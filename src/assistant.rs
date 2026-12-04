use crate::{
    engine::Result,
    native::{name, number, objects},
};
use objc2_core_audio::*;
use std::time::{Duration, Instant};

const START_DELAY: Duration = Duration::from_secs(4);
const END_DELAY: Duration = Duration::from_secs(45);
pub const SAVE_DELAY: Duration = Duration::from_secs(60);

fn application(bundle: &str) -> Option<&'static str> {
    [
        ("us.zoom.xos", "Zoom"),
        ("com.microsoft.teams", "Teams"),
        ("com.microsoft.teams2", "Teams"),
        ("com.cisco.webexmeetingsapp", "Webex"),
        ("com.tinyspeck.slackmacgap", "Slack"),
        ("com.apple.facetime", "FaceTime"),
        ("ru.keepcoder.telegram", "Telegram"),
        ("org.telegram.desktop", "Telegram"),
        ("com.hnc.discord", "Discord"),
        ("com.google.chrome", "Chrome"),
        ("com.apple.safari", "Safari"),
        ("com.apple.webkit.gpu", "Safari / WebKit"),
        ("com.apple.webkit.webcontent", "Safari / WebKit"),
        ("org.mozilla.firefox", "Firefox"),
        ("com.microsoft.edgemac", "Edge"),
        ("com.brave.browser", "Brave"),
        ("company.thebrowser.browser", "Arc"),
        ("ru.yandex.desktop.yandex-browser", "Яндекс Браузер"),
    ]
    .into_iter()
    .find(|(id, _)| bundle == *id || bundle.strip_prefix(id).is_some_and(|s| s.starts_with('.')))
    .map(|(_, label)| label)
}

// Reading the HAL process list opens neither an audio input nor a tap.
pub fn active_call() -> Result<Option<&'static str>> {
    let processes = objects(
        1,
        kAudioHardwarePropertyProcessObjectList,
        kAudioObjectPropertyScopeGlobal,
    )?;
    for process in processes {
        let Ok(bundle) = name(process, kAudioProcessPropertyBundleID) else {
            continue;
        };
        if let Some(app) = application(&bundle.to_lowercase())
            && number(process, kAudioProcessPropertyIsRunningInput)? != 0
        {
            return Ok(Some(app));
        }
    }
    Ok(None)
}

#[derive(Default)]
pub struct Assistant {
    present: Option<(Instant, &'static str)>,
    absent: Option<Instant>,
    offered_start: bool,
    watching_end: bool,
    end_offered: Option<Instant>,
    end_cancelled: bool,
}

#[derive(Debug, PartialEq)]
pub enum Hint {
    Start(&'static str),
    End,
    Save,
}

impl Assistant {
    pub fn recording_started(&mut self, linked: bool) {
        self.watching_end = linked;
        self.end_cancelled = false;
        self.end_offered = None;
    }
    pub fn recording_finished(&mut self) {
        self.watching_end = false;
        self.offered_start = true;
    }
    pub fn keep_recording(&mut self) {
        self.end_cancelled = true;
    }

    pub fn observe(
        &mut self,
        now: Instant,
        signal: Result<Option<&'static str>>,
        recording: bool,
        auto_save: bool,
    ) -> Option<Hint> {
        match signal {
            Err(_) => {
                self.present = None;
                self.absent = None;
                self.end_offered = None;
            }
            Ok(Some(app)) => {
                self.absent = None;
                self.end_offered = None;
                self.end_cancelled = false;
                let (since, label) = self.present.get_or_insert((now, app));
                *label = app;
                if !recording && !self.offered_start && now.duration_since(*since) >= START_DELAY {
                    self.offered_start = true;
                    return Some(Hint::Start(app));
                }
            }
            Ok(None) => {
                self.present = None;
                let since = *self.absent.get_or_insert(now);
                let elapsed = now.duration_since(since);
                if elapsed >= END_DELAY {
                    self.offered_start = false;
                    if recording && self.watching_end && !self.end_cancelled {
                        if self.end_offered.is_none() {
                            self.end_offered = Some(now);
                            return Some(Hint::End);
                        }
                        if auto_save
                            && self
                                .end_offered
                                .is_some_and(|offered| now.duration_since(offered) >= SAVE_DELAY)
                        {
                            return Some(Hint::Save);
                        }
                    }
                }
            }
        }
        None
    }
    pub fn end_pending(&self) -> bool {
        self.end_offered.is_some() && !self.end_cancelled
    }
    pub fn seconds_until_save(&self, now: Instant) -> u64 {
        self.end_offered
            .map(|at| {
                SAVE_DELAY
                    .as_secs()
                    .saturating_sub(now.duration_since(at).as_secs())
            })
            .unwrap_or(0)
    }
    pub fn restart_countdown(&mut self, now: Instant) {
        if self.end_pending() {
            self.end_offered = Some(now);
        }
    }
    pub fn present(&self) -> bool {
        self.present.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_invitation_per_call_even_after_manual_stop_or_a_short_disconnect() {
        let mut a = Assistant::default();
        let start = Instant::now();
        let mut observe = |s, active: bool| {
            a.observe(
                start + Duration::from_secs(s),
                Ok(active.then_some("Zoom")),
                false,
                false,
            )
        };
        assert_eq!(observe(0, true), None);
        assert_eq!(observe(4, true), Some(Hint::Start("Zoom")));
        assert_eq!(observe(9, false), None);
        assert_eq!(observe(20, true), None);
        assert_eq!(observe(30, true), None);
        observe(31, false);
        observe(76, false);
        observe(80, true);
        assert_eq!(observe(84, true), Some(Hint::Start("Zoom")));
    }
    #[test]
    fn only_a_linked_call_can_finish_after_two_uninterrupted_grace_periods() {
        let zero = Instant::now();
        for (linked, auto, cancel, expected) in [
            (false, true, false, None),
            (true, false, false, None),
            (true, true, true, None),
            (true, true, false, Some(Hint::Save)),
        ] {
            let mut a = Assistant::default();
            a.recording_started(linked);
            let at = |s| zero + Duration::from_secs(s);
            a.observe(at(0), Ok(None), true, auto);
            assert_eq!(a.observe(at(44), Ok(None), true, auto), None);
            a.observe(at(45), Err("HAL".into()), true, auto);
            assert_eq!(a.observe(at(90), Ok(None), true, auto), None);
            assert_eq!(
                a.observe(at(142), Ok(None), true, auto),
                linked.then_some(Hint::End)
            );
            if cancel {
                a.keep_recording();
            }
            assert_eq!(a.observe(at(201), Ok(None), true, auto), None);
            assert_eq!(a.observe(at(202), Ok(None), true, auto), expected);
        }
    }
    #[test]
    fn reconnect_with_microphone_cancels_pending_end() {
        let mut a = Assistant::default();
        a.recording_started(true);
        let t = Instant::now();
        a.observe(t, Ok(None), true, true);
        assert_eq!(
            a.observe(t + END_DELAY, Ok(None), true, true),
            Some(Hint::End)
        );
        a.observe(t + END_DELAY + SAVE_DELAY, Ok(Some("Teams")), true, true);
        assert!(!a.end_pending());
    }
}
