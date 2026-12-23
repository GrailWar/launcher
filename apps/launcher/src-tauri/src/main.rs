#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod actions;
#[path = "../../../shared/updater.rs"]
mod updater;
#[path = "../../../shared/desktop.rs"]
mod desktop;
mod model;

use desktop::Account;
use model::Hub;
use std::sync::Arc;
use tauri::Manager;

fn main() {
    use gw_platform::uninstall::{self, Product};
    uninstall::run_if_requested(Product::Launcher);
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            desktop::focus(app)
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            let root = Product::Launcher.root()?;
            app.manage(uninstall::app_guard(&root)?);
            let account = Account::new(&root, "launcher")?;
            let (hub, view, status) = Hub::create(root)?;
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
                if hub.cancel.lock().is_some() {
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
            desktop::login,
            desktop::exchange,
            desktop::logout,
            desktop::page,
            model::overview,
            model::refresh,
            model::save,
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
