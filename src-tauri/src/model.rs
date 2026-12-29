use crate::desktop::{self, Account, Reply, error};
use crate::{
    library::{self, Library},
    work::{Reason, Work},
};
use anyhow::{Context, Result, ensure};
use gw_platform::{
    adapter::{self, RunningGame},
    api::{Api, Bootstrap, ProjectCard, ProjectDirectory, Server},
    catalog::LEGACY_PROJECT,
    download::{Limits, Progress},
    graphics::{self, Graphics},
    install,
    operations::Operation,
    projects, steam,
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

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub server: String,
    pub auto_update: bool,
    pub prelaunch: bool,
    pub display: gw_platform::engine::DisplayMode,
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
            display: Default::default(),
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
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.graphics.modules.len() <= 256
                && self.graphics.modules.keys().all(|k| gwp::valid_id(k)),
            "Недопустимый выбор модулей."
        );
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
// Network, file and GPU checks can outlive a login or a change of server.
// Compare the exact choice again under the library lock before committing it.
struct ProjectView {
    account: String,
    steam_revision: u64,
    card: ProjectCard,
    settings: Settings,
}
impl ProjectView {
    fn capture(l: &Library, id: &str) -> Result<Self> {
        Ok(Self {
            account: l.account.clone(),
            steam_revision: l.steam_revision,
            card: l.require_selected(id)?.clone(),
            settings: l.prefs(id),
        })
    }
    fn check(&self, l: &Library) -> Result<()> {
        ensure!(l.account == self.account, "Учётная запись изменилась.");
        ensure!(
            l.steam_revision == self.steam_revision,
            "Папка Steam изменилась. Откройте настройки ещё раз."
        );
        ensure!(
            l.require_selected(&self.card.project_id)? == &self.card,
            "Проект изменился. Откройте его ещё раз."
        );
        Ok(())
    }
    fn check_settings(&self, l: &Library) -> Result<()> {
        self.check(l)?;
        ensure!(
            l.prefs(&self.card.project_id) == self.settings,
            "Настройки изменились. Откройте их ещё раз."
        );
        Ok(())
    }
    fn feed(&self, l: &Library) -> Result<Bootstrap> {
        self.check_settings(l)?;
        let id = &self.card.project_id;
        l.context(id)?;
        l.feeds
            .get(id)
            .filter(|f| f.error.is_none())
            .and_then(Feed::snapshot)
            .context("Обновите список серверов.")
    }
    fn check_modules(&self, l: &Library, boot: &Bootstrap) -> Result<()> {
        let current = self.feed(l)?;
        let before = self.settings.select(boot).context("Выберите сервер.")?;
        let now = self.settings.select(&current).context("Выберите сервер.")?;
        ensure!(
            now.id == before.id
                && now.address == before.address
                && now.channel == before.channel
                && now.generation == before.generation
                && current.gmod_builds == boot.gmod_builds
                && current.disabled == boot.disabled
                && current.maintenance == boot.maintenance,
            "Состав модулей или сервер изменился. Откройте настройки ещё раз."
        );
        Ok(())
    }
    // Opening and saving a form are separate IPC calls. Bind the choices to
    // the verified release and installation, without exposing local paths or
    // the session to the webview. Player counts and seat changes are transient.
    fn module_revision(
        &self,
        boot: &Bootstrap,
        game: &steam::Game,
        release: &str,
    ) -> Result<String> {
        let server = self.settings.select(boot).context("Выберите сервер.")?;
        Ok(gwp::digest(serde_json::to_vec(&(
            &self.account,
            self.steam_revision,
            &self.card,
            &self.settings,
            (
                &server.id,
                &server.address,
                &server.channel,
                server.generation,
            ),
            (&boot.gmod_builds, &boot.disabled, boot.maintenance),
            game,
            release,
        ))?))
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
#[derive(Clone, Copy, Default, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Recovery {
    #[default]
    Idle,
    Restoring,
    Failed,
}
pub struct Hub {
    pub root: PathBuf,
    pub watching: std::sync::atomic::AtomicBool,
    pub recovery: Mutex<Recovery>,
    pub library: Mutex<Library>,
    pub view: watch::Sender<View>,
    pub status: watch::Receiver<Status>,
    pub work: Mutex<Work>,
    pub wake: Notify,
    pub refresh: tokio::sync::Mutex<()>,
    pub pinned: Mutex<Option<String>>,
    pub timers: Mutex<Vec<(String, String, u64)>>,
    pub menu: Mutex<Option<Arc<gw_platform::standby::Menu>>>,
    pub running: Mutex<Option<RunningGame>>,
    pub handoff: Mutex<bool>,
    pub map: Mutex<Option<Arc<gw_platform::play::MapLoad>>>,
}
impl Hub {
    pub fn create(
        root: PathBuf,
        account: String,
    ) -> Result<(Arc<Self>, watch::Receiver<View>, watch::Sender<Status>)> {
        let library = Library::new(&root, account);
        let prefs = library.prefs(LEGACY_PROJECT);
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
                watching: Default::default(),
                recovery: Mutex::default(),
                root,
                library: Mutex::new(library),
                view,
                status: observe,
                work: Mutex::default(),
                wake: Notify::new(),
                refresh: tokio::sync::Mutex::new(()),
                pinned: Mutex::default(),
                timers: Mutex::default(),
                menu: Mutex::default(),
                running: Mutex::default(),
                handoff: Mutex::default(),
                map: Mutex::default(),
            }),
            rx,
            status,
        ))
    }
    pub fn can_switch_account(&self) -> Result<()> {
        ensure!(
            !self.work.lock().active() && self.running.lock().is_none(),
            "Сначала завершите операцию и закройте игру."
        );
        Ok(())
    }
    pub fn account_changed(&self, app: &AppHandle, key: String) {
        *self.library.lock() = Library::new(&self.root, key);
        self.work.lock().reset_history();
        self.timers.lock().clear();
        self.configure();
        self.publish(app);
    }
    pub fn active_project(&self) -> String {
        let library = self.library.lock();
        self.work
            .lock()
            .snapshot()
            .map(|j| j.project_id)
            .or_else(|| self.running.lock().as_ref().map(|g| g.project().to_owned()))
            .unwrap_or_else(|| library.selected.clone())
    }
    pub fn configure(&self) {
        let id = self.active_project();
        let (s, data) = {
            let library = self.library.lock();
            (library.prefs(&id), library.feed(&id))
        };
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
    fn prefs(&self, view: &ProjectView, new: Settings, boot: Option<&Bootstrap>) -> Result<()> {
        new.validate()?;
        {
            let mut library = self.library.lock();
            let id = view.card.project_id.as_str();
            let s = &view.settings;
            let modules_changed = new.graphics.modules != s.graphics.modules;
            if modules_changed {
                view.check_modules(&library, boot.context("Откройте список модулей.")?)?;
            } else {
                view.check_settings(&library)?;
            }
            ensure!(
                !self.work.lock().snapshot().is_some_and(
                    |job| job.project_id == id && job.kind == crate::actions::Operation::Remove
                ),
                "Дождитесь удаления проекта."
            );
            if new.server != s.server || modules_changed {
                ensure!(
                    !self.work.lock().active() && self.running.lock().is_none(),
                    "Сначала завершите текущую операцию."
                );
            }
            if modules_changed {
                ensure!(
                    *self.recovery.lock() == Recovery::Idle && !adapter::game_running()?,
                    "Дождитесь завершения игры и восстановления файлов."
                );
            }
            library.save(&self.root, id, new)?;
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
    pub fn restore_game(&self, trust: &gw_session::Trust) -> Result<()> {
        // The job or recovery state reserves this interval. Do not hold a UI
        // lock while hashing the installation and restoring large DLLs.
        let running = self.running.lock().clone();
        adapter::recover(&self.root, trust, running.as_ref())?;
        self.menu.lock().take();
        self.running.lock().take();
        Ok(())
    }
    pub fn game(&self, id: &str) -> Result<steam::Game> {
        let (context, display) = {
            let l = self.library.lock();
            (l.context(id)?, l.prefs(id).display)
        };
        Ok(context.inspect(&self.root, display)?.game)
    }
    pub fn update(&self, app: &AppHandle, op: &Operation, p: Progress) {
        let (event, boundary) = {
            let mut work = self.work.lock();
            let before = work.can_cancel();
            let event = work.report(op, p);
            (event, before != work.can_cancel())
        };
        if let Some(event) = event {
            let _ = app.emit("progress", event);
            if boundary {
                self.publish(app);
            }
        }
    }
    pub fn publish(&self, app: &AppHandle) {
        let _ = app.emit("change", ());
    }
    pub fn save_timing(&self, id: &str, phase: &str, at: Instant) {
        let mut times = self.timers.lock();
        if times.len() >= 24 {
            times.remove(0);
        }
        times.push((
            id.into(),
            phase.to_string(),
            at.elapsed().as_millis() as u64,
        ));
    }
    pub async fn fetch(
        &self,
        app: &AppHandle,
        api: &Api,
        id: &str,
        force: bool,
    ) -> Result<Bootstrap> {
        let _guard = self.refresh.lock().await;
        let account_key = api.account_key();
        let (directory, cached, reload) = {
            let l = self.library.lock();
            ensure!(l.account == account_key, "Учётная запись изменилась.");
            let refresh_after = if force { 3 } else { 300 };
            let due = l
                .checked
                .is_none_or(|t| t.elapsed().as_secs() >= refresh_after);
            let feed = l.feeds.get(id);
            if !due
                && let Some(f) = feed
                && f.error.is_none()
                && f.age() < 3
                && (!force || f.refreshed.is_some_and(|v| v.elapsed().as_secs() < 3))
                && let Some(b) = f.snapshot()
            {
                return Ok(b);
            }
            let cached = feed.and_then(|f| f.boot.clone());
            let reload = force
                || cached.is_none()
                || feed
                    .and_then(|f| f.refreshed)
                    .is_none_or(|v| v.elapsed().as_secs() >= 300);
            (due.then(|| l.directory.clone()), cached, reload)
        };
        let start = Instant::now();
        let (cards, bootstrap) = tokio::join!(
            async {
                match directory {
                    Some(d) => Some(api.projects(&d).await),
                    None => None,
                }
            },
            async {
                if reload {
                    api.bootstrap().await
                } else {
                    cached.context("Нет конфигурации.")
                }
            }
        );
        let (available, enabled) = {
            let mut l = self.library.lock();
            ensure!(l.account == account_key, "Учётная запись изменилась.");
            if let Some(reply) = cards {
                match reply {
                    Ok(d) => {
                        l.replace(&self.root, d);
                        l.checked = Some(start);
                    }
                    Err(_) => {
                        // Private cards are never returned from an unverified
                        // cache. A working v1 bootstrap can still serve GMod.
                        l.replace(&self.root, ProjectDirectory::legacy());
                        l.checked = None;
                    }
                }
            }
            (l.card(id).is_some(), l.context(id).is_ok())
        };
        let result = async {
            ensure!(available, "Проект недоступен.");
            let mut boot = bootstrap?;
            if !enabled {
                boot.servers.clear();
            } else if id != LEGACY_PROJECT {
                boot.servers = api.project_servers(id).await?;
            } else if !reload {
                boot.servers = api.status().await?;
            }
            Ok::<_, anyhow::Error>(boot)
        }
        .await;
        {
            let mut l = self.library.lock();
            ensure!(l.account == account_key, "Учётная запись изменилась.");
            if available {
                let f = l.feeds.entry(id.into()).or_default();
                if let Ok(b) = &result {
                    f.checked = Some(start);
                    f.error = None;
                    if reload {
                        f.refreshed = Some(start)
                    }
                    f.boot = Some(b.clone());
                } else {
                    f.error = Some("network".into());
                    if id != LEGACY_PROJECT {
                        f.boot = None;
                    }
                }
            }
        }
        self.configure();
        self.publish(app);
        result
    }
    fn check_interval(&self) -> Duration {
        // One backend query serves the server picker and Discord. Never contact game ports.
        let failed = {
            let l = self.library.lock();
            l.feeds.get(&l.selected).is_some_and(|f| f.error.is_some())
        };
        if failed {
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
            let id = self.library.lock().selected.clone();
            let _ = self.fetch(&app, &api, &id, false).await;
            // A card can disappear while polling. Keep the newly selected
            // card and the owner of the current Discord activity up to date.
            let selected = self.library.lock().selected.clone();
            let active = self.active_project();
            if selected != id && !selected.is_empty() {
                let _ = self.fetch(&app, &api, &selected, false).await;
            }
            if active != id && active != selected && self.library.lock().card(&active).is_some() {
                let _ = self.fetch(&app, &api, &active, false).await;
            }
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
// Keep connection addresses, service URLs and platform policy on the Rust side.
fn player_config(boot: Bootstrap) -> Value {
    let servers: Vec<_> = boot
        .servers
        .iter()
        .map(|s| {
            json!({
                "id":s.id,"session_title":s.name,"state":s.state,"age":s.age,
                "players":s.players,"capacity":s.capacity,"play":s.play,
                "release":(s.generation > 0).then(||format!("{}:{}",s.channel,s.generation))
            })
        })
        .collect();
    json!({"servers":servers,"news":boot.news,"maintenance":boot.maintenance,
        "updater":!boot.updater.is_empty(),"discord":{"interval_secs":boot.discord.interval_secs}})
}

#[tauri::command]
pub fn overview(state: State<'_, Arc<Hub>>) -> Value {
    snapshot(state.inner())
}
fn snapshot(h: &Hub) -> Value {
    let l = h.library.lock();
    let id = &l.selected;
    let err = l.feeds.get(id).and_then(|f| f.error.as_deref());
    let (operation, outcome) = {
        let work = h.work.lock();
        (work.snapshot(), work.previous(id))
    };
    let own = operation.as_ref().is_some_and(|job| &job.project_id == id);
    let status = *h.status.borrow();
    let (state, label) = {
        let v = h.view.borrow();
        let activity = if own { v.state } else { Activity::Launcher };
        (activity, activity.label())
    };
    let menu = h.open_menu().is_some_and(|m| m.project() == id);
    let connect = own && *h.handoff.lock();
    let stage = if own {
        h.map.lock().as_ref().map(|m| m.phase())
    } else {
        None
    };
    let recovery = *h.recovery.lock();
    let blocked = !own
        && (operation.is_some()
            || h.running
                .lock()
                .as_ref()
                .is_some_and(|g| g.project() != id || !menu));
    let progress = operation
        .as_ref()
        .filter(|_| own)
        .and_then(|j| j.progress.as_ref());
    json!({"project_id":id,"projects":l.cards(),"config":l.feed(id).map(player_config),
        "problem":err,"recovery":recovery,"settings":l.prefs(id),"menu":menu,"connect":connect,"mapStage":stage,
        "discord":status,"activity":state,"label":label,"progress":progress,"operation":operation,"outcome":outcome,
        "busy":own,"blocked":blocked,"version":VERSION})
}
#[tauri::command]
pub async fn select_project(
    app: AppHandle,
    state: State<'_, Arc<Hub>>,
    account: State<'_, Account>,
    project_id: String,
) -> Reply<()> {
    let api = account.api.read().await.clone();
    {
        let mut l = state.library.lock();
        if l.account != api.account_key() {
            return Err("Проверьте вход.".into());
        }
        l.select(&state.root, &project_id).map_err(error)?;
    }
    state.configure();
    state.publish(&app);
    let hub = state.inner().clone();
    tauri::async_runtime::spawn(async move {
        let _ = hub.fetch(&app, &api, &project_id, false).await;
    });
    Ok(())
}
#[tauri::command]
pub async fn project_cover(
    state: State<'_, Arc<Hub>>,
    project_id: String,
    hash: String,
) -> Reply<String> {
    let allowed = || {
        state
            .library
            .lock()
            .card(&project_id)
            .and_then(|card| card.cover_hash())
            .is_some_and(|h| h == hash)
    };
    if !allowed() {
        return Err("Обложка недоступна.".into());
    }
    let image = gw_platform::artwork::cover(&state.root, &hash)
        .await
        .map_err(|_| "Обложка недоступна.")?;
    if !allowed() {
        return Err("Проект изменился.".into());
    }
    Ok(image)
}
#[tauri::command]
pub async fn refresh(
    app: AppHandle,
    state: State<'_, Arc<Hub>>,
    account: State<'_, Account>,
) -> Reply<()> {
    let api = account.api.read().await.clone();
    let id = state.library.lock().selected.clone();
    let result = state.fetch(&app, &api, &id, true).await;
    let selected = state.library.lock().selected.clone();
    if selected.is_empty() {
        return Ok(());
    }
    if selected != id {
        return state
            .fetch(&app, &api, &selected, false)
            .await
            .map(|_| ())
            .map_err(error);
    }
    result.map(|_| ()).map_err(error)
}
#[tauri::command]
pub async fn save(
    app: AppHandle,
    state: State<'_, Arc<Hub>>,
    account: State<'_, Account>,
    project_id: String,
    settings: Settings,
    module_revision: Option<String>,
) -> Reply<()> {
    settings.validate().map_err(error)?;
    let view = ProjectView::capture(&state.library.lock(), &project_id).map_err(error)?;
    let previous = &view.settings;
    let boot = if settings.graphics.modules != previous.graphics.modules {
        let expected = module_revision
            .filter(|s| gwp::is_hash(s))
            .ok_or("Состав модулей изменился. Откройте настройки ещё раз.")?;
        if state.work.lock().active() || adapter::game_running().map_err(error)? {
            return Err("Дождитесь завершения игры и обновления.".into());
        }
        if settings.server != previous.server {
            return Err("Сначала выберите сервер.".into());
        }
        let api = account.api.read().await.clone();
        let (boot, mut m, release) = catalog(&state, &api, &view).await?;
        let hub = state.inner().clone();
        let prefs = settings.graphics.modules.clone();
        let original = previous.graphics.modules.clone();
        let (verified, game) = tauri::async_runtime::spawn_blocking(move || -> Result<_> {
            let game = hub.game(&project_id)?;
            for id in original.keys().chain(prefs.keys()) {
                ensure!(
                    original.get(id) == prefs.get(id)
                        || m.packages.iter().any(|p| &p.id == id && !p.required()),
                    "Состав модулей изменился. Откройте настройки ещё раз."
                );
            }
            m.select_modules(&prefs, Some(&game.build))?;
            api.trust.package_keys(&m)?;
            graphics::select(&m, &boot, &game)?;
            Ok((boot, game))
        })
        .await
        .map_err(error)?
        .map_err(error)?;
        if view
            .module_revision(&verified, &game, &release)
            .map_err(error)?
            != expected
        {
            return Err("Состав модулей изменился. Откройте настройки ещё раз.".into());
        }
        Some(verified)
    } else {
        None
    };
    state.prefs(&view, settings, boot.as_ref()).map_err(error)?;
    state.publish(&app);
    Ok(())
}
#[tauri::command]
pub async fn choose_steam(
    app: AppHandle,
    state: State<'_, Arc<Hub>>,
    project_id: String,
    reset: bool,
) -> Reply<bool> {
    let view = {
        let l = state.library.lock();
        l.context(&project_id).map_err(error)?;
        ProjectView::capture(&l, &project_id).map_err(error)?
    };
    let selection = if reset {
        None
    } else {
        let Some(steam) = desktop::pick(app, "Папка Steam со steam.exe").await? else {
            return Ok(false);
        };
        adapter::check_steam(&steam).map_err(error)?;
        Some(steam)
    };
    let mut library = state.library.lock();
    view.check(&library).map_err(error)?;
    let active = state.work.lock();
    if active.active()
        || state.running.lock().is_some()
        || *state.recovery.lock() != Recovery::Idle
        || adapter::game_running().map_err(error)?
    {
        return Err("Дождитесь завершения игры и восстановления файлов.".into());
    }
    let path = state.root.join("steam.json");
    if let Some(steam) = selection {
        atomic(&path, &serde_json::to_vec(&steam).map_err(error)?).map_err(error)?;
    } else if path.try_exists().map_err(error)? {
        std::fs::remove_file(path).map_err(error)?;
    }
    library.steam_revision += 1;
    Ok(true)
}
#[tauri::command]
pub async fn diagnostics(
    state: State<'_, Arc<Hub>>,
    account: State<'_, Account>,
    project_id: String,
    extended: bool,
) -> Reply<Value> {
    let view = ProjectView::capture(&state.library.lock(), &project_id).map_err(error)?;
    let s = state.inner().clone();
    let api = account.api.read().await.clone();
    if api.account_key() != view.account {
        return Err("Учётная запись изменилась.".into());
    }
    if extended && !api.me().await.map_err(error)?.staff {
        return Err("Недостаточно прав.".into());
    }
    let trust = api.trust;
    let result = tauri::async_runtime::spawn_blocking(move || {
        let game = s.game(&project_id);
        let version = projects::version(&s.root,&project_id);
        let issue = if version.is_err() {Some("Проверьте файлы проекта.")}
            else if game.is_err() {Some("Проверьте установку Garry’s Mod в Steam.")} else {None};
        if !extended {
            let code=if version.is_err(){Some(Reason::Install)}else if game.is_err(){Some(Reason::Steam)}else{None};
            let release=version.ok().flatten().map(|(n,c)|format!("{c}:{n}"));
            return json!({"game":game.is_ok(),"installed":release.is_some(),"release":release,"code":code,
                "resumable":projects::resumable(&s.root,&project_id).unwrap_or_default(),
                "problem":issue,"updater":!trust.updater_key.is_empty()});
        }
        let gpu = graphics::probe();
        let bytes = std::fs::read_dir(s.root.join("objects"))
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| e.path().symlink_metadata().ok())
                .filter(|e| e.is_file() && !gwp::link(e))
                .map(|e| e.len())
                .sum::<u64>();
        let times=library::joins(&s.root,&project_id);
        let timers:Vec<_>=s.timers.lock().iter().filter(|(id,_,_)|id==&project_id)
            .map(|(_,label,t)|(label.clone(),*t)).collect();
        json!({"game":game.as_ref().ok().map(|g|json!({"build":g.build,"branch":g.branch})),
            "installed":version.ok().flatten(),"problem":issue,"cache":bytes,
            "release_keys":trust.manifest_keys.len(),"package_keys":trust.package_keys.len(),
            "updater":!trust.updater_key.is_empty(),"vulkan":gpu.as_ref().ok(),
            "gpu_error":gpu.err().map(error),"game_running":adapter::game_running().ok(),
            "free":fs2::available_space(&s.root).ok(),"timings":timers,
            "joins":{"normal":times.normal,"menu":times.menu,"map":times.map,"preparation":times.preparation}})
    })
    .await
    .map_err(error)?;
    if extended {
        view.check(&state.library.lock()).map_err(error)?;
    }
    Ok(result)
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
                    let id=hub.active_project();
                    hub.save_timing(&id,"Подключение и допуск",started);
                    if hub.library.lock().prefs(&id).minimize
                        &&let Some(w)=app.get_webview_window("main"){let _=w.minimize();}
                }
                previous=state;
            }
        }
        hub.publish(&app);
    }
}

async fn catalog(
    h: &Hub,
    api: &Api,
    view: &ProjectView,
) -> Reply<(Bootstrap, gwp::Manifest, String)> {
    if !api.steam_login() || api.account_key() != view.account {
        return Err("Для Garry’s Mod войдите через Steam.".into());
    }
    let id = &view.card.project_id;
    let boot = view.feed(&h.library.lock()).map_err(error)?;
    let server = view.settings.select(&boot).ok_or("Выберите сервер.")?;
    let (m, release) = if id != LEGACY_PROJECT {
        let build = api.project_release(id, server).await.map_err(error)?;
        (build.manifest().clone(), build.id().to_owned())
    } else {
        let (env, m) = api
            .manifest(&server.channel)
            .await
            .map_err(error)?
            .ok_or("Нет доступных модулей.")?;
        if m.generation < server.generation {
            return Err("Обновите список серверов.".into());
        }
        (m, env.signature)
    };
    view.check_modules(&h.library.lock(), &boot)
        .map_err(error)?;
    Ok((boot, m, release))
}
#[tauri::command]
pub async fn modules(
    state: State<'_, Arc<Hub>>,
    account: State<'_, Account>,
    project_id: String,
) -> Reply<Value> {
    let view = ProjectView::capture(&state.library.lock(), &project_id).map_err(error)?;
    let api = account.api.read().await.clone();
    let (boot, m, release) = catalog(&state, &api, &view).await?;
    let hub = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || -> Reply<Value> {
        let game = hub.game(&project_id).map_err(error)?;
        let revision = view
            .module_revision(&boot, &game, &release)
            .map_err(error)?;
        let status = install::project_module_status(&hub.root, &project_id, &m).map_err(error)?;
        let hardware = graphics::hardware_support(&m);
        let settings = &view.settings.graphics;
        let rows = Value::Array(
            m.packages
                .iter()
                .map(|p| {
                    let meta = p.module.as_ref();
                    let enabled = p.required()
                        || settings
                            .modules
                            .get(&p.id)
                            .copied()
                            .unwrap_or_else(|| meta.is_some_and(|v| v.enabled_by_default));
                    let problem = graphics::compatibility(p, &boot, &game, hardware)
                        .err()
                        .map(error);
                    json!({"id":p.id,"name":p.title,"description":meta.map(|x|&x.description),
                "icon":meta.map(|x|&x.icon),"required":p.required(),"enabled":enabled,
                "compatible":problem.is_none(),"reason":problem,
                "size":p.parts.iter().map(|v|v.asset.size).sum::<u64>(),"status":status.get(&p.id),
                "dependencies":p.dependencies,"conflicts":meta.map(|x|&x.conflicts)})
                })
                .collect(),
        );
        view.check_modules(&hub.library.lock(), &boot)
            .map_err(error)?;
        Ok(json!({"revision":revision, "rows":rows}))
    })
    .await
    .map_err(error)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_module_decision_cannot_cross_accounts() -> Result<()> {
        let root = std::env::temp_dir().join(gw_platform::identity::random_id());
        std::fs::create_dir(&root)?;
        let (hub, _view, _status) = Hub::create(root.clone(), "before".into())?;
        hub.library
            .lock()
            .feeds
            .insert(LEGACY_PROJECT.into(), example_feed());
        let view = ProjectView::capture(&hub.library.lock(), LEGACY_PROJECT)?;
        let boot = view.feed(&hub.library.lock())?;
        let mut next = view.settings.clone();
        next.graphics.modules.insert("music".into(), false);
        // The module list was authorized for the previous Steam login.
        // Both logins have the same default selection and preferences.
        *hub.library.lock() = Library::new(&root, "after".into());
        hub.library
            .lock()
            .feeds
            .insert(LEGACY_PROJECT.into(), example_feed());
        assert!(view.check_modules(&hub.library.lock(), &boot).is_err());
        let result = hub.prefs(&view, next, Some(&boot));
        let saved = root.join("settings.json").exists();
        std::fs::remove_dir_all(root)?;
        assert!(
            result.is_err() && !saved,
            "stale module selection was persisted"
        );
        Ok(())
    }

    #[test]
    fn module_form_matches_the_release_shown_before_save() -> Result<()> {
        let home = std::env::temp_dir().join(gw_platform::identity::random_id());
        let mut library = Library::new(&home, "alice".into());
        let boot = example_feed().boot.unwrap();
        let game = steam::Game {
            steam: home.join("steam.exe"),
            directory: home.join("game"),
            build: "12345678".into(),
            branch: "public".into(),
            display: Default::default(),
        };
        let form = |l: &Library, b: &Bootstrap, g: &steam::Game, release: &str| {
            ProjectView::capture(l, LEGACY_PROJECT)?.module_revision(b, g, release)
        };
        let initial = form(&library, &boot, &game, "release-1")?;
        assert!(gwp::is_hash(&initial));
        let mut refresh = boot.clone();
        refresh.servers[0].players = Some(42);
        assert_eq!(form(&library, &refresh, &game, "release-1")?, initial);
        assert_ne!(form(&library, &boot, &game, "release-2")?, initial);
        refresh.disabled = None;
        assert_ne!(form(&library, &refresh, &game, "release-1")?, initial);
        let mut updated = game.clone();
        updated.build = "98765432".into();
        assert_ne!(form(&library, &boot, &updated, "release-1")?, initial);
        updated = game.clone();
        updated.directory = home.join("another-game");
        assert_ne!(form(&library, &boot, &updated, "release-1")?, initial);
        let open = ProjectView::capture(&library, LEGACY_PROJECT)?;
        library.steam_revision += 1;
        assert!(open.check(&library).is_err());
        assert_ne!(form(&library, &boot, &game, "release-1")?, initial);
        let refreshed = form(&library, &boot, &game, "release-1")?;
        library.account = "bob".into();
        assert_ne!(form(&library, &boot, &game, "release-1")?, refreshed);
        Ok(())
    }

    #[test]
    fn module_settings_follow_the_verified_card_server_and_policy() -> Result<()> {
        let root = std::env::temp_dir().join(gw_platform::identity::random_id());
        std::fs::create_dir(&root)?;
        let (hub, _view, _status) = Hub::create(root.clone(), "player".into())?;
        let mut directory = ProjectDirectory::legacy();
        let mut card = directory.projects[0].clone();
        card.project_id = "amber".into();
        card.capabilities = vec!["assignment".into()];
        directory.projects.push(card);
        let view = {
            let mut l = hub.library.lock();
            l.replace(&root, directory.clone());
            l.select(&root, "amber")?;
            l.feeds.insert("amber".into(), example_feed());
            ProjectView::capture(&l, "amber")?
        };
        let boot = view.feed(&hub.library.lock())?;
        let mut next = view.settings.clone();
        next.graphics.modules.insert("music".into(), false);
        let path = root.join("projects/amber/settings.json");
        let stale = || {
            assert!(view.check_modules(&hub.library.lock(), &boot).is_err());
            assert!(hub.prefs(&view, next.clone(), Some(&boot)).is_err());
            assert!(!path.exists());
        };
        hub.library.lock().select(&root, LEGACY_PROJECT)?;
        stale();
        hub.library.lock().select(&root, "amber")?;
        let mut edited = directory.clone();
        edited.projects[1].revision += 1;
        hub.library.lock().replace(&root, edited);
        hub.library
            .lock()
            .feeds
            .insert("amber".into(), example_feed());
        stale();
        hub.library.lock().replace(&root, directory);
        for change in 0..8 {
            let mut feed = example_feed();
            let b = feed.boot.as_mut().unwrap();
            match change {
                0 => b.servers[0].generation += 1,
                1 => b.servers[0].channel = "testing".into(),
                2 => b.servers[0].id = "b".into(),
                3 => b.servers[0].address = "127.0.0.1:27016".into(),
                4 => b.gmod_builds = None,
                5 => b.disabled = Some(vec!["music".into()]),
                6 => b.servers.clear(),
                _ => feed.error = Some("unavailable".into()),
            }
            hub.library.lock().feeds.insert("amber".into(), feed);
            stale();
        }
        let mut fresh = example_feed();
        fresh.boot.as_mut().unwrap().servers[0].players = Some(7);
        hub.library.lock().feeds.insert("amber".into(), fresh);
        view.check_modules(&hub.library.lock(), &boot)?;
        assert!(hub.prefs(&view, next.clone(), None).is_err());
        hub.prefs(&view, next.clone(), Some(&boot))?;
        assert!(path.exists());
        assert!(hub.prefs(&view, view.settings.clone(), None).is_err());
        assert!(hub.library.lock().prefs("amber") == next);
        assert!(!root.join("settings.json").exists());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn snapshot_tracks_the_job_while_navigation_changes() -> Result<()> {
        let root = std::env::temp_dir().join(gw_platform::identity::random_id());
        std::fs::create_dir(&root)?;
        let (hub, _view, _status) = Hub::create(root.clone(), "player".into())?;
        let mut directory = ProjectDirectory::legacy();
        let mut card = directory.projects[0].clone();
        card.project_id = "amber".into();
        card.capabilities = vec!["assignment".into()];
        directory.projects.push(card);
        hub.library.lock().replace(&root, directory);
        let job = hub
            .work
            .lock()
            .begin(LEGACY_PROJECT, crate::actions::Operation::Play)?;
        hub.work
            .lock()
            .report(&job, gw_platform::download::progress("download", 4, 10));
        let current = snapshot(&hub);
        assert_eq!(current["progress"]["operation_id"], job.id());
        assert_eq!(current["progress"]["done"], 4);
        hub.library.lock().select(&root, "amber")?;
        let other = snapshot(&hub);
        assert!(other["progress"].is_null() && other["busy"] == false && other["blocked"] == true);
        assert_eq!(other["operation"]["project_id"], LEGACY_PROJECT);
        assert_eq!(other["operation"]["progress"]["sequence"], 1);
        hub.work.lock().connecting(&job);
        hub.view
            .send_modify(|v| v.state = Activity::Playing { started: 123 });
        *hub.handoff.lock() = true;
        assert_eq!(hub.active_project(), LEGACY_PROJECT);
        assert!(hub.can_switch_account().is_err());
        assert_eq!(snapshot(&hub)["activity"], "launcher");
        assert_eq!(snapshot(&hub)["connect"], false);
        hub.library.lock().select(&root, LEGACY_PROJECT)?;
        assert_eq!(snapshot(&hub)["activity"]["playing"]["started"], 123);
        assert_eq!(snapshot(&hub)["connect"], true);
        hub.work.lock().finish(&job);
        assert!(hub.can_switch_account().is_ok());
        assert_eq!(snapshot(&hub)["blocked"], false);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    fn example_feed() -> Feed {
        let boot = Bootstrap {
            protocol: 1,
            maintenance: false,
            news: vec![],
            discord: Default::default(),
            gmod_builds: Some(vec!["12345678".into()]),
            disabled: Some(vec!["internal".into()]),
            updater: "https://grailwar.ru/api/v1/client/launcher".into(),
            servers: vec![
                serde_json::from_value(json!({
                    "id":"a","session_title":"Game","address":"127.0.0.1:27015",
                    "state":"LOBBY","players":4,"capacity":16,"age":1,"channel":"production",
                    "generation":3,"play":{"kind":"admin","event":0}
                }))
                .unwrap(),
            ],
        };
        Feed {
            boot: Some(boot),
            checked: Some(Instant::now()),
            ..Default::default()
        }
    }

    #[test]
    fn player_overview_only_exposes_ui_fields_and_expires_permissions() {
        let mut feed = example_feed();
        let view = player_config(feed.snapshot().unwrap());
        assert_eq!(view["updater"], true);
        assert_eq!(view["servers"][0]["release"], "production:3");
        assert_eq!(view["servers"][0]["play"]["kind"], "admin");
        let raw = view.to_string();
        for value in [
            "127.0.0.1",
            "https:",
            "application_id",
            "12345678",
            "internal",
            "protocol",
        ] {
            assert!(!raw.contains(value));
        }
        feed.error = Some("unavailable".into());
        assert!(player_config(feed.snapshot().unwrap())["servers"][0]["play"].is_null());
        feed.error = None;
        feed.checked = Some(Instant::now() - Duration::from_secs(60));
        let stale = player_config(feed.snapshot().unwrap());
        let server = &stale["servers"][0];
        assert!(server["play"].is_null() && server["players"].is_null());
        assert_eq!(server["state"], "OFFLINE");
    }
}
