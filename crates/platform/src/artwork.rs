//! Public, content-addressed WebP files. No session credentials or WebView
//! access to the network. Restrict decoded dimensions as well as wire bytes.
use crate::{api::limited, catalog::CONTENT};
use anyhow::{Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{io::Read, path::Path, time::Duration};

const LIMIT: usize = 2 << 20;
static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

fn dimensions(width: u32, height: u32) -> bool {
    (1..=4096).contains(&width) && (1..=4096).contains(&height) && width * height <= 8_388_608
}
fn still(data: &[u8]) -> bool {
    if data.len() < 20 || data.len() > LIMIT || &data[..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return false;
    }
    let word = |d: &[u8]| u32::from_le_bytes([d[0], d[1], d[2], d[3]]);
    if word(&data[4..]) as usize != data.len() - 8 {
        return false;
    }
    let mut chunks = &data[12..];
    let mut canvas = None;
    let mut image = None;
    while chunks.len() >= 8 {
        let tag = &chunks[..4];
        let n = word(&chunks[4..]) as usize;
        if n > chunks.len() - 8 || n + (n & 1) > chunks.len() - 8 {
            return false;
        }
        let body = &chunks[8..8 + n];
        chunks = &chunks[8 + n + (n & 1)..];
        let (w, h) = match tag {
            b"VP8X" if n == 10 && body[0] & 2 == 0 && canvas.is_none() && image.is_none() => {
                let size = |b: &[u8]| 1 + u32::from_le_bytes([b[0], b[1], b[2], 0]);
                let dims = (size(&body[4..]), size(&body[7..]));
                if !dimensions(dims.0, dims.1) {
                    return false;
                }
                canvas = Some(dims);
                continue;
            }
            b"VP8 " if n >= 10 && body[0] & 1 == 0 && body[3..6] == [0x9d, 1, 0x2a] => {
                let bits = word(&body[6..]);
                (bits & 0x3fff, (bits >> 16) & 0x3fff)
            }
            b"VP8L" if n >= 5 && body[0] == 0x2f && body[4] & 0xe0 == 0 => {
                let bits = word(&body[1..]);
                (1 + (bits & 0x3fff), 1 + ((bits >> 14) & 0x3fff))
            }
            b"ICCP" | b"EXIF" | b"XMP " | b"ALPH" if canvas.is_some() => continue,
            _ => return false,
        };
        if !dimensions(w, h) || image.replace((w, h)).is_some() {
            return false;
        }
    }
    image.is_some() && chunks.is_empty() && (canvas.is_none() || image == canvas)
}

fn validated(bytes: &[u8], hash: &str) -> bool {
    still(bytes) && gwp::digest(bytes) == hash
}
fn cached(root: &Path, rel: &str, hash: &str) -> Option<Vec<u8>> {
    let path = gwp::safe_join(root, rel, false).ok()?;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    validated(&bytes, hash).then_some(bytes)
}
fn remember(root: &Path, rel: &str, bytes: &[u8]) -> Result<()> {
    let path = gwp::safe_join(root, rel, true)?;
    let parent = path.parent().unwrap();
    let mut files = Vec::new();
    for entry in parent.read_dir()? {
        let e = entry?;
        if e.path() != path
            && e.file_name()
                .to_str()
                .and_then(|n| n.strip_suffix(".webp"))
                .is_some_and(gwp::is_hash)
        {
            let meta = e.path().symlink_metadata()?;
            if !gwp::link(&meta) && meta.is_file() {
                files.push((meta.modified()?, e.path()));
            }
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    for (_, old) in files.into_iter().skip(15) {
        std::fs::remove_file(old)?;
    }
    gw_session::atomic(&path, bytes)
}
pub async fn cover(root: &Path, hash: &str) -> Result<String> {
    ensure!(gwp::is_hash(hash), "Некорректная обложка.");
    let _slot = SLOTS.acquire().await?;
    let rel = format!("artwork/{hash}.webp");
    let bytes = if let Some(bytes) = cached(root, &rel, hash) {
        bytes
    } else {
        let client = reqwest::Client::builder()
            .https_only(true)
            .timeout(Duration::from_secs(12))
            .user_agent(concat!("GrailWar/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::custom(|r| {
                let u = r.url();
                if r.previous().len() <= 3
                    && u.scheme() == "https"
                    && u.port().is_none()
                    && u.username().is_empty()
                    && u.password().is_none()
                    && matches!(
                        u.host_str(),
                        Some(
                            "release-assets.githubusercontent.com"
                                | "objects.githubusercontent.com"
                        )
                    )
                {
                    r.follow()
                } else {
                    r.stop()
                }
            }))
            .build()?;
        let response = client.get(format!("{CONTENT}{rel}")).send().await?;
        if response.status() != reqwest::StatusCode::OK
            || response.content_length().is_some_and(|n| n > LIMIT as u64)
        {
            bail!("Обложка недоступна.")
        }
        let bytes = limited(response, LIMIT).await?;
        ensure!(validated(&bytes, hash), "Проверьте формат обложки.");
        let _ = remember(root, &rel, &bytes);
        bytes
    };
    Ok(format!("data:image/webp;base64,{}", STANDARD.encode(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn local_cover_checks_hash_size_and_animation() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut bytes =
            STANDARD.decode("UklGRiQAAABXRUJQVlA4IBgAAAAwAQCdASoBAAEAAUAmJaQAA3AA/v02aAA=")?;
        let hash = gwp::digest(&bytes);
        assert!(still(&bytes));
        remember(temp.path(), &format!("artwork/{hash}.webp"), &bytes)?;
        assert!(
            cover(temp.path(), &hash)
                .await?
                .starts_with("data:image/webp;base64,")
        );
        assert!(cover(temp.path(), "../x").await.is_err());
        assert!(!validated(&bytes, &"0".repeat(64)));
        bytes[25] = 0;
        assert!(!still(&bytes));
        bytes[25] = 0x2a;
        bytes[26..28].copy_from_slice(&8192u16.to_le_bytes());
        assert!(!still(&bytes));
        bytes[26..28].copy_from_slice(&1u16.to_le_bytes());
        bytes[12..16].copy_from_slice(b"ANIM");
        assert!(!still(&bytes));
        for n in 0..bytes.len() {
            assert!(!still(&bytes[..n]))
        }
        Ok(())
    }
}
