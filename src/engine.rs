use crate::native::Encoder;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub type Result<T> = std::result::Result<T, String>;
pub const SOURCE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct Packet {
    pub channels: Vec<Option<Vec<f32>>>,
}
impl Packet {
    pub fn source_valid(&self, range: std::ops::Range<usize>) -> bool {
        range.clone().all(|c| {
            self.channels
                .get(c)
                .and_then(Option::as_ref)
                .is_some_and(|v| !v.is_empty())
        })
    }
    pub fn mix(&self, mic_channels: usize) -> Vec<f32> {
        let frames = self
            .channels
            .iter()
            .flatten()
            .map(Vec::len)
            .max()
            .unwrap_or(0);
        let sample = |channel: usize, frame: usize| {
            self.channels
                .get(channel)
                .and_then(Option::as_ref)
                .and_then(|v| v.get(frame))
                .copied()
                .filter(|s| s.is_finite())
                .unwrap_or(0.0)
        };
        let mut stereo = Vec::with_capacity(frames * 2);
        for frame in 0..frames {
            let mic = (0..mic_channels).map(|c| sample(c, frame)).sum::<f32>()
                / mic_channels.max(1) as f32;
            for c in 0..2 {
                stereo.push((0.5 * mic + 0.5 * sample(mic_channels + c, frame)).clamp(-1.0, 1.0));
            }
        }
        stereo
    }
}

pub struct Health {
    last: [Instant; 2],
    pub paused: bool,
    pub failure: Option<String>,
    pub frames: u64,
    pub peaks: [f32; 2],
    pub recent: [f32; 2],
    pub callbacks: u64,
}
impl Health {
    pub fn new(now: Instant) -> Self {
        Self {
            last: [now; 2],
            paused: false,
            failure: None,
            frames: 0,
            peaks: [0.0; 2],
            recent: [0.0; 2],
            callbacks: 0,
        }
    }
    pub fn observe(&mut self, packet: &Packet, mic: usize, now: Instant) {
        self.callbacks += 1;
        for (i, range) in [0..mic, mic..mic + 2].into_iter().enumerate() {
            if packet.source_valid(range.clone()) {
                self.last[i] = now;
            }
            for channel in range {
                for value in packet.channels.get(channel).into_iter().flatten().flatten() {
                    self.recent[i] = self.recent[i].max(value.abs());
                }
            }
            self.peaks[i] = self.peaks[i].max(self.recent[i]);
        }
    }
    pub fn expired(&self, now: Instant) -> Option<String> {
        let missing: Vec<_> = self
            .last
            .iter()
            .enumerate()
            .filter(|(_, last)| now.saturating_duration_since(**last) >= SOURCE_TIMEOUT)
            .map(|(i, _)| ["микрофон", "системный звук"][i])
            .collect();
        (!missing.is_empty())
            .then(|| format!("Перестал передавать буферы: {}", missing.join(" и ")))
    }
    pub fn fail(&mut self, error: String) {
        if self.failure.is_none() {
            self.failure = Some(error);
        }
    }
    pub fn arm(&mut self) {
        self.last = [Instant::now(); 2];
    }
}

pub struct Sink {
    pub health: Arc<Mutex<Health>>,
    sender: SyncSender<Vec<f32>>,
    mic_channels: usize,
}
impl Sink {
    pub fn accept(&self, packet: Packet) {
        let mut h = self.health.lock().unwrap();
        h.observe(&packet, self.mic_channels, Instant::now());
        if h.paused || h.failure.is_some() {
            return;
        }
        let stereo = packet.mix(self.mic_channels);
        if stereo.is_empty() {
            return;
        }
        if self.sender.try_send(stereo).is_err() {
            h.fail("Запись на диск не успевает за аудио".into());
        }
    }
}

pub struct Writer {
    join: Option<JoinHandle<Result<u64>>>,
    pub temporary: PathBuf,
    pub target: PathBuf,
}
impl Writer {
    pub fn start(directory: &Path, base: &str, rate: f64, mic: usize) -> Result<(Self, Sink)> {
        std::fs::create_dir_all(directory).map_err(|e| e.to_string())?;
        let target = directory.join(format!("{base}.m4a"));
        let temporary = directory.join(format!(
            ".{base}-{}.partial.m4a",
            objc2_foundation::NSUUID::new().UUIDString()
        ));
        let (sender, receiver) = mpsc::sync_channel::<Vec<f32>>(64);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let health = Arc::new(Mutex::new(Health::new(Instant::now())));
        let state = health.clone();
        let path = temporary.clone();
        let join = thread::spawn(move || {
            let mut encoder = match Encoder::create(&path, rate) {
                Ok(e) => {
                    let _ = ready_tx.send(Ok(()));
                    e
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e.clone()));
                    return Err(e);
                }
            };
            let mut frames = 0;
            let mut error = None;
            for samples in receiver {
                if error.is_none() {
                    match encoder.write(&samples) {
                        Ok(()) => {
                            frames += (samples.len() / 2) as u64;
                            state.lock().unwrap().frames = frames;
                        }
                        Err(e) => {
                            state.lock().unwrap().fail(e.clone());
                            error = Some(e);
                        }
                    }
                }
            }
            let finish = encoder.finish();
            if let Some(e) = error {
                return Err(e);
            }
            finish?;
            Ok(frames)
        });
        match ready_rx.recv().map_err(|e| e.to_string())? {
            Ok(()) => Ok((
                Self {
                    join: Some(join),
                    temporary,
                    target,
                },
                Sink {
                    health,
                    sender,
                    mic_channels: mic,
                },
            )),
            Err(e) => {
                let _ = join.join();
                let _ = std::fs::remove_file(&temporary);
                Err(e)
            }
        }
    }
    // Sender must be dropped (after HAL stops) before joining: all accepted audio is drained.
    pub fn finish(mut self, incomplete: bool) -> Result<PathBuf> {
        let frames = self
            .join
            .take()
            .unwrap()
            .join()
            .map_err(|_| "Поток записи завершился с ошибкой".to_owned())??;
        if frames == 0 {
            let _ = std::fs::remove_file(&self.temporary);
            return Err("Аудиоустройство не передало ни одного кадра".into());
        }
        publish(&self.temporary, &self.target, incomplete)
    }
}

fn publish(temporary: &Path, target: &Path, incomplete: bool) -> Result<PathBuf> {
    let stem = target.file_stem().unwrap().to_string_lossy();
    let stem = format!("{stem}{}", if incomplete { "-incomplete" } else { "" });
    for n in 1..10000 {
        let name = if n == 1 {
            format!("{stem}.m4a")
        } else {
            format!("{stem}-{n}.m4a")
        };
        let path = target.with_file_name(name);
        // link is an atomic no-overwrite publication on the same Desktop filesystem.
        match std::fs::hard_link(temporary, &path) {
            Ok(()) => {
                std::fs::remove_file(temporary).map_err(|e| {
                    format!(
                        "Файл сохранён {}, но не удалён временный файл: {e}",
                        path.display()
                    )
                })?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!(
                    "Не удалось сохранить M4A: {e}. Временный файл: {}",
                    temporary.display()
                ));
            }
        }
    }
    Err("Слишком много записей с одинаковым именем".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn each_missing_source_times_out_but_valid_silence_does_not() {
        for missing in [None, Some(0), Some(1)] {
            let now = Instant::now();
            let mut h = Health::new(now);
            let mut packet = Packet {
                channels: vec![Some(vec![0.0; 32]); 3],
            };
            if let Some(i) = missing {
                packet.channels[if i == 0 { 0 } else { 1 }] = None;
            }
            h.observe(&packet, 1, now + SOURCE_TIMEOUT);
            assert_eq!(h.expired(now + SOURCE_TIMEOUT).is_some(), missing.is_some());
            if let Some(i) = missing {
                assert!(
                    h.expired(now + SOURCE_TIMEOUT)
                        .unwrap()
                        .contains(["микрофон", "системный звук"][i])
                );
            }
        }
    }
    #[test]
    fn empty_callbacks_cannot_extend_startup_deadline() {
        let now = Instant::now();
        let mut h = Health::new(now);
        h.observe(
            &Packet {
                channels: vec![Some(vec![]); 3],
            },
            1,
            now + SOURCE_TIMEOUT,
        );
        assert!(
            h.expired(now + SOURCE_TIMEOUT - Duration::from_nanos(1))
                .is_none()
        );
        assert!(
            h.expired(now + SOURCE_TIMEOUT)
                .unwrap()
                .contains("микрофон и системный звук")
        );
    }
}
