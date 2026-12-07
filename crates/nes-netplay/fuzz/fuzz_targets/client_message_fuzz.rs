//! Fuzzes JSON decoding of netplay `ClientMessage`s: arbitrary bytes must
//! never panic the deserializer.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nes_netplay::ClientMessage;

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = serde_json::from_str::<ClientMessage>(s);
    }
});
