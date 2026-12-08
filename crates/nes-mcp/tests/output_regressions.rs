//! Regression tests for the shared MCP output state.
//!
//! - #1517: `publish_frame_with` / `publish_audio_with` must not hold the
//!   output lock while running the caller's closure, so reading output from
//!   inside the closure cannot deadlock.
//! - A panicking closure must not poison the output state; later calls keep
//!   working. (These replace the old `havoc_*` tests that asserted the
//!   poisoning with `#[should_panic(expected = "output state lock")]`.)
//! - #1518: an absurd audio length or frame size is rejected up front instead
//!   of overflowing `Vec` capacity under the lock.

use nes_mcp::{
    MAX_AUDIO_CHUNK_SAMPLES, MAX_FRAME_RGBA_BYTES, audio_chunk, frame_chunk,
    latest_output_metadata, publish_audio, publish_audio_with, publish_frame, publish_frame_with,
};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

/// Runs `f` on another thread and fails the test if it does not finish
/// within a generous timeout (a deadlock would hang forever).
fn finishes_in_time(f: impl FnOnce() + Send + 'static) {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        f();
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(10))
        .expect("operation deadlocked");
}

#[test]
fn reading_frames_inside_publish_frame_with_does_not_deadlock() {
    finishes_in_time(|| {
        let published = publish_frame_with(256, 240, |buf| {
            let chunk = frame_chunk(0).expect("frame chunk");
            assert!(!chunk.rgba.is_empty());
            let _ = latest_output_metadata();
            let _ = audio_chunk(0);
            buf[0] = 7;
        });
        assert!(published);
    });
}

#[test]
fn reading_audio_inside_publish_audio_with_does_not_deadlock() {
    finishes_in_time(|| {
        let published = publish_audio_with(735, |buf| {
            let chunk = audio_chunk(0).expect("audio chunk");
            assert!(!chunk.samples.is_empty());
            let _ = frame_chunk(0);
            buf[0] = 7;
        });
        assert!(published);
    });
}

#[test]
fn nested_publish_inside_closure_does_not_deadlock() {
    finishes_in_time(|| {
        assert!(publish_frame_with(256, 240, |_| {
            publish_audio(vec![0; 735]);
            assert!(publish_audio_with(735, |_| {}));
        }));
    });
}

#[test]
fn panicking_frame_closure_does_not_poison_output_state() {
    let before = latest_output_metadata().frame_seq;
    let joined = thread::spawn(|| {
        publish_frame_with(256, 240, |_| panic!("closure panic"));
    })
    .join();
    assert!(
        joined.is_err(),
        "closure panic should propagate to its thread"
    );

    // Every entry point keeps working afterwards.
    assert!(frame_chunk(0).is_some());
    assert!(audio_chunk(0).is_some());
    publish_frame(256, 240, vec![1; 256 * 240 * 4]);
    assert!(publish_frame_with(256, 240, |buf| buf[0] = 9));
    assert!(latest_output_metadata().frame_seq >= before + 2);
}

#[test]
fn panicking_audio_closure_does_not_poison_output_state() {
    let before = latest_output_metadata().audio_seq;
    let joined = thread::spawn(|| {
        publish_audio_with(256, |_| panic!("closure panic"));
    })
    .join();
    assert!(
        joined.is_err(),
        "closure panic should propagate to its thread"
    );

    assert!(audio_chunk(0).is_some());
    assert!(frame_chunk(0).is_some());
    publish_audio(vec![0; 735]);
    assert!(publish_audio_with(735, |buf| buf[0] = 3));
    assert!(latest_output_metadata().audio_seq >= before + 2);
}

#[test]
fn panicking_closure_does_not_publish_partial_output() {
    // A closure that panics mid-write must leave the published chunk intact.
    let joined = thread::spawn(|| {
        publish_audio_with(4, |buf| {
            buf.fill(i16::MIN);
            panic!("closure panic after partial write");
        });
    })
    .join();
    assert!(joined.is_err());
    let chunk = audio_chunk(0).expect("audio chunk");
    assert!(
        chunk.samples.len() != 4 || chunk.samples.iter().any(|&s| s != i16::MIN),
        "partial output from a panicking closure was published"
    );
}

#[test]
fn huge_audio_length_is_rejected_without_panicking() {
    let before = latest_output_metadata().audio_seq;
    let mut ran = false;
    assert!(!publish_audio_with(usize::MAX, |_| ran = true));
    assert!(!publish_audio_with(MAX_AUDIO_CHUNK_SAMPLES + 1, |_| ran = true));
    assert!(!ran, "closure must not run for a rejected length");
    // Output state is still usable and was not bumped by the rejected calls.
    assert!(audio_chunk(0).is_some());
    assert!(latest_output_metadata().audio_seq >= before);
    assert!(publish_audio_with(MAX_AUDIO_CHUNK_SAMPLES, |buf| {
        assert_eq!(buf.len(), MAX_AUDIO_CHUNK_SAMPLES);
    }));
}

#[test]
fn huge_frame_dimensions_are_rejected_without_panicking() {
    let mut ran = false;
    assert!(!publish_frame_with(u32::MAX, u32::MAX, |_| ran = true));
    assert!(!publish_frame_with(65_535, 65_535, |_| ran = true));
    assert!(!ran, "closure must not run for rejected dimensions");
    assert!(frame_chunk(0).is_some());
    const { assert!(MAX_FRAME_RGBA_BYTES >= 256 * 240 * 4) };
}

#[test]
fn published_closure_output_is_visible_to_readers() {
    finishes_in_time(|| {
        assert!(publish_audio_with(3, |buf| buf.copy_from_slice(&[1, 2, 3])));
        let seq = latest_output_metadata().audio_seq;
        let chunk = audio_chunk(seq).expect("audio chunk");
        assert!(chunk.seq >= seq);
    });
}
