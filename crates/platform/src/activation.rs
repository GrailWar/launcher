//! Same-volume swaps for the managed Source addon and approved engine components.
//! A durable intent is written before touching live files. Recovery runs before every operation.
use crate::{
    graphics::{Selected, allowed_target},
    install::check,
    steam::{Game, pe64},
};
use anyhow::{Context, Result, bail, ensure};
use gw_session::atomic;
use gwp::{is_hash, link, safe_join};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

#[cfg(test)]
mod faults;

pub const ADDON: &str = "garrysmod/addons/grailwar_managed";
const MAX_JOURNAL: usize = 32 * 1024 * 1024;
const MAX_STATE: usize = 64 * 1024 * 1024;
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Active {
    pub transaction: String,
    pub manifest: String,
    pub channel: String,
    pub generation: u64,
    pub components: Selected,
    pub files: BTreeMap<String, String>,
    /// Old installations recorded file hashes only. Rebuild this index once on upgrade.
    #[serde(default)]
    pub modules: BTreeMap<String, String>,
    /// Cache references only. The signed assignment is verified on every visit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub catalogs: Vec<String>,
}
#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Op {
    target: String,
    was: Option<String>,
    new: Option<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    id: String,
    addon: bool,
    old_addon: bool,
    ops: Vec<Op>,
}
#[derive(Clone)]
pub struct Layout {
    pub game: PathBuf,
    pub base: PathBuf,
    pub root: PathBuf,
    project: Option<String>,
}
pub(crate) fn directory(parent: &Path, child: &str) -> Result<PathBuf> {
    let dir = parent.join(child);
    if !dir.exists() {
        fs::create_dir(&dir)?;
    }
    let m = dir.symlink_metadata()?;
    ensure!(
        m.is_dir() && !link(&m),
        "unsafe directory {}",
        dir.display()
    );
    Ok(dir)
}
fn copy_checked(src: &Path, dst: &Path, expected: &str) -> Result<()> {
    copy_checked_with(src, dst, expected, |_| Ok(()))
}
pub(crate) fn copy_checked_with(
    src: &Path,
    dst: &Path,
    expected: &str,
    mut progress: impl FnMut(u64) -> Result<()>,
) -> Result<()> {
    let m = src.symlink_metadata()?;
    ensure!(
        m.is_file() && !link(&m) && !dst.try_exists()?,
        "unsafe copy"
    );
    let mut tmp = tempfile::NamedTempFile::new_in(dst.parent().context("missing directory")?)?;
    let mut input = fs::File::open(src)?;
    let mut done = 0;
    while done < m.len() {
        progress(done / 2)?;
        let n = (m.len() - done).min(gwp::BLOCK_SIZE as u64);
        let copied = std::io::copy(&mut input.by_ref().take(n), &mut tmp)?;
        ensure!(copied == n, "Файл изменился во время копирования.");
        done += copied;
    }
    ensure!(
        input.read(&mut [0])? == 0,
        "Файл изменился во время копирования."
    );
    tmp.as_file().sync_all()?;
    ensure!(
        gwp::file_hash_with(tmp.path(), |n| progress((done + n) / 2))? == expected,
        "Копия не прошла проверку."
    );
    tmp.persist_noclobber(dst)?;
    Ok(())
}
fn regular_hash(path: &Path) -> Result<Option<String>> {
    regular_hash_with(path, |_| Ok(()))
}
fn regular_hash_with(
    path: &Path,
    progress: impl FnMut(u64) -> Result<()>,
) -> Result<Option<String>> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(m) => {
            ensure!(m.is_file() && !link(&m), "unsafe transaction file");
            Ok(Some(gwp::file_hash_with(path, progress)?))
        }
    }
}
fn existing_dir(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
        Ok(m) => {
            ensure!(m.is_dir() && !link(&m), "unsafe transaction directory");
            Ok(true)
        }
    }
}
impl Active {
    pub(crate) fn read(path: &Path) -> Result<Self> {
        let meta = match path.symlink_metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        ensure!(
            meta.is_file() && !link(&meta) && meta.len() <= MAX_STATE as u64,
            "bad install state"
        );
        let state: Self = serde_json::from_slice(&fs::read(path)?)?;
        state.validate()?;
        Ok(state)
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            is_hash(&self.transaction)
                && is_hash(&self.manifest)
                && self.generation > 0
                && matches!(
                    self.channel.as_str(),
                    "production" | "testing" | "development"
                )
                && self.modules.len() <= 256
                && crate::objects::valid_catalogs(&self.catalogs)
                && self
                    .modules
                    .iter()
                    .all(|(id, hash)| gwp::valid_id(id) && is_hash(hash))
                && self.files.iter().all(|(p, hash)| gwp::asset_allowed(p)
                    && gwp::checked_path(p).is_ok_and(|normalized| normalized == *p)
                    && is_hash(hash))
                && self.components.iter().all(|(p, c)| allowed_target(p)
                    && p == &c.target
                    && (p != gwp::CEF_BOOTSTRAP
                        || c.asset.sha256 == gwp::CEF_BOOTSTRAP_HASH
                            && c.asset.size == gwp::CEF_BOOTSTRAP_SIZE
                            && c.original.is_none())
                    && is_hash(&c.asset.sha256)
                    && c.original.as_deref().is_none_or(is_hash)),
            "invalid install state"
        );
        Ok(())
    }
}
impl Layout {
    // A running client must never trigger recovery, directory creation or swaps.
    pub(crate) fn in_use(game: &Path, root: &Path) -> Result<Self> {
        let base = game.join(".grailwar-platform");
        for path in [
            game,
            root,
            &base,
            &game.join("garrysmod"),
            &game.join("garrysmod/addons"),
            &base.join("stock"),
            &root.join("objects"),
            &root.join("releases"),
        ] {
            let meta = path.symlink_metadata()?;
            ensure!(
                meta.is_dir() && !link(&meta),
                "Небезопасный каталог клиента."
            );
        }
        ensure!(
            !base.join("pending.json").try_exists()?,
            "Закройте GMod для восстановления клиента."
        );
        Ok(Self {
            game: game.into(),
            root: root.into(),
            base,
            project: None,
        })
    }
    pub fn new(game: &Path, root: &Path) -> Result<Self> {
        Self::open(game, root, None)
    }
    pub(crate) fn for_profile(game: &Path, root: &Path, id: &str) -> Result<Self> {
        Self::open(game, root, Some(id.to_owned()))
    }
    fn open(game: &Path, root: &Path, project: Option<String>) -> Result<Self> {
        ensure!(
            !link(&game.symlink_metadata()?) && !link(&root.symlink_metadata()?),
            "unsafe root"
        );
        let gm = directory(game, "garrysmod")?;
        directory(&gm, "addons")?;
        let base = directory(game, ".grailwar-platform")?;
        for p in ["stock", "transactions"] {
            directory(&base, p)?;
        }
        for p in ["objects", "releases"] {
            directory(root, p)?;
        }
        let v = Self {
            game: game.into(),
            base,
            root: root.into(),
            project,
        };
        v.recover()?;
        Ok(v)
    }
    pub fn addon(&self) -> PathBuf {
        self.game.join(ADDON)
    }
    pub fn objects(&self) -> PathBuf {
        self.root.join("objects")
    }
    pub(crate) fn is_profile(&self) -> bool {
        self.project.is_some() || self.game == self.root.join("profile/garrysmod")
    }
    pub(crate) fn metadata_root(&self) -> &Path {
        if self
            .project
            .as_deref()
            .is_some_and(|id| id != crate::catalog::LEGACY_PROJECT)
        {
            &self.game
        } else {
            &self.root
        }
    }
    pub(crate) fn validate_storage(&self) -> Result<()> {
        if let Some(id) = &self.project {
            crate::projects::validate_profile(&self.root, id, &self.game)?;
        }
        for path in [
            &self.root,
            &self.game,
            &self.base,
            &self.game.join("garrysmod"),
            &self.game.join("garrysmod/addons"),
            &self.objects(),
            &self.root.join("releases"),
            &self.base.join("stock"),
            &self.base.join("transactions"),
        ] {
            ensure!(existing_dir(path)?, "Изменился каталог клиента.");
        }
        Ok(())
    }
    pub fn current(&self) -> Result<Active> {
        Active::read(&self.base.join("active.json"))
    }
    // tempfile persists via MoveFileExW. A transaction ID and a stock hash
    // alone occupy 135 characters, before adding a project's installation
    // path. Use the extended Windows path for the private staging tree.
    fn transactions(&self) -> Result<PathBuf> {
        self.validate_storage()?;
        let parent = self.base.join("transactions");
        #[cfg(windows)]
        let parent = parent.canonicalize()?;
        Ok(parent)
    }
    /// Reserve a random transaction ID exclusively. Before the journal exists,
    /// all failures, including cancellation, discard only this staging tree.
    fn transaction(&self, id: &str) -> Result<TempDir> {
        ensure!(is_hash(id), "invalid transaction");
        let parent = self.transactions()?;
        Ok(tempfile::Builder::new()
            .prefix(id)
            .rand_bytes(0)
            .tempdir_in(parent)?)
    }
    pub fn stage(&self, id: &str) -> Result<(TempDir, PathBuf)> {
        let tx = self.transaction(id)?;
        let addon = directory(tx.path(), "addon")?;
        Ok((tx, addon))
    }
    pub fn check_unknown(&self, active: &Active) -> Result<()> {
        let dir = self.addon();
        if !dir.exists() {
            return Ok(());
        }
        ensure!(
            !link(&dir.symlink_metadata()?) && dir.is_dir() && !active.transaction.is_empty(),
            "Каталог grailwar_managed уже существует и не принадлежит лаунчеру."
        );
        for entry in walkdir::WalkDir::new(&dir).follow_links(false).max_open(8) {
            let e = entry?;
            ensure!(
                !link(&e.path().symlink_metadata()?),
                "Обнаружена ссылка в управляемом каталоге."
            );
            if e.file_type().is_file() {
                let name = gwp::checked_path(
                    e.path()
                        .strip_prefix(&dir)?
                        .to_str()
                        .context("invalid path")?,
                )?;
                ensure!(
                    active.files.contains_key(&name),
                    "Посторонний файл в каталоге GrailWar: {name}. Переместите его из управляемой папки."
                );
            }
        }
        Ok(())
    }
    pub fn recover(&self) -> Result<()> {
        let pending = self.base.join("pending.json");
        if !pending.try_exists()? {
            return Ok(());
        }
        let meta = pending.symlink_metadata()?;
        ensure!(
            meta.is_file() && !link(&meta) && meta.len() <= MAX_JOURNAL as u64,
            "unsafe journal"
        );
        let tx: Intent = serde_json::from_slice(&fs::read(&pending)?)?;
        ensure!(is_hash(&tx.id), "invalid transaction");
        self.validate_storage()?;
        if self.current()?.transaction != tx.id {
            let dir = self.transactions()?.join(&tx.id);
            ensure!(existing_dir(&dir)?, "Отсутствует каталог восстановления.");
            // Validate every backup before moving a single live file. A missing
            // old-N is safe only before the swap or after a completed rollback.
            let mut rollback = Vec::new();
            let mut targets = BTreeSet::new();
            for (n, op) in tx.ops.iter().enumerate().rev() {
                ensure!(
                    allowed_target(&op.target)
                        && targets.insert(&op.target)
                        && (op.target != gwp::CEF_BOOTSTRAP
                            || op
                                .was
                                .iter()
                                .chain(&op.new)
                                .all(|hash| hash == gwp::CEF_BOOTSTRAP_HASH))
                        && op.was.as_deref().is_none_or(is_hash)
                        && op.new.as_deref().is_none_or(is_hash)
                        && op.was != op.new,
                    "unsafe rollback"
                );
                let saved = dir.join(format!("old-{n}"));
                let target = safe_join(&self.game, &op.target, true)?;
                let live = regular_hash(&target)?;
                if live == op.was {
                    continue;
                }
                ensure!(
                    live.is_none() || live == op.new,
                    "Состав игры изменился вне лаунчера."
                );
                let backup = regular_hash(&saved)?;
                if let Some(hash) = &op.was {
                    if backup.is_none() {
                        // The content-addressed stock copy is independent of the swap journal.
                        let stock = safe_join(&self.base.join("stock"), hash, false)
                            .context("Отсутствует резервная копия. Журнал сохранён.")?;
                        copy_checked(&stock, &saved, hash)?;
                    } else {
                        ensure!(
                            backup == op.was,
                            "Повреждён резервный файл. Журнал сохранён."
                        );
                    }
                } else {
                    ensure!(backup.is_none(), "unexpected transaction backup");
                }
                let unused = dir.join(format!("unused-{n}"));
                ensure!(
                    live.is_none() || !unused.try_exists()?,
                    "ambiguous transaction"
                );
                rollback.push((target, live, unused, op.was.as_ref().map(|_| saved)));
            }
            let saved = dir.join("old-addon");
            let live = self.addon();
            let unused = dir.join("unused-addon");
            let restore_addon = tx.addon && existing_dir(&saved)?;
            let move_addon = tx.addon && (restore_addon || !tx.old_addon) && existing_dir(&live)?;
            if tx.addon {
                ensure!(!restore_addon || tx.old_addon, "unexpected addon backup");
                if tx.old_addon && !restore_addon {
                    ensure!(
                        existing_dir(&live)?
                            && (existing_dir(&dir.join("addon"))? || existing_dir(&unused)?),
                        "Отсутствует резервная копия ресурсов. Журнал сохранён."
                    );
                }
                ensure!(
                    !move_addon || (!existing_dir(&unused)? && !existing_dir(&dir.join("addon"))?),
                    "Состав ресурсов изменился вне лаунчера."
                );
            }
            for (target, expected, unused, saved) in rollback {
                // Preflighting a large set of backups can take time. A Steam
                // update that completed in the meantime owns the new bytes.
                ensure!(
                    regular_hash(&target)? == expected,
                    "Состав игры изменился во время восстановления."
                );
                ensure!(!crate::steam::running()?, "Дождитесь закрытия игры.");
                if expected.is_some() {
                    fs::rename(&target, unused)?;
                }
                if let Some(saved) = saved {
                    fs::rename(saved, target)?;
                }
            }
            if tx.addon {
                ensure!(!crate::steam::running()?, "Дождитесь закрытия игры.");
                if move_addon {
                    fs::rename(&live, unused)?;
                }
                if restore_addon {
                    fs::rename(saved, live)?;
                }
            }
        } else {
            self.retain_previous(&tx.id)?;
        }
        fs::remove_file(pending)?;
        Ok(())
    }
    // Install the rollback reference only after active.json was committed.
    // Recovery can safely repeat this step after a process exit.
    fn retain_previous(&self, transaction: &str) -> Result<()> {
        if self.is_profile() {
            let dir = self.transactions()?.join(transaction);
            if existing_dir(&dir)? {
                let previous = Active::read(&dir.join("previous.json"))?;
                if !previous.manifest.is_empty() {
                    atomic(
                        &self.base.join("previous.json"),
                        &serde_json::to_vec(&previous)?,
                    )?;
                }
            }
        }
        Ok(())
    }
    fn component_ops(
        &self,
        dir: &Path,
        old: &Selected,
        desired: &Selected,
        restoring: bool,
        cancel: &CancellationToken,
    ) -> Result<(Vec<Op>, BTreeSet<String>)> {
        let mut ops = vec![];
        let mut stock = BTreeSet::new();
        let checkpoint = |_| check(cancel);
        for path in old.keys().chain(desired.keys()).collect::<BTreeSet<_>>() {
            check(cancel)?;
            ensure!(allowed_target(path), "Недопустимый компонент.");
            let dest = safe_join(&self.game, path, true)?;
            let was = regular_hash_with(&dest, checkpoint)?;
            if path == gwp::CEF_BOOTSTRAP {
                ensure!(
                    was.as_deref().is_none_or(|h| h == gwp::CEF_BOOTSTRAP_HASH),
                    "Обнаружен сторонний файл {path}. Переместите его перед продолжением."
                );
            }
            let before = old.get(path);
            let after = desired.get(path);
            if let Some(c) = after {
                c.asset.validate()?;
                ensure!(
                    c.original.as_deref().is_none_or(is_hash),
                    "invalid original digest"
                );
                if let Some(current) = before {
                    ensure!(
                        current.original == c.original || was == c.original,
                        "Обновились штатные библиотеки. Сначала восстановите Steam."
                    );
                } else {
                    ensure!(
                        was == c.original,
                        "Уже установлен сторонний компонент или не совпадает версия {path}. Изменений нет."
                    );
                }
                if let Some(hash) = &c.original {
                    let backup = safe_join(&self.base.join("stock"), hash, true)?;
                    if !backup.try_exists()? {
                        ensure!(
                            was.as_ref() == Some(hash),
                            "Не найдена резервная копия {path}."
                        );
                        // Keep new backups inside the transaction until all
                        // files pass preflight, including the final BuildID check.
                        if stock.insert(hash.clone()) {
                            copy_checked_with(
                                &dest,
                                &dir.join(format!("stock-{hash}")),
                                hash,
                                checkpoint,
                            )?;
                        }
                    } else {
                        ensure!(
                            gwp::file_hash_with(&backup, checkpoint)? == *hash,
                            "Повреждена резервная копия {path}."
                        );
                    }
                }
            }
            let new = after
                .map(|v| v.asset.sha256.clone())
                .or_else(|| before.and_then(|v| v.original.clone()));
            if new == was {
                continue;
            }
            if restoring && let Some(live) = &was {
                ensure!(
                    before.is_some_and(|c| c.asset.sha256 == *live),
                    "Состав игры изменился во время восстановления."
                );
            }
            if let Some(ref hash) = new {
                let src = if after.is_some() {
                    safe_join(&self.objects(), &format!("{hash}.bin"), false)?
                } else {
                    safe_join(&self.base.join("stock"), hash, false)?
                };
                if path.ends_with(".dll") {
                    ensure!(pe64(&src, true)?, "Неверный формат DLL {path}")
                }
                if path == gwp::CEF_BOOTSTRAP {
                    ensure!(
                        hash == gwp::CEF_BOOTSTRAP_HASH && pe64(&src, false)?,
                        "Неизвестный загрузчик CEF."
                    );
                }
                copy_checked_with(
                    &src,
                    &dir.join(format!("new-{}", ops.len())),
                    hash,
                    checkpoint,
                )?;
            }
            if let Some(previous) = before
                && was.is_some()
                && was.as_ref() != Some(&previous.asset.sha256)
                && was != previous.original
            {
                // Keep locally modified managed bytes for inspection. Never overwrite an unowned file.
                let rescue = directory(&self.base, "recovered")?;
                let hash = was.as_deref().unwrap();
                let copy = rescue.join(hash);
                match regular_hash_with(&copy, checkpoint)? {
                    None => copy_checked_with(&dest, &copy, hash, checkpoint)?,
                    Some(found) => ensure!(found == hash, "Повреждена сохранённая копия файла."),
                }
            }
            ops.push(Op {
                target: path.to_owned(),
                was,
                new,
            });
        }
        Ok((ops, stock))
    }
    pub fn commit(
        &self,
        old: &Active,
        next: &Active,
        staged: Option<TempDir>,
        cancel: &CancellationToken,
        game: Option<&Game>,
    ) -> Result<()> {
        self.commit_files(old, next, staged, None, cancel, game)
    }
    /// Keep the signed file list until detach has also cleaned the addon and stock.
    /// A retry can then distinguish restored originals from files replaced by Steam.
    pub(crate) fn restore_components(&self, active: &Active, owned: &Selected) -> Result<()> {
        if owned.is_empty() {
            return Ok(());
        }
        let mut receipt = active.clone();
        receipt.transaction = crate::identity::random_id();
        self.commit_files(
            active,
            &receipt,
            None,
            Some(owned),
            &CancellationToken::new(),
            None,
        )
    }
    fn commit_files(
        &self,
        old: &Active,
        next: &Active,
        staged: Option<TempDir>,
        restore: Option<&Selected>,
        cancel: &CancellationToken,
        game: Option<&Game>,
    ) -> Result<()> {
        check(cancel)?;
        self.validate_storage()?;
        next.validate()?;
        ensure!(
            old.transaction != next.transaction && self.current()?.transaction == old.transaction,
            "Установка изменилась во время подготовки."
        );
        let pending = self.base.join("pending.json");
        ensure!(!pending.try_exists()?, "Есть незаконченная установка.");
        let addon = staged.is_some();
        let staging = match staged {
            Some(tx) => tx,
            None => self.transaction(&next.transaction)?,
        };
        let dir = self.transactions()?.join(&next.transaction);
        ensure!(
            staging.path() == dir && existing_dir(&dir)?,
            "invalid staging directory"
        );
        let empty = Selected::new();
        let (before, desired) = match restore {
            Some(owned) => (owned, &empty),
            None => (&old.components, &next.components),
        };
        let (ops, stock) = self.component_ops(&dir, before, desired, restore.is_some(), cancel)?;
        let tx = Intent {
            id: next.transaction.clone(),
            addon,
            old_addon: existing_dir(&self.addon())?,
            ops,
        };
        if addon {
            self.check_unknown(old)?;
            ensure!(
                existing_dir(&dir.join("addon"))?,
                "Нет подготовленного аддона."
            )
        }
        let journal = serde_json::to_vec(&tx)?;
        let state = serde_json::to_vec(next)?;
        if self.is_profile() && !old.manifest.is_empty() && old.manifest != next.manifest {
            atomic(&dir.join("previous.json"), &serde_json::to_vec(old)?)?;
        }
        ensure!(
            journal.len() <= MAX_JOURNAL && state.len() <= MAX_STATE,
            "Слишком много файлов для установки."
        );
        // A Steam update can finish while large components and stock backups are staged.
        if let Some(game) = game {
            game.recheck()?;
        }
        ensure!(!crate::steam::running()?, "Игра уже запущена.");
        check(cancel)?;
        self.validate_storage()?;
        #[cfg(test)]
        faults::mark("staged");
        atomic(&pending, &journal)?;
        #[cfg(test)]
        faults::mark("pending");
        // From here on only commit or recovery may remove the transaction.
        let _ = staging.keep();
        let apply = (|| -> Result<()> {
            for hash in stock {
                let path = safe_join(&self.base.join("stock"), &hash, true)?;
                let tmp = tempfile::TempPath::try_from_path(dir.join(format!("stock-{hash}")))?;
                tmp.persist_noclobber(path)?;
                #[cfg(test)]
                faults::mark("stock");
            }
            if addon {
                ensure!(!crate::steam::running()?, "Игра уже запущена.");
                if tx.old_addon {
                    fs::rename(self.addon(), dir.join("old-addon"))?;
                    #[cfg(test)]
                    faults::mark("old-addon");
                }
                fs::rename(dir.join("addon"), self.addon())?;
                #[cfg(test)]
                faults::mark("addon");
            }
            for (n, op) in tx.ops.iter().enumerate() {
                let file = safe_join(&self.game, &op.target, true)?;
                ensure!(
                    regular_hash(&file)? == op.was,
                    "Состав игры изменился во время подготовки."
                );
                ensure!(!crate::steam::running()?, "Игра уже запущена.");
                if op.was.is_some() {
                    fs::rename(&file, dir.join(format!("old-{n}")))?;
                    #[cfg(test)]
                    faults::mark("old-file");
                }
                if op.new.is_some() {
                    fs::rename(dir.join(format!("new-{n}")), file)?;
                    #[cfg(test)]
                    faults::mark("new-file");
                }
            }
            atomic(&self.base.join("active.json"), &state)?;
            #[cfg(test)]
            faults::mark("active");
            Ok(())
        })();
        if let Err(e) = apply {
            self.recover()?;
            bail!("Установка отменена. Предыдущая версия восстановлена. {e}")
        }
        self.retain_previous(&tx.id)?;
        #[cfg(test)]
        faults::mark("previous");
        fs::remove_file(pending)?;
        #[cfg(test)]
        faults::mark("done");
        Ok(())
    }
    // Only discard staging trees with generated IDs after a successful commit. Stock originals and
    // recovered user modifications are never included in cache reclamation.
    pub fn tidy(&self) -> Result<()> {
        self.validate_storage()?;
        ensure!(
            !self.base.join("pending.json").try_exists()?,
            "pending transaction"
        );
        let parent = self.base.join("transactions");
        ensure!(existing_dir(&parent)?, "unsafe transaction directory");
        for e in fs::read_dir(&parent)? {
            let d = e?;
            let key = d.file_name();
            let id = key.to_string_lossy();
            if is_hash(&id) && d.file_type()?.is_dir() && !link(&d.path().symlink_metadata()?) {
                let root = d.path();
                for node in walkdir::WalkDir::new(&root)
                    .follow_links(false)
                    .contents_first(true)
                {
                    let n = node?;
                    let p = n.path();
                    ensure!(
                        p.starts_with(&parent) && !link(&p.symlink_metadata()?),
                        "unsafe cleanup"
                    );
                    if n.file_type().is_file() {
                        fs::remove_file(p)?
                    } else if n.file_type().is_dir() {
                        fs::remove_dir(p)?
                    }
                }
            }
        }
        Ok(())
    }
}
