//! Permanent files live in LocalAppData. Steam resolves binary paths relative
//! to its own installation, so only a running session borrows those paths.
use crate::{
    activation::{Active, copy_checked_with},
    download::Reporter,
    gmod::LibraryLock,
    identity::random_id,
    install::{FileProgress, Installed, check, exclusive, installed_release, verified_file},
    steam::{Game, running},
    uninstall,
};
use anyhow::{Result, ensure};
use gw_session::Trust;
use gwp::safe_join;
use std::path::Path;
use tokio_util::sync::CancellationToken;

#[cfg(test)]
pub(crate) fn profile(root: &Path) -> Result<crate::activation::Layout> {
    crate::projects::profile(root, crate::catalog::LEGACY_PROJECT)
}
pub fn restore(root: &Path, trust: &Trust) -> Result<()> {
    restore_under(root, trust, None)
}
pub(crate) fn restore_under(
    root: &Path,
    trust: &Trust,
    owner: Option<(&LibraryLock, &str)>,
) -> Result<()> {
    let _guard = exclusive(root)?;
    ensure!(!running()?, "Дождитесь закрытия игры.");
    if let Some((_, project)) = owner {
        ensure!(
            uninstall::project_owner(root)?
                .as_deref()
                .is_none_or(|id| id == project),
            "Изменился владелец установки."
        );
    }
    uninstall::remove_game_files_under(root, trust, owner.map(|(lease, _)| lease))?;
    crate::projects::recover(root)
}
pub fn needs_recovery(root: &Path) -> bool {
    root.join(uninstall::RECEIPT).try_exists().unwrap_or(true)
        || !crate::projects::pending(root).is_ok_and(|p| p.is_empty())
}
/// Use the same write-ahead journal for initial attach, repair and recovery.
pub fn attach(root: &Path, game: &Game, installed: &Installed, trust: &Trust) -> Result<()> {
    let notify: Reporter = std::sync::Arc::new(|_| {});
    attach_with(
        root,
        game,
        installed,
        trust,
        &notify,
        &CancellationToken::new(),
    )
}
/// Stop during staging, before the journal commits any live game paths.
pub fn attach_with(
    root: &Path,
    game: &Game,
    installed: &Installed,
    trust: &Trust,
    notify: &Reporter,
    cancel: &CancellationToken,
) -> Result<()> {
    let lease = LibraryLock::acquire(&game.directory)?;
    attach_under(root, game, installed, trust, notify, cancel, &lease)
}
pub(crate) fn attach_under(
    root: &Path,
    game: &Game,
    installed: &Installed,
    trust: &Trust,
    notify: &Reporter,
    cancel: &CancellationToken,
    lease: &LibraryLock,
) -> Result<()> {
    check(cancel)?;
    lease.validate(&game.directory)?;
    let _guard = exclusive(root)?;
    ensure!(!running()?, "Игра уже запущена.");
    uninstall::remove_game_files_under(root, trust, Some(lease))?;
    game.recheck()?;
    // The standalone browser is allowed only as part of the complete
    // authenticated CEF module. Never inherit a binary left in Steam.
    ensure!(
        !safe_join(&game.directory, gwp::CEF_BOOTSTRAP, true)?.try_exists()?,
        "В каталоге игры обнаружен посторонний загрузчик CEF. Переместите его перед продолжением."
    );
    let src = crate::projects::profile(root, installed.project())?;
    let saved = src.current()?;
    ensure!(
        saved.manifest == installed.envelope_id
            && installed_release(root, &saved, trust)? == installed.manifest
            && saved.components.len() == installed.components.len()
            && saved
                .components
                .iter()
                .all(|(path, file)| installed.components.get(path) == Some(&file.asset.sha256)),
        "Профиль изменился."
    );
    trust.package_keys(&installed.manifest)?;
    for pkg in &installed.manifest.packages {
        ensure!(
            pkg.module
                .as_ref()
                .is_none_or(|m| m.compatible(&game.build)),
            "Модуль несовместим с этой сборкой игры."
        );
    }
    check(cancel)?;
    ensure!(!running()?, "Игра уже запущена.");
    let target = uninstall::track_project(root, &game.directory, installed.project(), lease)?;
    let old = target.current()?;
    target.check_unknown(&old)?;
    ensure!(
        old.manifest.is_empty(),
        "Закройте игру и восстановите файлы."
    );
    let mut next = Active {
        transaction: random_id(),
        manifest: saved.manifest,
        generation: saved.generation,
        channel: saved.channel,
        modules: saved.modules,
        ..Default::default()
    };
    let (tx, stage) = target.stage(&next.transaction)?;
    for pkg in &installed.manifest.packages {
        for f in &pkg.files {
            if let Some(c) = pkg.component(f) {
                next.components.insert(f.path.clone(), c);
            }
        }
    }
    for c in &installed.manifest.components {
        for f in &c.files {
            if installed.components.get(&f.target) == Some(&f.asset.sha256) {
                next.components.insert(f.target.clone(), f.clone());
            }
        }
    }
    let mut files = installed.manifest.resolved();
    files.retain(|name, _| !name.ends_with(".lua") && !next.components.contains_key(*name));
    let total = files.values().map(|f| f.size).sum();
    let mut meter = FileProgress::new("activate", total, notify, cancel);
    for (name, f) in files {
        check(cancel)?;
        let from = safe_join(&src.addon(), name, false)?;
        let to = safe_join(&stage, name, true)?;
        // Only immutable addon resources can share storage, never stock Steam files.
        if std::fs::hard_link(&from, &to).is_ok() {
            ensure!(
                verified_file(&to, f.size, &f.sha256, meter.file(f.size))?,
                "Ресурс изменился после проверки. Восстановите файлы GrailWar."
            );
        } else {
            copy_checked_with(&from, &to, &f.sha256, meter.file(f.size))?;
        }
        next.files.insert(name.into(), f.sha256.clone());
    }
    ensure!(!running()?, "Игра уже запущена.");
    check(cancel)?;
    lease.validate(&game.directory)?;
    notify(crate::download::progress("commit", 0, 0));
    target.commit(&old, &next, Some(tx), cancel, Some(game))?;
    target.tidy()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayMode {
    #[default]
    Default,
    Windowed,
    Fullscreen,
}
impl DisplayMode {
    pub fn arguments(self) -> Option<&'static str> {
        match self {
            Self::Default => None,
            Self::Windowed => Some("-windowed"),
            Self::Fullscreen => Some("-fullscreen"),
        }
    }
}
