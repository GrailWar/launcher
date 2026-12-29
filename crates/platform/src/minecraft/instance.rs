use super::JavaPlan;
use crate::{download::require_single_link, install::check, projects};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeSet,
    fs,
    io::{ErrorKind, Read},
    path::Path,
};
use tokio_util::sync::CancellationToken;

pub struct RepairFile {
    pub id: String,
    pub relative: String,
}

#[derive(Default)]
pub struct RepairPlan {
    pub files: Vec<RepairFile>,
    pub download_bytes: u64,
}

// Unlike the installed GMod addon, Java's managed files never share an
// inode with another tree. Reject aliases before inspecting their contents.
fn verified(path: &Path, size: u64, hash: &str, cancel: &CancellationToken) -> Result<bool> {
    let before = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        before.is_file() && !gwp::link(&before),
        "Недопустимый файл проекта."
    );
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        };
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && !gwp::link(&meta),
        "Недопустимый файл проекта."
    );
    require_single_link(&file)?;
    if meta.len() != size {
        return Ok(false);
    }
    let actual = gwp::reader_hash_with((&file).take(size + 1), |_| check(cancel))?;
    let after = file.metadata()?;
    ensure!(
        after.len() == size && after.modified()? == meta.modified()?,
        "Файл изменился во время проверки."
    );
    Ok(actual == hash)
}

impl JavaPlan {
    /// Audit only the draft's managed names. Never scan, write or remove user
    /// data, extra files, the shared GMod cache or a global .minecraft.
    pub fn inspect_instance(&self, root: &Path, cancel: &CancellationToken) -> Result<RepairPlan> {
        let mut repair = RepairPlan::default();
        let mut available = BTreeSet::new();
        for item in self.items() {
            check(cancel)?;
            let relative = item.relative();
            let (folder, name) = relative
                .split_once('/')
                .context("Неверное назначение файла.")?;
            if let Some(dir) = projects::existing_managed(root, self.project(), folder)?
                && verified(&dir.join(name), item.size, &item.sha256, cancel)?
            {
                available.insert(&item.sha256);
                continue;
            }
            repair.files.push(RepairFile {
                id: item.id.clone(),
                relative,
            });
        }
        for item in self.items() {
            if available.insert(&item.sha256) {
                repair.download_bytes += item.size;
            }
        }
        Ok(repair)
    }
}
