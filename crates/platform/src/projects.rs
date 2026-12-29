//! Project-owned writable installations. GMod Runtime still resolves releases
//! and immutable objects relative to the original per-user root.
use crate::{
    activation::{Active, Layout},
    catalog::LEGACY_PROJECT,
    install, steam, uninstall,
};
use anyhow::{Context, Result, ensure};
use gw_session::Trust;
use gwp::{checked_path, link, safe_directory, valid_id};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
};

pub fn valid_project(id: &str) -> bool {
    valid_id(id) && checked_path(id).is_ok_and(|s| s == id)
}

fn relative(id: &str) -> Result<String> {
    ensure!(valid_project(id), "Недопустимый идентификатор проекта.");
    Ok(if id == LEGACY_PROJECT {
        "profile/garrysmod".into()
    } else {
        format!("projects/{id}/installations/default")
    })
}

// A read-only probe must never create a profile, follow a junction, or run
// recovery while a game is borrowing files from Steam.
fn existing(root: &Path, rel: &str) -> Result<Option<PathBuf>> {
    let mut at = root.to_path_buf();
    for part in std::iter::once("").chain(rel.split('/')) {
        if !part.is_empty() {
            at.push(part);
        }
        let meta = match at.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        ensure!(
            meta.is_dir() && !link(&meta),
            "Небезопасный каталог проекта."
        );
    }
    Ok(Some(at))
}

pub(crate) fn existing_managed(root: &Path, id: &str, folder: &str) -> Result<Option<PathBuf>> {
    ensure!(valid_project(folder), "Неверный каталог файлов.");
    existing(root, &format!("{}/managed/{folder}", relative(id)?))
}

pub(crate) fn profile(root: &Path, id: &str) -> Result<Layout> {
    let path = safe_directory(root, &relative(id)?)?;
    Layout::for_profile(&path, root, id)
}

pub(crate) fn validate_profile(root: &Path, id: &str, path: &Path) -> Result<()> {
    ensure!(
        existing(root, &relative(id)?)?.as_deref() == Some(path),
        "Каталог установки изменился во время подготовки."
    );
    Ok(())
}

pub(crate) fn base(root: &Path, id: &str) -> Result<Option<PathBuf>> {
    existing(root, &format!("{}/.grailwar-platform", relative(id)?))
}

pub(crate) fn state(root: &Path, id: &str) -> Result<Active> {
    match base(root, id)? {
        Some(dir) => Active::read(&dir.join("active.json")),
        None => Ok(Active::default()),
    }
}

pub fn version(root: &Path, id: &str) -> Result<Option<(u64, String)>> {
    let active = state(root, id)?;
    if active.manifest.is_empty() || existing(root, "releases")?.is_none() {
        return Ok(None);
    }
    let path = root
        .join("releases")
        .join(format!("{}.json", active.manifest));
    Ok(path
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && !link(&m))
        .then_some((active.generation, active.channel)))
}
pub fn resumable(root: &Path, id: &str) -> Result<bool> {
    let Some(dir) = base(root, id)? else {
        return Ok(false);
    };
    Ok(!crate::objects::pins(&dir)?.objects.is_empty())
}

fn local_projects(root: &Path) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    if let Some(dir) = existing(root, "projects")? {
        for item in dir.read_dir()? {
            let item = item?;
            let Some(name) = item.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name == LEGACY_PROJECT || !valid_project(&name) {
                continue;
            }
            ids.push(name);
        }
    }
    Ok(ids)
}

pub(crate) fn installed(root: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut found = Vec::new();
    for id in std::iter::once(LEGACY_PROJECT.to_owned()).chain(local_projects(root)?) {
        if let Some(dir) = base(root, &id)? {
            found.push((id, dir));
        }
    }
    Ok(found)
}

// Browsing a project can populate its catalogs before it has an installation.
pub(crate) fn catalog_dirs(root: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut found = Vec::new();
    for id in local_projects(root)? {
        if let Some(dir) = existing(root, &format!("projects/{id}/catalogs"))? {
            found.push((id, dir));
        }
    }
    Ok(found)
}

pub(crate) fn validate_catalogs(root: &Path, id: &str, path: &Path) -> Result<()> {
    ensure!(
        valid_project(id)
            && existing(root, &format!("projects/{id}/catalogs"))?.as_deref() == Some(path),
        "Каталог проекта изменился во время очистки."
    );
    Ok(())
}

pub(crate) fn pending(root: &Path) -> Result<Vec<String>> {
    let mut pending = Vec::new();
    for (id, dir) in installed(root)? {
        if dir.join("pending.json").try_exists()? {
            pending.push(id);
        }
    }
    Ok(pending)
}

pub(crate) fn recover(root: &Path) -> Result<()> {
    for id in pending(root)? {
        profile(root, &id)?.tidy()?;
    }
    Ok(())
}

pub fn remove(root: &Path, id: &str, trust: &Trust) -> Result<()> {
    let _guard = install::exclusive(root)?;
    ensure!(
        !steam::running()? && !root.join(uninstall::RECEIPT).try_exists()?,
        "Сначала закройте игру и восстановите файлы Steam."
    );
    if base(root, id)?.is_some() {
        let layout = profile(root, id)?;
        uninstall::purge_profile(&layout, trust, false)
            .context("Не удалось удалить файлы проекта.")?;
    }
    Ok(())
}
