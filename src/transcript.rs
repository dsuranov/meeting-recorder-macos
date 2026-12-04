use crate::{
    engine::Result,
    native::{check, pcm},
};
use objc2_audio_toolbox::*;
use objc2_core_audio_types::*;
use objc2_core_foundation::CFURL;
use std::{
    io::Write,
    path::Path,
    ptr::{self, NonNull},
};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

const RATE: usize = 16000;
struct Reader(ExtAudioFileRef);
impl Drop for Reader {
    fn drop(&mut self) {
        unsafe {
            ExtAudioFileDispose(self.0);
        }
    }
}
impl Reader {
    fn open(path: &Path) -> Result<Self> {
        let url = CFURL::from_file_path(path).ok_or("Недопустимый путь записи")?;
        let mut file = ptr::null_mut();
        unsafe {
            check(
                ExtAudioFileOpenURL(&url, NonNull::from(&mut file)),
                "Открытие записи",
            )?;
        }
        let reader = Self(file);
        let mut mono = AudioStreamBasicDescription {
            mChannelsPerFrame: 1,
            mBytesPerPacket: 4,
            mBytesPerFrame: 4,
            ..pcm(RATE as f64)
        };
        unsafe {
            check(
                ExtAudioFileSetProperty(
                    file,
                    kExtAudioFileProperty_ClientDataFormat,
                    size_of_val(&mono) as u32,
                    NonNull::from(&mut mono).cast(),
                ),
                "Декодирование записи",
            )?;
        }
        Ok(reader)
    }
    fn read(&mut self, samples: &mut [f32]) -> Result<usize> {
        let mut count = samples.len() as u32;
        let mut list = AudioBufferList {
            mNumberBuffers: 1,
            mBuffers: [AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: size_of_val(samples) as u32,
                mData: samples.as_mut_ptr().cast(),
            }],
        };
        unsafe {
            check(
                ExtAudioFileRead(self.0, NonNull::from(&mut count), NonNull::from(&mut list)),
                "Чтение записи",
            )?;
        }
        Ok(count as usize)
    }
}

pub fn transcribe(path: &Path, model: &Path) -> Result<()> {
    let output = path.with_extension("txt");
    if output.exists() {
        return Err("Рядом с записью уже есть текст".into());
    }
    let mut source = Reader::open(path)?;
    let mut output_file = tempfile::NamedTempFile::new_in(path.parent().ok_or("Нет папки")?)
        .map_err(|e| e.to_string())?;
    let ctx = WhisperContext::new_with_params(
        model.to_str().ok_or("Недопустимый путь модели")?,
        WhisperContextParameters::default(),
    )
    .map_err(|e| format!("Загрузка Whisper — {e}"))?;
    let mut state = ctx.create_state().map_err(|e| e.to_string())?;
    let mut read_buf = vec![0.; RATE];
    let mut chunk = Vec::<f32>::new();
    let mut offset = 0usize;
    let mut lines = 0;
    loop {
        let count = source.read(&mut read_buf)?;
        chunk.extend_from_slice(&read_buf[..count]);
        if count > 0 && chunk.len() < RATE * 240 {
            continue;
        }
        if chunk.is_empty() {
            break;
        }
        // Split long meetings near a quiet 100 ms interval and keep the tail.
        let cut = if count == 0 {
            chunk.len()
        } else {
            let from = chunk.len() - RATE * 5;
            let block = RATE / 10;
            let quiet = chunk[from..]
                .chunks_exact(block)
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    let energy = |s: &[f32]| s.iter().map(|x| x * x).sum::<f32>();
                    energy(a).total_cmp(&energy(b))
                })
                .unwrap()
                .0;
            from + block * quiet + block / 2
        };
        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_language(Some("auto"));
        params.set_translate(false);
        params.set_n_threads(4);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        state
            .full(params, &chunk[..cut])
            .map_err(|e| format!("Распознавание речи — {e}"))?;
        for seg in state.as_iter() {
            let text = seg.to_str_lossy().map_err(|e| e.to_string())?;
            if !text.trim().is_empty() {
                let sec = offset / RATE + seg.start_timestamp().max(0) as usize / 100;
                writeln!(
                    output_file,
                    "[{:02}:{:02}:{:02}] {}",
                    sec / 3600,
                    sec / 60 % 60,
                    sec % 60,
                    text.trim()
                )
                .map_err(|e| e.to_string())?;
                lines += 1;
            }
        }
        offset += cut;
        chunk.drain(..cut);
        if count == 0 {
            break;
        }
    }
    if lines == 0 {
        return Err("Whisper не обнаружил речь".into());
    }
    output_file
        .persist_noclobber(output)
        .map_err(|e| e.to_string())?;
    Ok(())
}
