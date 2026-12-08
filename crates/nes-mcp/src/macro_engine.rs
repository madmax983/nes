//! A lightweight scripting engine for programmatic emulator control.
//!
//! The macro engine allows users to write simple, line-based text scripts to
//! deterministically drive the emulator's inputs and execution frames. This is
//! useful for automating repetitive tasks, creating save states at precise
//! moments, or testing specific gameplay sequences.

use nes_core::{Button, Command, NesCore};

/// Maximum number of frames one macro script may step in total.
///
/// This is ten minutes of NTSC emulation (60 frames/s), which takes roughly a
/// minute of wall time in a release build. Longer runs can be split across
/// several scripts or `run_macro` calls. Without a cap, a single
/// `WAIT 18446744073709551615` line (reachable from the MCP `run_macro` tool)
/// would block the calling thread forever. The budget covers the whole script,
/// so many large `WAIT` lines cannot add up past it either.
pub const MAX_MACRO_FRAMES: u64 = 60 * 60 * 10;

/// Returns the new running frame total if stepping `frames` more frames keeps
/// the script within [`MAX_MACRO_FRAMES`], or `None` if it would exceed it.
///
/// Mirrors `reserve_frames` in `nes-proof/src/macro_budget.rs`.
#[must_use]
#[inline]
pub const fn reserve_frames(elapsed: u64, frames: u64) -> Option<u64> {
    match elapsed.checked_add(frames) {
        Some(total) if total <= MAX_MACRO_FRAMES => Some(total),
        _ => None,
    }
}

/// Executes a simple line-based macro script on the given [`NesCore`].
///
/// Scripts are executed synchronously and block until the entire sequence
/// completes. This is useful for fast-forwarding the emulator state deterministically
/// without manual user interaction.
///
/// Supported commands:
/// - `WAIT <frames>`: Steps the emulator for the given number of frames. The
///   total across all `WAIT` lines may not exceed [`MAX_MACRO_FRAMES`].
/// - `PRESS <button>`: Presses the given controller button.
/// - `RELEASE <button>`: Releases the given controller button.
/// - `RESET`: Resets the emulator.
///
/// Empty lines and lines starting with `#` or `//` are ignored. Trailing text on
/// a line after a valid command is also ignored.
///
/// ## Errors
///
/// Returns an error if:
/// - A command is not recognized.
/// - A command is missing required arguments (e.g. `WAIT` without a frame count).
/// - An invalid frame count or button name is provided.
/// - A `WAIT` would push the script's total past [`MAX_MACRO_FRAMES`]. The
///   check happens before any of that line's frames run, and commands on
///   earlier lines have already taken effect.
/// - The underlying [`NesCore`] fails to execute a command.
///
/// **Performance optimization:** Iterators are used instead of `collect::<Vec<&str>>()` to parse parts of the line.
/// This removes a heap allocation for `Vec<&str>` per non-empty line in a macro script.
/// Additionally, `eq_ignore_ascii_case` is used to match string commands and arguments without allocating strings on the heap via `.to_uppercase()`.
///
/// ## Examples
///
/// ```
/// use nes_core::NesCore;
/// use nes_mcp::macro_engine::execute_macro_script;
///
/// let mut core = NesCore::new();
/// // In a real scenario, you'd load a ROM first:
/// // core.load_ines_rom(&rom_bytes).unwrap();
///
/// let script = "
/// WAIT 10
/// PRESS Start
/// WAIT 1
/// RELEASE Start
/// ";
///
/// let frames_elapsed = execute_macro_script(&mut core, script, None).unwrap();
/// assert_eq!(frames_elapsed, 11);
/// ```
pub fn execute_macro_script(
    core: &mut NesCore,
    script: &str,
    mut progress_callback: Option<&mut dyn FnMut(usize, usize)>,
) -> Result<u64, String> {
    let mut frames_elapsed = 0;
    let total_lines = if progress_callback.is_some() {
        Some(script.lines().count())
    } else {
        None
    };

    for (line_num, line) in script.lines().enumerate() {
        if let (Some(total), Some(cb)) = (total_lines, &mut progress_callback) {
            cb(line_num + 1, total);
        }
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }

        let mut parts = line.split_whitespace();
        let Some(command) = parts.next() else {
            continue;
        };

        if command.eq_ignore_ascii_case("WAIT") {
            let Some(arg) = parts.next() else {
                return Err(format!("Line {}: WAIT needs a frame count", line_num + 1));
            };
            let frames: u64 = arg
                .parse()
                .map_err(|_| format!("Line {}: Invalid frame count '{}'", line_num + 1, arg))?;
            if reserve_frames(frames_elapsed, frames).is_none() {
                let line_no = line_num + 1;
                return Err(format!(
                    "Line {line_no}: WAIT {frames} exceeds the macro frame budget \
                     ({frames_elapsed} of {MAX_MACRO_FRAMES} frames already used)"
                ));
            }
            for _ in 0..frames {
                core.execute(Command::StepFrame)
                    .map_err(|e| format!("Line {}: Core error: {}", line_num + 1, e))?;
                frames_elapsed += 1;
            }
        } else if command.eq_ignore_ascii_case("PRESS") || command.eq_ignore_ascii_case("HOLD") {
            let Some(arg) = parts.next() else {
                return Err(format!("Line {}: {} needs a button", line_num + 1, command));
            };
            let btn = parse_btn(arg)
                .ok_or_else(|| format!("Line {}: Invalid button '{}'", line_num + 1, arg))?;
            core.execute(Command::PressButton(btn))
                .map_err(|e| format!("Line {}: Core error: {}", line_num + 1, e))?;
        } else if command.eq_ignore_ascii_case("RELEASE") {
            let Some(arg) = parts.next() else {
                return Err(format!("Line {}: RELEASE needs a button", line_num + 1));
            };
            let btn = parse_btn(arg)
                .ok_or_else(|| format!("Line {}: Invalid button '{}'", line_num + 1, arg))?;
            core.execute(Command::ReleaseButton(btn))
                .map_err(|e| format!("Line {}: Core error: {}", line_num + 1, e))?;
        } else if command.eq_ignore_ascii_case("RESET") {
            core.execute(Command::Reset)
                .map_err(|e| format!("Line {}: Core error: {}", line_num + 1, e))?;
        } else {
            return Err(format!(
                "Line {}: Unknown command '{}'",
                line_num + 1,
                command
            ));
        }
    }

    Ok(frames_elapsed)
}

#[inline]
fn parse_btn(s: &str) -> Option<Button> {
    if s.eq_ignore_ascii_case("A") {
        Some(Button::A)
    } else if s.eq_ignore_ascii_case("B") {
        Some(Button::B)
    } else if s.eq_ignore_ascii_case("SELECT") {
        Some(Button::Select)
    } else if s.eq_ignore_ascii_case("START") {
        Some(Button::Start)
    } else if s.eq_ignore_ascii_case("UP") {
        Some(Button::Up)
    } else if s.eq_ignore_ascii_case("DOWN") {
        Some(Button::Down)
    } else if s.eq_ignore_ascii_case("LEFT") {
        Some(Button::Left)
    } else if s.eq_ignore_ascii_case("RIGHT") {
        Some(Button::Right)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nes_core::NesCore;

    #[test]
    fn test_execute_macro_script_wait() {
        let mut core = NesCore::new();
        let initial_frames = core.ppu_frame_counter();

        let script = "WAIT 5";
        let elapsed = execute_macro_script(&mut core, script, None).unwrap();

        assert_eq!(elapsed, 5);
        assert_eq!(core.ppu_frame_counter(), initial_frames + 5);
    }

    #[test]
    fn test_execute_macro_script_with_progress_callback() {
        let mut core = NesCore::new();
        let script = "
            WAIT 1
            PRESS A
            RELEASE A
        ";

        let mut lines_reported = 0;
        let mut max_total_lines = 0;
        let mut callback = |current: usize, total: usize| {
            lines_reported += 1;
            max_total_lines = total;
            // The script has 5 lines total (including empty lines).
            assert!(current <= total);
        };

        execute_macro_script(&mut core, script, Some(&mut callback)).unwrap();

        assert_eq!(lines_reported, 5);
        assert_eq!(max_total_lines, 5);
    }

    #[test]
    fn test_execute_macro_script_buttons() {
        let mut core = NesCore::new();
        assert_eq!(core.controller_bits(), 0);

        let script = "
            PRESS A
            PRESS Start
        ";
        let elapsed = execute_macro_script(&mut core, script, None).unwrap();
        assert_eq!(elapsed, 0); // PRESS doesn't wait
        assert_eq!(
            core.controller_bits(),
            Button::A.bit_mask() | Button::Start.bit_mask()
        );

        let script2 = "RELEASE A";
        let elapsed2 = execute_macro_script(&mut core, script2, None).unwrap();
        assert_eq!(elapsed2, 0);
        assert_eq!(core.controller_bits(), Button::Start.bit_mask());
    }

    #[test]
    fn test_execute_macro_script_comments_and_whitespace() {
        let mut core = NesCore::new();
        let script = "
            # This is a comment
            // Also a comment

            PRESS B
            WAIT 1
            RELEASE B
        ";
        let elapsed = execute_macro_script(&mut core, script, None).unwrap();
        assert_eq!(elapsed, 1);
        assert_eq!(core.controller_bits(), 0);
    }

    #[test]
    fn test_execute_macro_script_invalid_command() {
        let mut core = NesCore::new();
        let script = "JUMP 10";
        let res = execute_macro_script(&mut core, script, None);
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("Unknown command 'JUMP'"));
    }

    #[test]
    fn test_execute_macro_script_invalid_args() {
        let mut core = NesCore::new();
        let res = execute_macro_script(&mut core, "WAIT X", None);
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("Invalid frame count 'X'"));

        let res2 = execute_macro_script(&mut core, "PRESS MAGIC_BUTTON", None);
        assert!(res2.is_err());
        assert!(res2.unwrap_err().contains("Invalid button 'MAGIC_BUTTON'"));
    }

    #[test]
    fn test_execute_macro_script_accepts_trailing_tokens_for_known_commands() {
        let mut core = NesCore::new();
        let initial_frames = core.ppu_frame_counter();
        let script = "
            WAIT 2 trailing
            PRESS A trailing
            RELEASE A trailing
        ";
        let elapsed =
            execute_macro_script(&mut core, script, None).expect("script with extra args");
        assert_eq!(elapsed, 2);
        assert_eq!(core.ppu_frame_counter(), initial_frames + 2);
        assert_eq!(core.controller_bits(), 0);
    }

    #[test]
    fn test_execute_macro_script_reset_and_directional_buttons() {
        let mut core = NesCore::new();
        let script = "
            PRESS Select
            PRESS Up
            PRESS Down
            PRESS Left
            PRESS Right
            RESET
        ";
        let elapsed = execute_macro_script(&mut core, script, None).expect("script executes");
        assert_eq!(elapsed, 0);
        assert_eq!(core.controller_bits(), 0);
    }

    #[test]
    fn test_execute_macro_script_hold_alias_and_lowercase_buttons() {
        let mut core = NesCore::new();
        assert_eq!(core.controller_bits(), 0);

        let script = "
            HOLD a
            HOLD start
        ";
        let elapsed = execute_macro_script(&mut core, script, None).unwrap();
        assert_eq!(elapsed, 0);
        assert_eq!(
            core.controller_bits(),
            Button::A.bit_mask() | Button::Start.bit_mask()
        );

        let script2 = "RELEASE a";
        let elapsed2 = execute_macro_script(&mut core, script2, None).unwrap();
        assert_eq!(elapsed2, 0);
        assert_eq!(core.controller_bits(), Button::Start.bit_mask());
    }

    #[test]
    fn test_reserve_frames_boundaries() {
        assert_eq!(reserve_frames(0, 0), Some(0));
        assert_eq!(reserve_frames(0, MAX_MACRO_FRAMES), Some(MAX_MACRO_FRAMES));
        assert_eq!(reserve_frames(0, MAX_MACRO_FRAMES + 1), None);
        assert_eq!(reserve_frames(MAX_MACRO_FRAMES, 0), Some(MAX_MACRO_FRAMES));
        assert_eq!(reserve_frames(MAX_MACRO_FRAMES, 1), None);
        assert_eq!(reserve_frames(1, u64::MAX), None);
        assert_eq!(reserve_frames(u64::MAX, u64::MAX), None);
    }

    #[test]
    fn test_budget_matches_verus_model() {
        let proof = include_str!("../../nes-proof/src/macro_budget.rs");
        let line = proof
            .lines()
            .find(|l| l.contains("const MAX_MACRO_FRAMES"))
            .expect("proof declares MAX_MACRO_FRAMES");
        let value: u64 = line
            .rsplit('=')
            .next()
            .expect("constant has a value")
            .trim()
            .trim_end_matches(';')
            .replace('_', "")
            .parse()
            .expect("constant parses as u64");
        assert_eq!(value, MAX_MACRO_FRAMES);
    }

    proptest::proptest! {
        #[test]
        fn prop_reserve_frames_never_exceeds_budget(elapsed in 0..=MAX_MACRO_FRAMES, frames: u64) {
            match reserve_frames(elapsed, frames) {
                Some(total) => {
                    proptest::prop_assert!(total <= MAX_MACRO_FRAMES);
                    proptest::prop_assert_eq!(total, elapsed + frames);
                }
                None => proptest::prop_assert!(u128::from(elapsed) + u128::from(frames) > u128::from(MAX_MACRO_FRAMES)),
            }
        }
    }

    #[test]
    fn test_wait_u64_max_is_rejected_without_stepping() {
        let mut core = NesCore::new();
        let initial_frames = core.ppu_frame_counter();
        let err = execute_macro_script(&mut core, "WAIT 18446744073709551615", None).unwrap_err();
        assert!(err.contains("Line 1"), "{err}");
        assert!(err.contains("exceeds the macro frame budget"), "{err}");
        assert_eq!(core.ppu_frame_counter(), initial_frames);
    }

    #[test]
    fn test_wait_budget_is_cumulative_across_lines() {
        let mut core = NesCore::new();
        let initial_frames = core.ppu_frame_counter();
        let script = format!("WAIT 3\nWAIT {MAX_MACRO_FRAMES}");
        let err = execute_macro_script(&mut core, &script, None).unwrap_err();
        assert!(err.contains("Line 2"), "{err}");
        assert!(err.contains("3 of"), "{err}");
        // Line 1 ran; line 2 was refused before stepping any frame.
        assert_eq!(core.ppu_frame_counter(), initial_frames + 3);
    }

    #[test]
    fn test_execute_macro_script_missing_arguments() {
        let mut core = NesCore::new();

        let wait_err = execute_macro_script(&mut core, "WAIT", None).unwrap_err();
        assert!(
            wait_err.contains("WAIT needs a frame count"),
            "Expected missing frame count error for WAIT"
        );

        let press_err = execute_macro_script(&mut core, "PRESS", None).unwrap_err();
        assert!(
            press_err.contains("PRESS needs a button"),
            "Expected missing button error for PRESS"
        );

        let hold_err = execute_macro_script(&mut core, "HOLD", None).unwrap_err();
        assert!(
            hold_err.contains("HOLD needs a button"),
            "Expected missing button error for HOLD"
        );

        let release_err = execute_macro_script(&mut core, "RELEASE", None).unwrap_err();
        assert!(
            release_err.contains("RELEASE needs a button"),
            "Expected missing button error for RELEASE"
        );
    }
}
