//! Native voice-message transmit panel: playlist persistence, playback state
//! and the recorder dialog state.
//!
//! The panel streams decoded WAV/FLAC files through the same TX audio path as
//! the microphone (see [`scu_audio::file_tx`]) and can record new messages to
//! 16 kHz mono WAV in the app config directory.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use scu_audio::clip::{probe_duration_ms, PreparedClip};
use scu_audio::file_tx::FileTx;
use scu_audio::preview::Preview;
use scu_audio::record::Recorder;
use serde::{Deserialize, Serialize};
use web_time::Instant;

use crate::paths;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlaylistEntry {
    pub path: String,
}

impl PlaylistEntry {
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_string_lossy().into_owned(),
        }
    }

    pub fn path_buf(&self) -> PathBuf {
        PathBuf::from(&self.path)
    }

    pub fn display_name(&self) -> String {
        self.path_buf()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.clone())
    }

    pub fn exists(&self) -> bool {
        self.path_buf().is_file()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Playlist {
    #[serde(default)]
    pub entries: Vec<PlaylistEntry>,
}

impl Playlist {
    fn path() -> Option<PathBuf> {
        Some(paths::config_dir()?.join("playlist.toml"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::path() else {
            return Self::default();
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        toml::from_str(&text).unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(path) = Self::path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = toml::to_string_pretty(self) {
            let _ = std::fs::write(path, text);
        }
    }
}

/// Directory holding recorded voice messages.
pub fn voice_dir() -> Option<PathBuf> {
    Some(paths::config_dir()?.join("voice"))
}

/// Turn a user-supplied recording name into a safe filename stem.
pub fn sanitize_name(name: &str) -> String {
    let mut out = String::new();
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            out.push(ch);
        } else if ch.is_ascii_whitespace() {
            out.push('-');
        }
    }
    while out.contains("--") {
        out = out.replace("--", "-");
    }
    out.trim_matches('-').to_ascii_lowercase()
}

/// Build a fresh path for a recording in the app voice directory.
pub fn new_recording_path(name: &str) -> Option<PathBuf> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis();
    let stem = sanitize_name(name);
    let file = if stem.is_empty() {
        format!("message-{stamp}.wav")
    } else {
        format!("{stem}-{stamp}.wav")
    };
    Some(voice_dir()?.join(file))
}

/// A transmission that is either waiting out the PTT lead-in or streaming.
pub enum PlaybackPhase {
    /// PTT was already keyed; wait this long before the first audio packet.
    LeadIn { until: Instant },
    /// Audio packets (plus the silence tail) are being emitted.
    Streaming(FileTx),
}

pub struct Playback {
    /// Playlist index being transmitted.
    pub index: usize,
    /// Prepared 16 kHz clip, moved into the worker once the lead-in ends.
    pub prepared: Option<PreparedClip>,
    pub phase: PlaybackPhase,
    /// Total clip frames (without the silence tail) for the progress bar.
    pub audio_frames: u64,
}

impl Playback {
    pub fn progress_fraction(&self) -> f32 {
        match &self.phase {
            PlaybackPhase::LeadIn { .. } => 0.0,
            PlaybackPhase::Streaming(tx) => tx.progress_fraction(),
        }
    }

    /// Total clip duration in milliseconds.
    pub fn duration_ms(&self) -> u64 {
        self.audio_frames * 1000 / scu_audio::clip::TX_SAMPLE_RATE as u64
    }
}

/// Local monitoring playback of one playlist entry (never keys the radio).
pub struct PreviewSession {
    pub index: usize,
    pub preview: Preview,
}

pub struct VoiceTxState {
    pub playlist: Playlist,
    /// Cached clip duration per playlist entry (parallel to `playlist.entries`).
    pub durations: Vec<Option<u64>>,
    pub playback: Option<Playback>,
    pub preview: Option<PreviewSession>,
    /// Playlist index whose removal is awaiting the keep/delete-file answer.
    pub pending_remove: Option<usize>,
    /// Transient status/error line shown at the top of the panel.
    pub status: String,
    /// Record-message dialog state.
    pub show_record_dialog: bool,
    pub record_device: Option<String>,
    pub record_name: String,
    pub recorder: Option<Recorder>,
    pub record_error: Option<String>,
}

impl VoiceTxState {
    pub fn new() -> Self {
        let playlist = Playlist::load();
        let durations = playlist
            .entries
            .iter()
            .map(|e| probe_duration_ms(&e.path_buf()))
            .collect();
        Self {
            playlist,
            durations,
            playback: None,
            preview: None,
            pending_remove: None,
            status: String::new(),
            show_record_dialog: false,
            record_device: None,
            record_name: String::new(),
            recorder: None,
            record_error: None,
        }
    }

    /// Append paths to the playlist (skipping duplicate paths). Returns how
    /// many entries were added.
    pub fn add_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> usize {
        let mut added = 0;
        for path in paths {
            if self
                .playlist
                .entries
                .iter()
                .any(|e| e.path == path.to_string_lossy())
            {
                continue;
            }
            let duration = probe_duration_ms(&path);
            self.playlist.entries.push(PlaylistEntry::new(&path));
            self.durations.push(duration);
            added += 1;
        }
        added
    }

    /// Add a single supported audio file (WAV/FLAC).
    pub fn add_audio_path(&mut self, path: PathBuf) -> bool {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "wav" | "wave" | "flac") {
            return false;
        }
        self.add_paths([path]) == 1
    }

    pub fn remove(&mut self, index: usize) {
        if index >= self.playlist.entries.len() {
            return;
        }
        self.playlist.entries.remove(index);
        if index < self.durations.len() {
            self.durations.remove(index);
        }
    }
}

/// Format a duration in milliseconds as `m:ss` (or `h:mm:ss` for long clips).
pub fn format_duration(ms: u64) -> String {
    let total_secs = ms / 1000;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hours = total_secs / 3600;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_recording_names() {
        assert_eq!(sanitize_name("CQ Call!"), "cq-call");
        assert_eq!(sanitize_name("  hello   world  "), "hello-world");
        assert_eq!(sanitize_name("a--b"), "a-b");
        assert_eq!(sanitize_name("///"), "");
    }

    #[test]
    fn formats_durations() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(5_400), "0:05");
        assert_eq!(format_duration(65_000), "1:05");
        assert_eq!(format_duration(3_665_000), "1:01:05");
    }

    #[test]
    fn playlist_round_trips_toml() {
        let playlist = Playlist {
            entries: vec![
                PlaylistEntry::new("/tmp/a.wav"),
                PlaylistEntry::new("/tmp/b.flac"),
            ],
        };
        let text = toml::to_string_pretty(&playlist).unwrap();
        let back: Playlist = toml::from_str(&text).unwrap();
        assert_eq!(playlist, back);
    }

    #[test]
    fn skips_duplicate_entries() {
        let mut state = VoiceTxState {
            playlist: Playlist::default(),
            durations: Vec::new(),
            playback: None,
            preview: None,
            pending_remove: None,
            status: String::new(),
            show_record_dialog: false,
            record_device: None,
            record_name: String::new(),
            recorder: None,
            record_error: None,
        };
        assert_eq!(state.add_paths([PathBuf::from("/nonexistent/a.wav")]), 1);
        assert_eq!(state.add_paths([PathBuf::from("/nonexistent/a.wav")]), 0);
        assert_eq!(state.playlist.entries.len(), 1);
        assert_eq!(state.durations.len(), 1);
        state.remove(0);
        assert!(state.playlist.entries.is_empty());
        assert!(state.durations.is_empty());
    }
}
