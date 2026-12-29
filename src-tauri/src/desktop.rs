//! Launcher account, file dialog and trusted site navigation commands.
use gw_platform::api::{AccountAction, Api, Pairing, Pending, Profile, Provider};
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
    pending: Mutex<Option<Pending>>,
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
    app: AppHandle,
    account: State<'_, Account>,
    state: State<'_, std::sync::Arc<crate::model::Hub>>,
    provider: Provider,
    action: AccountAction,
) -> Reply<Pairing> {
    let mut pending = account.pending.lock().await;
    state.can_switch_account().map_err(error)?;
    let api = account.api.read().await.clone();
    let p = api.begin_account(provider, action).await.map_err(error)?;
    app.opener()
        .open_url(&p.data.url, None::<&str>)
        .map_err(error)?;
    let display = p.data.clone();
    *pending = Some(p);
    Ok(display)
}
#[tauri::command]
pub async fn cancel_login(account: State<'_, Account>, id: String) -> Reply<()> {
    let mut pending = account.pending.lock().await;
    if pending.as_ref().is_some_and(|p| p.data.id == id) {
        *pending = None;
    }
    Ok(())
}
#[tauri::command]
pub async fn exchange(
    app: AppHandle,
    state: State<'_, std::sync::Arc<crate::model::Hub>>,
    account: State<'_, Account>,
    id: String,
) -> Reply<Option<Profile>> {
    let mut pending = account.pending.lock().await;
    let p = pending
        .as_ref()
        .filter(|p| p.data.id == id && p.data.expires > gw_session::now())
        .ok_or("Срок подтверждения истёк.")?;
    let mut current = account.api.write().await;
    state.can_switch_account().map_err(error)?;
    let mut api = current.clone();
    let profile = api.exchange(p).await.map_err(error)?;
    if profile.is_some() {
        if current.account_key() != api.account_key() {
            state.account_changed(&app, api.account_key());
        }
        *current = api;
        *pending = None;
    }
    Ok(profile)
}
#[tauri::command]
pub async fn logout(
    app: AppHandle,
    state: State<'_, std::sync::Arc<crate::model::Hub>>,
    account: State<'_, Account>,
) -> Reply<()> {
    *account.pending.lock().await = None;
    let mut api = account.api.write().await;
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
