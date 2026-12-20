#![no_main]
use gwp::*;
use libfuzzer_sys::fuzz_target;
use std::io::Cursor;

fuzz_target!(|data: &[u8]| {
    if data.len() > 2 * 1024 * 1024 {
        return;
    }
    let public = SigningKey::from_bytes(&[7; 32]).verifying_key();
    let _ = read_index(&mut Cursor::new(data), &public);
    // Exercise the post-signature deserializers directly inside this harness.
    if let Ok(index) = serde_json::from_slice::<Index>(data) {
        let end = index
            .blocks
            .last()
            .map(|b| b.offset.saturating_add(b.stored as u64))
            .unwrap_or(0);
        let _ = index.validate(end);
    }
    if let Ok(envelope) = serde_json::from_slice::<Envelope>(data) {
        let _ = envelope.verify(&[public], "development", 1);
    }
    if let Ok(manifest) = serde_json::from_slice::<Manifest>(data) {
        let _ = manifest.validate();
    }
    if let Ok(path) = std::str::from_utf8(data) {
        let _ = checked_path(path);
    }
});
