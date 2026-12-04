use crate::{
    assistant::{self, Assistant, Hint},
    library::Settings,
    notifications::{self, Offer, Permission, Reminder},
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
use tauri::AppHandle;

#[derive(Clone, Default, Serialize)]
pub struct View {
    phase: &'static str,
    seconds: u64,
    mic: String,
    levels: [f32; 2],
    notice: String,
    permission: Permission,
    notification_error: Option<String>,
    pub settings: Settings,
    pub revision: u64,
    pub saved: Option<std::path::PathBuf>,
    pub model: Option<String>,
    pub job: String,
    pub job_message: String,
}
pub enum Action {
    Start,
    Respond { id: String, confirm: bool },
    Posted { id: String, error: Option<String> },
    Permission(Permission),
    Granted(bool),
    Pause,
    Stop,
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

pub fn launch(app: AppHandle, sender: Sender<Action>, receiver: Receiver<Action>) -> Control {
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
    if settings.reminders {
        notifications::request_permission(sender.clone());
    }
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
            linked: None,
            reminder: None,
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
    linked: Option<&'static str>,
    reminder: Option<Reminder>,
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
        let mut next_permission_check = next_scan + Duration::from_secs(30);
        loop {
            let cmd = receiver.recv_timeout(Duration::from_millis(180));
            let done = objc2::rc::autoreleasepool(|_| {
                match cmd {
                    Ok(Action::Shutdown) => {
                        self.clear_hint();
                        self.finish();
                        return true;
                    }
                    Ok(Action::Quit) => {
                        self.clear_hint();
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
                if now >= next_permission_check {
                    if self.view.lock().unwrap().settings.reminders {
                        notifications::check_permission(self.sender.clone());
                    }
                    next_permission_check = now + Duration::from_secs(30);
                }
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
            Action::Start => self.prepare(None),
            Action::Respond { id, confirm } => {
                let Some(r) = &self.reminder else {
                    return;
                };
                if r.id != id {
                    return;
                }
                let offer = r.offer;
                let valid = r.matches(&id, &assistant::active_call());
                self.clear_hint();
                if !valid {
                    return;
                }
                match (offer, confirm) {
                    (Offer::Start(app), true) => self.prepare(Some(app)),
                    (Offer::End, true) => {
                        self.finish();
                    }
                    (Offer::End, false) => self.assistant.keep_recording(),
                    (Offer::Start(_), false) => {}
                }
            }
            Action::Posted { id, error } => {
                if let Some(r) = &mut self.reminder
                    && r.id == id
                {
                    r.accepted_by_system = error.is_none();
                    if r.offer == Offer::End {
                        self.assistant.restart_countdown(Instant::now());
                    }
                    self.view.lock().unwrap().notification_error = error;
                } else {
                    notifications::withdraw(&id);
                }
            }
            Action::Permission(permission) => {
                let previous = {
                    let mut v = self.view.lock().unwrap();
                    std::mem::replace(&mut v.permission, permission)
                };
                if previous == permission {
                    return;
                }
                if matches!(permission, Permission::Denied | Permission::Unknown) {
                    self.clear_hint();
                    self.assistant = Assistant::default();
                    self.assistant
                        .recording_started(self.session.is_some() && self.linked.is_some());
                } else if self.has_end_reminder() {
                    self.show_hint(Offer::End);
                }
            }
            Action::Granted(yes) if self.preparing => {
                self.preparing = false;
                if let Some(app) = self.linked
                    && !matches!(assistant::active_call(),Ok(Some(active)) if active==app)
                {
                    self.linked = None;
                    let mut view = self.view.lock().unwrap();
                    view.phase = "idle";
                    view.notice.clear();
                    return;
                }
                let result = if yes {
                    Session::start()
                } else {
                    Err("Разрешите доступ в настройках macOS → Конфиденциальность и безопасность → Микрофон.".into())
                };
                match result {
                    Ok(s) => {
                        self.view.lock().unwrap().notice.clear();
                        self.session = Some(s);
                        self.assistant.recording_started(self.linked.is_some());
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
            Action::Settings(settings) => {
                let previous = self.view.lock().unwrap().settings;
                if let Err(e) = settings.save() {
                    self.view.lock().unwrap().notice =
                        format!("Не удалось сохранить настройки. {e}");
                    return;
                }
                self.view.lock().unwrap().settings = settings;
                if previous.auto_finish != settings.auto_finish
                    && settings.reminders
                    && self.has_end_reminder()
                {
                    self.show_hint(Offer::End);
                }
                if previous.reminders != settings.reminders {
                    self.assistant = Assistant::default();
                    self.clear_hint();
                    if settings.reminders {
                        self.assistant
                            .recording_started(self.session.is_some() && self.linked.is_some());
                        notifications::request_permission(self.sender.clone());
                    }
                }
            }
            _ => {}
        }
    }
    fn prepare(&mut self, linked: Option<&'static str>) {
        if self.session.is_some() || self.preparing {
            return;
        }
        self.linked = linked;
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
    fn clear_hint(&mut self) {
        if let Some(r) = self.reminder.take() {
            notifications::withdraw(&r.id);
        }
    }
    fn has_end_reminder(&self) -> bool {
        self.reminder
            .as_ref()
            .is_some_and(|r| r.offer == Offer::End)
    }
    fn show_hint(&mut self, offer: Offer) {
        self.clear_hint();
        let auto_finish = {
            let mut v = self.view.lock().unwrap();
            v.notification_error = None;
            v.settings.auto_finish && v.permission == Permission::Allowed
        };
        self.reminder = Some(notifications::post(offer, auto_finish, self.sender.clone()));
    }
    fn scan(&mut self, now: Instant) {
        let (settings, permission) = {
            let v = self.view.lock().unwrap();
            (v.settings, v.permission)
        };
        if !settings.reminders
            || self.preparing
            || matches!(permission, Permission::Denied | Permission::Unknown)
        {
            return;
        }
        let signal = assistant::active_call();
        if self
            .reminder
            .as_ref()
            .is_some_and(|r| !r.matches(&r.id, &signal))
        {
            self.clear_hint();
        }
        let can_auto_save = settings.auto_finish && permission == Permission::Allowed;
        let warned = self
            .reminder
            .as_ref()
            .is_some_and(|r| r.offer == Offer::End && r.accepted_by_system);
        match self
            .assistant
            .observe(now, signal, self.session.is_some(), can_auto_save && warned)
        {
            Some(Hint::Start(app)) => self.show_hint(Offer::Start(app)),
            Some(Hint::End) => self.show_hint(Offer::End),
            Some(Hint::Save) => {
                self.finish();
            }
            None => {}
        }
    }
    fn refresh(&mut self, now: Instant) {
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
