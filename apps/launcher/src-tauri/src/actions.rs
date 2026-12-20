use crate::{
    desktop::{Account, Reply, error},
    model::{Hub, Settings},
};
use anyhow::{Context, Result, bail, ensure};
use gw_platform::{
    api::{Api, Bootstrap, allowed_page},
    download::progress,
    identity::Device,
    install,
    play::GameSession,
    steam,
};
use gw_presence::State as Activity;
use parking_lot::Mutex;
use serde::Deserialize;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_updater::UpdaterExt;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Play,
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
    fn begin(app: AppHandle, hub: Arc<Hub>) -> Result<Self> {
        let cancel = CancellationToken::new();
        {
            let mut active = hub.cancel.lock();
            ensure!(active.is_none(), "Дождитесь окончания операции.");
            *active = Some(cancel.clone());
        }
        hub.update(&app, progress("prepare", 0, 0));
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
    async fn upgrade(&self, api: &Api, b: &Bootstrap) -> Result<bool> {
        ensure!(
            !api.trust.updater_key.is_empty() && !b.updater.is_empty(),
            "Обновление лаунчера ещё не настроено владельцем проекта."
        );
        let address = allowed_page(&api.trust.origin, &b.updater)?;
        let updater = self
            .app
            .updater_builder()
            .endpoints(vec![address])?
            .pubkey(&api.trust.updater_key)
            .timeout(Duration::from_secs(60))
            .build()?;
        let Some(update) = updater
            .check()
            .await
            .context("Не удалось проверить версию лаунчера.")?
        else {
            return Ok(false);
        };
        self.check()?;
        let url = &update.download_url;
        ensure!(
            url.scheme() == "https"
                && url.host_str() == Some("github.com")
                && url.path().contains("/releases/download/")
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && !update.signature.is_empty(),
            "Некорректный источник обновления."
        );
        ensure!(
            !steam::running()?,
            "Закройте Garry’s Mod перед установкой новой версии."
        );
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
        self.check()?;
        update
            .install(bytes)
            .context("Установка новой версии не удалась.")?;
        Ok(true)
    }
    async fn maintenance(&self, op: Operation) -> Result<String> {
        let h = self.hub.clone();
        let result = tauri::async_runtime::spawn_blocking(move || -> Result<String> {
            let game = h.game()?;
            match op {
                Operation::Clean => {
                    let bytes = install::clean(&h.root, &game)?;
                    Ok(format!("Освобождено {:.1} МиБ.", bytes as f64 / 1048576.0))
                }
                Operation::Restore | Operation::Steam => {
                    install::restore_graphics(&h.root, &game)?;
                    let mut prefs = h.settings.lock().clone();
                    prefs.graphics = Default::default();
                    h.prefs(prefs)?;
                    if op == Operation::Steam {
                        steam::restore(&game)?;
                        Ok("В Steam запрошена проверка файлов игры.".into())
                    } else {
                        Ok("Штатная графика и CEF восстановлены.".into())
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
                || s.select(&b).is_none())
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
        if op == Operation::Play {
            b.allow(&server.id, &game.build)?;
            let target = target.context("Сначала выберите доступную игру.")?;
            ensure!(
                target.server == server.id
                    && Some(target.event) == server.play.as_ref().map(|p| p.event),
                "Доступная игра изменилась. Проверьте назначение и повторите вход."
            );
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
        let updated = install::Update {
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
        }
        .execute()
        .await?;
        h.save_timing("Проверка и подготовка клиента", start);
        self.check()?;
        if op == Operation::Play {
            *h.progress.lock() = None;
            h.view.send_modify(|v| v.state = Activity::Connecting);
            h.publish(&self.app);
            let session = GameSession {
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
            session.run().await?;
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
            format!("Проверен выпуск №{}.", updated.manifest.generation)
        })
    }
}
impl Drop for Job {
    fn drop(&mut self) {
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
    let job = Job::begin(app, state.inner().clone()).map_err(error)?;
    let api = account.api.read().await.clone();
    let settings = state.settings.lock().clone();
    job.execute(api, settings, operation, target)
        .await
        .map_err(error)
}
#[tauri::command]
pub fn cancel(state: State<'_, Arc<Hub>>) {
    if let Some(token) = state.cancel.lock().as_ref() {
        token.cancel()
    }
}
