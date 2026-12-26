use anyhow::{Context, Result, bail, ensure};
use std::fs;
use std::path::{Path, PathBuf};

pub fn checked_path(input: &str) -> Result<String> {
    ensure!(
        !input.is_empty() && input.len() <= 512,
        "invalid virtual path length"
    );
    let path = input.replace('\\', "/").to_lowercase();
    ensure!(path.len() <= 512, "virtual path too long");
    for s in path.split('/') {
        ensure!(
            !s.is_empty() && s.len() <= 240 && !s.ends_with(['.', ' ']) && !s.starts_with(' '),
            "bad path component in {input}"
        );
        ensure!(
            !s.chars().any(|c| c.is_control()
                || "<>:\"|?*".contains(c)
                || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')),
            "unsafe path: {input}"
        );
        let stem = s.split('.').next().unwrap_or("").trim_end();
        ensure!(
            !matches!(
                stem,
                "con" | "prn" | "aux" | "nul" | "conin$" | "conout$" | "clock$"
            ),
            "reserved name"
        );
        if let Some(tail) = stem
            .strip_prefix("com")
            .or_else(|| stem.strip_prefix("lpt"))
        {
            ensure!(
                !matches!(
                    tail,
                    "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                ),
                "reserved device"
            );
        }
    }
    Ok(path)
}

pub fn valid_id(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
}
pub fn is_hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

pub fn link(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        m.is_symlink()
    }
}
/// Walk one directory at a time. Never follow a symlink, junction or other reparse point.
pub fn safe_join(root: &Path, rel: &str, create: bool) -> Result<PathBuf> {
    safe_destination(root, rel, create, false)
}
/// Create an explicit virtual directory without traversing reparse points.
pub fn safe_directory(root: &Path, rel: &str) -> Result<PathBuf> {
    safe_destination(root, rel, true, true)
}
fn safe_destination(root: &Path, rel: &str, create: bool, directory: bool) -> Result<PathBuf> {
    let path = checked_path(rel)?;
    ensure!(
        !link(&root.symlink_metadata()?) && root.is_dir(),
        "unsafe root"
    );
    let mut dst = root.to_path_buf();
    let mut segments = path.split('/').peekable();
    while let Some(segment) = segments.next() {
        dst.push(segment);
        match dst.symlink_metadata() {
            Ok(meta) => ensure!(
                !link(&meta)
                    && if directory || segments.peek().is_some() {
                        meta.is_dir()
                    } else {
                        meta.is_file()
                    },
                "unsafe destination {}",
                dst.display()
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && create => {
                if directory || segments.peek().is_some() {
                    if let Err(e) = fs::create_dir(&dst)
                        && e.kind() != std::io::ErrorKind::AlreadyExists
                    {
                        return Err(e.into());
                    }
                    let m = dst.symlink_metadata()?;
                    ensure!(m.is_dir() && !link(&m), "unsafe parent");
                }
            }
            Err(e) => return Err(e).with_context(|| dst.display().to_string()),
        }
    }
    Ok(dst)
}
pub fn asset_allowed(path: &str) -> bool {
    let Some((folder, _)) = path.split_once('/') else {
        return false;
    };
    let ext = path.rsplit('.').next().unwrap_or("");
    if ext == "json" {
        return path.starts_with("cfg/client/") || path.starts_with("grailwar/client/");
    }
    matches!(
        (folder, ext),
        ("materials", "vmt" | "vtf" | "png" | "jpg" | "jpeg" | "webp")
            | ("models", "mdl" | "vvd" | "vtx" | "phy" | "ani")
            | ("maps", "bsp" | "nav" | "ain" | "lmp")
            | ("particles", "pcf")
            | ("resource", "ttf" | "otf" | "woff" | "woff2")
            | ("sound", "wav" | "mp3" | "ogg")
            | ("scenes", "vcd")
            | ("scripts", "pcf" | "vsc")
    )
}
pub fn client_script(path: &str) -> Result<()> {
    ensure!(
        checked_path(path)? == path && path.ends_with(".lua") && !path.contains("/server/"),
        "unsafe script {path}"
    );
    for s in path.split('/') {
        if s.starts_with('.')
            || s.starts_with("sv_")
            || s == "server"
            || s == "init.lua"
            || [
                "password",
                "secret",
                "private",
                "credential",
                "token",
                "webhook",
                "database",
                "mysql",
            ]
            .iter()
            .any(|x| s.contains(x))
        {
            bail!("forbidden script {path}")
        }
    }
    Ok(())
}
