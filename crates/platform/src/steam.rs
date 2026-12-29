use anyhow::{Context, Result, bail, ensure};
use gwp::link;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Command,
};
use tokio_util::sync::CancellationToken;

pub const APP_ID: &str = "4000";
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Game {
    #[serde(default)]
    pub display: crate::engine::DisplayMode,
    pub steam: PathBuf,
    pub directory: PathBuf,
    pub build: String,
    pub branch: String,
}
impl Game {
    /// Downloads and admission can outlast an update or a Steam library move.
    pub(crate) fn recheck(&self) -> Result<()> {
        let current = discover(Some(
            self.steam.parent().context("Не найден каталог Steam.")?,
        ))?;
        ensure!(
            self.steam == current.steam
                && self.directory == current.directory
                && self.build == current.build
                && self.branch == current.branch,
            "Установка Garry’s Mod изменилась. Дождитесь окончания обновления в Steam и повторите проверку."
        );
        Ok(())
    }
}
fn pairs(s: &str) -> Vec<(String, String)> {
    let mut pairs = vec![];
    for line in s.lines() {
        let mut chars = line.trim().chars().peekable();
        let mut value = || -> Option<String> {
            while chars.peek().is_some_and(|c| c.is_whitespace()) {
                chars.next();
            }
            if chars.next() != Some('"') {
                return None;
            }
            let mut buf = String::new();
            while let Some(c) = chars.next() {
                match c {
                    '"' => return Some(buf),
                    '\\' => match chars.peek() {
                        Some('\\' | '"') => buf.push(chars.next()?),
                        _ => buf.push(c),
                    },
                    _ => buf.push(c),
                }
            }
            None
        };
        if let Some(k) = value()
            && let Some(v) = value()
        {
            pairs.push((k.to_ascii_lowercase(), v));
        }
    }
    pairs
}
fn vdf(p: &Path) -> Result<Vec<(String, String)>> {
    ensure!(p.metadata()?.len() <= 8 * 1024 * 1024, "VDF file too large");
    Ok(pairs(&fs::read_to_string(p)?))
}
#[cfg(windows)]
fn registry() -> Option<PathBuf> {
    use std::ptr::null_mut;
    use windows_sys::Win32::System::Registry::*;
    let name = "Software\\Valve\\Steam\0"
        .encode_utf16()
        .collect::<Vec<_>>();
    let value = "SteamPath\0".encode_utf16().collect::<Vec<_>>();
    let mut data = [0u16; 2048];
    let mut len = 4096;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            name.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            data.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if r != 0 || len < 4 {
        return None;
    }
    Some(
        String::from_utf16(&data[..len as usize / 2 - 1])
            .ok()?
            .replace('/', "\\")
            .into(),
    )
}
#[cfg(not(windows))]
fn registry() -> Option<PathBuf> {
    None
}

pub fn discover(custom: Option<&Path>) -> Result<Game> {
    let mut roots = vec![];
    if let Some(p) = custom {
        roots.push(p.to_owned())
    } else {
        roots.extend(registry());
        for var in ["ProgramFiles(x86)", "ProgramFiles"] {
            if let Some(dir) = std::env::var_os(var) {
                roots.push(PathBuf::from(dir).join("Steam"))
            }
        }
    }
    let steam = roots
        .into_iter()
        .find(|p| p.is_absolute() && p.join("steam.exe").is_file())
        .context("Не найден Steam. Укажите папку со steam.exe.")?;
    let mut libs = vec![steam.clone()];
    let library = steam.join("steamapps/libraryfolders.vdf");
    if library.exists() {
        for (k, v) in vdf(&library)? {
            let p = PathBuf::from(v);
            if (k == "path" || k.parse::<u32>().is_ok()) && p.is_absolute() && !libs.contains(&p) {
                libs.push(p)
            }
        }
    }
    for lib in libs {
        let base = lib.join("steamapps");
        let file = base.join("appmanifest_4000.acf");
        if !file.exists() {
            continue;
        }
        let map = vdf(&file)?;
        let val = |key: &str| {
            map.iter()
                .find(|p| p.0 == key)
                .map(|p| p.1.as_str())
                .unwrap_or("")
        };
        ensure!(
            val("appid") == APP_ID && val("installdir").eq_ignore_ascii_case("GarrysMod"),
            "Повреждён манифест Steam."
        );
        ensure!(
            val("stateflags") == "4"
                && gwp::valid_build(val("buildid"))
                && val("buildid").bytes().any(|b| b != b'0'),
            "Дождитесь окончания установки Garry’s Mod в Steam."
        );
        let branch = val("betakey");
        ensure!(
            matches!(branch, "" | "public" | "x86-64" | "x86_64"),
            "Неизвестная ветка Garry’s Mod."
        );
        let dir = base.join("common").join(val("installdir"));
        for p in [
            &dir,
            &dir.join("garrysmod"),
            &dir.join("bin"),
            &dir.join("bin/win64"),
        ] {
            ensure!(
                p.is_dir() && !link(&p.symlink_metadata()?),
                "Неполная или перенаправленная установка."
            );
        }
        for name in [
            "gmod_win64.exe",
            "bin/win64/engine.dll",
            "bin/win64/shaderapidx9.dll",
        ] {
            ensure!(
                pe64(&dir.join(name), name.ends_with(".dll")).unwrap_or(false),
                "Нужна установка x86-64. Проверьте файлы в Steam ({name})."
            );
        }
        return Ok(Game {
            display: Default::default(),
            steam: steam.join("steam.exe"),
            directory: dir,
            build: val("buildid").to_string(),
            branch: if branch.is_empty() {
                "public".into()
            } else {
                branch.to_string()
            },
        });
    }
    bail!("Garry’s Mod не установлен в библиотеках Steam.")
}
pub fn pe64(p: &Path, dll: bool) -> Result<bool> {
    let meta = p.symlink_metadata()?;
    if link(&meta) || !meta.is_file() || meta.len() < 64 {
        return Ok(false);
    }
    let mut f = fs::File::open(p)?;
    let mut h = [0u8; 64];
    f.read_exact(&mut h)?;
    if &h[..2] != b"MZ" {
        return Ok(false);
    }
    let pos = u32::from_le_bytes(h[60..64].try_into()?);
    if pos < 64 || u64::from(pos) + 26 > meta.len() {
        return Ok(false);
    }
    f.seek(SeekFrom::Start(pos as u64))?;
    f.read_exact(&mut h[..26])?;
    let sections = u16::from_le_bytes(h[6..8].try_into()?);
    let optional = u16::from_le_bytes(h[20..22].try_into()?);
    let flags = u16::from_le_bytes(h[22..24].try_into()?);
    Ok(&h[..6] == b"PE\0\0\x64\x86"
        && (1..=96).contains(&sections)
        && optional >= 112
        && u64::from(pos) + 24 + u64::from(optional) + 40 * u64::from(sections) <= meta.len()
        && flags & 2 != 0
        && (flags & 0x2000 != 0) == dll
        && h[24..26] == [0x0b, 0x02])
}
#[cfg(windows)]
pub fn running() -> Result<bool> {
    Ok(!process_snapshot(true)?.is_empty())
}
#[cfg(windows)]
pub(crate) fn game_processes() -> Result<Vec<(u32, u32)>> {
    // Standby authenticates only instances of the game's own executable.
    process_snapshot(false)
}
#[cfg(windows)]
fn process_snapshot(include_cef: bool) -> Result<Vec<(u32, u32)>> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::*,
    };
    // Keep parent IDs from the same snapshot. CEF may run several helpers
    // under the game's executable name. Any of them still blocks a file swap.
    unsafe {
        let handle = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut data = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(handle, &mut data);
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            CloseHandle(handle);
            return Err(err.into());
        }
        let mut found = Vec::new();
        while ok != 0 {
            let n = data
                .szExeFile
                .iter()
                .position(|b| *b == 0)
                .unwrap_or(data.szExeFile.len());
            let name = String::from_utf16_lossy(&data.szExeFile[..n]);
            if matches!(
                name.to_ascii_lowercase().as_str(),
                "gmod.exe" | "gmod_win64.exe" | "gmod_win32.exe"
            ) || include_cef && name.eq_ignore_ascii_case("grailwar_cef.exe")
            {
                found.push((data.th32ProcessID, data.th32ParentProcessID));
            }
            ok = Process32NextW(handle, &mut data);
        }
        let last = std::io::Error::last_os_error();
        CloseHandle(handle);
        if last.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
            return Err(last.into());
        }
        Ok(found)
    }
}
#[cfg(not(windows))]
pub fn running() -> Result<bool> {
    bail!("Windows required")
}

pub async fn resolve(server: &str) -> Result<Vec<SocketAddr>> {
    let (host, port) = server
        .rsplit_once(':')
        .context("Проверьте адрес сервера.")?;
    ensure!(
        host.len() <= 253
            && !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.'),
        "Неверное имя сервера."
    );
    let port = port.parse::<u16>()?;
    ensure!(port != 0, "Порт не указан.");
    let addresses = tokio::time::timeout(
        std::time::Duration::from_secs(6),
        tokio::net::lookup_host((host, port)),
    )
    .await??
    .filter(|a| a.is_ipv4() && !a.ip().is_multicast() && !a.ip().is_unspecified())
    .take(8)
    .collect::<Vec<_>>();
    ensure!(!addresses.is_empty(), "Сервер не найден.");
    Ok(addresses)
}
pub fn arguments(addr: SocketAddr) -> Vec<String> {
    vec![
        "-applaunch".into(),
        APP_ID.into(),
        "-64bit".into(),
        "+connect".into(),
        addr.to_string(),
    ]
}
pub(crate) fn play(
    game: &Game,
    addr: SocketAddr,
    preload: bool,
    cancel: &CancellationToken,
) -> Result<()> {
    game.recheck()?;
    ensure!(!running()?, "Закройте Garry’s Mod перед запуском.");
    let mut args = arguments(addr);
    if preload {
        args.insert(3, "-noworkshop".into());
    }
    if let Some(v) = game.display.arguments() {
        args.insert(3, v.into())
    }
    ensure!(!cancel.is_cancelled(), "Запуск отменён.");
    Command::new(&game.steam)
        .args(args)
        .spawn()
        .context("Не удалось открыть Steam.")?;
    Ok(())
}
pub fn restore(game: &Game) -> Result<()> {
    ensure!(!running()?, "Сначала закройте Garry’s Mod.");
    Command::new(&game.steam)
        .arg("steam://validate/4000")
        .spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn folders_and_args() {
        assert_eq!(
            pairs("\"path\"  \"D:\\\\Игры Steam\"\n{")[0].1,
            "D:\\Игры Steam"
        );
        let args = arguments("127.0.0.1:27015".parse().unwrap());
        assert_eq!(
            args,
            [
                "-applaunch",
                "4000",
                "-64bit",
                "+connect",
                "127.0.0.1:27015"
            ]
        );
        assert!(!args.iter().any(|s| s.contains("ticket")));
    }
    #[test]
    fn missing_and_wrong_branch() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let d = dir.path();
        assert!(discover(Some(d)).is_err());
        fs::write(d.join("steam.exe"), [])?;
        assert!(discover(Some(d)).is_err());
        fs::create_dir_all(d.join("steamapps"))?;
        fs::write(
            d.join("steamapps/appmanifest_4000.acf"),
            "\"appid\" \"4000\"\n\"installdir\" \"GarrysMod\"\n\"StateFlags\" \"4\"\n\"buildid\" \"1\"\n\"betakey\" \"unsupported\"",
        )?;
        assert!(discover(Some(d)).unwrap_err().to_string().contains("ветка"));
        Ok(())
    }
    #[test]
    #[ignore = "requires a local Steam installation"]
    fn actual_installation() -> Result<()> {
        let g = discover(None)?;
        println!(
            "Garry's Mod {} {}, running={}",
            g.build,
            g.branch,
            running()?
        );
        Ok(())
    }
}
