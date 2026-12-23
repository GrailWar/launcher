use crate::desktop::{self, Account, Reply, error};
use anyhow::{Context, Result, ensure};
use gw_platform::{
    api::{Api, Bootstrap, Server},
    download::{Limits, Progress},
    graphics::{self, Graphics},
    install, steam,
};
use gw_presence::{State as Activity, Status, View};
use gw_session::{VERSION, atomic};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub server: String,
    pub auto_update: bool,
    pub prelaunch: bool,
    pub minimize: bool,
    pub discord: bool,
    pub interval_secs: u64,
    pub graphics: Graphics,
    pub limits: Limits,
    pub cache_mib: usize,
    pub consent: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            server: String::new(),
            auto_update: true,
            prelaunch: false,
            minimize: true,
            discord: true,
            interval_secs: 0,
            graphics: Graphics::default(),
            limits: Limits::default(),
            cache_mib: 32,
            consent: false,
        }
    }
}
impl Settings {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.server.len() <= 128
                && self
                    .server
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_')),
            "Проверьте сервер."
        );
        ensure!(
            self.interval_secs == 0 || (20..=300).contains(&self.interval_secs),
            "Интервал Discord должен быть от 20 до 300 секунд."
        );
        ensure!(
            (1..=8).contains(&self.limits.connections) && self.limits.kib_per_sec <= 1048576,
            "Проверьте ограничения скорости и соединений."
        );
        ensure!(
            (8..=256).contains(&self.cache_mib),
            "Размер кеша должен быть от 8 до 256 МиБ."
        );
        Ok(())
    }
    pub fn select<'a>(&self, b: &'a Bootstrap) -> Option<&'a Server> {
        b.select(&self.server)
    }
}
#[derive(Default)]
pub struct Feed {
    pub boot: Option<Bootstrap>,
    pub error: Option<String>,
    pub checked: Option<Instant>,
    pub refreshed: Option<Instant>,
    pub account_key: String,
}
impl Feed {
    fn age(&self) -> u64 {
        self.checked.map_or(60, |at| at.elapsed().as_secs())
    }
    pub fn snapshot(&self) -> Option<Bootstrap> {
        let mut b = self.boot.clone()?;
        for s in &mut b.servers {
            s.age = s.age.saturating_add(self.age());
            if self.error.is_some() || s.age >= 60 {
                s.play = None;
            }
            if s.age >= 60 {
                s.players = None;
                s.capacity = None;
                s.state = "OFFLINE".into();
            }
        }
        Some(b)
    }
}
#[derive(Default, Serialize, Deserialize, Clone)]
pub struct JoinTimes {
    pub key: String,
    pub normal: Option<u64>,
    pub menu: Option<u64>,
    pub map: Option<u64>,
    pub preparation: Option<u64>,
}
pub struct Hub {
    pub root: PathBuf,
    pub settings: Mutex<Settings>,
    pub view: watch::Sender<View>,
    pub status: watch::Receiver<Status>,
    pub feed: Mutex<Feed>,
    pub cancel: Mutex<Option<CancellationToken>>,
    pub progress: Mutex<Option<Progress>>,
    pub wake: Notify,
    pub refresh: tokio::sync::Mutex<()>,
    pub pinned: Mutex<Option<String>>,
    pub timers: Mutex<Vec<(String, u64)>>,
    pub menu: Mutex<Option<Arc<gw_platform::standby::Menu>>>,
    pub handoff: Mutex<Option<std::net::SocketAddr>>,
    pub map: Mutex<Option<Arc<gw_platform::play::MapLoad>>>,
    pub times: Mutex<JoinTimes>,
}
impl Hub {
    pub fn create(
        root: PathBuf,
    ) -> Result<(Arc<Self>, watch::Receiver<View>, watch::Sender<Status>)> {
        let history = root.join("join-times.json");
        let times = history
            .symlink_metadata()
            .ok()
            .filter(|m| m.is_file() && m.len() < 4096)
            .and_then(|_| std::fs::read(&history).ok())
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        let path = root.join("settings.json");
        let prefs = if path.exists() {
            (|| -> Result<Settings> {
                ensure!(path.metadata()?.len() < 32768, "Ошибка настройки.");
                let p: Settings = serde_json::from_slice(&std::fs::read(path)?)?;
                p.validate()?;
                Ok(p)
            })()
            .unwrap_or_default()
        } else {
            Settings::default()
        };
        let (view, rx) = watch::channel(View {
            enabled: prefs.discord,
            ..View::default()
        });
        let (status, observe) = watch::channel(if prefs.discord {
            Status::Unconfigured
        } else {
            Status::Disabled
        });
        Ok((
            Arc::new(Self {
                root,
                settings: Mutex::new(prefs),
                view,
                status: observe,
                feed: Mutex::default(),
                cancel: Mutex::default(),
                progress: Mutex::default(),
                wake: Notify::new(),
                refresh: tokio::sync::Mutex::new(()),
                pinned: Mutex::default(),
                timers: Mutex::default(),
                menu: Mutex::default(),
                handoff: Mutex::default(),
                map: Mutex::default(),
                times: Mutex::new(times),
            }),
            rx,
            status,
        ))
    }
    pub fn configure(&self) {
        let s = self.settings.lock().clone();
        let data = self.feed.lock().snapshot();
        let pinned = self.pinned.lock().clone();
        self.view.send_modify(|v| {
            v.enabled = s.discord;
            v.config = data.as_ref().map(|b| b.discord.clone()).unwrap_or_default();
            if s.interval_secs != 0 {
                v.config.interval_secs = s.interval_secs
            }
            v.online = data
                .as_ref()
                .and_then(|b| match &pinned {
                    Some(id) => b.servers.iter().find(|e| e.id == *id),
                    None => s.select(b),
                })
                .and_then(Server::online);
        });
    }
    pub fn prefs(&self, new: Settings) -> Result<()> {
        new.validate()?;
        {
            let mut s = self.settings.lock();
            ensure!(
                new.server == s.server || self.cancel.lock().is_none(),
                "Сначала завершите текущую операцию."
            );
            atomic(
                &self.root.join("settings.json"),
                &serde_json::to_vec_pretty(&new)?,
            )?;
            *s = new;
        }
        self.configure();
        self.wake.notify_one();
        Ok(())
    }
    pub fn open_menu(&self) -> Option<Arc<gw_platform::standby::Menu>> {
        let mut current = self.menu.lock();
        if current.as_ref().is_some_and(|m| !m.alive()) {
            *current = None;
        }
        current.clone()
    }
    pub fn game(&self) -> Result<steam::Game> {
        let hint = self.root.join("steam.json");
        let path = if hint.is_file() {
            ensure!(hint.metadata()?.len() < 16384, "Проверьте каталог Steam.");
            Some(serde_json::from_slice::<PathBuf>(&std::fs::read(hint)?)?)
        } else {
            None
        };
        steam::discover(path.as_deref())
    }
    pub fn update(&self, app: &AppHandle, p: Progress) {
        *self.progress.lock() = Some(p.clone());
        let _ = app.emit("progress", p);
    }
    pub fn publish(&self, app: &AppHandle) {
        let _ = app.emit("change", ());
    }
    pub fn save_timing(&self, phase: &str, at: Instant) {
        let mut times = self.timers.lock();
        if times.len() >= 24 {
            times.remove(0);
        }
        times.push((phase.to_string(), at.elapsed().as_millis() as u64));
    }
    pub async fn fetch(&self, app: &AppHandle, api: &Api, force: bool) -> Result<Bootstrap> {
        let _guard = self.refresh.lock().await;
        let account_key = api.account_key();
        let reload = {
            let mut f = self.feed.lock();
            if f.account_key != account_key {
                *f = Feed {
                    account_key,
                    ..Default::default()
                };
            }
            if f.error.is_none()
                && f.checked
                    .is_some_and(|v| v.elapsed() < Duration::from_secs(3))
                && (!force
                    || f.refreshed
                        .is_some_and(|v| v.elapsed() < Duration::from_secs(3)))
                && let Some(b) = f.snapshot()
            {
                return Ok(b);
            }
            force
                || f.boot.is_none()
                || f.refreshed
                    .is_none_or(|v| v.elapsed() > Duration::from_secs(300))
        };
        let start = Instant::now();
        let result = if reload {
            api.bootstrap().await
        } else {
            api.status().await.and_then(|rows| {
                let mut b = self.feed.lock().boot.clone().context("Нет конфигурации.")?;
                b.servers = rows;
                Ok(b)
            })
        };
        {
            let mut f = self.feed.lock();
            if let Ok(b) = &result {
                f.checked = Some(start);
                f.error = None;
                if reload {
                    f.refreshed = Some(start)
                }
                f.boot = Some(b.clone());
            } else if let Err(e) = &result {
                f.error = Some(e.to_string())
            }
        }
        self.configure();
        self.publish(app);
        result
    }
    fn check_interval(&self) -> Duration {
        // One backend query serves the server picker and Discord. Never contact game ports.
        if self.feed.lock().error.is_some() {
            return Duration::from_secs(60);
        }
        let v = self.view.borrow();
        if v.enabled {
            v.config.interval().min(Duration::from_secs(45))
        } else {
            Duration::from_secs(45)
        }
    }
    pub async fn poll(self: Arc<Self>, app: AppHandle) {
        loop {
            let api = app.state::<Account>().api.read().await.clone();
            let _ = self.fetch(&app, &api, false).await;
            let checked = Instant::now();
            let mut expired = false;
            loop {
                let target = checked + self.check_interval();
                let expiry = self.view.borrow().online.map(|o| o.expires());
                tokio::select! {
                    _=tokio::time::sleep_until(target.into())=>break,
                    _=self.wake.notified()=>{},
                    _=tokio::time::sleep_until(expiry.unwrap_or_else(||target.into())),if expiry.is_some()&&!expired=>{
                        expired=true;self.publish(&app);
                    }
                }
            }
        }
    }
}
#[tauri::command]
pub fn overview(state: State<'_, Arc<Hub>>) -> Value {
    let h = state.inner();
    let (boot, err) = {
        let f = h.feed.lock();
        (f.snapshot(), f.error.clone())
    };
    let status = *h.status.borrow();
    let (state, label) = {
        let v = h.view.borrow();
        (v.state, v.state.label())
    };
    let menu = h.open_menu().is_some();
    let connect = h.handoff.lock().map(|a| a.to_string());
    let stage = h.map.lock().as_ref().map(|m| m.phase());
    json!({"config":boot,"problem":err,"settings":h.settings.lock().clone(),"menu":menu,"connect":connect,"mapStage":stage,
        "discord":status,"activity":state,"label":label,"progress":h.progress.lock().clone(),
        "busy":h.cancel.lock().is_some(),"version":VERSION})
}
#[tauri::command]
pub async fn refresh(
    app: AppHandle,
    state: State<'_, Arc<Hub>>,
    account: State<'_, Account>,
) -> Reply<()> {
    let api = account.api.read().await.clone();
    state
        .fetch(&app, &api, true)
        .await
        .map(|_| ())
        .map_err(error)
}
#[tauri::command]
pub fn save(app: AppHandle, state: State<'_, Arc<Hub>>, settings: Settings) -> Reply<()> {
    state.prefs(settings).map_err(error)?;
    state.publish(&app);
    Ok(())
}
#[tauri::command]
pub async fn choose_steam(app: AppHandle, state: State<'_, Arc<Hub>>, reset: bool) -> Reply<()> {
    if state.cancel.lock().is_some() {
        return Err("Дождитесь окончания операции.".into());
    }
    let path = state.root.join("steam.json");
    if reset {
        if path.exists() {
            std::fs::remove_file(path).map_err(error)?;
        }
    } else if let Some(steam) = desktop::pick(app, "Папка Steam со steam.exe").await? {
        steam::discover(Some(&steam)).map_err(error)?;
        atomic(&path, &serde_json::to_vec(&steam).map_err(error)?).map_err(error)?;
    }
    Ok(())
}
#[tauri::command]
pub async fn diagnostics(
    state: State<'_, Arc<Hub>>,
    account: State<'_, Account>,
    extended: bool,
) -> Reply<Value> {
    let s = state.inner().clone();
    let trust = account.api.read().await.trust.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let game = s.game();
        let (version, issue) = match &game {
            Ok(g) => match install::cached_version(&s.root, g) {
                Ok(v) => (v, None),
                Err(e) => (None, Some(e.to_string())),
            },
            Err(e) => (None, Some(e.to_string())),
        };
        let gpu = extended.then(graphics::probe);
        let mut value = json!({"game":game.as_ref().ok(),"installed":version,"problem":issue,
            "release_keys":trust.manifest_keys.len(),"updater":!trust.updater_key.is_empty(),
            "vulkan":gpu.as_ref().and_then(|g|g.as_ref().ok()),
            "gpu_error":gpu.and_then(|r|r.err()).map(error),"game_running":steam::running().ok(),
            "free":fs2::available_space(&s.root).ok(),"timings":s.timers.lock().clone(),"joins":s.times.lock().clone()});
        if extended {
            let bytes = std::fs::read_dir(s.root.join("objects"))
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| e.metadata().ok())
                .filter(|e| e.is_file())
                .map(|e| e.len())
                .sum::<u64>();
            value["cache"] = json!(bytes);
        }
        value
    })
    .await
    .map_err(error)
}
#[tauri::command]
pub async fn report(account: State<'_, Account>, code: String) -> Reply<()> {
    if !matches!(
        code.as_str(),
        "network" | "startup" | "install" | "steam" | "discord" | "graphics" | "session"
    ) {
        return Err("Неизвестный вид ошибки.".into());
    }
    let api = account.api.read().await.clone();
    api.diagnostic(&code).await.map_err(error)
}
pub async fn state_events(app: AppHandle, hub: Arc<Hub>) {
    let mut status = hub.status.clone();
    let mut view = hub.view.subscribe();
    let mut previous = Activity::Launcher;
    let mut started = Instant::now();
    loop {
        tokio::select! {
            r=status.changed()=>if r.is_err(){break},
            r=view.changed()=>{
                if r.is_err(){break}
                let state=view.borrow_and_update().state;
                if state==previous{continue}
                if matches!(state,Activity::Connecting){started=Instant::now();}
                if matches!(state,Activity::Playing{..}){
                    hub.save_timing("Подключение и допуск",started);
                    if hub.settings.lock().minimize
                        &&let Some(w)=app.get_webview_window("main"){let _=w.minimize();}
                }
                previous=state;
            }
        }
        hub.publish(&app);
    }
}
