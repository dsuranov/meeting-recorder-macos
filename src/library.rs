use crate::engine::Result;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").expect("macOS home directory"))
}
fn legacy_setting(key: &str) -> Option<PathBuf> {
    let source = fs::read_to_string(home().join(".config/meetrec/config")).ok()?;
    let value = source
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(k, _)| k.trim() == key)?
        .1
        .trim()
        .trim_matches('"');
    let path = value
        .strip_prefix("~/")
        .map(|v| home().join(v))
        .unwrap_or_else(|| PathBuf::from(value));
    path.is_absolute().then_some(path)
}
pub fn root() -> PathBuf {
    legacy_setting("RECORDINGS_DIR").unwrap_or_else(|| home().join("Recordings/meetrec"))
}
pub fn model() -> Option<PathBuf> {
    legacy_setting("WHISPER_MODEL")
        .filter(|p| p.is_file())
        .or_else(|| {
            let mut files: Vec<_> = fs::read_dir(home().join(".local/share/whisper"))
                .ok()?
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension().is_some_and(|x| x == "bin")
                        && p.file_name()
                            .unwrap()
                            .to_string_lossy()
                            .starts_with("ggml-")
                })
                .collect();
            files.sort();
            files.into_iter().next()
        })
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub reminders: bool,
    pub auto_finish: bool,
    pub desktop: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            reminders: true,
            auto_finish: false,
            desktop: false,
        }
    }
}
fn preferences() -> PathBuf {
    home().join("Library/Application Support/Meeting Recorder/settings.json")
}
impl Settings {
    pub fn load() -> Result<Self> {
        match fs::read(preferences()) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.to_string()),
        }
    }
    pub fn save(self) -> Result<()> {
        let path = preferences();
        let parent = path.parent().unwrap();
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let temp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        serde_json::to_writer(&temp, &self).map_err(|e| e.to_string())?;
        temp.persist(path).map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[derive(Serialize)]
pub struct Record {
    pub path: PathBuf,
    title: String,
    modified: u64,
    bytes: u64,
    pub transcript: bool,
    partial: bool,
}
fn audio(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| !n.to_string_lossy().starts_with('.'))
        && path.extension().and_then(|v| v.to_str()).is_some_and(|s| {
            matches!(
                s.to_ascii_lowercase().as_str(),
                "m4a" | "wav" | "mp3" | "mp4" | "aac" | "mov" | "flac"
            )
        })
}
fn entries(path: &Path) -> Result<Vec<PathBuf>> {
    match fs::read_dir(path) {
        Ok(entries) => entries
            .map(|e| e.map(|x| x.path()).map_err(|e| e.to_string()))
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("{} — {e}", path.display())),
    }
}
pub fn scan(directory: &Path, desktop: Option<&Path>) -> Result<Vec<Record>> {
    let mut list = Vec::new();
    let mut add = |path: PathBuf, title: Option<String>| -> Result<()> {
        let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if !meta.is_file() {
            return Ok(());
        }
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let partial = stem.contains("-incomplete");
        let title = title.unwrap_or_else(|| stem.into_owned());
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|t| t.as_secs())
            .unwrap_or_default();
        list.push(Record {
            title,
            modified,
            bytes: meta.len(),
            transcript: path.with_extension("txt").is_file(),
            partial,
            path,
        });
        Ok(())
    };
    for p in entries(directory)? {
        let ty = fs::symlink_metadata(&p)
            .map_err(|e| e.to_string())?
            .file_type();
        if ty.is_file() && audio(&p) {
            add(p, None)?;
        } else if ty.is_dir() && !p.file_name().unwrap().to_string_lossy().starts_with('.') {
            let mut candidates: Vec<_> = entries(&p)?
                .into_iter()
                .filter(|x| audio(x) && fs::symlink_metadata(x).is_ok_and(|m| m.is_file()))
                .collect();
            candidates.sort_by_cached_key(|x| {
                (
                    x.file_stem().is_some_and(|s| s == "meeting"),
                    fs::metadata(x).map(|m| m.len()).unwrap_or(0),
                )
            });
            if let Some(path) = candidates.pop() {
                let meta: Option<serde_json::Value> = fs::read(p.join("meta.json"))
                    .ok()
                    .and_then(|b| serde_json::from_slice(&b).ok());
                let title = meta
                    .as_ref()
                    .and_then(|v| v["title"].as_str())
                    .unwrap_or_else(|| p.file_name().unwrap().to_str().unwrap_or("Встреча"));
                add(path, Some(title.to_owned()))?;
            }
        }
    }
    if let Some(desktop) = desktop
        && desktop != directory
    {
        for p in entries(desktop)? {
            if p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("Meeting-")
                && p.extension().is_some_and(|v| v == "m4a")
            {
                add(p, None)?;
            }
        }
    }
    list.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| b.path.cmp(&a.path))
    });
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn library_finds_both_versions_excluding_unfinished_or_unrelated_audio() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("library");
        let desktop = d.path().join("desktop");
        fs::create_dir_all(root.join("old")).unwrap();
        fs::create_dir(&desktop).unwrap();
        for p in [
            root.join("Meeting-new-incomplete.m4a"),
            root.join(".pending.partial.m4a"),
            root.join("old/meeting.m4a"),
            root.join("old/input.wav"),
            desktop.join("Meeting-previous.m4a"),
            desktop.join("personal.m4a"),
        ] {
            fs::write(p, b"audio").unwrap();
        }
        fs::write(root.join("old/meta.json"), br#"{"title":"Design review"}"#).unwrap();
        let list = scan(&root, Some(&desktop)).unwrap();
        assert_eq!(list.len(), 3);
        assert!(
            list.iter()
                .any(|r| r.path.ends_with("old/meeting.m4a") && r.title == "Design review")
        );
        assert!(list.iter().any(|r| r.partial));
        assert!(
            list.iter()
                .any(|r| r.path == desktop.join("Meeting-previous.m4a"))
        );
    }
}
