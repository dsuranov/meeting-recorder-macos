use crate::{
    engine::{Health, Result, Writer},
    native::Capture,
};
use objc2::AnyThread;
use objc2_foundation::*;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

pub struct Session {
    pub capture: Capture,
    writer: Writer,
    pub health: Arc<Mutex<Health>>,
}
impl Session {
    pub fn start() -> Result<Self> {
        let mut capture = Capture::prepare()?;
        let directory = crate::library::root();
        let formatter = NSDateFormatter::new();
        formatter.setLocale(Some(&NSLocale::initWithLocaleIdentifier(
            NSLocale::alloc(),
            ns_string!("en_US_POSIX"),
        )));
        formatter.setDateFormat(Some(ns_string!("yyyy-MM-dd-HH-mm")));
        let base = format!("Meeting-{}", formatter.stringFromDate(&NSDate::now()));
        let (writer, sink) = Writer::start(&directory, &base, capture.rate, capture.mic_channels)?;
        let health = sink.health.clone();
        if let Err(e) = capture.start(sink) {
            let _ = capture.stop();
            let _ = writer.finish(true);
            return Err(e);
        }
        eprintln!(
            "START mic={} rate={} channels={}",
            capture.microphone_name, capture.rate, capture.mic_channels
        );
        Ok(Self {
            capture,
            writer,
            health,
        })
    }
    pub fn finish(mut self) -> Result<(PathBuf, Option<String>)> {
        let cleanup = self.capture.stop();
        let h = self.health.lock().unwrap();
        let reason = h.failure.clone().or_else(|| cleanup.err());
        eprintln!(
            "STOP frames={} callbacks={} micPeak={:.6} systemPeak={:.6} reason={reason:?}",
            h.frames, h.callbacks, h.peaks[0], h.peaks[1]
        );
        drop(h);
        let temporary = self.writer.temporary.clone();
        let path = self
            .writer
            .finish(reason.is_some())
            .map_err(|e| format!("{e}. Временный файл: {}", temporary.display()))?;
        eprintln!("SAVED {}", path.display());
        Ok((path, reason))
    }
}
