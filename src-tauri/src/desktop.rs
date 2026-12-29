//! Launcher account, file dialog and trusted site navigation commands.
use gw_platform::api::{AccountAction, Api, Pairing, Pending, Profile, Provider, VerifiedExchange};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;
use tokio::sync::{Mutex, RwLock};

pub type Reply<T> = Result<T, String>;
pub fn error(e: impl std::fmt::Display) -> String {
    e.to_string().chars().take(700).collect()
}
pub struct Account {
    pub api: RwLock<Api>,
    pending: Mutex<Option<Login>>,
}
struct Login {
    pair: Pending,
    step: LoginStep,
}
enum LoginStep {
    Requested,
    Open,
    Checking,
    Ready(Box<VerifiedExchange>),
}
impl Login {
    fn valid(&self, id: &str) -> bool {
        self.pair.data.id == id && self.pair.data.expires > gw_session::now()
    }

    fn discard(self) {
        if let LoginStep::Ready(confirmation) = self.step {
            tauri::async_runtime::spawn(confirmation.discard());
        }
    }
}
impl Account {
    pub fn new(root: &Path, scope: &str) -> anyhow::Result<Self> {
        Ok(Self {
            api: RwLock::new(Api::new(root, scope)?),
            pending: Mutex::new(None),
        })
    }
}
pub fn focus(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}
pub async fn pick(app: AppHandle, title: &'static str) -> Reply<Option<PathBuf>> {
    tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title(title)
            .blocking_pick_folder()
            .map(|p| p.into_path().map_err(error))
            .transpose()
    })
    .await
    .map_err(error)?
}
#[tauri::command]
pub async fn profile(account: State<'_, Account>) -> Reply<Option<Profile>> {
    let api = account.api.read().await.clone();
    if !api.logged_in() {
        return Ok(None);
    }
    let profile = api.me().await.map_err(error)?;
    if account.api.read().await.account_key() != api.account_key() {
        return Err("Учётная запись изменилась.".into());
    }
    Ok(Some(profile))
}
#[tauri::command]
pub async fn login_providers(account: State<'_, Account>) -> Reply<Vec<Provider>> {
    let api = account.api.read().await.clone();
    api.login_providers().await.map_err(error)
}
#[tauri::command]
pub async fn login(
    account: State<'_, Account>,
    state: State<'_, std::sync::Arc<crate::model::Hub>>,
    provider: Provider,
    action: AccountAction,
) -> Reply<Pairing> {
    let mut pending = account.pending.lock().await;
    state.can_switch_account().map_err(error)?;
    let api = account.api.read().await.clone();
    let p = api.begin_account(provider, action).await.map_err(error)?;
    let display = p.data.clone();
    if let Some(old) = pending.replace(Login {
        pair: p,
        step: LoginStep::Requested,
    }) {
        old.discard();
    }
    Ok(display)
}
// Pair creation may take seconds. Never open a browser until the webview
// confirms that the initiating dialog is still visible.
#[tauri::command]
pub async fn open_login(
    app: AppHandle,
    account: State<'_, Account>,
    state: State<'_, std::sync::Arc<crate::model::Hub>>,
    id: String,
) -> Reply<()> {
    let mut pending = account.pending.lock().await;
    let login = pending
        .as_mut()
        .filter(|p| p.valid(&id) && matches!(p.step, LoginStep::Requested))
        .ok_or("Срок подтверждения истёк.")?;
    state.can_switch_account().map_err(error)?;
    app.opener()
        .open_url(&login.pair.data.url, None::<&str>)
        .map_err(error)?;
    login.step = LoginStep::Open;
    Ok(())
}
#[tauri::command]
pub async fn cancel_login(account: State<'_, Account>, id: String) -> Reply<()> {
    let mut pending = account.pending.lock().await;
    if let Some(login) = pending.take_if(|p| p.pair.data.id == id) {
        login.discard();
    }
    Ok(())
}
#[tauri::command]
pub async fn exchange(
    state: State<'_, std::sync::Arc<crate::model::Hub>>,
    account: State<'_, Account>,
    id: String,
) -> Reply<bool> {
    let (api, pair) = {
        let mut pending = account.pending.lock().await;
        let login = pending
            .as_mut()
            .filter(|p| p.valid(&id) && matches!(p.step, LoginStep::Open))
            .ok_or("Срок подтверждения истёк.")?;
        let api = account.api.read().await.clone();
        state.can_switch_account().map_err(error)?;
        login.step = LoginStep::Checking;
        (api, login.pair.clone())
    };
    // Neither account lock is held during the exchange or profile request.
    let result = api.verify_exchange(&pair).await;
    let mut pending = account.pending.lock().await;
    let Some(login) = pending
        .as_mut()
        .filter(|p| p.valid(&id) && matches!(p.step, LoginStep::Checking))
    else {
        drop(pending);
        if let Ok(Some(confirmation)) = result {
            confirmation.discard().await;
        }
        return Err("Срок подтверждения истёк.".into());
    };
    login.step = LoginStep::Open;
    if let Some(confirmation) = result.map_err(error)? {
        login.step = LoginStep::Ready(Box::new(confirmation));
        return Ok(true);
    }
    Ok(false)
}
#[tauri::command]
pub async fn finish_login(
    app: AppHandle,
    state: State<'_, std::sync::Arc<crate::model::Hub>>,
    account: State<'_, Account>,
    id: String,
) -> Reply<Profile> {
    let mut pending = account.pending.lock().await;
    let mut current = account.api.write().await;
    state.can_switch_account().map_err(error)?;
    let login = pending
        .take_if(|p| p.valid(&id) && matches!(p.step, LoginStep::Ready(_)))
        .ok_or("Срок подтверждения истёк.")?;
    let LoginStep::Ready(mut confirmation) = login.step else {
        return Err("Подтверждение не получено.".into());
    };
    let before = current.account_key();
    let profile = confirmation.finish(&mut current, &id).map_err(|e| {
        tauri::async_runtime::spawn(confirmation.discard());
        error(e)
    })?;
    if before != current.account_key() {
        state.account_changed(&app, current.account_key());
    }
    Ok(profile)
}
#[tauri::command]
pub async fn logout(
    app: AppHandle,
    state: State<'_, std::sync::Arc<crate::model::Hub>>,
    account: State<'_, Account>,
) -> Reply<()> {
    let mut pending = account.pending.lock().await;
    if let Some(login) = pending.take() {
        login.discard();
    }
    let mut api = account.api.write().await;
    drop(pending);
    state.can_switch_account().map_err(error)?;
    let result = api.logout().await.map_err(error);
    if !api.logged_in() {
        state.account_changed(&app, api.account_key());
    }
    result
}
#[tauri::command]
pub async fn page(
    app: AppHandle,
    account: State<'_, Account>,
    kind: String,
    slug: Option<String>,
) -> Reply<()> {
    let mut url = account.api.read().await.trust.origin.clone();
    match kind.as_str() {
        "home" => (),
        "wiki" | "news" | "patchnotes" | "status" | "legal" | "rules" | "games" => {
            url.push('/');
            url.push_str(&kind);
        }
        _ => return Err("Нет такой страницы.".into()),
    }
    if let Some(s) = slug {
        if !matches!(kind.as_str(), "news" | "patchnotes")
            || s.is_empty()
            || s.len() > 255
            || !s
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
        {
            return Err("Неверная ссылка на публикацию.".into());
        }
        url.push('/');
        url.push_str(&s);
    }
    app.opener().open_url(url, None::<&str>).map_err(error)
}
