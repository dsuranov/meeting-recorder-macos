use crate::{
    assistant::{self, Assistant, Hint},
    library::Settings,
    session::Session,
};
use objc2::runtime::Bool;
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use serde::Serialize;
use std::{
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager};

#[derive(Clone, Default, Serialize)]
pub struct View {
    phase: &'static str,
    seconds: u64,
    end_seconds: u64,
    mic: String,
    levels: [f32; 2],
    notice: String,
    hint: String,
    call: String,
    pub settings: Settings,
    pub revision: u64,
    pub saved: Option<std::path::PathBuf>,
    pub model: Option<String>,
    pub job: String,
    pub job_message: String,
}
#[derive(Clone, Copy)]
pub enum Action {
    Start,
    StartCall,
    Granted(bool),
    Pause,
    Stop,
    Dismiss,
    Settings(Settings),
    Quit,
    Shutdown,
}
pub struct Control {
    pub sender: Sender<Action>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
    pub view: Arc<Mutex<View>>,
}

impl Control {
    pub fn shutdown(&self) {
        // AppKit Quit can deliver Exit without an earlier Tauri ExitRequested.
        // Drain the encoder before AppKit returns control to the OS.
        let _ = self.sender.send(Action::Shutdown);
        if let Some(worker) = self.worker.lock().unwrap().take() {
            let _ = worker.join();
        }
    }
}

pub fn launch(app: AppHandle) -> Control {
    let (sender, receiver) = mpsc::channel();
    let (settings, notice) = Settings::load()
        .map(|s| (s, String::new()))
        .unwrap_or_else(|e| (Settings::default(), format!("Ошибка чтения настроек — {e}")));
    let model = crate::library::model().map(|p| {
        p.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    });
    let view = Arc::new(Mutex::new(View {
        phase: "idle",
        settings,
        notice,
        model,
        ..View::default()
    }));
    let tx = sender.clone();
    let snapshot = view.clone();
    let worker = thread::spawn(move || {
        Worker {
            app,
            sender: tx,
            view: snapshot,
            assistant: Assistant::default(),
            session: None,
            preparing: false,
            linked: false,
            last_tray: String::new(),
        }
        .run(receiver)
    });
    Control {
        sender,
        view,
        worker: Mutex::new(Some(worker)),
    }
}
struct Worker {
    app: AppHandle,
    sender: Sender<Action>,
    view: Arc<Mutex<View>>,
    assistant: Assistant,
    session: Option<Session>,
    preparing: bool,
    linked: bool,
    last_tray: String,
}
impl Worker {
    // UI effects are always queued. Native Quit can safely join this worker on the main thread.
    fn ui(&self, effect: impl FnOnce(&AppHandle) + Send + 'static) {
        let app = self.app.clone();
        let _ = self.app.run_on_main_thread(move || effect(&app));
    }
    fn run(mut self, receiver: Receiver<Action>) {
        let mut next_scan = Instant::now();
        loop {
            let cmd = receiver.recv_timeout(Duration::from_millis(180));
            let done = objc2::rc::autoreleasepool(|_| {
                match cmd {
                    Ok(Action::Shutdown) => {
                        self.finish();
                        return true;
                    }
                    Ok(Action::Quit) => {
                        if self.finish() {
                            self.ui(crate::allow_exit);
                            return true;
                        }
                        self.ui(crate::show_main);
                    }
                    Ok(action) => self.action(action),
                    Err(mpsc::RecvTimeoutError::Disconnected) => return true,
                    _ => {}
                }
                let now = Instant::now();
                if now >= next_scan {
                    self.scan(now);
                    next_scan = now + Duration::from_secs(2);
                }
                self.refresh(now);
                false
            });
            if done {
                break;
            }
        }
    }
    fn action(&mut self, action: Action) {
        match action {
            Action::Start | Action::StartCall if self.session.is_none() && !self.preparing => {
                self.linked = matches!(action, Action::StartCall)
                    && self.assistant.present()
                    && self.view.lock().unwrap().settings.reminders;
                self.clear_hint();
                self.preparing = true;
                {
                    let mut v = self.view.lock().unwrap();
                    v.phase = "preparing";
                    v.notice.clear();
                }
                unsafe {
                    let media = AVMediaTypeAudio.unwrap();
                    match AVCaptureDevice::authorizationStatusForMediaType(media) {
                        AVAuthorizationStatus::Authorized => self.action(Action::Granted(true)),
                        AVAuthorizationStatus::NotDetermined => {
                            self.view.lock().unwrap().notice =
                                "Разрешите доступ к микрофону в запросе macOS.".into();
                            let tx = self.sender.clone();
                            AVCaptureDevice::requestAccessForMediaType_completionHandler(
                                media,
                                &block2::RcBlock::new(move |granted: Bool| {
                                    let _ = tx.send(Action::Granted(granted.as_bool()));
                                }),
                            );
                        }
                        _ => self.action(Action::Granted(false)),
                    }
                }
            }
            Action::Granted(yes) if self.preparing => {
                self.preparing = false;
                let result = if yes {
                    Session::start()
                } else {
                    Err("Разрешите доступ в настройках macOS → Конфиденциальность и безопасность → Микрофон.".into())
                };
                match result {
                    Ok(s) => {
                        self.view.lock().unwrap().notice.clear();
                        self.session = Some(s);
                        self.assistant.recording_started(self.linked);
                    }
                    Err(e) => {
                        let mut v = self.view.lock().unwrap();
                        v.phase = "idle";
                        v.notice = format!("Запись не началась. {e}");
                        drop(v);
                        self.ui(crate::show_main);
                    }
                }
            }
            Action::Pause => {
                if let Some(s) = &self.session {
                    let mut h = s.health.lock().unwrap();
                    h.paused = !h.paused;
                }
            }
            Action::Stop => {
                self.finish();
            }
            Action::Dismiss => {
                if self.assistant.end_pending() {
                    self.assistant.keep_recording();
                }
                self.clear_hint();
            }
            Action::Settings(settings) => {
                let previous = self.view.lock().unwrap().settings;
                if let Err(e) = settings.save() {
                    self.view.lock().unwrap().notice =
                        format!("Не удалось сохранить настройки. {e}");
                    return;
                }
                self.view.lock().unwrap().settings = settings;
                if previous.auto_finish != settings.auto_finish {
                    self.assistant.restart_countdown(Instant::now());
                }
                if previous.reminders != settings.reminders {
                    self.assistant = Assistant::default();
                    self.clear_hint();
                }
            }
            _ => {}
        }
    }
    fn clear_hint(&self) {
        let had = {
            let mut v = self.view.lock().unwrap();
            let had = !v.hint.is_empty();
            v.hint.clear();
            v.call.clear();
            had
        };
        if had {
            self.ui(|app| {
                if let Some(w) = app.get_webview_window("hint") {
                    let _ = w.hide();
                }
            });
        }
    }
    fn scan(&mut self, now: Instant) {
        let settings = self.view.lock().unwrap().settings;
        if !settings.reminders || self.preparing {
            return;
        }
        let signal = assistant::active_call();
        let hint =
            self.assistant
                .observe(now, signal, self.session.is_some(), settings.auto_finish);
        match hint {
            Some(Hint::Save) => {
                self.finish();
            }
            Some(h) => {
                {
                    let mut v = self.view.lock().unwrap();
                    match h {
                        Hint::Start(app) => {
                            v.hint = "start".into();
                            v.call = app.into();
                        }
                        Hint::End => v.hint = "end".into(),
                        _ => unreachable!(),
                    }
                }
                self.ui(|app| {
                    let visible = app
                        .get_webview_window("main")
                        .is_some_and(|w| w.is_focused().unwrap_or(false));
                    if !visible && let Some(w) = app.get_webview_window("hint") {
                        let _ = w.show();
                    }
                });
            }
            None => {
                let stale = {
                    let v = self.view.lock().unwrap();
                    (v.hint == "start" && !self.assistant.present())
                        || (v.hint == "end" && !self.assistant.end_pending())
                };
                if stale {
                    self.clear_hint();
                }
            }
        }
    }
    fn refresh(&mut self, now: Instant) {
        self.view.lock().unwrap().end_seconds = self.assistant.seconds_until_save(now);
        if let Some(s) = &self.session {
            let mut h = s.health.lock().unwrap();
            if let Some(e) = h.expired(now) {
                h.fail(e);
            }
            if h.failure.is_some() {
                drop(h);
                self.finish();
                self.ui(crate::show_main);
            } else {
                let mut v = self.view.lock().unwrap();
                v.phase = if h.paused { "paused" } else { "recording" };
                v.seconds = (h.frames as f64 / s.capture.rate) as u64;
                v.mic.clone_from(&s.capture.microphone_name);
                v.levels = std::mem::take(&mut h.recent);
            }
        }
        let title = {
            let v = self.view.lock().unwrap();
            match v.phase {
                "recording" => format!("● {:02}:{:02}", v.seconds / 60, v.seconds % 60),
                "paused" => format!("Ⅱ {:02}:{:02}", v.seconds / 60, v.seconds % 60),
                _ => String::new(),
            }
        };
        if title != self.last_tray {
            self.last_tray.clone_from(&title);
            self.ui(move |app| {
                if let Some(tray) = app.tray_by_id("recorder") {
                    let _ = tray.set_title(Some(&title));
                }
            });
        }
    }
    fn finish(&mut self) -> bool {
        let Some(s) = self.session.take() else {
            return true;
        };
        self.view.lock().unwrap().phase = "saving";
        self.clear_hint();
        self.assistant.recording_finished();
        let result = s.finish();
        let mut v = self.view.lock().unwrap();
        v.phase = "idle";
        v.levels = [0.; 2];
        v.seconds = 0;
        v.mic.clear();
        v.revision += 1;
        match result {
            Ok((p, reason)) => {
                v.saved = Some(p);
                v.notice = reason
                    .map(|e| format!("Сохранена неполная запись. {e}"))
                    .unwrap_or_else(|| "Запись сохранена".into());
                true
            }
            Err(e) => {
                v.notice = format!("Не удалось сохранить запись. {e}");
                false
            }
        }
    }
}
