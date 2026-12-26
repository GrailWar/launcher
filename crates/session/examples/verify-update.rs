//! Release check using the same minisign implementation as tauri-plugin-updater.
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use minisign_verify::{PublicKey, Signature};
use std::{env, fs, path::PathBuf};

fn verify(data: &[u8], public: &str, signed: &str, version: &str) -> Result<()> {
    let decode = |s: &str| -> Result<String> { Ok(String::from_utf8(STANDARD.decode(s.trim())?)?) };
    let key = PublicKey::decode(&decode(public)?)?;
    let signature = Signature::decode(&decode(signed)?)?;
    key.verify(data, &signature, false)?;
    let mut versions = signature
        .trusted_comment()
        .split('\t')
        .filter_map(|field| field.strip_prefix("version:"));
    ensure!(
        versions.next() == Some(version) && versions.next().is_none(),
        "Missing or incorrect signed version"
    );
    Ok(())
}

fn main() -> Result<()> {
    let file = PathBuf::from(env::args_os().nth(1).context("Expected NSIS installer")?);
    verify(
        &fs::read(&file)?,
        &gw_session::Trust::load()?.updater_key,
        &fs::read_to_string(file.with_extension("exe.sig"))?,
        gw_session::VERSION,
    )
}

#[test]
fn tauri_signed_version() -> Result<()> {
    // Public test vector from tauri-plugin-updater 2.14.1 (offline_tests).
    let public = STANDARD.encode("untrusted comment: minisign public key: A49EF4746FA6E6D7\nRWTX5qZvdPSepDGWg2bz8n6ArQnBMwgQK1geVosorcbLzcunD+KJ+cYe");
    let original = "untrusted comment: signature from tauri secret key\nRUTX5qZvdPSepPF2zsjvP/L/TQtBLRnWRvaq+4omK1UEugtQp/USrGiI1v762sDy3id3aor7bRC9ETyeot6lMHHrWoZ5hjUM1Qc=\ntrusted comment: timestamp:1791649051\tfile:payload\tversion:2.0.0\nDDq2CLOEl5cQmC2eJRHlnZPVViOZsu1CjpPKQoei4A/XBfkDqGO0B+QMrcrHgEQ5qV3mne75tdFWhJpqUXh9AA==";
    let signed = STANDARD.encode(original);
    verify(b"test", &public, &signed, "2.0.0")?;
    assert!(verify(b"changed", &public, &signed, "2.0.0").is_err());
    assert!(verify(b"test", &public, &signed, "2.1.0").is_err());
    let changed = STANDARD.encode(original.replace("2.0.0", "2.1.0"));
    assert!(verify(b"test", &public, &changed, "2.1.0").is_err());
    Ok(())
}
