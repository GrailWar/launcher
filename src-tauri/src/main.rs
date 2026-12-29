#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod actions;
mod desktop;
mod library;
mod model;
mod updater;
mod work;

use desktop::Account;
use model::Hub;
use std::sync::Arc;
use tauri::Manager;

fn main() {
    use gw_platform::uninstall;
    uninstall::run_if_requested();
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            desktop::focus(app)
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            let root = gw_session::data_dir()?;
            app.manage(uninstall::app_guard(&root)?);
            let account = Account::new(&root, "launcher")?;
            let (hub, view, status) = Hub::create(root, account.api.try_read()?.account_key())?;
            if gw_platform::adapter::needs_recovery(&hub.root) {
                *hub.recovery.lock() = model::Recovery::Restoring;
                actions::watch_game(
                    app.handle().clone(),
                    hub.clone(),
                    gw_session::Trust::load()?,
                );
            }
            app.manage(account);
            app.manage(hub.clone());
            tauri::async_runtime::spawn(gw_presence::run(view, status));
            tauri::async_runtime::spawn(model::state_events(app.handle().clone(), hub.clone()));
            tauri::async_runtime::spawn(hub.poll(app.handle().clone()));
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let Some(hub) = window.try_state::<Arc<Hub>>() else {
                    return;
                };
                if hub.work.lock().active()
                    || hub.watching.load(std::sync::atomic::Ordering::Acquire)
                {
                    // A running app is the single Discord and admission owner.
                    api.prevent_close();
                    let _ = window.minimize();
                    return;
                }
                api.prevent_close();
                hub.view.send_modify(|v| v.enabled = false);
                let mut status = hub.status.clone();
                let app = window.app_handle().clone();
                tauri::async_runtime::spawn(async move {
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_millis(450),
                        status.wait_for(|s| *s == gw_presence::Status::Disabled),
                    )
                    .await;
                    app.exit(0);
                });
            }
        })
        .invoke_handler(tauri::generate_handler![
            desktop::profile,
            desktop::login_providers,
            desktop::login,
            desktop::open_login,
            desktop::cancel_login,
            desktop::exchange,
            desktop::finish_login,
            desktop::logout,
            desktop::page,
            model::overview,
            model::select_project,
            model::project_cover,
            model::refresh,
            model::save,
            model::modules,
            model::choose_steam,
            model::diagnostics,
            model::report,
            actions::perform,
            actions::enter_map,
            actions::cancel
        ])
        .run(tauri::generate_context!())
        .expect("Не удалось запустить GrailWar Launcher");
}
