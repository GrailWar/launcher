//! Small shared trust and ticket boundary. No networking or UI runtime inside the game.
use anyhow::{Context, Result, ensure};
use gwp::{VerifyingKey, link, public};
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
        c.keys()?;
        Ok(c)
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
                && !self.addresses.is_empty(),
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
#[cfg(all(test, windows))]
mod tests {
    use super::*;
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
