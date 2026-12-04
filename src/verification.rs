//! These tests use actual Apple's AAC encoder and independently decode with FFmpeg.
//! FFmpeg is test-only; the installed app does not use it to capture or decode audio.
use crate::engine::{Packet, Writer};
use std::{
    path::{Path, PathBuf},
    process::Command,
};
fn directory() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/verification")
        .join(objc2_foundation::NSUUID::new().UUIDString().to_string());
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
fn signal(rate: usize, frames: usize, hz: f32) -> Vec<f32> {
    (0..frames)
        .map(|i| 0.2 * (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin())
        .collect()
}
fn packet(rate: usize) -> Packet {
    Packet {
        channels: [997.0, 1499.0, 2203.0]
            .map(|hz| Some(signal(rate, rate / 10, hz)))
            .to_vec(),
    }
}
fn decode(path: &Path, rate: usize) -> Vec<f32> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args([
            "-f",
            "f32le",
            "-acodec",
            "pcm_f32le",
            "-ac",
            "2",
            "-ar",
            &rate.to_string(),
            "-",
        ])
        .output()
        .expect("FFmpeg is required for independent M4A verification");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
        .collect()
}
// Each packet starts at zero, so measure one packet away from AAC boundaries.
fn amplitude(samples: &[f32], rate: usize, channel: usize, hz: f64) -> f64 {
    let frames = rate / 10;
    let start = rate / 2;
    let (mut re, mut im) = (0.0, 0.0);
    for frame in 0..frames {
        let phase = std::f64::consts::TAU * hz * frame as f64 / rate as f64;
        let value = samples[(start + frame) * 2 + channel] as f64;
        re += value * phase.cos();
        im += value * phase.sin();
    }
    2.0 * (re * re + im * im).sqrt() / frames as f64
}
#[test]
fn decoded_m4a_preserves_mic_and_stereo_and_omits_pause() {
    for rate in [16000, 44100, 48000] {
        let dir = directory();
        let (writer, sink) = Writer::start(&dir, "Meeting-test", rate as f64, 1).unwrap();
        for _ in 0..10 {
            sink.accept(packet(rate));
        }
        sink.health.lock().unwrap().paused = true;
        for _ in 0..10 {
            sink.accept(Packet {
                channels: vec![Some(signal(rate, rate / 10, 3179.0)); 3],
            });
        }
        sink.health.lock().unwrap().paused = false;
        for _ in 0..10 {
            sink.accept(packet(rate));
        }
        drop(sink);
        let path = writer.finish(false).unwrap();
        let decoded = decode(&path, rate);
        assert!(
            (decoded.len() as f64 / 2.0 / rate as f64 - 2.0).abs() < 0.05,
            "pause leaked into duration"
        );
        for channel in 0..2 {
            for hz in [997.0, [1499.0, 2203.0][channel]] {
                assert!(
                    amplitude(&decoded, rate, channel, hz) > 0.07,
                    "missing {hz} on {channel}"
                );
            }
            assert!(
                amplitude(&decoded, rate, channel, [2203.0, 1499.0][channel]) < 0.02,
                "stereo collapsed"
            );
            assert!(
                maximum_amplitude(&decoded, rate, channel, 3179.0) < 0.01,
                "pause leaked into audio"
            );
        }
        println!(
            "PASS rate={rate} duration={:.3} markers=997mic/1499L/2203R pause3179=absent {}",
            decoded.len() as f64 / 2.0 / rate as f64,
            path.display()
        );
    }
}
#[test]
fn source_loss_publishes_readable_visible_incomplete_without_overwriting_recordings() {
    for missing in [0, 1] {
        let dir = directory();
        let existing = dir.join("Meeting-test-incomplete.m4a");
        std::fs::write(&existing, b"existing recording").unwrap();
        let (writer, sink) = Writer::start(&dir, "Meeting-test", 48000.0, 1).unwrap();
        for _ in 0..10 {
            sink.accept(packet(48000));
        }
        let mut interrupted = packet(48000);
        interrupted.channels[missing] = None;
        for _ in 0..5 {
            sink.accept(interrupted.clone());
        }
        drop(sink);
        let path = writer.finish(true).unwrap();
        let decoded = decode(&path, 48000);
        assert_eq!(path.file_name().unwrap(), "Meeting-test-incomplete-2.m4a");
        assert_eq!(std::fs::read(existing).unwrap(), b"existing recording");
        assert!(decoded.len() >= 48000 * 2, "available part was lost");
        assert!(amplitude(&decoded, 48000, 0, 997.0) > 0.07);
    }
}
#[test]
fn valid_silence_is_saved_as_decodable_audio() {
    let dir = directory();
    let (writer, sink) = Writer::start(&dir, "Silence", 48000.0, 1).unwrap();
    sink.accept(Packet {
        channels: vec![Some(vec![0.0; 48000]); 3],
    });
    drop(sink);
    let decoded = decode(&writer.finish(false).unwrap(), 48000);
    assert!(decoded.len() >= 48000 * 2 && decoded.iter().all(|v| v.abs() < 0.0001));
}
#[test]
fn zero_frames_are_not_published() {
    let dir = directory();
    let (writer, sink) = Writer::start(&dir, "Empty", 48000.0, 1).unwrap();
    drop(sink);
    assert!(writer.finish(false).is_err());
    assert!(!dir.join("Empty.m4a").exists());
}
#[test]
fn file_creation_errors_are_returned_before_capture() {
    let dir = directory();
    let blocked = dir.join("file");
    std::fs::write(&blocked, b"file").unwrap();
    assert!(Writer::start(&blocked, "Failed", 48000.0, 1).is_err());
}

fn maximum_amplitude(samples: &[f32], rate: usize, channel: usize, hz: f64) -> f64 {
    let window = rate / 10;
    samples
        .chunks_exact(window * 2)
        .map(|block| {
            let (mut re, mut im) = (0.0, 0.0);
            for frame in 0..window {
                let phase = std::f64::consts::TAU * hz * frame as f64 / rate as f64;
                let value = block[frame * 2 + channel] as f64;
                re += value * phase.cos();
                im += value * phase.sin();
            }
            2.0 * re.hypot(im) / window as f64
        })
        .fold(0.0, f64::max)
}

fn command(program: &str, args: &[&str]) -> String {
    let output = Command::new(program).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{program}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}
fn ui(args: &[&str]) -> String {
    let mut all = vec!["computer"];
    all.extend_from_slice(args);
    all.extend_from_slice(&["--app", "local.denis.meetingrecorder", "--json"]);
    if args[0] != "wait" {
        all.push("--no-screenshot");
        if args[0] == "click" {
            all.push("--full-tree");
        }
    }
    let value: serde_json::Value = serde_json::from_str(&command(
        &std::env::var("ORCA_CLI_COMMAND").unwrap_or_else(|_| "orca".into()),
        &all,
    ))
    .unwrap();
    assert_eq!(value["ok"], true, "{value}");
    if args[0] == "wait" {
        return ui(&["get-app-state"]);
    }
    value["result"]["snapshot"]["treeText"]
        .as_str()
        .unwrap_or("")
        .to_owned()
}
fn click(tree: &str, title: &str) -> String {
    let line = tree
        .lines()
        .find(|line| {
            line.trim().ends_with(&format!("button {title}")) && !line.contains("disabled")
        })
        .unwrap_or_else(|| panic!("No enabled {title}: {tree}"));
    let index = line.split_whitespace().next().unwrap();
    ui(&["click", "--element-index", index])
}

#[test]
#[ignore = "explicit live acceptance: installed app, microphone permission, Orca and FFmpeg; produces short recordings in the library"]
fn live_app_record_pause_resume_stop_restart_and_close() {
    let dir = directory();
    let marker = dir.join("system.wav");
    let paused_marker = dir.join("pause.wav");
    for (path, source) in [
        (
            &marker,
            "aevalsrc=0.06*sin(2*PI*1499*t)|0.06*sin(2*PI*2203*t):s=48000:d=1",
        ),
        (
            &paused_marker,
            "aevalsrc=0.1*sin(2*PI*3179*t)|0.1*sin(2*PI*3179*t):s=48000:d=1",
        ),
    ] {
        command(
            "ffmpeg",
            &[
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                source,
                "-y",
                path.to_str().unwrap(),
            ],
        );
    }
    let root = crate::library::root();
    let files_before: std::collections::HashSet<_> = crate::library::scan(&root, None)
        .unwrap()
        .into_iter()
        .map(|r| r.path)
        .collect();
    let before_volume = command("osascript", &["-e", "get volume settings"]);
    let before_output = crate::native::number(
        1,
        objc2_core_audio::kAudioHardwarePropertyDefaultOutputDevice,
    )
    .unwrap();
    let tree = ui(&["get-app-state"]);
    let _ = click(&tree, "Начать запись");
    struct QuitOnExit;
    impl Drop for QuitOnExit {
        fn drop(&mut self) {
            let _ = Command::new("osascript").args(["-e", "if application id \"local.denis.meetingrecorder\" is running then tell application id \"local.denis.meetingrecorder\" to quit"]).output();
        }
    }
    let _guard = QuitOnExit;
    let ready = ui(&["wait", "--text", "00:02", "--timeout", "20000"]);
    assert!(ready.contains("Идёт запись"));
    let _ = click(&ready, "Пауза");
    let pause = ui(&["wait", "--enabled", "Продолжить", "--timeout", "5000"]);
    assert!(pause.contains("Пауза"));
    command("afplay", &[paused_marker.to_str().unwrap()]);
    let paused = ui(&["get-app-state"]);
    let clock = |t: &str| {
        t.lines()
            .flat_map(|line| line.split_whitespace())
            .find(|s| s.len() == 8 && s.as_bytes()[2] == b':' && s.as_bytes()[5] == b':')
            .unwrap()
            .to_owned()
    };
    assert_eq!(
        clock(&pause),
        clock(&paused),
        "recording clock moved during pause"
    );
    let _ = click(&paused, "Продолжить");
    command("afplay", &[marker.to_str().unwrap()]);
    let recording = ui(&["get-app-state"]);
    assert!(recording.contains("Идёт запись"));
    let _ = click(&recording, "Сохранить запись");
    let saved = ui(&["wait", "--text", "Запись сохранена", "--timeout", "10000"]);
    let mut created: Vec<_> = crate::library::scan(&root, None)
        .unwrap()
        .into_iter()
        .map(|r| r.path)
        .filter(|p| !files_before.contains(p))
        .collect();
    assert_eq!(created.len(), 1);
    let path = created.pop().unwrap();
    let samples = decode(&path, 48000);
    for (channel, hz) in [(0, 1499.0), (1, 2203.0)] {
        let expected = maximum_amplitude(&samples, 48000, channel, hz);
        let crosstalk = maximum_amplitude(&samples, 48000, 1 - channel, hz);
        assert!(
            expected > 0.015 && expected > crosstalk * 2.0,
            "stereo system marker missing: {expected}, cross={crosstalk}"
        );
        assert!(
            maximum_amplitude(&samples, 48000, channel, 3179.0) < 0.003,
            "paused marker present"
        );
    }
    // Before the first test playback, only the built-in microphone can supply sound.
    let first_second_rms = (samples[..96000]
        .iter()
        .map(|v| (*v as f64).powi(2))
        .sum::<f64>()
        / 96000.0)
        .sqrt();
    println!(
        "LIVE saved={} duration={:.3} initialRMS={first_second_rms:.7}",
        path.display(),
        samples.len() as f64 / 96000.0
    );
    let recordings = path.parent().unwrap();
    let before: std::collections::HashSet<_> = std::fs::read_dir(recordings)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    let _ = click(&saved, "Начать запись");
    let _ = ui(&["wait", "--text", "00:02", "--timeout", "10000"]);
    // Apple Events acknowledge Quit before AppKit finishes termination. Inspect the library after exit.
    command(
        "osascript",
        &[
            "-e",
            r#"tell application id "local.denis.meetingrecorder" to quit
set deadline to (current date) + 10
repeat while application id "local.denis.meetingrecorder" is running
    if (current date) > deadline then error "Recorder did not quit"
    delay 0.1
end repeat"#,
        ],
    );
    let new: Vec<_> = std::fs::read_dir(recordings)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            !before.contains(p)
                && p.extension().is_some_and(|s| s == "m4a")
                && !p.file_name().unwrap().to_string_lossy().starts_with('.')
        })
        .collect();
    assert_eq!(new.len(), 1, "normal close did not publish exactly one M4A");
    assert!(!decode(&new[0], 48000).is_empty());
    assert_eq!(
        crate::native::number(
            1,
            objc2_core_audio::kAudioHardwarePropertyDefaultOutputDevice
        )
        .unwrap(),
        before_output
    );
    assert_eq!(
        command("osascript", &["-e", "get volume settings"]),
        before_volume
    );
    println!(
        "LIVE restart+quit={} output={before_output} {before_volume}",
        new[0].display()
    );
}

#[test]
#[ignore = "explicit live acceptance: opens BlackHole input in this test process and records 2 seconds in the installed app"]
fn live_app_selects_another_process_active_blackhole_input() {
    let original_output = crate::native::number(
        1,
        objc2_core_audio::kAudioHardwarePropertyDefaultOutputDevice,
    )
    .unwrap();
    let _probe = crate::native::ActiveInputProbe::blackhole().unwrap();
    let tree = ui(&["get-app-state"]);
    let _ = click(&tree, "Начать запись");
    let selected = ui(&["wait", "--text", "BlackHole 2ch", "--timeout", "10000"]);
    assert!(selected.contains("Идёт запись"), "{selected}");
    let recording = ui(&["wait", "--text", "00:02", "--timeout", "10000"]);
    let _ = click(&recording, "Сохранить запись");
    let saved = ui(&["wait", "--text", "Запись сохранена", "--timeout", "10000"]);
    assert_eq!(
        crate::native::number(
            1,
            objc2_core_audio::kAudioHardwarePropertyDefaultOutputDevice
        )
        .unwrap(),
        original_output
    );
    println!("ACTIVE INPUT PASS: {saved}");
}
