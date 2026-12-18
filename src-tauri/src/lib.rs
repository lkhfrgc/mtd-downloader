mod capture;
mod clipboard;
mod commands;
mod credentials;
mod manager;
mod models;
mod platform;
mod scheduling;
mod store;

use std::sync::Arc;

use manager::Manager as AppManager;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager as _, WindowEvent};

fn show_main(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn request_quit(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let manager = app.state::<Arc<AppManager>>().inner().clone();
        if !manager.is_shutting_down() {
            manager.shutdown_gracefully().await;
        }
        app.exit(0);
    });
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "打开 MTD", true, None::<&str>)?;
    let pause = MenuItem::with_id(app, "pause_all", "暂停全部", true, None::<&str>)?;
    let resume = MenuItem::with_id(app, "resume_all", "继续全部", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出 MTD", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &pause, &resume, &quit])?;
    let icon = app
        .default_window_icon()
        .cloned()
        .ok_or_else(|| tauri::Error::AssetNotFound("default window icon".into()))?;
    TrayIconBuilder::with_id("mtd-tray")
        .icon(icon)
        .tooltip("MTD 多线程下载器")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show" => show_main(app),
            "pause_all" => {
                if let Err(error) = app.state::<Arc<AppManager>>().pause_all() {
                    eprintln!("mtd: pause all from tray failed: {error}");
                }
            }
            "resume_all" => {
                if let Err(error) = app.state::<Arc<AppManager>>().resume_all() {
                    eprintln!("mtd: resume all from tray failed: {error}");
                }
            }
            "quit" => request_quit(app.clone()),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main(app);
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            let manager = AppManager::bootstrap(app.handle().clone())
                .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
            let scheduler = manager.clone();
            app.manage(manager);
            scheduler.start_scheduler();
            clipboard::start(app.handle().clone(), scheduler.clone());
            capture::start(scheduler.clone());
            build_tray(app.handle())?;
            // Windows 11 Mica gives the window a native material. On Windows 10
            // (or if DWM rejects the request) the web layer has an opaque
            // fallback background, so the app remains fully usable.
            #[cfg(target_os = "windows")]
            if let Some(window) = app.get_webview_window("main") {
                if let Err(error) = window_vibrancy::apply_mica(&window, None) {
                    eprintln!("mtd: Mica is unavailable, using the opaque surface: {error}");
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle().clone();
                let manager = app.state::<Arc<AppManager>>().inner().clone();
                if manager.is_shutting_down() {
                    return;
                }
                let settings = manager.current_settings();
                if settings.close_to_tray {
                    api.prevent_close();
                    let _ = window.hide();
                } else {
                    api.prevent_close();
                    request_quit(app);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::list_tasks,
            commands::get_settings,
            commands::update_settings,
            commands::add_tasks,
            commands::pause_task,
            commands::resume_task,
            commands::remove_task,
            commands::pause_all,
            commands::resume_all,
            commands::open_task,
            commands::reveal_task,
            commands::open_directory,
            commands::clear_completed,
            commands::probe_url,
            commands::list_queues,
            commands::save_queue,
            commands::move_queue,
            commands::delete_queue,
            commands::pause_queue,
            commands::resume_queue,
            commands::move_task,
            commands::list_categories,
            commands::save_category,
            commands::delete_category,
        ])
        .run(tauri::generate_context!())
        .expect("failed to run MTD desktop application");
}
