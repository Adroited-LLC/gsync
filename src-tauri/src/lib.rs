mod rclone;

use rclone::{AuthManager, MountManager, Settings};
use serde_json::json;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{Manager, State};
use tauri_plugin_opener::OpenerExt;

#[tauri::command]
fn list_remotes() -> Result<Vec<String>, String> {
    rclone::list_remotes()
}

#[tauri::command]
fn get_settings() -> Settings {
    rclone::load_settings()
}

#[tauri::command]
fn save_settings(settings: Settings, state: State<MountManager>) -> Result<(), String> {
    rclone::save_settings(&settings)?;
    // Re-run the offline pinner promptly if the folder selection changed.
    state.nudge_pinner();
    Ok(())
}

#[tauri::command]
fn list_dirs(path: String) -> Result<Vec<rclone::DirEntry>, String> {
    let settings = rclone::load_settings();
    if settings.remote.is_empty() {
        return Err("No remote selected".into());
    }
    rclone::list_dirs(&settings.remote, &path)
}

#[tauri::command]
fn get_pin_status(state: State<MountManager>) -> rclone::PinStatus {
    state.pin_status()
}

#[tauri::command]
fn start_add_account(name: String, auth: State<AuthManager>) -> Result<(), String> {
    auth.start(&name)
}

#[tauri::command]
fn get_auth_status(auth: State<AuthManager>) -> rclone::AuthStatus {
    auth.status()
}

#[tauri::command]
fn cancel_add_account(auth: State<AuthManager>) {
    auth.cancel()
}

#[tauri::command]
fn delete_account(remote: String, state: State<MountManager>) -> Result<(), String> {
    let mut settings = rclone::load_settings();
    // If the account being removed is the one in use, disconnect it first.
    if settings.remote == remote {
        if state.is_mounted() {
            state.unmount()?;
        }
        settings.remote = String::new();
        settings.offline_paths.clear();
        rclone::save_settings(&settings)?;
    }
    rclone::delete_remote(&remote)
}

#[tauri::command]
fn open_url(app: tauri::AppHandle, url: String) -> Result<(), String> {
    app.opener()
        .open_url(url, None::<String>)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn check_rclone() -> Result<String, String> {
    let out = std::process::Command::new("rclone")
        .arg("--version")
        .output()
        .map_err(|_| "rclone is not installed".to_string())?;
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("rclone")
        .to_string())
}

#[tauri::command]
fn mount(state: State<MountManager>) -> Result<(), String> {
    let settings = rclone::load_settings();
    state.mount(&settings)
}

#[tauri::command]
fn unmount(state: State<MountManager>) -> Result<(), String> {
    state.unmount()
}

#[tauri::command]
fn get_status(state: State<MountManager>) -> serde_json::Value {
    json!({
        "mounted": state.is_mounted(),
        "mountPoint": state.mount_point(),
    })
}

#[tauri::command]
fn get_stats(state: State<MountManager>) -> Result<serde_json::Value, String> {
    state.rc("core/stats", json!({}))
}

#[tauri::command]
fn get_about() -> Result<serde_json::Value, String> {
    let settings = rclone::load_settings();
    if settings.remote.is_empty() {
        return Err("No remote selected".into());
    }
    rclone::about(&settings.remote)
}

#[tauri::command]
fn open_folder(app: tauri::AppHandle, state: State<MountManager>) -> Result<(), String> {
    let path = state
        .mount_point()
        .unwrap_or_else(|| rclone::load_settings().mount_point);
    app.opener()
        .open_path(path, None::<String>)
        .map_err(|e| e.to_string())
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(MountManager::new())
        .manage(AuthManager::new())
        .invoke_handler(tauri::generate_handler![
            list_remotes,
            get_settings,
            save_settings,
            list_dirs,
            get_pin_status,
            start_add_account,
            get_auth_status,
            cancel_add_account,
            delete_account,
            open_url,
            check_rclone,
            mount,
            unmount,
            get_status,
            get_stats,
            get_about,
            open_folder,
        ])
        .setup(|app| {
            let open_item = MenuItem::with_id(app, "open_folder", "Open synced folder", true, None::<&str>)?;
            let dash_item = MenuItem::with_id(app, "dashboard", "Open GSync", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open_item, &dash_item, &quit_item])?;

            TrayIconBuilder::with_id("main")
                .icon(app.default_window_icon().unwrap().clone())
                .menu(&menu)
                .show_menu_on_left_click(true)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open_folder" => {
                        let state: State<MountManager> = app.state();
                        let path = state
                            .mount_point()
                            .unwrap_or_else(|| rclone::load_settings().mount_point);
                        let _ = app.opener().open_path(path, None::<String>);
                    }
                    "dashboard" => show_main_window(app),
                    "quit" => {
                        let state: State<MountManager> = app.state();
                        let _ = state.unmount();
                        app.exit(0);
                    }
                    _ => {}
                })
                .build(app)?;

            // Autostart entries launch with --hidden: start in the tray only.
            if std::env::args().any(|a| a == "--hidden") {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.hide();
                }
            }

            // Mirror Drive for Desktop: connect automatically on launch.
            let settings = rclone::load_settings();
            if settings.auto_mount && !settings.remote.is_empty() {
                let state: State<MountManager> = app.state();
                let _ = state.mount(&settings);
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                // Close hides to tray; Quit lives in the tray menu.
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
