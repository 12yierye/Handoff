mod client;
mod conflict;
mod paths;
mod server;
mod service;
mod state;
mod update;
mod util;
mod watcher;

use serde_json::{json, Value};
use service::Service;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, RunEvent, State, WindowEvent};
use tauri_plugin_dialog::DialogExt;

struct AppFlags {
    quitting: AtomicBool,
}

fn data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("HANDOFF_DATA_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        return PathBuf::from(appdata).join("Handoff");
    }
    PathBuf::from("data")
}

pub const REPO: &str = "12yierye/Handoff";

#[tauri::command]
fn get_state(service: State<'_, Arc<Service>>) -> Value {
    service.get_state()
}

#[tauri::command]
fn get_logs(service: State<'_, Arc<Service>>, since: Option<u64>) -> Vec<Value> {
    service.logs_since(since.unwrap_or(0))
}

#[tauri::command]
fn app_info(service: State<'_, Arc<Service>>) -> Value {
    json!({
        "version": service.version,
        "dataDir": service.state.data_dir().to_string_lossy(),
        "platform": std::env::consts::OS,
        "port": service.port()
    })
}

#[tauri::command]
async fn pick_folder(app: AppHandle, options: Option<Value>) -> Option<String> {
    let title = options
        .as_ref()
        .and_then(|o| o.get("title"))
        .and_then(|v| v.as_str())
        .unwrap_or("选择文件夹")
        .to_string();
    app.dialog()
        .file()
        .set_title(title)
        .blocking_pick_folder()
        .and_then(|p| p.into_path().ok())
        .map(|p| p.to_string_lossy().to_string())
}

#[tauri::command]
fn create_share(service: State<'_, Arc<Service>>, payload: Value) -> Result<Value, String> {
    service.create_share(&payload)
}

#[tauri::command]
fn update_share(service: State<'_, Arc<Service>>, share_id: String, payload: Value) -> Result<Value, String> {
    service.update_share(&share_id, &payload)
}

#[tauri::command]
fn delete_share(service: State<'_, Arc<Service>>, share_id: String) -> Result<(), String> {
    service.delete_share(&share_id)
}

#[tauri::command]
fn rotate_share(service: State<'_, Arc<Service>>, share_id: String) -> Result<Value, String> {
    service.rotate_share(&share_id)
}

#[tauri::command]
fn open_share(service: State<'_, Arc<Service>>, share_id: String) -> Result<bool, String> {
    let share = service.state.get_share(&share_id).ok_or_else(|| "共享不存在".to_string())?;
    let path = share.get("path").and_then(|v| v.as_str()).unwrap_or("");
    std::process::Command::new("explorer")
        .arg(path)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(true)
}

#[tauri::command]
async fn create_link(service: State<'_, Arc<Service>>, payload: Value) -> Result<Value, String> {
    let svc = service.inner().clone();
    svc.create_link(&payload).await
}

#[tauri::command]
fn update_link(service: State<'_, Arc<Service>>, link_id: String, payload: Value) -> Result<Value, String> {
    let svc = service.inner().clone();
    svc.update_link(&link_id, &payload)
}

#[tauri::command]
fn toggle_link(service: State<'_, Arc<Service>>, link_id: String, enabled: bool) -> Result<Value, String> {
    let svc = service.inner().clone();
    svc.toggle_link(&link_id, enabled)
}

#[tauri::command]
fn delete_link(service: State<'_, Arc<Service>>, link_id: String) -> Result<(), String> {
    service.delete_link(&link_id)
}

#[tauri::command]
fn sync_link(service: State<'_, Arc<Service>>, link_id: String) -> Result<bool, String> {
    let svc = service.inner().clone();
    svc.sync_link(&link_id)?;
    Ok(true)
}

#[tauri::command]
async fn test_link(service: State<'_, Arc<Service>>, link_id: String) -> Result<Value, String> {
    service.test_link(&link_id).await
}

#[tauri::command]
async fn mkdir_remote(service: State<'_, Arc<Service>>, link_id: String, rel: String) -> Result<String, String> {
    service.mkdir_remote(&link_id, &rel).await
}

#[tauri::command]
fn update_settings(app: AppHandle, service: State<'_, Arc<Service>>, payload: Value) -> Result<Value, String> {
    let svc = service.inner().clone();
    let view = svc.update_settings(&payload)?;
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.set_background_color(Some(tauri::window::Color(6, 10, 18, 255)));
    }
    Ok(view)
}

#[tauri::command]
fn open_data_dir(service: State<'_, Arc<Service>>) -> Result<bool, String> {
    std::process::Command::new("explorer")
        .arg(service.state.data_dir())
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(true)
}

#[tauri::command]
fn copy_text(text: String) -> Result<bool, String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    clipboard.set_text(text).map_err(|e| e.to_string())?;
    Ok(true)
}

#[tauri::command]
async fn check_update(service: State<'_, Arc<Service>>) -> Result<Value, String> {
    let svc = service.inner().clone();
    update::check_update(&svc).await
}

#[tauri::command]
async fn download_update(
    service: State<'_, Arc<Service>>,
    asset_name: String,
    asset_url: String,
    sha_url: String,
) -> Result<Value, String> {
    let svc = service.inner().clone();
    update::download_update(&svc, &asset_name, &asset_url, &sha_url).await
}

fn show_main(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

pub fn run() {
    let service = Service::new(&data_dir(), env!("CARGO_PKG_VERSION"), REPO);
    {
        let svc = service.clone();
        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = std::fs::write(svc.state.data_dir().join("start-error.log"), format!("runtime: {}", e));
                    return;
                }
            };
            rt.block_on(async move {
                svc.start().await;
                std::future::pending::<()>().await;
            });
        });
    }
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(service.clone())
        .manage(AppFlags { quitting: AtomicBool::new(false) })
        .invoke_handler(tauri::generate_handler![
            get_state,
            get_logs,
            app_info,
            pick_folder,
            create_share,
            update_share,
            delete_share,
            rotate_share,
            open_share,
            create_link,
            update_link,
            toggle_link,
            delete_link,
            sync_link,
            test_link,
            mkdir_remote,
            update_settings,
            open_data_dir,
            copy_text,
            check_update,
            download_update
        ])
        .setup({
            let service = service.clone();
            move |app| {
                let open_item = MenuItem::with_id(app, "open", "打开 Handoff", true, None::<&str>)?;
                let quit_item = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
                let menu = Menu::with_items(app, &[&open_item, &quit_item])?;
                let mut tray_builder = TrayIconBuilder::with_id("main")
                    .tooltip("Handoff")
                    .menu(&menu)
                    .show_menu_on_left_click(false)
                    .on_menu_event(|app, event| match event.id().as_ref() {
                        "open" => show_main(app),
                        "quit" => {
                            if let Some(flags) = app.try_state::<AppFlags>() {
                                flags.quitting.store(true, Ordering::SeqCst);
                            }
                            app.exit(0);
                        }
                        _ => {}
                    })
                    .on_tray_icon_event(|tray, event| {
                        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                            show_main(tray.app_handle());
                        }
                    });
                if let Some(icon) = app.default_window_icon().cloned() {
                    tray_builder = tray_builder.icon(icon);
                }
                let _tray = tray_builder.build(app)?;
                Ok(())
            }
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle();
                let quitting = app.try_state::<AppFlags>().map(|f| f.quitting.load(Ordering::SeqCst)).unwrap_or(false);
                let close_to_tray = {
                    let svc = app.try_state::<Arc<Service>>();
                    svc.map(|s| {
                        s.state
                            .settings_view()
                            .get("closeAction")
                            .and_then(|v| v.as_str())
                            .unwrap_or("tray")
                            == "tray"
                    })
                    .unwrap_or(false)
                };
                if !quitting && close_to_tray {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("failed to build Handoff");
    app.run(|app, event| {
        if let RunEvent::ExitRequested { .. } = event {
            if let Some(svc) = app.try_state::<Arc<Service>>() {
                if app.try_state::<AppFlags>().map(|f| f.quitting.load(Ordering::SeqCst)).unwrap_or(true) {
                    svc.stop();
                }
            }
        }
    });
}
