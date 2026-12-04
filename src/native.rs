//! The only Core Audio pointer boundary. HAL owns callback buffers until callback return;
//! the callback context lives until AudioDeviceDestroyIOProcID completes.
use crate::engine::{Packet, Result, Sink};
use objc2::{AnyThread, rc::Retained, runtime::AnyObject};
use objc2_audio_toolbox::*;
use objc2_core_audio::*;
use objc2_core_audio_types::*;
use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CFURL};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSUUID};
use std::{
    ffi::c_void,
    mem::{MaybeUninit, size_of},
    path::Path,
    ptr::{self, NonNull},
    slice,
    sync::Mutex,
};

pub fn check(status: i32, action: &str) -> Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(format!("{action} (Core Audio: {status})"))
    }
}
fn address(selector: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}
fn property<T: Copy>(id: u32, selector: u32, scope: u32) -> Result<T> {
    let mut value = MaybeUninit::<T>::uninit();
    let mut size = size_of::<T>() as u32;
    let mut a = address(selector, scope);
    unsafe {
        check(
            AudioObjectGetPropertyData(
                id,
                NonNull::from(&mut a),
                0,
                ptr::null(),
                NonNull::from(&mut size),
                NonNull::new(value.as_mut_ptr().cast()).unwrap(),
            ),
            "Чтение аудиоустройства",
        )?;
        if size as usize != size_of::<T>() {
            return Err("Неожиданный размер свойства аудиоустройства".into());
        }
        Ok(value.assume_init())
    }
}
pub fn number(id: u32, selector: u32) -> Result<u32> {
    property(id, selector, kAudioObjectPropertyScopeGlobal)
}
pub fn name(id: u32, selector: u32) -> Result<String> {
    let raw: *mut CFString = property(id, selector, kAudioObjectPropertyScopeGlobal)?;
    let ptr = NonNull::new(raw).ok_or("Нет имени аудиоустройства")?;
    // Core Audio returns owned CFStrings for these name/UID properties.
    Ok(unsafe { CFRetained::from_raw(ptr) }.to_string())
}
pub fn objects(id: u32, selector: u32, scope: u32) -> Result<Vec<u32>> {
    let mut a = address(selector, scope);
    let mut size = 0;
    unsafe {
        check(
            AudioObjectGetPropertyDataSize(
                id,
                NonNull::from(&mut a),
                0,
                ptr::null(),
                NonNull::from(&mut size),
            ),
            "Список аудиоустройств",
        )?;
        let mut result = vec![0u32; (size as usize).div_ceil(4)];
        if size == 0 {
            return Ok(result);
        }
        check(
            AudioObjectGetPropertyData(
                id,
                NonNull::from(&mut a),
                0,
                ptr::null(),
                NonNull::from(&mut size),
                NonNull::new(result.as_mut_ptr().cast()).unwrap(),
            ),
            "Список аудиоустройств",
        )?;
        result.truncate(size as usize / 4);
        Ok(result)
    }
}
pub fn devices() -> Result<Vec<u32>> {
    objects(
        kAudioObjectSystemObject as u32,
        kAudioHardwarePropertyDevices,
        kAudioObjectPropertyScopeGlobal,
    )
}
pub fn channels(id: u32) -> Result<usize> {
    let mut a = address(
        kAudioDevicePropertyStreamConfiguration,
        kAudioObjectPropertyScopeInput,
    );
    let mut size = 0;
    unsafe {
        check(
            AudioObjectGetPropertyDataSize(
                id,
                NonNull::from(&mut a),
                0,
                ptr::null(),
                NonNull::from(&mut size),
            ),
            "Каналы входа",
        )?;
        // u64 provides AudioBufferList alignment; Core Audio specifies the allocation size.
        let mut storage = vec![0u64; (size as usize).div_ceil(8)];
        if size < size_of::<u32>() as u32 {
            return Ok(0);
        }
        check(
            AudioObjectGetPropertyData(
                id,
                NonNull::from(&mut a),
                0,
                ptr::null(),
                NonNull::from(&mut size),
                NonNull::new(storage.as_mut_ptr().cast()).unwrap(),
            ),
            "Каналы входа",
        )?;
        let list = &*(storage.as_ptr().cast::<AudioBufferList>());
        Ok(
            slice::from_raw_parts(list.mBuffers.as_ptr(), list.mNumberBuffers as usize)
                .iter()
                .map(|b| b.mNumberChannels as usize)
                .sum(),
        )
    }
}
#[derive(Debug)]
pub struct Device {
    pub id: u32,
    pub name: String,
    pub transport: u32,
    pub inputs: usize,
}
pub fn inventory() -> Result<Vec<Device>> {
    devices()?
        .into_iter()
        .map(|id| {
            Ok(Device {
                id,
                name: name(id, kAudioObjectPropertyName)?,
                transport: number(id, kAudioDevicePropertyTransportType)?,
                inputs: channels(id)?,
            })
        })
        .collect()
}
pub fn choose_input(active: &[u32], default: u32, devices: &[Device]) -> Result<u32> {
    let mut active = active.to_vec();
    active.sort_unstable();
    active.dedup();
    if active.len() == 1 {
        return Ok(active[0]);
    }
    if active.len() > 1 {
        return Err(format!(
            "Одновременно используются разные входы: {}. Остановите лишний захват и повторите Record.",
            active
                .iter()
                .map(|id| devices
                    .iter()
                    .find(|d| d.id == *id)
                    .map(|d| d.name.clone())
                    .unwrap_or(id.to_string()))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if let Some(d) = devices.iter().find(|d| d.id == default && d.inputs > 0)
        && ![
            kAudioDeviceTransportTypeBluetooth,
            kAudioDeviceTransportTypeBluetoothLE,
            kAudioDeviceTransportTypeVirtual,
            kAudioDeviceTransportTypeAggregate,
        ]
        .contains(&d.transport)
    {
        return Ok(d.id);
    }
    devices.iter().find(|d| d.transport == kAudioDeviceTransportTypeBuiltIn && d.inputs > 0).map(|d| d.id).ok_or("Нужен встроенный или USB/проводной микрофон. Свободный Bluetooth-микрофон не открывается, чтобы сохранить качество звука.".into())
}
pub fn microphone() -> Result<u32> {
    let mut active = Vec::new();
    for process in objects(
        1,
        kAudioHardwarePropertyProcessObjectList,
        kAudioObjectPropertyScopeGlobal,
    )? {
        if number(process, kAudioProcessPropertyIsRunningInput).unwrap_or(0) == 1
            && number(process, kAudioProcessPropertyPID).unwrap_or(0) != std::process::id()
        {
            active.extend(objects(
                process,
                kAudioProcessPropertyDevices,
                kAudioObjectPropertyScopeInput,
            )?);
        }
    }
    choose_input(
        &active,
        number(1, kAudioHardwarePropertyDefaultInputDevice)?,
        &inventory()?,
    )
}
fn dictionary(entries: &[(&str, &AnyObject)]) -> Retained<NSDictionary<NSString, AnyObject>> {
    let keys: Vec<_> = entries.iter().map(|(s, _)| NSString::from_str(s)).collect();
    NSDictionary::from_slices(
        &keys.iter().map(|s| &**s).collect::<Vec<_>>(),
        &entries.iter().map(|(_, v)| *v).collect::<Vec<_>>(),
    )
}

fn validate_stream_format(fmt: &AudioStreamBasicDescription, io_rate: f64) -> Result<()> {
    // The aggregate clocks both IOProc buffers at io_rate. A sub-tap can still
    // advertise its own virtual rate (48 kHz with a 16 kHz Bluetooth clock).
    let buffer_channels = if fmt.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0 {
        1
    } else {
        fmt.mChannelsPerFrame
    };
    if fmt.mFormatID != kAudioFormatLinearPCM
        || fmt.mFormatFlags & kAudioFormatFlagIsFloat == 0
        || fmt.mFormatFlags & kAudioFormatFlagIsBigEndian != 0
        || fmt.mBitsPerChannel != 32
        || fmt.mChannelsPerFrame == 0
        || buffer_channels.checked_mul(4) != Some(fmt.mBytesPerFrame)
    {
        return Err(format!(
            "Неподдерживаемый формат потока: {} бит, {} канал(а), {} Гц (запись {} Гц)",
            fmt.mBitsPerChannel, fmt.mChannelsPerFrame, fmt.mSampleRate, io_rate
        ));
    }
    Ok(())
}

pub struct Capture {
    device: u32,
    tap: u32,
    io: AudioDeviceIOProcID,
    sink: Option<Box<Mutex<Option<Sink>>>>,
    pub rate: f64,
    pub mic_channels: usize,
    pub microphone_name: String,
}
impl Capture {
    pub fn prepare() -> Result<Self> {
        let mic = microphone()?;
        let mut c = Self {
            device: 0,
            tap: 0,
            io: None,
            sink: None,
            rate: 0.0,
            mic_channels: channels(mic)?,
            microphone_name: name(mic, kAudioObjectPropertyName)?,
        };
        if c.mic_channels == 0 {
            return Err("Выбранный микрофон не имеет входных каналов".into());
        }
        unsafe {
            let description = CATapDescription::initStereoGlobalTapButExcludeProcesses(
                CATapDescription::alloc(),
                &NSArray::new(),
            );
            description.setName(&NSString::from_str("Meeting Recorder"));
            description.setPrivate(true);
            description.setMuteBehavior(CATapMuteBehavior::Unmuted);
            check(
                AudioHardwareCreateProcessTap(Some(&description), &mut c.tap),
                "Доступ к системному звуку",
            )?;
            let mic_uid = NSString::from_str(&name(mic, kAudioDevicePropertyDeviceUID)?);
            let tap_uid = description.UUID().UUIDString();
            let one = NSNumber::new_i32(1);
            let zero = NSNumber::new_bool(false);
            let sub = dictionary(&[("uid", &mic_uid)]);
            let tapsub = dictionary(&[("uid", &tap_uid), ("drift", &one)]);
            let subs = NSArray::from_slice(&[&*sub]);
            let taps = NSArray::from_slice(&[&*tapsub]);
            let uid = NSString::from_str(&format!(
                "local.meeting-recorder.{}",
                NSUUID::new().UUIDString()
            ));
            let config = dictionary(&[
                ("name", &NSString::from_str("Meeting Recorder Input")),
                ("uid", &uid),
                ("private", &one),
                ("master", &mic_uid),
                ("subdevices", &subs),
                ("taps", &taps),
                ("tapautostart", &zero),
            ]);
            // NSDictionary and CFDictionary are toll-free bridged, lifetime is config's scope.
            let cf =
                &*((&*config as *const NSDictionary<NSString, AnyObject>).cast::<CFDictionary>());
            check(
                AudioHardwareCreateAggregateDevice(cf, NonNull::from(&mut c.device)),
                "Создание входа записи",
            )?;
        }
        if channels(c.device)? != c.mic_channels + 2 {
            return Err("Недоступны оба источника звука".into());
        }
        c.rate = property(
            c.device,
            kAudioDevicePropertyNominalSampleRate,
            kAudioObjectPropertyScopeGlobal,
        )?;
        if !c.rate.is_finite() || c.rate < 8000.0 {
            return Err("Неверная частота аудиоустройства".into());
        }
        for stream in objects(
            c.device,
            kAudioDevicePropertyStreams,
            kAudioObjectPropertyScopeInput,
        )? {
            let fmt: AudioStreamBasicDescription = property(
                stream,
                kAudioStreamPropertyVirtualFormat,
                kAudioObjectPropertyScopeGlobal,
            )?;
            validate_stream_format(&fmt, c.rate)?;
        }
        Ok(c)
    }
    pub fn start(&mut self, sink: Sink) -> Result<()> {
        let health = sink.health.clone();
        self.sink = Some(Box::new(Mutex::new(Some(sink))));
        let context = &mut **self.sink.as_mut().unwrap() as *mut Mutex<Option<Sink>>;
        unsafe {
            check(
                AudioDeviceCreateIOProcID(
                    self.device,
                    Some(callback),
                    context.cast(),
                    NonNull::from(&mut self.io),
                ),
                "Создание записи",
            )?;
            check(AudioDeviceStart(self.device, self.io), "Запуск записи")?;
        }
        health.lock().unwrap().arm();
        Ok(())
    }
    pub fn stop(&mut self) -> Result<()> {
        let mut errors = Vec::new();
        // Wait for the current callback, then close the sender. Even a failed HAL
        // shutdown cannot keep the writer alive or access a freed Sink.
        if let Some(context) = &self.sink {
            context.lock().unwrap().take();
        }
        let mut callback_removed = true;
        unsafe {
            if self.io.is_some() {
                if let Err(e) = check(AudioDeviceStop(self.device, self.io), "Остановка записи")
                {
                    errors.push(e);
                }
                if let Err(e) = check(
                    AudioDeviceDestroyIOProcID(self.device, self.io),
                    "Закрытие аудиопотока",
                ) {
                    errors.push(e);
                    callback_removed = false;
                }
                self.io = None;
            }
            if let Some(context) = self.sink.take()
                && !callback_removed
            {
                let _ = Box::leak(context);
            }
            if self.device != 0 {
                if let Err(e) = check(
                    AudioHardwareDestroyAggregateDevice(self.device),
                    "Удаление временного входа",
                ) {
                    errors.push(e);
                }
                self.device = 0;
            }
            if self.tap != 0 {
                if let Err(e) = check(
                    AudioHardwareDestroyProcessTap(self.tap),
                    "Закрытие системного захвата",
                ) {
                    errors.push(e);
                }
                self.tap = 0;
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join(". "))
        }
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
unsafe extern "C-unwind" fn callback(
    _: u32,
    _: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _: NonNull<AudioTimeStamp>,
    _: NonNull<AudioBufferList>,
    _: NonNull<AudioTimeStamp>,
    context: *mut c_void,
) -> i32 {
    // HAL provides the variable-sized buffer list and keeps it valid for this call.
    unsafe {
        let context = &*(context.cast::<Mutex<Option<Sink>>>());
        let guard = context.lock().unwrap();
        let Some(sink) = guard.as_ref() else {
            return 0;
        };
        let list = input.as_ref();
        let buffers = slice::from_raw_parts(list.mBuffers.as_ptr(), list.mNumberBuffers as usize);
        sink.accept(copy_packet(buffers));
    }
    0
}
// Buffer pointers remain HAL-owned; callers guarantee Float32 and declared lengths.
unsafe fn copy_packet(buffers: &[AudioBuffer]) -> Packet {
    unsafe {
        let mut channels = Vec::new();
        for b in buffers {
            let n = b.mNumberChannels as usize;
            let frames = if n > 0 {
                b.mDataByteSize as usize / (4 * n)
            } else {
                0
            };
            if b.mData.is_null() || frames == 0 {
                channels.extend((0..n).map(|_| None));
                continue;
            }
            let samples = slice::from_raw_parts(b.mData.cast::<f32>(), frames * n);
            for channel in 0..n {
                channels.push(Some(
                    (0..frames)
                        .map(|frame| samples[frame * n + channel])
                        .collect(),
                ));
            }
        }
        Packet { channels }
    }
}

pub fn pcm(rate: f64) -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        mSampleRate: rate,
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
        mBytesPerPacket: 8,
        mFramesPerPacket: 1,
        mBytesPerFrame: 8,
        mChannelsPerFrame: 2,
        mBitsPerChannel: 32,
        mReserved: 0,
    }
}
pub struct Encoder {
    file: ExtAudioFileRef,
}
impl Encoder {
    pub fn create(path: &Path, rate: f64) -> Result<Self> {
        let url = CFURL::from_file_path(path).ok_or("Неверный путь записи")?;
        let mut format = AudioStreamBasicDescription {
            mSampleRate: rate,
            mFormatID: kAudioFormatMPEG4AAC,
            mChannelsPerFrame: 2,
            mFormatFlags: 0,
            mBytesPerPacket: 0,
            mFramesPerPacket: 1024,
            mBytesPerFrame: 0,
            mBitsPerChannel: 0,
            mReserved: 0,
        };
        let mut encoder = Self {
            file: ptr::null_mut(),
        };
        unsafe {
            check(
                ExtAudioFileCreateWithURL(
                    &url,
                    kAudioFileM4AType,
                    NonNull::from(&mut format),
                    ptr::null(),
                    0,
                    NonNull::from(&mut encoder.file),
                ),
                "Создание M4A",
            )?;
            let mut client = pcm(rate);
            check(
                ExtAudioFileSetProperty(
                    encoder.file,
                    kExtAudioFileProperty_ClientDataFormat,
                    size_of::<AudioStreamBasicDescription>() as u32,
                    NonNull::from(&mut client).cast(),
                ),
                "Формат PCM",
            )?;
        }
        Ok(encoder)
    }
    pub fn write(&mut self, samples: &[f32]) -> Result<()> {
        let mut list = AudioBufferList {
            mNumberBuffers: 1,
            mBuffers: [AudioBuffer {
                mNumberChannels: 2,
                mDataByteSize: std::mem::size_of_val(samples) as u32,
                mData: samples.as_ptr().cast_mut().cast(),
            }],
        };
        unsafe {
            check(
                ExtAudioFileWrite(
                    self.file,
                    (samples.len() / 2) as u32,
                    NonNull::from(&mut list),
                ),
                "Ошибка кодирования/записи M4A",
            )
        }
    }
    pub fn finish(&mut self) -> Result<()> {
        let file = std::mem::replace(&mut self.file, ptr::null_mut());
        if file.is_null() {
            return Ok(());
        }
        unsafe { check(ExtAudioFileDispose(file), "Завершение M4A") }
    }
}
impl Drop for Encoder {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

// Live-test fixture: opens only the installed virtual BlackHole device. It never
// switches defaults or opens an idle Bluetooth microphone.
#[cfg(test)]
pub struct ActiveInputProbe {
    device: u32,
    io: AudioDeviceIOProcID,
}
#[cfg(test)]
impl ActiveInputProbe {
    pub fn blackhole() -> Result<Self> {
        let device = inventory()?
            .into_iter()
            .find(|d| d.name == "BlackHole 2ch")
            .ok_or("BlackHole 2ch is not installed")?
            .id;
        let mut probe = Self { device, io: None };
        unsafe {
            check(
                AudioDeviceCreateIOProcID(
                    device,
                    Some(probe_callback),
                    ptr::null_mut(),
                    NonNull::from(&mut probe.io),
                ),
                "Probe input",
            )?;
            check(AudioDeviceStart(device, probe.io), "Start probe input")?;
        }
        Ok(probe)
    }
}
#[cfg(test)]
impl Drop for ActiveInputProbe {
    fn drop(&mut self) {
        unsafe {
            if self.io.is_some() {
                AudioDeviceStop(self.device, self.io);
                AudioDeviceDestroyIOProcID(self.device, self.io);
            }
        }
    }
}
#[cfg(test)]
unsafe extern "C-unwind" fn probe_callback(
    _: u32,
    _: NonNull<AudioTimeStamp>,
    _: NonNull<AudioBufferList>,
    _: NonNull<AudioTimeStamp>,
    output: NonNull<AudioBufferList>,
    _: NonNull<AudioTimeStamp>,
    _: *mut c_void,
) -> i32 {
    unsafe {
        let list = output.as_ref();
        for buffer in slice::from_raw_parts(list.mBuffers.as_ptr(), list.mNumberBuffers as usize) {
            if !buffer.mData.is_null() {
                ptr::write_bytes(buffer.mData.cast::<u8>(), 0, buffer.mDataByteSize as usize);
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn headset_clock_accepts_a_stereo_tap_with_a_different_virtual_rate() {
        let headset_io_rate = 16_000.0;
        let mut tap = pcm(48_000.0);
        validate_stream_format(&tap, headset_io_rate).unwrap();

        tap.mFormatFlags = kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked;
        assert!(validate_stream_format(&tap, headset_io_rate).is_err());
    }

    #[test]
    fn null_hal_data_is_missing_even_when_byte_size_is_nonzero() {
        let zeros = [0.0f32; 32];
        for missing in [0, 1] {
            let buffers: Vec<_> = (0..3)
                .map(|i| AudioBuffer {
                    mNumberChannels: 1,
                    mDataByteSize: 128,
                    mData: if i == missing {
                        ptr::null_mut()
                    } else {
                        zeros.as_ptr().cast_mut().cast()
                    },
                })
                .collect();
            let packet = unsafe { copy_packet(&buffers) };
            assert!(packet.channels[missing].is_none());
            assert_eq!(packet.channels[2].as_ref().unwrap(), &zeros);
        }
    }
    #[test]
    fn active_input_wins_but_idle_bluetooth_falls_back_and_ambiguity_is_rejected() {
        let devices = vec![
            Device {
                id: 1,
                name: "Mac".into(),
                transport: kAudioDeviceTransportTypeBuiltIn,
                inputs: 1,
            },
            Device {
                id: 2,
                name: "Headset".into(),
                transport: kAudioDeviceTransportTypeBluetooth,
                inputs: 1,
            },
            Device {
                id: 3,
                name: "BlackHole".into(),
                transport: kAudioDeviceTransportTypeVirtual,
                inputs: 2,
            },
        ];
        for (active, default, expected) in [
            (vec![], 2, 1),
            (vec![], 3, 1),
            (vec![2], 1, 2),
            (vec![3, 3], 1, 3),
        ] {
            assert_eq!(choose_input(&active, default, &devices).unwrap(), expected);
        }
        assert!(
            choose_input(&[1, 2], 1, &devices)
                .unwrap_err()
                .contains("Mac, Headset")
        );
        assert!(choose_input(&[], 2, &devices[1..]).is_err());
    }
}
