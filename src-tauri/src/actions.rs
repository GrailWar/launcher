use crate::{
    desktop::{Account, Reply, error},
    model::{Hub, Recovery, Settings},
    work::{Failure, Reason},
};
use anyhow::{Context, Result, bail, ensure};
use gw_platform::{
    adapter,
    api::{Api, Bootstrap},
    catalog::LEGACY_PROJECT,
    download::progress,
    identity::Device,
    install,
    operations::Operation as Handle,
    projects,
};
use gw_presence::State as Activity;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Instant};
use tauri::{AppHandle, Manager, State};

use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Play,
    LoadMap,
    Prelaunch,
    Install,
    Repair,
    Restore,
    Steam,
    Clean,
    Remove,
    Auto,
    Upgrade,
}

struct Job {
    app: AppHandle,
    hub: Arc<Hub>,
    handle: Handle,
    cancel: CancellationToken,
}
impl Job {
    fn begin(app: AppHandle, hub: Arc<Hub>, id: &str, op: Operation) -> Result<(Self, Settings)> {
        let (handle, settings) = {
            let mut l = hub.library.lock();
            let card = l.require_selected(id).context(Reason::Selection)?;
            if !matches!(
                op,
                Operation::Upgrade
                    | Operation::Restore
                    | Operation::Steam
                    | Operation::Clean
                    | Operation::Remove
            ) {
                let context = l.context(id).context(Reason::Unsupported)?;
                ensure!(
                    !matches!(
                        op,
                        Operation::Play | Operation::LoadMap | Operation::Prelaunch
                    ) || id == LEGACY_PROJECT
                        || card.capabilities.iter().any(|c| c == "sessions"),
                    Reason::Access
                );
                ensure!(
                    !matches!(op, Operation::Prelaunch | Operation::LoadMap) || context.preload,
                    Reason::Unsupported
                );
            } else if !matches!(op, Operation::Upgrade | Operation::Clean) {
                ensure!(
                    card.adapter_id == "gmod" && card.game_id == "gmod",
                    Reason::Unsupported
                );
            }
            let mut work = hub.work.lock();
            ensure!(!work.active(), Reason::Busy);
            match *hub.recovery.lock() {
                Recovery::Restoring => bail!(Reason::Busy),
                Recovery::Failed if !matches!(op, Operation::Restore | Operation::Steam) => {
                    bail!(Reason::Recovery)
                }
                _ => {}
            }
            if let Some(game) = hub.running.lock().as_ref() {
                ensure!(
                    matches!(op, Operation::Restore | Operation::Steam)
                        || game.project() == id
                            && matches!(op, Operation::Play | Operation::LoadMap)
                            && hub.open_menu().is_some_and(|m| m.project() == id),
                    Reason::Busy
                );
            }
            if op == Operation::Remove {
                ensure!(
                    !adapter::game_running()? && !adapter::needs_recovery(&hub.root),
                    Reason::Busy
                );
                l.disable_auto_install(&hub.root, id)?;
            }
            (work.begin(id, op)?, l.prefs(id))
        };
        let cancel = handle.token();
        let phase = if matches!(
            op,
            Operation::Repair | Operation::Restore | Operation::Steam
        ) {
            "restore"
        } else {
            "prepare"
        };
        hub.update(&app, &handle, progress(phase, 0, 0));
        hub.publish(&app);
        Ok((
            Self {
                app,
                hub,
                handle,
                cancel,
            },
            settings,
        ))
    }
    fn check(&self) -> Result<()> {
        ensure!(!self.cancel.is_cancelled(), "Операция отменена.");
        Ok(())
    }
    fn updating(&self) {
        self.hub.view.send_modify(|v| v.state = Activity::Updating);
    }
    fn ready_to_upgrade(&self) -> Result<()> {
        self.check()?;
        ensure!(
            !adapter::game_running()?,
            "Закройте Garry’s Mod перед установкой новой версии."
        );
        ensure!(
            !adapter::needs_recovery(&self.hub.root),
            "Сначала восстановите штатные файлы игры."
        );
        Ok(())
    }
    async fn upgrade(&self, api: &Api, b: &Bootstrap) -> Result<bool> {
        ensure!(
            !api.trust.updater_key.is_empty() && !b.updater.is_empty(),
            "Обновление лаунчера ещё не настроено владельцем проекта."
        );
        let Some(update) = crate::updater::check(&self.app, api, &b.updater).await? else {
            return Ok(false);
        };
        self.ready_to_upgrade()?;
        if let Some(notes) = &update.body {
            use tauri::Emitter;
            let _ = self
                .app
                .emit("release-notes", format!("{} · {}", update.version, notes));
        }
        self.updating();
        let mut got = 0u64;
        let mut last = Instant::now();
        let bytes = tokio::select! {
            _=self.cancel.cancelled()=>bail!("Обновление отменено."),
            r=update.download(|chunk,total|{
                got+=chunk as u64;
                if last.elapsed().as_millis()>150||Some(got)==total{
                    last=Instant::now();self.hub.update(&self.app,&self.handle,progress("launcher",got,total.unwrap_or(0)));
                }
            },||{})=>r.context("Ошибка скачивания или подписи обновления.")?
        };
        // Steam can launch independently while the installer downloads.
        self.hub
            .update(&self.app, &self.handle, progress("commit", 0, 0));
        self.ready_to_upgrade()?;
        crate::updater::install(update, bytes).context("Установка новой версии не удалась.")?;
        Ok(true)
    }
    async fn maintenance(&self, op: Operation) -> Result<String> {
        let h = self.hub.clone();
        let project = self.handle.project().to_owned();
        let result = tauri::async_runtime::spawn_blocking(move || -> Result<String> {
            match op {
                Operation::Clean => {
                    let bytes = install::clean(&h.root, &gw_session::Trust::load()?)?;
                    Ok(format!("Освобождено {:.1} МиБ.", bytes as f64 / 1048576.0))
                }
                Operation::Remove => {
                    projects::remove(&h.root, &project, &gw_session::Trust::load()?)?;
                    Ok("Файлы проекта удалены. Автообновление отключено.".into())
                }
                Operation::Restore | Operation::Steam => {
                    h.restore_game(&gw_session::Trust::load()?)?;
                    *h.recovery.lock() = Recovery::Idle;
                    if op == Operation::Steam {
                        adapter::verify_steam(&h.root)?;
                        Ok("В Steam запрошена проверка файлов игры.".into())
                    } else {
                        Ok("Штатные файлы игры восстановлены.".into())
                    }
                }
                _ => bail!("Недоступная операция."),
            }
        })
        .await??;
        Ok(result)
    }
    async fn execute(
        &self,
        api: Api,
        s: Settings,
        op: Operation,
        target: Option<PlayTarget>,
    ) -> Result<String> {
        let h = &self.hub;
        let initiated = Instant::now();
        let joining = matches!(op, Operation::Play | Operation::LoadMap);
        let project_id = self.handle.project();
        if matches!(
            op,
            Operation::Clean | Operation::Restore | Operation::Steam | Operation::Remove
        ) {
            return self.maintenance(op).await;
        }
        let auto = op == Operation::Auto;
        if auto && (!s.auto_update || adapter::game_running()?) {
            return Ok(String::new());
        }
        let b = tokio::select! {
            _=self.cancel.cancelled()=>bail!(Reason::Cancelled),
            value=h.fetch(&self.app, &api,project_id, true)=>value.context(Reason::Network)?
        };
        if op == Operation::Upgrade
            || auto && !api.trust.updater_key.is_empty() && !b.updater.is_empty()
        {
            let upgraded = self.upgrade(&api, &b).await.context(Reason::Update)?;
            if upgraded || op == Operation::Upgrade {
                return Ok(if upgraded {
                    "Обновление установлено."
                } else {
                    "Используется актуальная версия лаунчера."
                }
                .into());
            }
        }
        if auto
            && (!api.steam_login()
                || !s.consent
                || b.maintenance
                || api.trust.manifest_keys.is_empty()
                || s.select(&b).is_none_or(|server| server.generation == 0))
        {
            return Ok(String::new());
        }
        self.check()?;
        ensure!(api.steam_login(), Reason::Access);
        ensure!(
            !api.trust.keys()?.is_empty(),
            "Выпуск без ключа GrailWar. Для установки нужен подписанный дистрибутив проекта."
        );
        ensure!(!b.maintenance, Reason::Selection);
        let project = {
            let library = h.library.lock();
            if joining && project_id != LEGACY_PROJECT {
                ensure!(
                    library
                        .card(project_id)
                        .is_some_and(|p| p.capabilities.iter().any(|c| c == "sessions")),
                    Reason::Access
                );
            }
            library.context(project_id).context(Reason::Selection)?
        };
        let game = project
            .inspect(&h.root, s.display)
            .context(Reason::Steam)?
            .game;
        let server = s.select(&b).context(Reason::Selection)?;
        ensure!(server.generation > 0, Reason::Selection);
        let early = op == Operation::Prelaunch
            || auto && project.preload && s.prelaunch && server.joinable();
        let menu = if joining { h.open_menu() } else { None };
        if joining || early {
            ensure!(server.joinable(), Reason::Selection);
            b.allow(&server.id, &game.build)
                .context(Reason::Unsupported)?;
            if joining {
                let target = target.context("Сначала выберите доступную игру.")?;
                ensure!(
                    target.server == server.id
                        && Some(target.event) == server.play.as_ref().map(|p| p.event),
                    Reason::Selection
                );
            }
        } else {
            ensure!(
                b.gmod_builds
                    .as_ref()
                    .is_some_and(|v| v.contains(&game.build)),
                Reason::Unsupported
            );
        }
        *h.pinned.lock() = Some(server.id.clone());
        h.configure();
        self.updating();
        let start = Instant::now();
        if server.channel != "production" {
            ensure!(api.me().await?.staff, Reason::Access);
        }
        let device = Device::load(&h.root, s.consent).context(Reason::Access)?;
        let id = api.register(&device).await?;
        h.save_timing(project_id, "Регистрация устройства", start);
        self.check()?;
        let start = Instant::now();
        let update = install::Update {
            root: &h.root,
            game: &game,
            api: &api,
            bootstrap: &b,
            server,
            device: &id,
            graphics: &s.graphics,
            limits: s.limits.clone(),
            full: op == Operation::Repair,
            notify: {
                let state = h.clone();
                let handle = self.app.clone();
                let operation = self.handle.clone();
                let last = Mutex::new((String::new(), Instant::now()));
                Arc::new(move |p| {
                    let mut previous = last.lock();
                    if previous.0 != p.phase
                        || previous.1.elapsed().as_millis() >= 170
                        || p.done == p.total
                    {
                        *previous = (p.phase.clone(), Instant::now());
                        state.update(&handle, &operation, p)
                    }
                })
            },
            cancel: self.cancel.clone(),
        };
        let prepared = project
            .prepare(&update, early || joining, menu.as_deref())
            .await?;
        if let Some(game) = prepared.running() {
            *h.running.lock() = Some(game);
        }
        h.save_timing(project_id, "Проверка и подготовка клиента", start);
        self.check()?;
        if early {
            h.update(&self.app, &self.handle, progress("prelaunch", 0, 0));
            let at = Instant::now();
            let open = prepared.open_menu().await?;
            *h.menu.lock() = Some(Arc::new(open));
            h.save_timing(project_id, "Старт процесса GMod", at);
            return Ok(
                "GMod запускается. Дождитесь главного меню и нажмите «Войти» в лаунчере.".into(),
            );
        }
        if joining {
            let preload = op == Operation::LoadMap;
            let times = Arc::new(Mutex::new((initiated, None::<u64>)));
            let stage = if preload {
                let weak = Arc::downgrade(h);
                let stamp = times.clone();
                let app = self.app.clone();
                Some(Arc::new(gw_platform::play::MapLoad::new(move |phase| {
                    if phase == "ready" {
                        stamp.lock().1 = Some(initiated.elapsed().as_millis() as u64);
                    }
                    if phase == "entering" {
                        stamp.lock().0 = Instant::now();
                    }
                    if let Some(h) = weak.upgrade() {
                        h.publish(&app)
                    }
                })))
            } else {
                None
            };
            *h.map.lock() = stage.clone();
            h.work.lock().connecting(&self.handle);
            h.view.send_modify(|v| v.state = Activity::Connecting);
            h.publish(&self.app);
            let key = format!(
                "{}:{}:{}:{}",
                server.id,
                server.play.as_ref().map_or(0, |p| p.event),
                game.build,
                prepared.envelope_id()
            );
            let mark = || {
                let (start, prepare) = *times.lock();
                let ms = start.elapsed().as_millis() as u64;
                let mut stats = crate::library::joins(&h.root, project_id);
                if stats.key != key {
                    stats = crate::model::JoinTimes {
                        key: key.clone(),
                        ..Default::default()
                    };
                }
                if preload {
                    stats.map = Some(ms);
                    stats.preparation = prepare;
                } else if menu.is_some() {
                    stats.menu = Some(ms)
                } else {
                    stats.normal = Some(ms)
                }
                let _ = crate::library::save_joins(&h.root, project_id, &stats);
            };
            prepared
                .launch(s.cache_mib, h.view.clone(), stage.as_deref(), &mark, |_| {
                    *h.handoff.lock() = true;
                    h.publish(&self.app);
                })
                .await?;
            if s.minimize
                && let Some(window) = self.app.get_webview_window("main")
            {
                let _ = window.unminimize();
            }
            return Ok("Сессия завершена.".into());
        }
        Ok(if auto {
            String::new()
        } else {
            "Игровые файлы проверены.".into()
        })
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        *self.hub.map.lock() = None;
        *self.hub.handoff.lock() = false;
        *self.hub.pinned.lock() = None;
        self.hub.view.send_modify(|v| v.state = Activity::Launcher);
        self.hub.work.lock().finish(&self.handle);
        self.hub.configure();
        self.hub.publish(&self.app);
    }
}
#[derive(Deserialize)]
pub struct PlayTarget {
    server: String,
    event: u64,
}

#[tauri::command]
pub async fn perform(
    app: AppHandle,
    account: State<'_, Account>,
    state: State<'_, Arc<Hub>>,
    project_id: String,
    operation: Operation,
    target: Option<PlayTarget>,
) -> std::result::Result<String, Failure> {
    let (api, job, settings) = {
        let api = account.api.read().await;
        let (job, settings) =
            Job::begin(app.clone(), state.inner().clone(), &project_id, operation).map_err(
                |e| Failure::rejected(&project_id, Reason::classify(&e, operation, None)),
            )?;
        (api.clone(), job, settings)
    };
    let result = job.execute(api.clone(), settings, operation, target).await;
    if adapter::needs_recovery(&state.root) {
        watch_game(app, state.inner().clone(), api.trust.clone());
    }
    result.map_err(|e| {
        let mut work = state.work.lock();
        let event = work.snapshot().and_then(|job| job.progress);
        let reason = Reason::classify(
            &e,
            operation,
            event.as_ref().map(|p| p.progress.phase.as_str()),
        );
        work.failure(&job.handle, reason)
    })
}
#[tauri::command]
pub fn enter_map(
    state: State<'_, Arc<Hub>>,
    project_id: String,
    operation_id: String,
) -> Reply<()> {
    let work = state.work.lock();
    if !work.owns(&project_id, &operation_id) || !work.can_cancel() {
        return Err("Сессия уже завершена.".into());
    }
    let stage = state
        .map
        .lock()
        .clone()
        .context("Нет подготовленной карты.")
        .map_err(error)?;
    stage.request().map_err(error)
}
#[tauri::command]
pub fn cancel(
    app: AppHandle,
    state: State<'_, Arc<Hub>>,
    project_id: String,
    operation_id: String,
) -> Reply<()> {
    if !state.work.lock().cancel(&project_id, &operation_id) {
        return Err("Отмена этой операции недоступна.".into());
    }
    state.publish(&app);
    Ok(())
}

pub fn watch_game(app: AppHandle, h: Arc<Hub>, trust: gw_session::Trust) {
    if h.watching.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let result = loop {
            let restore = {
                // Reserve the gap between jobs before handing off to the blocking pool.
                let active = h.work.lock();
                if active.active() {
                    false
                } else {
                    match adapter::game_running() {
                        Ok(true) => false,
                        Ok(false) => {
                            *h.recovery.lock() = Recovery::Restoring;
                            true
                        }
                        Err(_) => break Recovery::Failed,
                    }
                }
            };
            if restore {
                h.publish(&app);
                let hub = h.clone();
                let t = trust.clone();
                let restored =
                    tauri::async_runtime::spawn_blocking(move || hub.restore_game(&t)).await;
                if matches!(restored, Ok(Ok(()))) {
                    break Recovery::Idle;
                }
                if !matches!(adapter::game_running(), Ok(true)) {
                    break Recovery::Failed;
                }
                *h.recovery.lock() = Recovery::Idle;
                h.publish(&app);
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        };
        h.watching
            .store(false, std::sync::atomic::Ordering::Release);
        *h.recovery.lock() = result;
        h.configure();
        h.publish(&app);
    });
}
