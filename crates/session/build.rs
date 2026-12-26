use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{env, fs, path::PathBuf};

// Never include a server sidecar by accident. Serialize a closed, strictly public schema.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Public {
    origin: String,
    manifest_keys: Vec<String>,
    #[serde(default)]
    package_keys: Vec<String>,
    updater_key: String,
    mirrors: Vec<String>,
}
fn dns(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        })
}
fn tauri_key(encoded: &str) -> bool {
    if encoded.len() > 512 {
        return false;
    }
    let Some(text) = STANDARD
        .decode(encoded)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
    else {
        return false;
    };
    let mut lines = text.lines();
    lines
        .next()
        .is_some_and(|s| s.starts_with("untrusted comment: minisign public key: "))
        && lines
            .next()
            .and_then(|s| STANDARD.decode(s).ok())
            .is_some_and(|k| k.len() == 42 && k.starts_with(b"Ed"))
        && lines.next().is_none()
}
fn main() {
    println!("cargo:rerun-if-env-changed=GW_CLIENT_CONFIG");
    println!("cargo:rerun-if-env-changed=GW_REQUIRE_TRUST");
    let file = env::var_os("GW_CLIENT_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("../../configs/client.json"));
    println!("cargo:rerun-if-changed={}", file.display());
    let src = fs::read(file).expect("missing GrailWar public configuration");
    let Some(p) = serde_json::from_slice::<Public>(&src).ok() else {
        panic!("only a public client.json is permitted")
    };
    let host = p.origin.strip_prefix("https://").unwrap_or("");
    assert!(
        dns(host) && (host == "grailwar.ru" || host.ends_with(".grailwar.ru")),
        "invalid GrailWar HTTPS origin"
    );
    assert!(
        p.manifest_keys.len() <= 16
            && p.package_keys.len() <= 32
            && p.manifest_keys
                .iter()
                .chain(&p.package_keys)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == p.manifest_keys.len() + p.package_keys.len()
            && p.manifest_keys
                .iter()
                .chain(&p.package_keys)
                .all(|s| s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    && !s.bytes().all(|b| b == b'0')),
        "invalid public key or shared manifest and package key"
    );
    assert!(
        p.mirrors.len() <= 16 && p.mirrors.iter().all(|s| dns(s)),
        "invalid mirror host"
    );
    assert!(
        p.updater_key.is_empty() || tauri_key(&p.updater_key),
        "Tauri public key expected"
    );
    if env::var("GW_REQUIRE_TRUST").as_deref() == Ok("1") {
        assert!(
            !p.manifest_keys.is_empty() && !p.package_keys.is_empty() && !p.updater_key.is_empty(),
            "distribution requires manifest, package and updater public keys"
        );
    }
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("client.json"),
        serde_json::to_vec(&p).unwrap(),
    )
    .unwrap();
}
