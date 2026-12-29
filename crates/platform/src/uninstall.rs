//! Uninstaller entry point. Never accepts a path from the command line or
//! follows paths outside the managed profile or the recorded Steam installation.
use crate::{activation::Layout, api::Api, identity::random_id, install, steam};
use anyhow::{Context, Result, ensure};
use gw_session::{TICKET, Trust, seal, unseal};
use gwp::{is_hash, link, safe_join};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

pub const RECEIPT: &str = "installations.bin";

/// Held by the app process, distinct from the shorter update transaction lock.
pub fn app_guard(root: &Path) -> Result<fs::File> {
    let p = safe_join(root, "app.lock", true)?;
    let guard = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .truncate(false)
        .create(true)
        .open(p)?;
    fs2::FileExt::try_lock_exclusive(&guard).context("Сначала закройте приложение GrailWar.")?;
    Ok(guard)
}
const MARKER: &str = "owner.id";
#[derive(serde::Serialize, serde::Deserialize)]
struct Receipt {
    id: String,
    games: Vec<PathBuf>,
    #[serde(default = "legacy_owner")]
    project_id: String,
}
fn legacy_owner() -> String {
    crate::catalog::LEGACY_PROJECT.into()
}
fn receipts(root: &Path) -> Result<Option<Receipt>> {
    let path = root.join(RECEIPT);
    if !path.try_exists()? {
        return Ok(None);
    }
    let receipt: Receipt = unseal(&path)?;
    ensure!(
        is_hash(&receipt.id)
            && crate::projects::valid_project(&receipt.project_id)
            && receipt.games.len() <= 32
            && receipt.games.iter().all(|d| d.is_absolute()),
        "invalid installation receipt"
    );
    Ok(Some(receipt))
}

fn owner(base: &Path) -> Result<Option<String>> {
    if !managed_dir(base)? {
        return Ok(None);
    }
    let file = base.join(MARKER);
    let meta = match file.symlink_metadata() {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        meta.is_file() && !link(&meta) && meta.len() == 64,
        "invalid owner file"
    );
    let id = fs::read_to_string(file)?;
    ensure!(is_hash(&id), "invalid installation id");
    Ok(Some(id))
}

/// Bind the managed tree to this Windows profile before recovery or activation.
/// A Steam path can later point to a different copy of the game.
#[cfg(test)]
pub(crate) fn tracked_layout(root: &Path, game: &Path) -> Result<Layout> {
    track_project(
        root,
        game,
        crate::catalog::LEGACY_PROJECT,
        &crate::gmod::LibraryLock::acquire(game)?,
    )
}
pub(crate) fn track_project(
    root: &Path,
    game: &Path,
    project: &str,
    lease: &crate::gmod::LibraryLock,
) -> Result<Layout> {
    lease.validate(game)?;
    ensure!(
        crate::projects::valid_project(project),
        "Неизвестный проект."
    );
    ensure!(
        game.is_absolute() && managed_dir(game)?,
        "invalid game root"
    );
    let base = game.join(".grailwar-platform");
    let mut receipt = receipts(root)?.unwrap_or_else(|| Receipt {
        id: random_id(),
        games: vec![],
        project_id: project.into(),
    });
    ensure!(
        receipt.project_id == project,
        "Сначала восстановите файлы другого проекта."
    );
    let marker = owner(&base)?;
    if let Some(id) = &marker {
        ensure!(
            id == &receipt.id,
            "Этой установкой управляет другой профиль Windows."
        );
    } else {
        ensure!(
            !base.join("active.json").try_exists()? && !base.join("pending.json").try_exists()?,
            "Не найдена метка установки GrailWar. Восстановите owner.id из резервной копии."
        );
    }
    if !receipt.games.iter().any(|d| d == game) {
        ensure!(receipt.games.len() < 32, "too many Steam libraries");
        receipt.games.push(game.to_path_buf());
        seal(&root.join(RECEIPT), &receipt)?;
    }
    if marker.is_none() {
        if !base.try_exists()? {
            fs::create_dir(&base)?;
        }
        ensure!(managed_dir(&base)?, "invalid platform directory");
        // A second Windows user may also be initializing this Steam library.
        // Persist without replacing any marker created concurrently.
        let mut f = tempfile::NamedTempFile::new_in(&base)?;
        std::io::Write::write_all(&mut f, receipt.id.as_bytes())?;
        f.as_file().sync_all()?;
        f.persist_noclobber(base.join(MARKER))?;
    }
    Layout::new(game, root)
}
fn remove_owned(file: &Path) -> Result<()> {
    match file.symlink_metadata() {
        Ok(m) => {
            ensure!(m.is_file() && !link(&m), "unexpected file type");
            fs::remove_file(file)?;
        }
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}
fn empty(dir: &Path) -> Result<()> {
    match fs::remove_dir(dir) {
        Ok(()) => Ok(()),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty) => Ok(()),
        Err(e) => Err(e.into()),
    }
}
fn managed_dir(path: &Path) -> Result<bool> {
    if !path.try_exists()? {
        return Ok(false);
    }
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_dir() && !link(&meta),
        "linked or invalid managed directory"
    );
    Ok(true)
}
fn named_files(path: &Path, allowed: impl Fn(&str) -> bool) -> Result<()> {
    if !managed_dir(path)? {
        return Ok(());
    }
    for item in fs::read_dir(path)? {
        let item = item?;
        if item.file_type()?.is_file() && item.file_name().to_str().is_some_and(&allowed) {
            remove_owned(&item.path())?;
        }
    }
    empty(path)
}
fn clear_cache(root: &Path) -> Result<()> {
    let object = |name: &str| {
        name.split_once('.').is_some_and(|(key, ext)| {
            is_hash(key) && matches!(ext, "bin" | "gwp" | "bin.partial" | "gwp.partial")
        })
    };
    named_files(&root.join("objects"), object)?;
    named_files(&root.join("releases"), |n| {
        n.strip_suffix(".json").is_some_and(is_hash)
    })?;
    named_files(&root.join("artwork"), |n| {
        n.strip_suffix(".webp").is_some_and(is_hash)
    })?;
    let projects = root.join("projects");
    if managed_dir(&projects)? {
        for item in fs::read_dir(&projects)? {
            let item = item?;
            if !item.file_type()?.is_dir()
                || !item
                    .file_name()
                    .to_str()
                    .is_some_and(crate::projects::valid_project)
                || !managed_dir(&item.path())?
            {
                continue;
            }
            let dir = item.path();
            named_files(&dir.join("catalogs"), |n| {
                n.strip_suffix(".json").is_some_and(is_hash)
            })?;
            for name in ["settings.json", "join-times.json"] {
                remove_owned(&dir.join(name))?;
            }
            if managed_dir(&dir.join("installations"))? {
                empty(&dir.join("installations"))?;
            }
            empty(&dir)?;
        }
        empty(&projects)?;
    }
    for file in [
        "settings.json",
        "join-times.json",
        "steam.json",
        "device.bin",
        "installation.sqlite",
        "installation.sqlite-wal",
        "installation.sqlite-shm",
        "installation.sqlite-journal",
    ] {
        remove_owned(&root.join(file))?
    }
    Ok(())
}

// The signed manifest determines exactly which installed files we can touch.
// Local changes and files not present in the release are retained.
fn detach(layout: &Layout, trust: &Trust) -> Result<()> {
    let old = layout.current()?;
    if old.manifest.is_empty() {
        return Ok(());
    }
    let manifest = install::installed_release(&layout.root, &old, trust)?;
    let resolved = manifest.resolved();
    for (name, hash) in &old.files {
        ensure!(
            !name.ends_with(".lua")
                && resolved
                    .get(name.as_str())
                    .is_some_and(|f| f.sha256 == *hash),
            "untrusted installed file"
        );
    }
    let mut owned = old.components.clone();
    let mut protected_backups = std::collections::BTreeSet::new();
    for (name, file) in &old.components {
        ensure!(
            manifest
                .components
                .iter()
                .any(|c| gwp::native_path(name) && c.files.contains(file))
                || manifest
                    .packages
                    .iter()
                    .any(|pkg| pkg.files.iter().any(|f| pkg.component(f).is_some_and(
                        |mut expected| {
                            if layout.is_profile() {
                                expected.original = None;
                            }
                            &expected == file
                        }
                    ))),
            "component not covered by the signed release"
        );
        let target = safe_join(&layout.game, name, true)?;
        if target.try_exists()? {
            let found = gwp::file_hash(&target)?;
            if file.original.as_ref() == Some(&found) {
                // Steam or a previous rollback has already restored this file.
                owned.remove(name);
                continue;
            }
            if found != file.asset.sha256 {
                // Steam or the user has replaced this component. Leave it alone.
                owned.remove(name);
                if let Some(h) = &file.original {
                    protected_backups.insert(h);
                }
                continue;
            }
        } else if file.original.is_none() {
            // An earlier attempt already removed this extra file.
            owned.remove(name);
            continue;
        }
        if let Some(hash) = &file.original {
            let backup = safe_join(&layout.base.join("stock"), hash, false)?;
            ensure!(gwp::file_hash(&backup)? == *hash, "invalid stock backup");
        }
    }
    // Restore stock files and remove unmodified GrailWar binaries through the same
    // crash-recoverable component journal as installation. A retry is idempotent.
    layout.restore_components(&old, &owned)?;
    ensure!(!steam::running()?, "Дождитесь закрытия игры.");
    clean_addon(&layout.addon(), &old.files, steam::running)?;
    layout.tidy()?;
    for file in old.components.values() {
        if let Some(hash) = &file.original
            && !protected_backups.contains(hash)
        {
            let backup = layout.base.join("stock").join(hash);
            if backup.try_exists()?
                && !link(&backup.symlink_metadata()?)
                && gwp::file_hash(&backup)? == *hash
            {
                remove_owned(&backup)?;
            }
        }
    }
    remove_owned(&layout.base.join("previous.json"))?;
    remove_owned(&layout.base.join("active.json"))?;
    for folder in ["transactions", "stock"] {
        empty(&layout.base.join(folder))?
    }
    empty(&layout.base)
}
fn clean_addon(
    addon: &Path,
    files: &std::collections::BTreeMap<String, String>,
    mut running: impl FnMut() -> Result<bool>,
) -> Result<()> {
    if !managed_dir(addon)? {
        return Ok(());
    }
    for node in walkdir::WalkDir::new(addon)
        .follow_links(false)
        .contents_first(true)
    {
        let e = node?;
        let p = e.path();
        let meta = p.symlink_metadata()?;
        if link(&meta) {
            continue;
        }
        if meta.is_dir() {
            ensure!(!running()?, "Дождитесь закрытия игры.");
            empty(p)?;
            continue;
        }
        let Some(name) = p
            .strip_prefix(addon)?
            .to_str()
            .and_then(|s| gwp::checked_path(s).ok())
        else {
            continue;
        };
        if let Some(hash) = files.get(&name)
            && meta.is_file()
            && gwp::file_hash(p)? == *hash
        {
            // Steam may have launched the game while a large map was being hashed.
            ensure!(!running()?, "Дождитесь закрытия игры.");
            remove_owned(p)?;
        }
    }
    Ok(())
}
pub(crate) fn remove_game_files(root: &Path, trust: &Trust) -> Result<()> {
    remove_game_files_under(root, trust, None)
}
pub(crate) fn project_owner(root: &Path) -> Result<Option<String>> {
    Ok(receipts(root)?.map(|r| r.project_id))
}
pub(crate) fn remove_game_files_under(
    root: &Path,
    trust: &Trust,
    held: Option<&crate::gmod::LibraryLock>,
) -> Result<()> {
    if let Some(Receipt { id, mut games, .. }) = receipts(root)? {
        // Steam can move an installation after the receipt was recorded.
        let custom = fs::read(root.join("steam.json"))
            .ok()
            .and_then(|s| serde_json::from_slice::<PathBuf>(&s).ok());
        if let Ok(game) = steam::discover(custom.as_deref())
            && !games.contains(&game.directory)
            && owner(&game.directory.join(".grailwar-platform"))
                .ok()
                .flatten()
                .as_ref()
                == Some(&id)
        {
            games.push(game.directory)
        }
        let mut missing = false;
        let mut recovered = false;
        for path in games {
            ensure!(
                path.file_name()
                    .is_some_and(|s| s.eq_ignore_ascii_case("GarrysMod")),
                "invalid Steam directory"
            );
            let base = path.join(".grailwar-platform");
            if !managed_dir(&path)? {
                missing = true;
                continue;
            }
            if !managed_dir(&base)? {
                continue;
            }
            let _guard = match held {
                Some(lease) if lease.owns(&path)? => None,
                _ => Some(crate::gmod::LibraryLock::acquire(&path)?),
            };
            ensure!(!steam::running()?, "Дождитесь закрытия игры.");
            match owner(&base)? {
                Some(marker) if marker == id => {}
                None if base.join("active.json").try_exists()?
                    || base.join("pending.json").try_exists()? =>
                {
                    anyhow::bail!(
                        "Не найдена метка установки GrailWar. Сохраните каталог восстановления."
                    )
                }
                _ => continue,
            }
            let layout = Layout::new(&path, root)?;
            detach(&layout, trust)?;
            // Also handle an aborted first install without a release.
            if managed_dir(&base.join("transactions"))? {
                layout.tidy()?;
            }
            for folder in ["transactions", "stock"] {
                empty(&base.join(folder))?;
            }
            remove_owned(&base.join(MARKER))?;
            empty(&base)?;
            recovered = true;
        }
        ensure!(
            !missing || recovered,
            "Библиотека Steam недоступна. Подключите диск и повторите восстановление."
        );
    }
    remove_owned(&root.join(RECEIPT))?;
    remove_owned(&root.join(TICKET))
}
pub(crate) fn purge_profile(layout: &Layout, trust: &Trust, purge: bool) -> Result<()> {
    ensure!(layout.is_profile(), "Требуется локальная установка.");
    layout.validate_storage()?;
    crate::objects::clear_pin(&layout.base)?;
    detach(layout, trust)?;
    let dir = &layout.game;
    if purge && layout.metadata_root() == dir {
        for name in [
            "installation.sqlite",
            "installation.sqlite-wal",
            "installation.sqlite-shm",
            "installation.sqlite-journal",
        ] {
            remove_owned(&dir.join(name))?;
        }
    }
    for name in [
        "garrysmod/addons",
        "garrysmod/lua/bin",
        "garrysmod/lua",
        "garrysmod",
        "bin/win64/locales",
        "bin/win64",
        "bin",
    ] {
        let mut current = dir.to_path_buf();
        for part in name.split('/') {
            current.push(part);
            if !managed_dir(&current)? {
                break;
            }
        }
        if current == dir.join(name) {
            empty(&current)?;
        }
    }
    empty(dir)?;
    Ok(())
}
fn remove(purge: bool) -> Result<i32> {
    let root = gw_session::data_dir()?;
    let Ok(guard) = app_guard(&root) else {
        return Ok(10);
    };
    let update = {
        if root.join(RECEIPT).try_exists()? && steam::running()? {
            return Ok(11);
        }
        let Ok(lock) = install::exclusive(&root) else {
            return Ok(10);
        };
        remove_game_files(&root, &Trust::load()?)?;
        lock
    };
    // Logout is best effort when disconnected. Always erase local credentials.
    let scope = "launcher";
    if let Ok(mut api) = Api::new(&root, scope)
        && api.logged_in()
    {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let _ = runtime.block_on(api.logout());
    }
    remove_owned(&root.join(format!("{scope}.bin")))?;
    if purge {
        let trust = Trust::load()?;
        for (id, _) in crate::projects::installed(&root)? {
            let layout = crate::projects::profile(&root, &id)?;
            purge_profile(&layout, &trust, true)?;
        }
        empty(&root.join("profile"))?;
        clear_cache(&root)?
    }
    drop(update);
    {
        remove_owned(&root.join("client.lock"))?;
    }
    drop(guard);
    remove_owned(&root.join("app.lock"))?;
    empty(&root)?;
    if let Some(parent) = root.parent() {
        empty(parent)?
    }
    Ok(0)
}
/// Called before Tauri initialization and before its single-instance checks.
/// The NSIS hook passes only these two exact commands. No arbitrary path or URL.
pub fn run_if_requested() {
    let mut args = std::env::args_os().skip(1);
    let Some(op) = args.next() else { return };
    if op != "--grailwar-uninstall" || args.next().is_some() {
        return;
    }
    let Ok(mode) = std::env::var("GW_NSIS_REMOVE") else {
        std::process::exit(12)
    };
    if !matches!(mode.as_str(), "keep" | "purge") {
        std::process::exit(12)
    }
    let result = remove(mode == "purge");
    std::process::exit(result.unwrap_or(12))
}
#[cfg(test)]
mod tests;
