//! Same-volume swaps for the managed Source addon and approved engine components.
//! A durable intent is written before touching live files. Recovery runs before every operation.
use crate::{
    graphics::{Selected, allowed_target},
    identity::random_id,
    steam::pe64,
};
use anyhow::{Context, Result, bail, ensure};
use gw_session::atomic;
use gwp::{file_hash, is_hash, link, safe_join};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

pub const ADDON: &str = "garrysmod/addons/grailwar_managed";
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Active {
    pub transaction: String,
    pub manifest: String,
    pub channel: String,
    pub generation: u64,
    pub components: Selected,
    pub files: BTreeMap<String, String>,
}
#[derive(Serialize, Deserialize, Debug)]
struct Op {
    target: String,
    was: Option<String>,
    new: Option<String>,
}
#[derive(Serialize, Deserialize)]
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
}
fn directory(parent: &Path, child: &str) -> Result<PathBuf> {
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
    ensure!(
        !link(&src.symlink_metadata()?) && !dst.exists(),
        "unsafe copy"
    );
    fs::copy(src, dst)?;
    ensure!(file_hash(dst)? == expected, "Копия не прошла проверку.");
    fs::File::options().write(true).open(dst)?.sync_all()?;
    Ok(())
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
        })
    }
    pub fn new(game: &Path, root: &Path) -> Result<Self> {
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
    pub fn current(&self) -> Result<Active> {
        let f = self.base.join("active.json");
        if !f.exists() {
            return Ok(Active::default());
        }
        let meta = f.symlink_metadata()?;
        ensure!(
            meta.is_file() && !link(&meta) && meta.len() < 64 * 1024 * 1024,
            "bad install state"
        );
        let v: Active = serde_json::from_slice(&fs::read(f)?)?;
        ensure!(
            is_hash(&v.transaction)
                && is_hash(&v.manifest)
                && v.components.iter().all(|(p, c)| allowed_target(p)
                    && p == &c.target
                    && is_hash(&c.asset.sha256)
                    && c.original.as_deref().is_none_or(is_hash)),
            "invalid install state"
        );
        Ok(v)
    }
    fn transaction(&self, id: &str) -> Result<PathBuf> {
        ensure!(is_hash(id), "invalid transaction");
        directory(&self.base.join("transactions"), id)
    }
    pub fn stage(&self, id: &str) -> Result<PathBuf> {
        directory(&self.transaction(id)?, "addon")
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
        if !pending.exists() {
            return Ok(());
        }
        ensure!(
            !link(&pending.symlink_metadata()?) && pending.metadata()?.len() < 1024 * 1024,
            "unsafe journal"
        );
        let tx: Intent = serde_json::from_slice(&fs::read(&pending)?)?;
        if self.current()?.transaction != tx.id {
            let dir = self.transaction(&tx.id)?;
            for (n, op) in tx.ops.iter().enumerate().rev() {
                ensure!(allowed_target(&op.target), "unsafe rollback");
                let saved = dir.join(format!("old-{n}"));
                let target = safe_join(&self.game, &op.target, true)?;
                if saved.exists() || op.was.is_none() {
                    if target.exists() {
                        ensure!(
                            Some(file_hash(&target)?) == op.new,
                            "Состав игры изменился вне лаунчера."
                        );
                        fs::rename(&target, dir.join(format!("unused-{n}")))?;
                    }
                    if saved.exists() {
                        ensure!(
                            !link(&saved.symlink_metadata()?) && Some(file_hash(&saved)?) == op.was,
                            "Повреждён резервный файл."
                        );
                        fs::rename(saved, target)?;
                    }
                }
            }
            let saved = dir.join("old-addon");
            let live = self.addon();
            if tx.addon && (saved.exists() || !tx.old_addon) {
                if live.exists() {
                    ensure!(!link(&live.symlink_metadata()?), "unsafe addon");
                    fs::rename(&live, dir.join("unused-addon"))?;
                }
                if saved.exists() {
                    ensure!(!link(&saved.symlink_metadata()?), "unsafe backup");
                    fs::rename(saved, live)?;
                }
            }
        }
        fs::remove_file(pending)?;
        Ok(())
    }
    fn component_ops(&self, dir: &Path, old: &Active, desired: &Selected) -> Result<Vec<Op>> {
        let mut ops = vec![];
        for path in old
            .components
            .keys()
            .chain(desired.keys())
            .collect::<BTreeSet<_>>()
        {
            ensure!(allowed_target(path), "Недопустимый компонент.");
            let dest = safe_join(&self.game, path, true)?;
            let was = if dest.exists() {
                Some(file_hash(&dest)?)
            } else {
                None
            };
            let before = old.components.get(path);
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
                    if !backup.exists() {
                        ensure!(
                            was.as_ref() == Some(hash),
                            "Не найдена резервная копия {path}."
                        );
                        copy_checked(&dest, &backup, hash)?;
                    } else {
                        ensure!(
                            file_hash(&backup)? == *hash,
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
            if let Some(ref hash) = new {
                let src = if after.is_some() {
                    safe_join(&self.objects(), &format!("{hash}.bin"), false)?
                } else {
                    safe_join(&self.base.join("stock"), hash, false)?
                };
                if path.ends_with(".dll") {
                    ensure!(pe64(&src)?, "Неверный формат DLL {path}")
                }
                copy_checked(&src, &dir.join(format!("new-{}", ops.len())), hash)?;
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
                if !copy.exists() {
                    copy_checked(&dest, &copy, hash)?;
                }
            }
            ops.push(Op {
                target: path.to_owned(),
                was,
                new,
            });
        }
        Ok(ops)
    }
    pub fn commit(&self, old: &Active, next: &Active, addon: bool) -> Result<()> {
        let dir = self.transaction(&next.transaction)?;
        let tx = Intent {
            id: next.transaction.clone(),
            addon,
            old_addon: self.addon().exists(),
            ops: self.component_ops(&dir, old, &next.components)?,
        };
        if addon {
            ensure!(dir.join("addon").is_dir(), "Нет подготовленного аддона.")
        }
        let pending = self.base.join("pending.json");
        ensure!(!pending.exists(), "Есть незаконченная установка.");
        if !old.manifest.is_empty() {
            atomic(&self.base.join("previous.json"), &serde_json::to_vec(old)?)?;
        }
        atomic(&pending, &serde_json::to_vec(&tx)?)?;
        let apply = (|| -> Result<()> {
            if addon {
                if tx.old_addon {
                    fs::rename(self.addon(), dir.join("old-addon"))?;
                }
                fs::rename(dir.join("addon"), self.addon())?;
            }
            for (n, op) in tx.ops.iter().enumerate() {
                let file = safe_join(&self.game, &op.target, true)?;
                if op.was.is_some() {
                    fs::rename(&file, dir.join(format!("old-{n}")))?
                }
                if op.new.is_some() {
                    fs::rename(dir.join(format!("new-{n}")), file)?
                }
            }
            atomic(&self.base.join("active.json"), &serde_json::to_vec(next)?)?;
            Ok(())
        })();
        if let Err(e) = apply {
            self.recover()?;
            bail!("Установка отменена. Предыдущая версия восстановлена. {e}")
        }
        fs::remove_file(pending)?;
        Ok(())
    }
    pub fn disable_optional(&self) -> Result<()> {
        let old = self.current()?;
        let mut next = old.clone();
        next.components.retain(|p, _| p.starts_with("garrysmod/"));
        if old.components.len() != next.components.len() {
            next.transaction = random_id();
            self.commit(&old, &next, false)?;
        }
        Ok(())
    }

    // Only discard staging trees with generated IDs after a successful commit. Stock originals and
    // recovered user modifications are never included in cache reclamation.
    pub fn tidy(&self, keep: &str) -> Result<()> {
        ensure!(
            !self.base.join("pending.json").exists(),
            "pending transaction"
        );
        let parent = self.base.join("transactions");
        for e in fs::read_dir(&parent)? {
            let d = e?;
            let key = d.file_name();
            let id = key.to_string_lossy();
            if is_hash(&id)
                && id != keep
                && d.file_type()?.is_dir()
                && !link(&d.path().symlink_metadata()?)
            {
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
