//! Uninstaller entry point. Never accepts a path from the command line or
//! reads Publisher input directories. Each product owns a separate data root.
use crate::{activation::Layout, api::Api, identity::random_id, install, steam};
use anyhow::{Context, Result, ensure};
use gw_session::{TICKET, Trust, seal, unseal};
use gwp::{Envelope, digest, is_hash, link, safe_join};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

const RECEIPT: &str = "installations.bin";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Product {
    Launcher,
    Publisher,
}
impl Product {
    pub fn root(self) -> Result<PathBuf> {
        gw_session::product_dir(match self {
            Self::Launcher => "Client",
            Self::Publisher => "Publisher",
        })
    }
    fn scope(self) -> &'static str {
        match self {
            Self::Launcher => "launcher",
            Self::Publisher => "publisher",
        }
    }
}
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
}
fn receipts(root: &Path) -> Result<Option<Receipt>> {
    let path = root.join(RECEIPT);
    if !path.try_exists()? {
        return Ok(None);
    }
    let receipt: Receipt = unseal(&path)?;
    ensure!(
        is_hash(&receipt.id)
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
pub(crate) fn tracked_layout(root: &Path, game: &Path) -> Result<Layout> {
    ensure!(
        game.is_absolute() && managed_dir(game)?,
        "invalid game root"
    );
    let base = game.join(".grailwar-platform");
    let mut receipt = receipts(root)?.unwrap_or_else(|| Receipt {
        id: random_id(),
        games: vec![],
    });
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
fn clear_cache(root: &Path, product: Product) -> Result<()> {
    let object = |name: &str| {
        name.split_once('.').is_some_and(|(key, ext)| {
            is_hash(key) && matches!(ext, "bin" | "gwp" | "bin.partial" | "gwp.partial")
        })
    };
    match product {
        Product::Publisher => {
            let builds = root.join("builds");
            if managed_dir(&builds)? {
                for entry in fs::read_dir(&builds)? {
                    let entry = entry?;
                    if entry.file_type()?.is_dir()
                        && entry.file_name().to_str().is_some_and(is_hash)
                    {
                        named_files(&entry.path(), |n| {
                            object(n)
                                || matches!(n, "worker.lock" | "prepared.json" | "intent.sha256")
                        })?;
                    }
                }
                empty(&builds)?;
            }
            remove_owned(&root.join("queue.json"))?;
        }
        Product::Launcher => {
            named_files(&root.join("objects"), object)?;
            named_files(&root.join("releases"), |n| {
                n.strip_suffix(".json").is_some_and(is_hash)
            })?;
            for file in [
                "settings.json",
                "steam.json",
                "device.bin",
                "installation.sqlite",
                "installation.sqlite-wal",
                "installation.sqlite-shm",
                "installation.sqlite-journal",
            ] {
                remove_owned(&root.join(file))?
            }
        }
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
    let path = safe_join(
        &layout.root.join("releases"),
        &format!("{}.json", old.manifest),
        false,
    )?;
    ensure!(
        path.metadata()?.len() <= 2 * gwp::MAX_MANIFEST as u64,
        "manifest too large"
    );
    let raw = fs::read(path)?;
    ensure!(digest(&raw) == old.manifest, "invalid local release");
    let manifest = serde_json::from_slice::<Envelope>(&raw)?.verify(
        &trust.keys()?,
        &old.channel,
        old.generation,
    )?;
    ensure!(
        manifest.generation == old.generation,
        "invalid installed generation"
    );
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
    let mut previous = old.clone();
    let mut protected_backups = Vec::new();
    for (name, file) in &old.components {
        ensure!(
            manifest
                .components
                .iter()
                .any(|c| crate::graphics::target_ok(&c.kind, name) && c.files.contains(file)),
            "component not covered by the signed release"
        );
        let target = safe_join(&layout.game, name, true)?;
        if target.try_exists()? {
            let found = gwp::file_hash(&target)?;
            if found != file.asset.sha256 && file.original.as_ref() != Some(&found) {
                // Steam or the user has replaced this component. Leave it alone.
                previous.components.remove(name);
                if let Some(h) = &file.original {
                    protected_backups.push(h.clone())
                }
                continue;
            }
        }
        if let Some(hash) = &file.original {
            let backup = safe_join(&layout.base.join("stock"), hash, false)?;
            ensure!(gwp::file_hash(&backup)? == *hash, "invalid stock backup");
        }
    }
    // Restore stock files and remove unmodified GrailWar binaries through the same
    // crash-recoverable component journal as installation. A retry is idempotent.
    if !old.components.is_empty() {
        let mut next = old.clone();
        next.components.clear();
        next.transaction = random_id();
        layout.commit(&previous, &next, false)?;
    }
    let addon = layout.addon();
    if managed_dir(&addon)? {
        // Never traverse a junction, including an unexpected one inside the addon.
        for node in walkdir::WalkDir::new(&addon)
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
                empty(p)?;
                continue;
            }
            let Some(name) = p
                .strip_prefix(&addon)?
                .to_str()
                .and_then(|s| gwp::checked_path(s).ok())
            else {
                continue;
            };
            if let Some(hash) = old.files.get(&name)
                && meta.is_file()
                && gwp::file_hash(p)? == *hash
            {
                remove_owned(p)?;
            }
        }
    }
    layout.tidy("")?;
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
fn remove_game_files(root: &Path, trust: &Trust) -> Result<()> {
    if let Some(Receipt { id, mut games }) = receipts(root)? {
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
        for path in games {
            ensure!(
                path.file_name()
                    .is_some_and(|s| s.eq_ignore_ascii_case("GarrysMod")),
                "invalid Steam directory"
            );
            let base = path.join(".grailwar-platform");
            if !managed_dir(&path)? || !managed_dir(&base)? {
                continue;
            }
            if owner(&base)?.as_ref() != Some(&id) {
                continue;
            }
            let layout = Layout::new(&path, root)?;
            detach(&layout, trust)?;
            // Also handle an aborted first install without a release.
            if managed_dir(&base.join("transactions"))? {
                layout.tidy("")?;
            }
            for folder in ["transactions", "stock"] {
                empty(&base.join(folder))?;
            }
            remove_owned(&base.join(MARKER))?;
            empty(&base)?;
        }
    }
    remove_owned(&root.join(RECEIPT))?;
    remove_owned(&root.join(TICKET))
}
fn remove(product: Product, purge: bool) -> Result<i32> {
    let root = product.root()?;
    let Ok(guard) = app_guard(&root) else {
        return Ok(10);
    };
    let update = if product == Product::Launcher {
        if root.join(RECEIPT).try_exists()? && steam::running()? {
            return Ok(11);
        }
        let Ok(lock) = install::exclusive(&root) else {
            return Ok(10);
        };
        remove_game_files(&root, &Trust::load()?)?;
        Some(lock)
    } else {
        None
    };
    // Logout is best effort when disconnected. Always erase local credentials.
    let scope = product.scope();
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
        clear_cache(&root, product)?
    }
    drop(update);
    if product == Product::Launcher {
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
pub fn run_if_requested(product: Product) {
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
    let result = remove(product, mode == "purge");
    std::process::exit(result.unwrap_or(12))
}
#[cfg(test)]
mod tests;
