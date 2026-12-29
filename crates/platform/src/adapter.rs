//! Static game dispatch. The registry supplies IDs and capabilities, never
//! executable paths, command lines or a plug-in to load.
use crate::{
    api::ProjectCard,
    catalog::LEGACY_PROJECT,
    engine::{self, DisplayMode},
    gmod::{self, LibraryLock},
    install::{Installed, Update, check},
    play::{GameSession, MapLoad},
    projects,
    standby::Menu,
    steam::{self, Game},
};
use anyhow::{Result, bail, ensure};
use gw_session::Trust;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Adapter {
    Gmod,
}

fn resolve_adapter(id: &str) -> Result<Adapter> {
    match id {
        "gmod" => Ok(Adapter::Gmod),
        "minecraft-java" => {
            bail!("Проект Minecraft Java Edition пока доступен для предварительного просмотра.")
        }
        _ => bail!("Для этой игры требуется обновление GrailWar Launcher."),
    }
}

#[derive(Clone, Debug)]
pub struct ProjectContext {
    project: String,
    adapter: Adapter,
    pub preload: bool,
}

pub struct Readiness {
    pub game: Game,
    pub installed: Option<(u64, String)>,
}

impl ProjectContext {
    pub fn legacy() -> Self {
        Self {
            project: LEGACY_PROJECT.into(),
            adapter: Adapter::Gmod,
            preload: true,
        }
    }
    pub fn from_card(card: &ProjectCard) -> Result<Self> {
        ensure!(
            projects::valid_project(&card.project_id),
            "Проверьте проект."
        );
        ensure!(card.state == "active", "Сейчас проект недоступен.");
        let adapter = resolve_adapter(&card.adapter_id)?;
        let has = |key: &str| card.capabilities.iter().any(|v| v == key);
        ensure!(
            card.game_id == "gmod"
                && (if card.project_id == LEGACY_PROJECT {
                    has("legacy")
                } else {
                    has("assignment")
                }),
            "Проверьте доступность выпуска проекта."
        );
        Ok(Self {
            project: card.project_id.clone(),
            adapter,
            preload: has("preload"),
        })
    }
    pub fn id(&self) -> &str {
        &self.project
    }
    pub fn inspect(&self, root: &Path, display: DisplayMode) -> Result<Readiness> {
        let game = match self.adapter {
            Adapter::Gmod => gmod::discover(root, display)?,
        };
        Ok(Readiness {
            game,
            installed: projects::version(root, self.id())?,
        })
    }
    /// Only the adapter obtains an assignment. The signed selection is kept
    /// with the game through key delivery, admission and Runtime handoff.
    pub async fn prepare<'a>(
        &self,
        update: &'a Update<'a>,
        attach: bool,
        menu: Option<&'a Menu>,
    ) -> Result<PreparedGame<'a>> {
        check(&update.cancel)?;
        let game = update.game;
        game.recheck()?;
        let lease = match menu {
            Some(open) => {
                ensure!(attach && self.preload, "Предварительное меню недоступно.");
                open.validate(game, update.api, update.server, self.id())?;
                open.lease.clone()
            }
            None => {
                ensure!(
                    !steam::running()?,
                    "Закройте Garry’s Mod перед подготовкой."
                );
                Arc::new(LibraryLock::acquire(&game.directory)?)
            }
        };
        let verified = if self.id() == LEGACY_PROJECT {
            None
        } else {
            Some(tokio::select! {
                _=update.cancel.cancelled()=>bail!("Подготовка отменена."),
                value=update.api.project_release(self.id(),update.server)=>value?,
            })
        };
        let installed = update.prepare(self.id(), verified, menu, &lease).await?;
        check(&update.cancel)?;
        let running = RunningGame {
            project: self.project.clone(),
            root: update.root.to_owned(),
            lease,
        };
        let installed = if attach && menu.is_none() {
            let (game, trust, notify, cancel, held) = (
                game.clone(),
                update.api.trust.clone(),
                update.notify.clone(),
                update.cancel.clone(),
                running.clone(),
            );
            tokio::task::spawn_blocking(move || {
                engine::attach_under(
                    &held.root,
                    &game,
                    &installed,
                    &trust,
                    &notify,
                    &cancel,
                    &held.lease,
                )?;
                Ok::<_, anyhow::Error>(installed)
            })
            .await??
        } else {
            installed
        };
        Ok(PreparedGame {
            update,
            installed,
            running,
            menu,
            attached: attach,
            preload: self.preload,
        })
    }
}

/// A session may end while Steam is still running. Keep the physical lease
/// until the exit watcher has restored all signed originals.
#[derive(Clone)]
pub struct RunningGame {
    project: String,
    root: PathBuf,
    lease: Arc<LibraryLock>,
}
impl RunningGame {
    pub fn project(&self) -> &str {
        &self.project
    }
    pub fn finish(&self, trust: &Trust) -> Result<()> {
        engine::restore_under(&self.root, trust, Some((&self.lease, &self.project)))
    }
}

pub struct PreparedGame<'a> {
    update: &'a Update<'a>,
    installed: Installed,
    running: RunningGame,
    menu: Option<&'a Menu>,
    attached: bool,
    preload: bool,
}
impl PreparedGame<'_> {
    pub fn envelope_id(&self) -> &str {
        &self.installed.envelope_id
    }
    pub fn running(&self) -> Option<RunningGame> {
        self.attached.then(|| self.running.clone())
    }
    fn validate(&self) -> Result<()> {
        check(&self.update.cancel)?;
        ensure!(
            self.attached
                && self.installed.project() == self.running.project()
                && crate::uninstall::project_owner(self.update.root)?.as_deref()
                    == Some(self.installed.project()),
            "Подготовьте файлы проекта перед запуском."
        );
        self.running.lease.validate(&self.update.game.directory)?;
        self.update.game.recheck()
    }
    pub async fn open_menu(&self) -> Result<Menu> {
        self.validate()?;
        ensure!(
            self.preload && self.menu.is_none(),
            "Предварительный запуск для этого проекта недоступен."
        );
        let u = self.update;
        Menu::open(
            u.game,
            u.api,
            u.server,
            &self.installed,
            &u.cancel,
            self.running.lease.clone(),
        )
        .await
    }
    pub async fn launch(
        &self,
        cache_mib: usize,
        presence: tokio::sync::watch::Sender<gw_presence::View>,
        stage: Option<&MapLoad>,
        ready: &(dyn Fn() + Sync),
        sent: impl FnOnce(std::net::SocketAddr),
    ) -> Result<()> {
        self.validate()?;
        ensure!(
            self.preload || stage.is_none(),
            "Для проекта недоступна загрузка карты до входа."
        );
        let u = self.update;
        let session = GameSession {
            world_ready: Some(ready),
            api: u.api,
            game: u.game,
            server: u.server,
            root: u.root,
            device: u.device,
            installed: &self.installed,
            cache_mib,
            presence,
            cancel: u.cancel.clone(),
        };
        if let Some(stage) = stage {
            session.preload(stage, self.menu, sent).await
        } else if let Some(open) = self.menu {
            session.run_prepared(open, sent).await
        } else {
            session.run().await
        }
    }
}

pub fn needs_recovery(root: &Path) -> bool {
    engine::needs_recovery(root)
}
pub fn recover(root: &Path, trust: &Trust, running: Option<&RunningGame>) -> Result<()> {
    match running {
        Some(game) => {
            ensure!(game.root == root, "Изменился каталог профиля.");
            game.finish(trust)
        }
        None => engine::restore(root, trust),
    }
}
pub fn game_running() -> Result<bool> {
    steam::running()
}
pub fn verify_steam(root: &Path) -> Result<()> {
    steam::restore(&gmod::discover(root, DisplayMode::default())?)
}
pub fn check_steam(path: &Path) -> Result<()> {
    steam::discover(Some(path)).map(|_| ())
}

#[cfg(all(test, windows))]
mod control;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adapter_is_compiled_in_and_checks_the_project_contract() {
        for id in ["enua", "minecraft-java", "file:///game", "other", "Gmod"] {
            assert!(resolve_adapter(id).is_err());
        }
        let mut card = ProjectCard {
            project_id: "new-world".into(),
            game_id: "gmod".into(),
            adapter_id: "gmod".into(),
            name: "World".into(),
            game_name: "Game".into(),
            state: "active".into(),
            revision: 1,
            cover: String::new(),
            cover_url: None,
            capabilities: vec!["legacy".into()],
            channels: vec![],
        };
        assert!(ProjectContext::from_card(&card).is_err());
        card.capabilities = vec!["assignment".into()];
        assert_eq!(ProjectContext::from_card(&card).unwrap().id(), "new-world");
        card.game_id = "minecraft-java".into();
        assert!(ProjectContext::from_card(&card).is_err());
        card.game_id = "gmod".into();
        card.state = "maintenance".into();
        assert!(ProjectContext::from_card(&card).is_err());
    }
}
