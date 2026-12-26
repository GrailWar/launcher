use crate::{
    desktop::{Account, Reply, error},
    model::{Hub, Recovery, Settings},
};
use anyhow::{Context, Result, bail, ensure};
use gw_platform::{
    api::{Api, Bootstrap},
    download::progress,
    identity::Device,
    install,
    play::GameSession,
    steam,
};
use gw_presence::State as Activity;
use parking_lot::Mutex;
use serde::Deserialize;
use std::{sync::Arc, time::Instant};
use tauri::{AppHandle, Manager, State};

use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, PartialEq, Deserialize)]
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
    Auto,
    Upgrade,
}

struct Job {
    app: AppHandle,
    hub: Arc<Hub>,
    cancel: CancellationToken,
}
impl Job {
    fn begin(app: AppHandle, hub: Arc<Hub>, op: Operation) -> Result<Self> {
        let cancel = CancellationToken::new();
        {
            let mut active = hub.cancel.lock();
            ensure!(active.is_none(), "Дождитесь окончания операции.");
            match *hub.recovery.lock() {
                Recovery::Restoring => bail!("Дождитесь восстановления файлов игры."),
                Recovery::Failed if !matches!(op, Operation::Restore | Operation::Steam) => {
                    bail!("Сначала восстановите штатные файлы игры.")
                }
                _ => {}
            }
            *active = Some(cancel.clone());
        }
        let phase = if matches!(
            op,
            Operation::Repair | Operation::Restore | Operation::Steam
        ) {
            "restore"
        } else {
            "prepare"
        };
        hub.update(&app, progress(phase, 0, 0));
        hub.publish(&app);
        Ok(Self { app, hub, cancel })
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
            !steam::running()?,
            "Закройте Garry’s Mod перед установкой новой версии."
        );
        ensure!(
            !gw_platform::engine::needs_recovery(&self.hub.root),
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
                    last=Instant::now();self.hub.update(&self.app,progress("launcher",got,total.unwrap_or(0)));
                }
            },||{})=>r.context("Ошибка скачивания или подписи обновления.")?
        };
        // Steam can launch independently while the installer downloads.
        self.ready_to_upgrade()?;
        crate::updater::install(update, bytes).context("Установка новой версии не удалась.")?;
        Ok(true)
    }
    async fn maintenance(&self, op: Operation) -> Result<String> {
        let h = self.hub.clone();
        let result = tauri::async_runtime::spawn_blocking(move || -> Result<String> {
            match op {
                Operation::Clean => {
                    let bytes = install::clean(&h.root, &gw_session::Trust::load()?)?;
                    Ok(format!("Освобождено {:.1} МиБ.", bytes as f64 / 1048576.0))
                }
                Operation::Restore | Operation::Steam => {
                    gw_platform::engine::restore(&h.root, &gw_session::Trust::load()?)?;
                    *h.recovery.lock() = Recovery::Idle;
                    if op == Operation::Steam {
                        steam::restore(&h.game()?)?;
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
        if matches!(op, Operation::Clean | Operation::Restore | Operation::Steam) {
            return self.maintenance(op).await;
        }
        let auto = op == Operation::Auto;
        if auto && (!s.auto_update || steam::running()?) {
            return Ok(String::new());
        }
        let b = h.fetch(&self.app, &api, true).await?;
        if op == Operation::Upgrade
            || auto && !api.trust.updater_key.is_empty() && !b.updater.is_empty()
        {
            let upgraded = self.upgrade(&api, &b).await?;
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
            && (!api.logged_in()
                || !s.consent
                || b.maintenance
                || api.trust.manifest_keys.is_empty()
                || s.select(&b).is_none_or(|server| server.generation == 0))
        {
            return Ok(String::new());
        }
        self.check()?;
        ensure!(api.logged_in(), "Войдите на сайт через Steam.");
        ensure!(
            !api.trust.keys()?.is_empty(),
            "Выпуск без ключа GrailWar. Для установки нужен подписанный дистрибутив проекта."
        );
        ensure!(!b.maintenance, "Проводятся технические работы.");
        let game = h.game()?;
        let server = s.select(&b).context("Выберите доступный сервер.")?;
        ensure!(
            server.generation > 0,
            "Игровые ресурсы временно недоступны."
        );
        let early = op == Operation::Prelaunch || auto && s.prelaunch && server.joinable();
        let menu = if joining { h.open_menu() } else { None };
        if joining || early {
            b.allow(&server.id, &game.build)?;
            if joining {
                let target = target.context("Сначала выберите доступную игру.")?;
                ensure!(
                    target.server == server.id
                        && Some(target.event) == server.play.as_ref().map(|p| p.event),
                    "Доступная игра изменилась. Проверьте назначение и повторите вход."
                );
            }
        } else {
            ensure!(
                b.gmod_builds
                    .as_ref()
                    .is_some_and(|v| v.contains(&game.build)),
                "Эта сборка игры не разрешена."
            );
        }
        *h.pinned.lock() = Some(server.id.clone());
        h.configure();
        self.updating();
        let start = Instant::now();
        if server.channel != "production" {
            ensure!(
                api.me().await?.staff,
                "Тестовый сервер доступен только разработчикам."
            );
        }
        let device = Device::load(&h.root, s.consent)?;
        let id = api.register(&device).await?;
        h.save_timing("Регистрация устройства", start);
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
                let last = Mutex::new((String::new(), Instant::now()));
                Arc::new(move |p| {
                    let mut previous = last.lock();
                    if previous.0 != p.phase
                        || previous.1.elapsed().as_millis() >= 170
                        || p.done == p.total
                    {
                        *previous = (p.phase.clone(), Instant::now());
                        state.update(&handle, p)
                    }
                })
            },
            cancel: self.cancel.clone(),
        };
        let updated = match &menu {
            Some(open) => update.recheck(open).await?,
            None => update.execute().await?,
        };
        h.save_timing("Проверка и подготовка клиента", start);
        self.check()?;
        let updated = if (early || joining) && menu.is_none() {
            let (root, game, trust) = (h.root.clone(), game.clone(), api.trust.clone());
            let (notify, cancel) = (update.notify, update.cancel);
            tauri::async_runtime::spawn_blocking(move || {
                gw_platform::engine::attach_with(&root, &game, &updated, &trust, &notify, &cancel)
                    .map(|_| updated)
            })
            .await??
        } else {
            updated
        };
        self.check()?;
        if early {
            h.update(&self.app, progress("prelaunch", 0, 0));
            let at = Instant::now();
            let open =
                gw_platform::standby::Menu::open(&game, &api, server, &updated, &self.cancel)
                    .await?;
            *h.menu.lock() = Some(Arc::new(open));
            h.save_timing("Старт процесса GMod", at);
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
            *h.progress.lock() = None;
            h.view.send_modify(|v| v.state = Activity::Connecting);
            h.publish(&self.app);
            let key = format!(
                "{}:{}:{}:{}",
                server.id,
                server.play.as_ref().map_or(0, |p| p.event),
                game.build,
                updated.envelope_id
            );
            let mark = || {
                let (start, prepare) = *times.lock();
                let ms = start.elapsed().as_millis() as u64;
                let mut stats = h.times.lock();
                if stats.key != key {
                    *stats = crate::model::JoinTimes {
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
                if let Ok(data) = serde_json::to_vec(&*stats) {
                    let _ = gw_session::atomic(&h.root.join("join-times.json"), &data);
                }
            };
            let session = GameSession {
                world_ready: Some(&mark),
                api: &api,
                root: &h.root,
                server,
                game: &game,
                installed: &updated,
                device: &id,
                cache_mib: s.cache_mib,
                presence: h.view.clone(),
                cancel: self.cancel.clone(),
            };
            if let Some(load) = stage {
                session
                    .preload(&load, menu.as_deref(), |_| {
                        *h.handoff.lock() = true;
                        h.publish(&self.app);
                    })
                    .await?;
            } else if let Some(open) = &menu {
                session
                    .run_prepared(open, |_| {
                        *h.handoff.lock() = true;
                        h.publish(&self.app);
                    })
                    .await?;
            } else {
                session.run().await?;
            }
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
        *self.hub.progress.lock() = None;
        self.hub.configure();
        *self.hub.cancel.lock() = None;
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
    operation: Operation,
    target: Option<PlayTarget>,
) -> Reply<String> {
    let job = Job::begin(app.clone(), state.inner().clone(), operation).map_err(error)?;
    let api = account.api.read().await.clone();
    let settings = state.settings.lock().clone();
    let result = job.execute(api.clone(), settings, operation, target).await;
    if gw_platform::engine::needs_recovery(&state.root) {
        watch_game(app, state.inner().clone(), api.trust.clone());
    }
    result.map_err(error)
}
#[tauri::command]
pub fn enter_map(state: State<'_, Arc<Hub>>) -> Reply<()> {
    let stage = state
        .map
        .lock()
        .clone()
        .context("Нет подготовленной карты.")
        .map_err(error)?;
    stage.request().map_err(error)
}
#[tauri::command]
pub fn cancel(state: State<'_, Arc<Hub>>) {
    if let Some(token) = state.cancel.lock().as_ref() {
        token.cancel()
    }
}

pub fn watch_game(app: AppHandle, h: Arc<Hub>, trust: gw_session::Trust) {
    if h.watching.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let result = loop {
            let restore = {
                // Reserve the gap between jobs before handing off to the blocking pool.
                let active = h.cancel.lock();
                if active.is_some() {
                    false
                } else {
                    match steam::running() {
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
                let root = h.root.clone();
                let t = trust.clone();
                let restored = tauri::async_runtime::spawn_blocking(move || {
                    gw_platform::engine::restore(&root, &t)
                })
                .await;
                if matches!(restored, Ok(Ok(()))) {
                    break Recovery::Idle;
                }
                if !matches!(steam::running(), Ok(true)) {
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
        h.publish(&app);
    });
}
