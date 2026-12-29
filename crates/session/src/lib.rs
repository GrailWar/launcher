//! Small shared trust and ticket boundary. No networking or UI runtime inside the game.
use anyhow::{Context, Result, ensure};
use gwp::{Manifest, VerifyingKey, key_id, link, public};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use zeroize::{Zeroize, Zeroizing};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const TICKET: &str = "launch.bin";
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct Trust {
    pub origin: String,
    pub manifest_keys: Vec<String>,
    #[serde(default)]
    pub package_keys: Vec<String>,
    pub updater_key: String,
    pub mirrors: Vec<String>,
}
impl Trust {
    pub fn load() -> Result<Self> {
        let c: Self = serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/client.json")))?;
        ensure!(
            c.origin == "https://grailwar.ru"
                || c.origin
                    .strip_prefix("https://")
                    .is_some_and(|s| s.ends_with(".grailwar.ru")
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')),
            "invalid site origin"
        );
        // Validate the entire public configuration during CI and at startup,
        // even on clients without an installed manifest yet.
        c.trusted_packagers()?;
        Ok(c)
    }
    pub fn trusted_packagers(&self) -> Result<Vec<VerifyingKey>> {
        let keys = self
            .package_keys
            .iter()
            .map(|v| public(v))
            .collect::<Result<Vec<_>>>()?;
        let server = self.keys()?;
        ensure!(
            keys.iter().all(|k| !server.contains(k)),
            "Ключ упаковщика совпадает с ключом манифеста."
        );
        Ok(keys)
    }
    pub fn package_keys(&self, manifest: &Manifest) -> Result<Vec<VerifyingKey>> {
        let mut keys = self.trusted_packagers()?;
        // Only pre-module packages may use the old shared signer. Check each
        // catalog before admitting legacy keys, including on the fast path.
        for p in &manifest.packages {
            if p.module.is_some() {
                ensure!(
                    keys.iter().any(|k| key_id(k.as_bytes()) == p.signing_key),
                    "Нет доверенного ключа для модуля «{}». Обновите лаунчер.",
                    p.title
                );
            }
        }
        if manifest.packages.iter().any(|p| p.module.is_none()) {
            keys.extend(self.keys()?);
        }
        Ok(keys)
    }
    pub fn keys(&self) -> Result<Vec<VerifyingKey>> {
        self.manifest_keys.iter().map(|v| public(v)).collect()
    }
}
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub fn data_dir() -> Result<PathBuf> {
    product_dir("Client")
}
pub fn product_dir(name: &str) -> Result<PathBuf> {
    ensure!(matches!(name, "Client" | "Publisher"), "invalid app");
    let mut root =
        PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA unavailable")?);
    ensure!(
        root.is_absolute() && root.is_dir(),
        "invalid local directory"
    );
    for folder in ["GrailWar", name] {
        root.push(folder);
        if let Err(e) = fs::create_dir(&root)
            && e.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(e.into());
        }
        let meta = root.symlink_metadata()?;
        ensure!(meta.is_dir() && !link(&meta), "linked data directory");
    }
    Ok(root)
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ticket {
    // Pre-module Runtime versions reject unknown fields, including a null selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modules: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preload_map: bool,
    pub id: String,
    pub ticket: String,
    pub channel: String,
    pub generation: u64,
    pub expires: u64,
    pub keys: Vec<String>,
    pub pipe: String,
    pub manifest: String,
    pub server: String,
    pub addresses: Vec<String>,
    pub cache_mib: usize,
}
impl Drop for Ticket {
    fn drop(&mut self) {
        self.ticket.zeroize();
        self.keys.zeroize();
        self.pipe.zeroize();
    }
}
impl Ticket {
    pub fn validate(&self) -> Result<()> {
        let n = now();
        ensure!(
            self.generation > 0
                && self.id.len() == 32
                && self.id.bytes().all(|b| b.is_ascii_hexdigit())
                && gwp::is_hash(&self.ticket)
                && gwp::is_hash(&self.pipe)
                && gwp::is_hash(&self.manifest)
                && self.expires > n
                && self.expires <= n + 360
                && self.keys.len() <= 64
                && self.keys.iter().all(|k| gwp::is_hash(k))
                && matches!(
                    self.channel.as_str(),
                    "development" | "testing" | "production"
                )
                && self.modules.as_ref().is_none_or(|ids| {
                    (1..=256).contains(&ids.len())
                        && ids
                            .iter()
                            .enumerate()
                            .all(|(i, id)| gwp::valid_id(id) && !ids[..i].contains(id))
                })
                && (1..=8).contains(&self.addresses.len())
                && self
                    .addresses
                    .iter()
                    .all(|v| v
                        .parse::<std::net::SocketAddrV4>()
                        .is_ok_and(|a| a.port() != 0
                            && !a.ip().is_unspecified()
                            && !a.ip().is_multicast())),
            "invalid or expired launch ticket"
        );
        Ok(())
    }
    pub fn pipe_name(&self) -> String {
        format!(r"\\.\pipe\GrailWar-{}", self.pipe)
    }
}
pub fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("invalid path")?;
    fs::create_dir_all(dir)?;
    ensure!(
        !link(&dir.symlink_metadata()?) && !path.symlink_metadata().is_ok_and(|m| link(&m)),
        "unsafe file"
    );
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}
#[cfg(windows)]
fn dpapi(input: &[u8], protect: bool) -> Result<Zeroizing<Vec<u8>>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
    let b = CRYPT_INTEGER_BLOB {
        cbData: input.len().try_into()?,
        pbData: input.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    let f = CRYPTPROTECT_UI_FORBIDDEN;
    // DPAPI frees the returned allocation via LocalFree. Use the current Windows user, never LOCAL_MACHINE.
    unsafe {
        let ok = if protect {
            CryptProtectData(&b, null(), null(), null(), null(), f, &mut out)
        } else {
            CryptUnprotectData(&b, null_mut(), null(), null(), null(), f, &mut out)
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        ensure!(!out.pbData.is_null(), "empty DPAPI buffer");
        let bytes = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let value = Zeroizing::new(bytes.to_vec());
        bytes.zeroize();
        LocalFree(out.pbData.cast());
        Ok(value)
    }
}
#[cfg(not(windows))]
fn dpapi(_input: &[u8], _protect: bool) -> Result<Zeroizing<Vec<u8>>> {
    anyhow::bail!("DPAPI requires Windows")
}

pub fn seal(path: &Path, value: &impl Serialize) -> Result<()> {
    let raw = Zeroizing::new(serde_json::to_vec(value)?);
    atomic(path, &dpapi(&raw, true)?)
}
pub fn unseal<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let m = path.symlink_metadata()?;
    ensure!(
        m.is_file() && !link(&m) && m.len() < 1024 * 1024,
        "invalid private file"
    );
    Ok(serde_json::from_slice(&dpapi(&fs::read(path)?, false)?)?)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_omits_selection_only_for_legacy_runtime() -> Result<()> {
        let legacy = serde_json::json!({
            "id":"ab".repeat(16),"ticket":"12".repeat(32),"channel":"production",
            "generation":1,"expires":now()+180,"keys":[],"pipe":"34".repeat(32),
            "manifest":"56".repeat(32),"server":"a","addresses":["127.0.0.1:27015"],"cache_mib":8
        });
        let mut ticket: Ticket = serde_json::from_value(legacy.clone())?;
        ticket.validate()?;
        assert_eq!(serde_json::to_value(&ticket)?, legacy);
        ticket.modules = Some(vec!["core".into()]);
        ticket.validate()?;
        assert_eq!(
            serde_json::to_value(&ticket)?["modules"],
            serde_json::json!(["core"])
        );
        ticket.modules = Some(vec![]);
        assert!(ticket.validate().is_err());
        Ok(())
    }

    #[test]
    fn public_configuration_and_key_roles() -> Result<()> {
        let mut trust = Trust::load()?;
        let package_key = gwp::SigningKey::from_bytes(&[7; 32]).verifying_key();
        let public: String = package_key
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        trust.manifest_keys.clear();
        trust.package_keys = vec![public.clone()];
        assert_eq!(trust.trusted_packagers()?, [package_key]);
        trust.manifest_keys.push(public);
        assert!(trust.trusted_packagers().is_err());
        trust.package_keys = vec!["00".repeat(32)];
        assert!(trust.trusted_packagers().is_err());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_roundtrip() -> Result<()> {
        let d = tempfile::tempdir()?;
        let p = d.path().join("session.bin");
        let text = "sensitive-client-data";
        seal(&p, &text)?;
        let mut b = fs::read(&p)?;
        assert!(!b.windows(text.len()).any(|w| w == text.as_bytes()));
        assert_eq!(unseal::<String>(&p)?, text);
        let last = b.len() - 1;
        b[last] ^= 0xff;
        fs::write(&p, b)?;
        assert!(unseal::<String>(&p).is_err());
        Ok(())
    }
}
