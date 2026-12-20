use anyhow::Result;
use gw_session::{seal, unseal};
use gwp::digest;
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use std::path::Path;
use zeroize::Zeroizing;

pub fn random_id() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}
#[derive(Serialize, Deserialize)]
pub struct Device {
    pub installation: String,
    pub hardware: String,
    pub consent: bool,
}
impl Device {
    pub fn load(root: &Path, consent: bool) -> Result<Self> {
        anyhow::ensure!(
            consent,
            "Подтвердите обработку идентификатора устройства в настройках."
        );
        let p = root.join("device.bin");
        let install = if p.exists() {
            unseal::<String>(&p)?
        } else {
            let token = random_id();
            seal(&p, &token)?;
            token
        };
        Ok(Self {
            installation: digest(format!("grailwar:installation:v1:{install}")),
            hardware: hardware().unwrap_or_default(),
            consent,
        })
    }
}
#[cfg(windows)]
fn hardware() -> Option<String> {
    use windows_sys::Win32::System::SystemInformation::GetSystemFirmwareTable;
    // Use only SMBIOS type 1's UUID. Discard firmware bytes immediately, including on parse errors.
    const RSMB: u32 = u32::from_be_bytes(*b"RSMB");
    let n = unsafe { GetSystemFirmwareTable(RSMB, 0, std::ptr::null_mut(), 0) };
    if !(32..=4 * 1024 * 1024).contains(&n) {
        return None;
    }
    let mut raw = Zeroizing::new(vec![0u8; n as usize]);
    if unsafe { GetSystemFirmwareTable(RSMB, 0, raw.as_mut_ptr(), n) } != n {
        return None;
    }
    firmware_uuid(&raw)
}
#[cfg(not(windows))]
fn hardware() -> Option<String> {
    None
}
fn firmware_uuid(raw: &[u8]) -> Option<String> {
    let mut data = raw.get(8..)?;
    while data.len() >= 4 {
        let len = data[1] as usize;
        if len < 4 || len > data.len() || data[0] == 127 {
            return None;
        }
        if data[0] == 1 && len >= 24 {
            let uuid = &data[8..24];
            if uuid.iter().all(|b| *b == 0) || uuid.iter().all(|b| *b == 255) {
                return None;
            }
            return Some(digest(
                Zeroizing::new([b"grailwar:board:v1:".as_slice(), uuid].concat()).as_slice(),
            ));
        }
        let text = data.get(len..)?;
        let end = text.windows(2).position(|v| v == [0, 0])?;
        data = text.get(end + 2..)?;
    }
    None
}
#[test]
fn rejects_missing_uuid() {
    let mut raw = [0u8; 34];
    raw[8] = 1;
    raw[9] = 24;
    assert!(firmware_uuid(&raw).is_none());
    raw[17] = 3;
    assert_eq!(firmware_uuid(&raw).unwrap().len(), 64);
    assert!(firmware_uuid(&raw[..20]).is_none());
}
