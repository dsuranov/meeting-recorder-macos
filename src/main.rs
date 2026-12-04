mod assistant;
mod controller;
mod engine;
mod library;
mod native;
mod notifications;
mod session;
mod transcript;
#[cfg(test)]
mod verification;

use controller::{Action, Control, View};
use engine::Result;
use library::{Record, Settings};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use tauri::{AppHandle, Manager, State, menu::MenuBuilder, tray::TrayIconBuilder};

struct ExitReady(AtomicBool);
fn allow_exit(app: &AppHandle) {
    app.state::<ExitReady>().0.store(true, Ordering::Release);
    app.exit(0);
}
fn show_main(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}
fn send(control: &Control, action: Action) -> Result<()> {
    control
        .sender
        .send(action)
        .map_err(|_| "Служба записи завершилась".into())
}
#[tauri::command]
fn snapshot(control: State<Control>) -> View {
    control.view.lock().unwrap().clone()
}
#[tauri::command]
fn operate(control: State<Control>, action: String) -> Result<()> {
    send(
        &control,
        match action.as_str() {
            "start" => Action::Start,
            "pause" => Action::Pause,
            "stop" => Action::Stop,
            _ => return Err("Неизвестная команда".into()),
        },
    )
}
#[tauri::command]
fn preferences(control: State<Control>, settings: Settings) -> Result<()> {
    send(&control, Action::Settings(settings))
}
#[tauri::command]
fn notification_settings() -> Result<()> {
    let status=std::process::Command::new("/usr/bin/open")
        .arg("x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=local.denis.meetingrecorder")
        .status().map_err(|e|e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err("Не удалось открыть настройки уведомлений macOS".into())
    }
}
#[tauri::command]
fn login_item(app: AppHandle, enabled: Option<bool>) -> Result<bool> {
    use tauri_plugin_autostart::ManagerExt;
    let manager = app.autolaunch();
    if let Some(enable) = enabled {
        if enable {
            manager.enable()
        } else {
            manager.disable()
        }
        .map_err(|e| e.to_string())?;
    }
    manager.is_enabled().map_err(|e| e.to_string())
}
fn records(control: &Control) -> Result<Vec<Record>> {
    let legacy = control
        .view
        .lock()
        .unwrap()
        .settings
        .desktop
        .then(|| library::home().join("Desktop"));
    library::scan(&library::root(), legacy.as_deref())
}
#[tauri::command]
async fn list_records(control: State<'_, Control>) -> Result<Vec<Record>> {
    records(&control)
}
fn record_path(control: &Control, path: &Path) -> Result<PathBuf> {
    records(control)?
        .into_iter()
        .map(|r| r.path)
        .find(|p| p == path)
        .ok_or_else(|| "Файл отсутствует в библиотеке".into())
}
#[tauri::command]
async fn open_record(
    app: AppHandle,
    control: State<'_, Control>,
    path: PathBuf,
    action: String,
) -> Result<String> {
    let file = record_path(&control, &path)?;
    match action.as_str() {
        "play" => {
            app.asset_protocol_scope()
                .allow_file(&file)
                .map_err(|e| e.to_string())?;
            Ok(file.to_string_lossy().into_owned())
        }
        "text" => std::fs::read_to_string(file.with_extension("txt")).map_err(|e| e.to_string()),
        "reveal" => {
            let status = std::process::Command::new("/usr/bin/open")
                .arg("-R")
                .arg(file)
                .status()
                .map_err(|e| e.to_string())?;
            if status.success() {
                Ok(String::new())
            } else {
                Err("Finder не открыл файл".into())
            }
        }
        _ => Err("Неизвестная команда".into()),
    }
}
#[tauri::command]
async fn transcribe_record(control: State<'_, Control>, path: PathBuf) -> Result<()> {
    let file = record_path(&control, &path)?;
    let model = library::model().ok_or("Поместите модель ggml-*.bin в ~/.local/share/whisper/")?;
    let shared = control.view.clone();
    {
        let mut v = shared.lock().unwrap();
        if !v.job.is_empty() {
            return Err("Другая расшифровка ещё выполняется".into());
        }
        v.job = file.to_string_lossy().into_owned();
        v.job_message.clear();
    }
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(|| transcript::transcribe(&file, &model))
            .unwrap_or_else(|_| Err("Модель завершилась с ошибкой".into()));
        let mut v = shared.lock().unwrap();
        v.job.clear();
        v.revision += 1;
        v.job_message = result
            .map(|_| "Расшифровка готова".into())
            .unwrap_or_else(|e| format!("Ошибка расшифровки. {e}"));
    });
    Ok(())
}
fn tray_image() -> tauri::image::Image<'static> {
    let mut pixels = vec![0; 32 * 32 * 4];
    for (i, h) in [9, 18, 28, 17, 10].into_iter().enumerate() {
        for x in 3 + i * 6..6 + i * 6 {
            for y in (32 - h) / 2..(32 + h) / 2 {
                pixels[(y * 32 + x) * 4 + 3] = 255;
            }
        }
    }
    tauri::image::Image::new_owned(pixels, 32, 32)
}
fn main() {
    if std::env::args().any(|a| a == "--devices") {
        println!(
            "{:#?}\nselected input: {:?}\ncall: {:?}",
            native::inventory(),
            native::microphone(),
            assistant::active_call()
        );
        return;
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    let _notification_delegate = notifications::install(sender.clone());
    tauri::Builder::default()
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--background"]),
        ))
        .manage(ExitReady(AtomicBool::new(false)))
        .setup(move |app| {
            let menu = MenuBuilder::new(app)
                .text("show", "Открыть Meeting Recorder")
                .separator()
                .text("start", "Начать запись")
                .text("pause", "Пауза / Продолжить")
                .text("stop", "Сохранить запись")
                .separator()
                .text("quit", "Завершить Meeting Recorder")
                .build()?;
            TrayIconBuilder::with_id("recorder")
                .menu(&menu)
                .icon_templated(tray_image())
                .tooltip("Meeting Recorder")
                .on_menu_event(|app, event| {
                    let action = match event.id().as_ref() {
                        "show" => {
                            show_main(app);
                            return;
                        }
                        "start" => Action::Start,
                        "pause" => Action::Pause,
                        "stop" => Action::Stop,
                        "quit" => Action::Quit,
                        _ => return,
                    };
                    let _ = send(&app.state::<Control>(), action);
                })
                .build(app)?;
            if std::env::args().any(|a| a == "--background")
                && let Some(w) = app.get_webview_window("main")
            {
                w.hide()?;
            }
            app.manage(controller::launch(app.handle().clone(), sender, receiver));
            Ok(())
        })
        .on_window_event(|w, e| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = e {
                api.prevent_close();
                let _ = w.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            snapshot,
            login_item,
            notification_settings,
            operate,
            preferences,
            list_records,
            open_record,
            transcribe_record
        ])
        .build(tauri::generate_context!())
        .expect("Meeting Recorder")
        .run(|app, event| match event {
            tauri::RunEvent::ExitRequested { api, .. }
                if !app.state::<ExitReady>().0.load(Ordering::Acquire) =>
            {
                api.prevent_exit();
                let _ = send(&app.state::<Control>(), Action::Quit);
            }
            tauri::RunEvent::Exit => app.state::<Control>().shutdown(),
            tauri::RunEvent::Reopen { .. } => show_main(app),
            _ => {}
        });
}
