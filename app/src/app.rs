//! The egui application: connection, rig controls, audio, spectrum, waterfall.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use web_time::Instant;

#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

use eframe::egui;
#[cfg(not(target_arch = "wasm32"))]
use scu_audio::clip::decode_file;
#[cfg(not(target_arch = "wasm32"))]
use scu_audio::file_tx::FileTx;
use scu_audio::input::{MicConfig, MicInput, TxAudioSink};
use scu_audio::output::{AudioOutput, AudioSink};
#[cfg(not(target_arch = "wasm32"))]
use scu_audio::preview::Preview;
#[cfg(not(target_arch = "wasm32"))]
use scu_audio::record::Recorder;
#[cfg(not(target_arch = "wasm32"))]
use scu_audio::vox::{Vox, VoxConfig};
use scu_cat::{
    self, Agc, MeterKind, Mode, Preamp, RadioModel, RoofingFilter, ScopeCenter, ScopeMode,
};
use scu_client::{ConnectConfig, Event, ScuClient, ScuHandle};
use scu_scope::Colormap;
#[cfg(not(target_arch = "wasm32"))]
use scu_wavelog::{default_qsy_mode, mode_from_wavelog, DxSpot, QsyRequest, WavelogRadioSnapshot};
use serde::{Deserialize, Serialize};

#[cfg(not(target_arch = "wasm32"))]
use crate::antenna::{self, AntennaAction, AntennaConfig};
#[cfg(not(target_arch = "wasm32"))]
use crate::hotkeys;
use crate::layout::{self, LayoutsFile, Pane};
use crate::meter::{scale_for, LinearMeter};
use crate::shortcuts;
use crate::theme;
#[cfg(not(target_arch = "wasm32"))]
use crate::voicetx::{
    format_duration, new_recording_path, Playback, PlaybackPhase, PreviewSession,
};
use crate::waterfall::Waterfall;
use crate::widgets;
#[cfg(not(target_arch = "wasm32"))]
use crate::widgets::{Icon, IconButton};

#[cfg(not(target_arch = "wasm32"))]
use crate::cat_server::CatServerState;

#[cfg(not(target_arch = "wasm32"))]
#[path = "dx_table.rs"]
mod dx_table;
#[cfg(not(target_arch = "wasm32"))]
#[path = "swl_table.rs"]
mod swl_table;

/// Messages from the background session engine to the UI.
enum EngineMsg {
    Handle(ScuHandle),
    Event(Event),
    Failed(String),
    Stopped,
}

/// A modal prompt for naming a layout: either saving the current tree as a new
/// preset, or renaming an existing one (by id).
#[derive(Clone)]
enum LayoutPrompt {
    SaveAs,
    Rename(String),
}

/// UI preferences, persisted separately from the connection config.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    /// RM indices (`MeterKind::from_rm_index`) shown in the side rail.
    #[serde(default = "default_visible_meters")]
    pub visible_meters: Vec<u8>,
    #[serde(default = "default_true")]
    pub show_cat_console: bool,
    /// Start the external CAT server (native rigctld endpoint) alongside the session.
    #[serde(default)]
    pub cat_server_enabled: bool,
    #[serde(default = "default_rigctld_port")]
    pub cat_server_port: u16,
    /// Let rigctld clients change the radio's VFO selection and split state.
    /// Off by default: needed only for WSJT-X *Split Operation: Rig*.
    #[serde(default)]
    pub cat_server_split_control: bool,
    /// Route RX to a loopback device for external software.
    #[serde(default)]
    pub rx_stream_enabled: bool,
    #[serde(default)]
    pub rx_stream_device: Option<String>,
    /// Use the loopback TX preset instead of the local-microphone preset.
    #[serde(default)]
    pub tx_stream_enabled: bool,
    /// Automatically select the TX source from the operating mode: microphone
    /// for USB, loopback for the DATA modes.
    #[serde(default = "default_true")]
    pub follow_mode_tx_source: bool,
    #[serde(default)]
    pub tx_stream_device: Option<String>,
    /// Capture gain for the loopback TX preset.
    #[serde(default = "default_mic_capture_gain")]
    pub tx_stream_gain: f32,
    /// Voice-operated transmit.
    #[serde(default)]
    pub vox_enabled: bool,
    #[serde(default = "default_vox_threshold")]
    pub vox_threshold: u16,
    #[serde(default = "default_vox_attack")]
    pub vox_attack_ms: u32,
    #[serde(default = "default_vox_hang")]
    pub vox_hang_ms: u32,
    /// Active colour palette.
    #[serde(default)]
    pub theme_kind: theme::ThemeKind,
    /// UI zoom step (fonts, spacing, hit targets).
    #[serde(default)]
    pub ui_scale: theme::UiScale,
    /// Boosts contrast for low-vision use.
    #[serde(default)]
    pub high_contrast: bool,
    /// Enlarges control hit targets for easier pointing.
    #[serde(default)]
    pub large_targets: bool,
    /// Console log verbosity.
    #[serde(default)]
    pub log_level: LogLevel,
    /// Local playback volume (`0.0..=1.5`).
    #[serde(default = "default_volume")]
    pub volume: f32,
    /// Show the radio microphone gain control in the Operate pane.
    #[serde(default = "default_true")]
    pub show_tx_mic_gain: bool,
    /// Silence local RX playback.
    #[serde(default)]
    pub muted: bool,
    /// Local playback output device (`None` = system default).
    #[serde(default)]
    pub rx_device: Option<String>,
    /// Route channel 1 to the right output instead of duplicating to both.
    #[serde(default)]
    pub stereo: bool,
    /// Capture gain for the local-microphone TX preset.
    #[serde(default = "default_mic_capture_gain")]
    pub mic_gain: f32,
    /// Local-microphone TX preset device (`None` = system default).
    #[serde(default)]
    pub mic_device: Option<String>,
    /// Tuning step used by the frequency editors and step buttons.
    #[serde(default = "default_freq_step")]
    pub freq_step_hz: u64,
    /// Keep the radio scope centered on the active VFO.
    #[serde(default = "default_true")]
    pub follow_vfo: bool,
    /// Show the spectrum trace in the panadapter.
    #[serde(default = "default_true")]
    pub show_spectrum: bool,
    /// Show the waterfall in the panadapter.
    #[serde(default = "default_true")]
    pub show_waterfall: bool,
    /// Waterfall colour palette.
    #[serde(default = "default_colormap")]
    pub waterfall_colormap: Colormap,
    /// Waterfall magnitude clamped to the colormap floor.
    #[serde(default = "default_black_level")]
    pub waterfall_black_level: f32,
    /// Waterfall contrast gain above the black level.
    #[serde(default = "default_waterfall_gain")]
    pub waterfall_gain: f32,
    /// Fraction of the panadapter body given to the spectrum trace when both
    /// the spectrum and the waterfall are visible.
    #[serde(default = "default_panadapter_split")]
    pub panadapter_split: f32,
    /// Drive an external LAN antenna switch from the Operate pane.
    #[serde(default)]
    pub antenna_enabled: bool,
    /// Host name or IP of the antenna switch.
    #[serde(default = "default_antenna_host")]
    pub antenna_host: String,
    /// HTTP port of the antenna switch.
    #[serde(default = "default_antenna_port")]
    pub antenna_port: u16,
    /// HTTP basic-auth user for the antenna switch.
    #[serde(default)]
    pub antenna_username: String,
    /// HTTP basic-auth password for the antenna switch.
    #[serde(default)]
    pub antenna_password: String,
    /// Number of antenna ports on the switch.
    #[serde(default = "default_antenna_ports")]
    pub antenna_ports: u8,
    /// How often to read the switch state, in seconds.
    #[serde(default = "default_antenna_poll_secs")]
    pub antenna_poll_secs: u32,
    /// Publish radio status to Wavelog and optionally accept its QSY callbacks.
    #[serde(default)]
    pub wavelog_enabled: bool,
    /// Full Wavelog URL including `/index.php`.
    #[serde(default)]
    pub wavelog_url: String,
    /// Wavelog v1 API key or v2 `wl2_…` token.
    #[serde(default)]
    pub wavelog_key: String,
    /// Radio row name in Wavelog's Hardware Interfaces.
    #[serde(default = "default_wavelog_radio_name")]
    pub wavelog_radio_name: String,
    /// Accept Wavelog's loopback HTTP click-to-tune callbacks.
    #[serde(default = "default_true")]
    pub wavelog_qsy_enabled: bool,
    /// Loopback port for Wavelog's QSY callback.
    #[serde(default = "default_wavelog_qsy_port")]
    pub wavelog_qsy_port: u16,
    /// Also change the radio mode on a Wavelog QSY request.
    #[serde(default = "default_true")]
    pub wavelog_set_mode_on_qsy: bool,
    /// Overlay DX cluster spots fetched from Wavelog's DX cache on the panadapter.
    #[serde(default)]
    pub dx_overlay_enabled: bool,
    /// Base URL of the DX cluster cache (Wavelog's `dxcache_url`).
    #[serde(default = "default_dx_cache_url")]
    pub dx_cache_url: String,
    /// Hide spots older than this many minutes (`0` = no limit).
    #[serde(default = "default_dx_max_age_minutes")]
    pub dx_max_age_minutes: u32,
    /// How often to poll the DX cluster cache, in seconds.
    #[serde(default = "default_dx_poll_secs")]
    pub dx_poll_secs: u32,
    /// Show callsign labels above DX spot markers.
    #[serde(default = "default_true")]
    pub dx_show_labels: bool,
    /// Last inner size of the popped-out DX Cluster window.
    #[serde(default)]
    pub dx_popout_size: Option<[f32; 2]>,
    /// UI scale for the popped-out DX Cluster window (1.0 = 100%).
    #[serde(default = "default_dx_popout_scale")]
    pub dx_popout_scale: f32,
    /// URL template of the EiBi shortwave schedule CSV (`{season}` expands to
    /// the current broadcast season code, e.g. `b26`).
    #[serde(default = "default_swl_schedule_url")]
    pub swl_schedule_url: String,
    /// How often to refresh the shortwave schedule, in minutes.
    #[serde(default = "default_swl_refresh_minutes")]
    pub swl_refresh_minutes: u32,
    /// Last inner size of the popped-out SWL window.
    #[serde(default)]
    pub swl_popout_size: Option<[f32; 2]>,
    /// UI scale for the popped-out SWL window (1.0 = 100%).
    #[serde(default = "default_swl_popout_scale")]
    pub swl_popout_scale: f32,
    /// System-wide PTT/MOX shortcut, in canonical `global-hotkey` form
    /// (`"alt+KeyP"`, `"F13"`, ...). `None` disables it.
    #[serde(default)]
    pub ptt_hotkey: Option<String>,
    /// Connect to the radio automatically when the app starts.
    #[serde(default)]
    pub auto_connect: bool,
    /// Playback gain for voice-message files.
    #[serde(default = "default_mic_capture_gain")]
    pub voice_tx_gain: f32,
    /// PTT lead-in before the first voice-message packet (ms).
    #[serde(default = "default_voice_lead_ms")]
    pub voice_tx_lead_ms: u32,
    /// Silence tail after the last voice-message packet (ms).
    #[serde(default = "default_voice_tail_ms")]
    pub voice_tx_tail_ms: u32,
    /// Last main-window inner size, in UI points.
    #[serde(default)]
    pub window_size: Option<[f32; 2]>,
    /// Whether the main window was maximized when last seen.
    #[serde(default)]
    pub window_maximized: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            visible_meters: default_visible_meters(),
            show_cat_console: true,
            cat_server_enabled: false,
            cat_server_port: default_rigctld_port(),
            cat_server_split_control: false,
            rx_stream_enabled: false,
            rx_stream_device: None,
            tx_stream_enabled: false,
            follow_mode_tx_source: true,
            tx_stream_device: None,
            tx_stream_gain: default_mic_capture_gain(),
            vox_enabled: false,
            vox_threshold: default_vox_threshold(),
            vox_attack_ms: default_vox_attack(),
            vox_hang_ms: default_vox_hang(),
            theme_kind: theme::ThemeKind::default(),
            ui_scale: theme::UiScale::default(),
            high_contrast: false,
            large_targets: false,
            log_level: LogLevel::default(),
            volume: default_volume(),
            show_tx_mic_gain: true,
            muted: false,
            rx_device: None,
            stereo: false,
            mic_gain: default_mic_capture_gain(),
            mic_device: None,
            freq_step_hz: default_freq_step(),
            follow_vfo: true,
            show_spectrum: true,
            show_waterfall: true,
            waterfall_colormap: default_colormap(),
            waterfall_black_level: default_black_level(),
            waterfall_gain: default_waterfall_gain(),
            panadapter_split: default_panadapter_split(),
            antenna_enabled: false,
            antenna_host: default_antenna_host(),
            antenna_port: default_antenna_port(),
            antenna_username: String::new(),
            antenna_password: String::new(),
            antenna_ports: default_antenna_ports(),
            antenna_poll_secs: default_antenna_poll_secs(),
            wavelog_enabled: false,
            wavelog_url: String::new(),
            wavelog_key: String::new(),
            wavelog_radio_name: default_wavelog_radio_name(),
            wavelog_qsy_enabled: true,
            wavelog_qsy_port: default_wavelog_qsy_port(),
            wavelog_set_mode_on_qsy: true,
            dx_overlay_enabled: false,
            dx_cache_url: default_dx_cache_url(),
            dx_max_age_minutes: default_dx_max_age_minutes(),
            dx_poll_secs: default_dx_poll_secs(),
            dx_show_labels: true,
            dx_popout_size: None,
            dx_popout_scale: default_dx_popout_scale(),
            swl_schedule_url: default_swl_schedule_url(),
            swl_refresh_minutes: default_swl_refresh_minutes(),
            swl_popout_size: None,
            swl_popout_scale: default_swl_popout_scale(),
            ptt_hotkey: None,
            auto_connect: false,
            voice_tx_gain: default_mic_capture_gain(),
            voice_tx_lead_ms: default_voice_lead_ms(),
            voice_tx_tail_ms: default_voice_tail_ms(),
            window_size: None,
            window_maximized: false,
        }
    }
}

fn default_voice_lead_ms() -> u32 {
    300
}

fn default_voice_tail_ms() -> u32 {
    250
}

fn default_vox_threshold() -> u16 {
    scu_audio::vox::VoxConfig::default().threshold
}

fn default_vox_attack() -> u32 {
    scu_audio::vox::VoxConfig::default().attack_ms
}

fn default_vox_hang() -> u32 {
    scu_audio::vox::VoxConfig::default().hang_ms
}

fn default_rigctld_port() -> u16 {
    4532
}

fn default_wavelog_radio_name() -> String {
    "SCU-LAN10".into()
}

fn default_wavelog_qsy_port() -> u16 {
    54321
}

fn default_dx_cache_url() -> String {
    "https://dxc.wavelog.org/dxcache".into()
}

fn default_dx_max_age_minutes() -> u32 {
    60
}

fn default_dx_poll_secs() -> u32 {
    30
}

fn default_dx_popout_scale() -> f32 {
    1.0
}

fn default_swl_schedule_url() -> String {
    "http://www.eibispace.de/dx/sked-{season}.csv".into()
}

fn default_swl_refresh_minutes() -> u32 {
    360
}

fn default_swl_popout_scale() -> f32 {
    1.0
}

/// Scale presets offered in the DX Cluster popout window.
#[cfg(not(target_arch = "wasm32"))]
const DX_POPOUT_SCALES: [f32; 7] = [0.7, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5];

fn default_volume() -> f32 {
    1.0
}

fn default_mic_capture_gain() -> f32 {
    1.0
}

fn default_freq_step() -> u64 {
    1_000
}

fn default_colormap() -> Colormap {
    Colormap::Turbo
}

fn default_black_level() -> f32 {
    0.30
}

fn default_waterfall_gain() -> f32 {
    1.4
}

fn default_panadapter_split() -> f32 {
    SPECTRUM_SHARE
}

fn default_antenna_host() -> String {
    "192.168.1.165".into()
}

fn default_antenna_port() -> u16 {
    80
}

fn default_antenna_ports() -> u8 {
    6
}

fn default_antenna_poll_secs() -> u32 {
    60
}

fn default_visible_meters() -> Vec<u8> {
    METER_INDICES.to_vec()
}

fn default_true() -> bool {
    true
}

/// RM meter indices offered by the FTDX10 (`RM3` ..= `RM9`).
const METER_INDICES: [u8; 7] = [3, 4, 5, 6, 7, 8, 9];

/// Settle time allowed after a VFO switch before the per-VFO state is re-read.
/// The radio broadcasts crossed pre/post-switch values during this window.
const VFO_SWITCH_SETTLE: Duration = Duration::from_millis(300);

/// On-screen width, in pixels, at which the passband indicator turns green.
/// Below this it is drawn amber, echoing kiwisdr's "zoomed in enough" cue.
const PASSBAND_GREEN_MIN_PX: f32 = 40.0;

/// Height of the frequency ribbon drawn above the waterfall, in pixels.
const SCALE_BAR_H: f32 = 34.0;

/// Horizontal hit radius, in pixels, around a DX spot marker.
#[cfg(not(target_arch = "wasm32"))]
const DX_SPOT_HIT_PX: f32 = 7.0;

/// The raw scope sweep covers about 7.5% more RF bandwidth than the span
/// reported by `SS05`. Measured with the radio in waterfall/CENTER mode and
/// `SCOPE CTR = CARRIER`: a known 7.074 MHz signal at a 7.030 MHz VFO and
/// reported 100 kHz span appears at a raw +40.9 kHz position.
///
/// Keep this a uniform scale until measurements at several positions and spans
/// establish a reproducible non-linear response.
const SCOPE_AXIS_SCALE: f64 = 1.075;

fn scope_axis_span_hz(reported_span_hz: f64) -> f64 {
    reported_span_hz * SCOPE_AXIS_SCALE
}

/// Default fraction of the panadapter body given to the spectrum trace when
/// both the spectrum and the waterfall are visible.
const SPECTRUM_SHARE: f32 = 0.38;

/// Base delay before the first automatic reconnect attempt.
const RECONNECT_BASE_DELAY_SECS: u64 = 1;

/// Maximum delay between automatic reconnect attempts.
const RECONNECT_MAX_DELAY_SECS: u64 = 30;

/// Settle time after the radio reports it has powered on before reconnecting.
///
/// The SCU-LAN10 accepts the session handshake while the transceiver is off,
/// but its AUDIO/SCOPE channel setup is not applied. Re-establishing the
/// session once the radio answers gives those channels a fresh handshake.
const POWER_ON_RECONNECT_DELAY: Duration = Duration::from_millis(2000);

/// Tracks when a live session was established while the radio was off.
///
/// A session opened against a powered-down transceiver still authenticates
/// and keeps its CAT/keepalive channel alive, but never receives audio or
/// scope until it is re-established after the radio powers up.
#[derive(Debug, Default)]
struct PowerSessionState {
    reinit_needed: bool,
}

impl PowerSessionState {
    fn on_connected(&mut self) {
        self.reinit_needed = false;
    }

    fn on_power_on_requested(&mut self) {
        self.reinit_needed = true;
    }

    /// Record a `PS` reply. Returns `true` when the radio has just reported
    /// itself powered on and the session needs a fresh handshake.
    fn on_power_reported(&mut self, on: bool) -> bool {
        if on {
            let needs_reinit = self.reinit_needed;
            self.reinit_needed = false;
            needs_reinit
        } else {
            self.reinit_needed = true;
            false
        }
    }
}

/// Console log verbosity, applied live to the tracing subscriber.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LogLevel {
    Error,
    Warn,
    #[default]
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    pub const ALL: [LogLevel; 5] = [
        LogLevel::Error,
        LogLevel::Warn,
        LogLevel::Info,
        LogLevel::Debug,
        LogLevel::Trace,
    ];

    pub fn label(self) -> &'static str {
        match self {
            LogLevel::Error => "Error",
            LogLevel::Warn => "Warning",
            LogLevel::Info => "Info",
            LogLevel::Debug => "Debug",
            LogLevel::Trace => "Trace",
        }
    }

    /// The string handed to `tracing_subscriber::EnvFilter`.
    pub fn filter(self) -> &'static str {
        match self {
            LogLevel::Error => "error",
            LogLevel::Warn => "warn",
            LogLevel::Info => "info",
            LogLevel::Debug => "debug",
            LogLevel::Trace => "trace",
        }
    }
}

/// Sections of the Settings window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SettingsTab {
    #[default]
    Appearance,
    Connection,
    Meters,
    Antenna,
    Wavelog,
    Shortwave,
    Keys,
    Panes,
    Logging,
    Debug,
}

impl SettingsTab {
    const ALL: [SettingsTab; 10] = [
        SettingsTab::Appearance,
        SettingsTab::Connection,
        SettingsTab::Meters,
        SettingsTab::Antenna,
        SettingsTab::Wavelog,
        SettingsTab::Shortwave,
        SettingsTab::Keys,
        SettingsTab::Panes,
        SettingsTab::Logging,
        SettingsTab::Debug,
    ];

    fn label(self) -> &'static str {
        match self {
            SettingsTab::Appearance => "Appearance",
            SettingsTab::Connection => "Connection",
            SettingsTab::Meters => "Meters",
            SettingsTab::Antenna => "Antenna",
            SettingsTab::Wavelog => "Wavelog",
            SettingsTab::Shortwave => "Shortwave",
            SettingsTab::Keys => "Keys",
            SettingsTab::Panes => "Panes",
            SettingsTab::Logging => "Logging",
            SettingsTab::Debug => "Debug",
        }
    }
}

pub struct ScuApp {
    config: ConnectConfig,

    handle: Option<ScuHandle>,
    audio: Option<AudioOutput>,
    engine_rx: Option<std::sync::mpsc::Receiver<EngineMsg>>,
    shutdown: Option<Arc<AtomicBool>>,
    connecting: bool,
    /// Set after the first frame so one-shot start-up actions run exactly once.
    started: bool,
    /// When to attempt the next automatic reconnect, if one is scheduled.
    reconnect_at: Option<Instant>,
    /// Consecutive automatic reconnect attempts, used for exponential backoff.
    reconnect_attempt: u32,
    /// Power-on/session-setup tracking for the current connection.
    power_session: PowerSessionState,
    /// When to redial the session after the radio powered on.
    power_reconnect_at: Option<Instant>,

    status: String,
    radio: Option<RadioModel>,
    radio_power: Option<bool>,
    frequency: u64,
    frequency_b: u64,
    rx_sub: bool,
    split: bool,
    rit_on: bool,
    xit_on: bool,
    /// One clarifier offset is shared by RIT and XIT on the FTDX10.
    clarifier_offset_hz: i32,
    noise_blanker: bool,
    noise_reduction: bool,
    auto_notch: bool,
    narrow: bool,
    /// Roofing filter (`RF`) last reported by the radio.
    roofing_filter: Option<RoofingFilter>,
    /// Scope screen centre reference (`SCOPE CTR`, `EX040202`).
    scope_center: Option<ScopeCenter>,
    /// Noise blanker level (`NL`, 1-20) per VFO (0 = A/Main, 1 = B/Sub).
    noise_blanker_level: [u8; 2],
    /// Noise reduction (DNR) level (`RL`, 1-15) per VFO.
    noise_reduction_level: [u8; 2],
    /// Receiver front-end stage (`PA`, `None` until the radio answers).
    ///
    /// On the FTDX10 this is a single global setting, not per-VFO.
    preamp: Option<Preamp>,
    /// Attenuator step code (`RA`, 0 = off ... 3 = 18 dB). Global on the FTDX10.
    attenuator: u8,
    agc: Option<Agc>,
    rf_gain: u8,
    squelch: u8,
    /// Operating mode per VFO (0 = A/Main, 1 = B/Sub).
    mode: [Option<Mode>; 2],
    smeter: u8,
    /// Transmit state last reported by the radio's `TX;` poll.
    radio_tx: bool,
    meters: [Option<u8>; 10],
    /// Peak-hold state per meter index: the held fraction and the wall-clock
    /// time (egui seconds) it was last exceeded.
    meter_peak: [f32; 10],
    meter_peak_at: [f64; 10],
    span_hz: f64,
    scope_mode: Option<ScopeMode>,
    scope_centered_sent: bool,
    /// Radio-side scope reference level (`SS04`), in dB.
    scope_level_db: f32,
    /// Radio-side scope peak/color density (`SS01`), LV1-LV5.
    scope_peak: u8,

    latest_bins: Vec<f32>,
    /// Smoothed lower/upper bounds of the spectrum magnitude, used to auto-scale
    /// the panadapter trace so it fills the pane instead of hugging the floor
    /// (the native scope packs its useful range into the lower half).
    spectrum_lo: f32,
    spectrum_hi: f32,
    waterfall: Waterfall,

    /// Editable frequency text, indexed by VFO (0 = A/Main, 1 = B/Sub).
    freq_input: [String; 2],
    freq_editing: [bool; 2],
    cat_input: String,
    cat_log: Vec<String>,
    /// Case-insensitive substring filter for the CAT console; empty shows all.
    cat_filter: String,
    /// When set, incoming CAT frames are not appended to the console log, so a
    /// busy stream can be frozen while reading or copying it.
    cat_paused: bool,

    ptt: bool,
    tx_power: u16,
    radio_mic_gain: u8,
    atu_on: bool,
    /// Active TX capture source (microphone or loopback preset).
    tx_input: Option<MicInput>,
    tx_input_devices: Vec<String>,
    tx_input_status: String,

    settings: AppSettings,
    show_settings: bool,
    /// Active section of the Settings window.
    settings_tab: SettingsTab,

    /// Keyboard-shortcuts help overlay.
    show_shortcuts: bool,
    /// Transient message from a shortcut (text, shown-since).
    notice: Option<(String, Instant)>,
    /// VFO frequency editors asked to take focus on the next frame.
    focus_freq: [bool; 2],
    /// IF width (`SH`) code per VFO; 0 is the radio's mode default.
    if_width: [u8; 2],
    /// Whether the user last chose the mode default (`SH` code 0) on a VFO.
    /// The radio resolves code 0 to a concrete width, so this keeps the control
    /// on "Default" until the user picks a specific width instead.
    if_width_default: [bool; 2],
    /// IF shift (`IS`) in Hz per VFO.
    if_shift_hz: [i32; 2],
    /// While set and in the future, crossed per-VFO width/shift frames from the
    /// radio are ignored. Around a `VS` switch the radio emits the outgoing
    /// VFO's values for the P1=0-fixed `SH`/`IS` commands; the per-VFO state is
    /// re-read once the window closes. `MD` is per-VFO and not affected.
    vfo_switch_ignore_until: Option<Instant>,
    /// A post-switch per-VFO re-read is pending once the settle window closes.
    vfo_switch_refresh: bool,
    /// Whether the pending VFO-switch refresh follows a switch this app made.
    vfo_switch_local: bool,
    /// Set after a switch we did not initiate: once a fresh `FA`/`FB` reply for
    /// the active VFO arrives, that value is written back to recentre the scope.
    recentre_pending: Option<Instant>,
    /// Transmit VFO reported by the radio's `FT` reply (`true` = VFO-B / Sub).
    tx_sub: Option<bool>,
    /// When the app last sent `ST0;`/`ST1;`. A poll reply that left the radio
    /// before the set can arrive after it, so the split state is not trusted
    /// for a moment after the app changes it.
    split_reply_guard: Option<Instant>,
    /// Whether split is wanted: set by the app's SPLIT control, and never by a
    /// split the radio turns on by itself.
    split_requested: bool,
    /// Set when the app sends `VS`. A poll reply that left the radio before the
    /// switch can arrive after it and flip the app's idea of the active VFO, so
    /// `VS` replies are not trusted for a moment after the app switches.
    vfo_reply_guard: Option<Instant>,

    /// Active palette (source of truth; mirrored into the theme module).
    theme: theme::Theme,
    /// Last appearance settings pushed to egui, so changes apply once.
    applied_appearance: Option<(theme::ThemeKind, theme::UiScale, bool, bool)>,

    /// Persisted dock layout (working draft, active id and named presets).
    layouts: LayoutsFile,
    /// Set when the tree changes; drives debounced persistence.
    layout_dirty: bool,
    last_layout_save: Instant,
    /// Pending "save/rename layout" prompt, if any.
    layout_prompt: Option<LayoutPrompt>,
    /// Editable name buffer for the pending layout prompt, kept across frames.
    layout_prompt_input: String,
    /// Whether the layout prompt's name field still needs initial focus.
    layout_prompt_focus: bool,

    /// PTT button held this frame (set while rendering the Operate pane).
    ptt_held: bool,
    /// Panes asked to pop out this frame (processed after the tree render).
    popout_requests: Vec<Pane>,
    /// Panes whose tab was closed this frame; hidden in place after the render
    /// so they can be reopened in the same slot.
    close_requests: Vec<Pane>,

    /// External LAN antenna switch (status + command worker).
    #[cfg(not(target_arch = "wasm32"))]
    antenna: antenna::AntennaState,

    /// System-wide PTT/MOX hotkey registration.
    #[cfg(not(target_arch = "wasm32"))]
    hotkeys: hotkeys::HotkeyManager,
    /// True while the Settings "Keys" tab is capturing a keypress.
    #[cfg(not(target_arch = "wasm32"))]
    recording_hotkey: bool,

    /// Audio fan-out the engine writes RX frames to (local + streaming outputs).
    audio_sinks: Arc<std::sync::Mutex<Vec<AudioSink>>>,

    #[cfg(not(target_arch = "wasm32"))]
    rx_stream: Option<AudioOutput>,
    #[cfg(not(target_arch = "wasm32"))]
    output_devices: Vec<String>,
    #[cfg(not(target_arch = "wasm32"))]
    vox: Vox,
    #[cfg(not(target_arch = "wasm32"))]
    vox_last: Instant,

    #[cfg(not(target_arch = "wasm32"))]
    cat_server: CatServerState,
    /// Native Wavelog bridge workers and status.
    #[cfg(not(target_arch = "wasm32"))]
    wavelog: crate::wavelog_link::WavelogController,
    /// Reveal the Wavelog API key in Settings (never persisted).
    #[cfg(not(target_arch = "wasm32"))]
    wavelog_show_key: bool,
    /// Wavelog settings were edited but not applied yet.
    #[cfg(not(target_arch = "wasm32"))]
    wavelog_apply_pending: bool,
    /// One-shot startup initialisation of the Wavelog bridge.
    #[cfg(not(target_arch = "wasm32"))]
    wavelog_initialized: bool,
    /// Native DX cluster spot poller and overlay state.
    #[cfg(not(target_arch = "wasm32"))]
    dx_cluster: crate::dxcluster_link::DxClusterController,
    /// DX cluster settings were edited but not applied yet.
    #[cfg(not(target_arch = "wasm32"))]
    dx_cluster_apply_pending: bool,
    /// One-shot startup initialisation of the DX cluster poller.
    #[cfg(not(target_arch = "wasm32"))]
    dx_cluster_initialized: bool,
    /// Native shortwave schedule poller and SWL table state.
    #[cfg(not(target_arch = "wasm32"))]
    swl: crate::swl_link::SwlController,
    /// SWL settings were edited but not applied yet.
    #[cfg(not(target_arch = "wasm32"))]
    swl_apply_pending: bool,
    /// Lazy initialisation of the SWL schedule poller when the pane opens.
    #[cfg(not(target_arch = "wasm32"))]
    swl_initialized: bool,
    /// SWL table filters and sort order.
    #[cfg(not(target_arch = "wasm32"))]
    swl_band_filter: Option<String>,
    #[cfg(not(target_arch = "wasm32"))]
    swl_language_filter: Option<String>,
    #[cfg(not(target_arch = "wasm32"))]
    swl_search: String,
    #[cfg(not(target_arch = "wasm32"))]
    swl_sort: swl_table::SwlSort,
    /// Embedded country flag atlas for DX spot callsign labels.
    #[cfg(not(target_arch = "wasm32"))]
    flags: crate::flags::FlagAtlas,
    /// DX cluster table filters and sort order.
    #[cfg(not(target_arch = "wasm32"))]
    dx_region_filter: dx_table::DxRegionFilter,
    #[cfg(not(target_arch = "wasm32"))]
    dx_mode_filter: dx_table::DxModeFilter,
    #[cfg(not(target_arch = "wasm32"))]
    dx_band_filter: Option<String>,
    #[cfg(not(target_arch = "wasm32"))]
    dx_sort: dx_table::DxSort,
    /// Last observed external-PTT state, to detect rigctld key-ups.
    #[cfg(not(target_arch = "wasm32"))]
    external_ptt_seen: bool,
    /// Voice-message playlist, playback state and recorder dialog.
    #[cfg(not(target_arch = "wasm32"))]
    voice_tx: crate::voicetx::VoiceTxState,

    last_poll: Instant,
}

impl ScuApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        #[allow(unused_mut)]
        let mut config = load_config().unwrap_or_default();
        #[cfg(target_arch = "wasm32")]
        if config.bridge_url.is_none() {
            config.bridge_url = Some("ws://127.0.0.1:9000".into());
        }
        let freq_input = [
            freq_input_text(config_default_freq()),
            freq_input_text(config_default_freq()),
        ];
        let settings = load_settings().unwrap_or_default();
        let theme = theme::Theme::for_kind(settings.theme_kind);
        theme::apply(
            &cc.egui_ctx,
            theme,
            settings.ui_scale,
            settings.high_contrast,
            settings.large_targets,
        );
        let appearance = (
            settings.theme_kind,
            settings.ui_scale,
            settings.high_contrast,
            settings.large_targets,
        );
        let layouts = LayoutsFile::load();
        let mut waterfall = Waterfall::new(1024, 480);
        waterfall.colormap = settings.waterfall_colormap;
        waterfall.black_level = settings.waterfall_black_level;
        waterfall.gain = settings.waterfall_gain;
        // RUST_LOG wins; otherwise apply the saved level to the subscriber.
        #[cfg(not(target_arch = "wasm32"))]
        if std::env::var_os("RUST_LOG").is_none() {
            crate::logging::set_level(settings.log_level.filter());
        }
        #[cfg(not(target_arch = "wasm32"))]
        let hotkeys = {
            let mut hotkeys = hotkeys::HotkeyManager::new(cc.egui_ctx.clone());
            hotkeys.apply(settings.ptt_hotkey.as_deref());
            hotkeys
        };
        Self {
            config,
            handle: None,
            audio: None,
            engine_rx: None,
            shutdown: None,
            connecting: false,
            started: false,
            reconnect_at: None,
            reconnect_attempt: 0,
            power_session: PowerSessionState::default(),
            power_reconnect_at: None,
            status: "disconnected".into(),
            radio: None,
            radio_power: None,
            frequency: 0,
            frequency_b: 0,
            rx_sub: false,
            split: false,
            rit_on: false,
            xit_on: false,
            clarifier_offset_hz: 0,
            noise_blanker: false,
            noise_reduction: false,
            auto_notch: false,
            narrow: false,
            roofing_filter: None,
            scope_center: None,
            noise_blanker_level: [10, 10],
            noise_reduction_level: [1, 1],
            preamp: None,
            attenuator: 0,
            agc: None,
            rf_gain: 128,
            squelch: 0,
            mode: [None, None],
            smeter: 0,
            radio_tx: false,
            meters: [None; 10],
            meter_peak: [0.0; 10],
            meter_peak_at: [0.0; 10],
            span_hz: 200_000.0,
            scope_mode: None,
            scope_centered_sent: false,
            scope_level_db: 0.0,
            scope_peak: 3,
            latest_bins: Vec::new(),
            spectrum_lo: f32::INFINITY,
            spectrum_hi: f32::NEG_INFINITY,
            waterfall,
            freq_input,
            freq_editing: [false, false],
            cat_input: String::new(),
            cat_log: Vec::new(),
            cat_filter: String::new(),
            cat_paused: false,
            ptt: false,
            tx_power: scu_cat::POWER_MAX_W,
            radio_mic_gain: 50,
            atu_on: false,
            tx_input: None,
            tx_input_devices: MicInput::devices(),
            tx_input_status: String::new(),
            settings,
            show_settings: false,
            settings_tab: SettingsTab::default(),
            show_shortcuts: false,
            notice: None,
            focus_freq: [false, false],
            if_width: [0, 0],
            if_width_default: [false, false],
            if_shift_hz: [0, 0],
            vfo_switch_ignore_until: None,
            vfo_switch_refresh: false,
            vfo_switch_local: false,
            recentre_pending: None,
            tx_sub: None,
            split_reply_guard: None,
            split_requested: false,
            vfo_reply_guard: None,
            theme,
            applied_appearance: Some(appearance),
            layouts,
            layout_dirty: false,
            last_layout_save: Instant::now(),
            layout_prompt: None,
            layout_prompt_input: String::new(),
            layout_prompt_focus: false,
            ptt_held: false,
            popout_requests: Vec::new(),
            close_requests: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            antenna: antenna::AntennaState::new(),
            #[cfg(not(target_arch = "wasm32"))]
            hotkeys,
            #[cfg(not(target_arch = "wasm32"))]
            recording_hotkey: false,
            audio_sinks: Arc::new(std::sync::Mutex::new(Vec::new())),
            #[cfg(not(target_arch = "wasm32"))]
            rx_stream: None,
            #[cfg(not(target_arch = "wasm32"))]
            output_devices: AudioOutput::devices(),
            #[cfg(not(target_arch = "wasm32"))]
            vox: Vox::new(),
            #[cfg(not(target_arch = "wasm32"))]
            vox_last: Instant::now(),
            #[cfg(not(target_arch = "wasm32"))]
            cat_server: CatServerState::new(),
            #[cfg(not(target_arch = "wasm32"))]
            wavelog: crate::wavelog_link::WavelogController::new(),
            #[cfg(not(target_arch = "wasm32"))]
            wavelog_show_key: false,
            #[cfg(not(target_arch = "wasm32"))]
            wavelog_apply_pending: false,
            #[cfg(not(target_arch = "wasm32"))]
            wavelog_initialized: false,
            #[cfg(not(target_arch = "wasm32"))]
            dx_cluster: crate::dxcluster_link::DxClusterController::new(),
            #[cfg(not(target_arch = "wasm32"))]
            dx_cluster_apply_pending: false,
            #[cfg(not(target_arch = "wasm32"))]
            dx_cluster_initialized: false,
            #[cfg(not(target_arch = "wasm32"))]
            swl: crate::swl_link::SwlController::new(),
            #[cfg(not(target_arch = "wasm32"))]
            swl_apply_pending: false,
            #[cfg(not(target_arch = "wasm32"))]
            swl_initialized: false,
            #[cfg(not(target_arch = "wasm32"))]
            swl_band_filter: None,
            #[cfg(not(target_arch = "wasm32"))]
            swl_language_filter: None,
            #[cfg(not(target_arch = "wasm32"))]
            swl_search: String::new(),
            #[cfg(not(target_arch = "wasm32"))]
            swl_sort: swl_table::SwlSort::default(),
            #[cfg(not(target_arch = "wasm32"))]
            flags: crate::flags::FlagAtlas::new(&cc.egui_ctx),
            #[cfg(not(target_arch = "wasm32"))]
            dx_region_filter: dx_table::DxRegionFilter::default(),
            #[cfg(not(target_arch = "wasm32"))]
            dx_mode_filter: dx_table::DxModeFilter::default(),
            #[cfg(not(target_arch = "wasm32"))]
            dx_band_filter: None,
            #[cfg(not(target_arch = "wasm32"))]
            dx_sort: dx_table::DxSort::default(),
            #[cfg(not(target_arch = "wasm32"))]
            external_ptt_seen: false,
            #[cfg(not(target_arch = "wasm32"))]
            voice_tx: crate::voicetx::VoiceTxState::new(),
            last_poll: Instant::now(),
        }
    }

    fn connect(&mut self, ctx: egui::Context) {
        if self.connecting || self.engine_rx.is_some() {
            return;
        }
        self.reconnect_at = None;
        self.power_reconnect_at = None;
        save_config(&self.config);
        self.ensure_audio();
        self.sync_audio_sinks();

        let config = self.config.clone();
        let sinks = Arc::clone(&self.audio_sinks);
        let (tx, rx) = std::sync::mpsc::channel();
        let shutdown = Arc::new(AtomicBool::new(false));

        self.engine_rx = Some(rx);
        self.shutdown = Some(Arc::clone(&shutdown));
        self.connecting = true;
        self.status = "connecting...".into();

        if start_engine(config, sinks, tx, shutdown, ctx).is_err() {
            self.connecting = false;
            self.engine_rx = None;
            self.shutdown = None;
            self.status = "failed to start engine".into();
            self.schedule_reconnect();
        }
    }

    /// Schedule the next automatic reconnect, backing off exponentially.
    /// No-op unless the user enabled auto-connect or a retry is already queued.
    fn schedule_reconnect(&mut self) {
        if !self.settings.auto_connect || self.reconnect_at.is_some() {
            return;
        }
        let exp = self.reconnect_attempt.min(5);
        let secs = (RECONNECT_BASE_DELAY_SECS << exp).min(RECONNECT_MAX_DELAY_SECS);
        self.reconnect_attempt = self.reconnect_attempt.saturating_add(1);
        self.reconnect_at = Some(Instant::now() + Duration::from_secs(secs));
        self.status = format!("reconnecting in {secs}s");
    }

    /// Cancel any scheduled reconnect and reset the backoff counter.
    fn clear_reconnect(&mut self) {
        self.reconnect_at = None;
        self.power_reconnect_at = None;
        self.reconnect_attempt = 0;
    }

    /// Log how much already-decoded audio is still queued for playback.
    fn log_audio_buffer(&self, context: &str) {
        let Some(audio) = &self.audio else {
            return;
        };
        let (ring_ms, queue_ms) = audio.buffered_ms();
        tracing::info!(
            context,
            ring_ms = ring_ms as f64,
            queue_ms = queue_ms as f64,
            total_ms = (ring_ms + queue_ms) as f64,
            "audio buffer at stop"
        );
    }

    fn disconnect(&mut self) {
        self.log_audio_buffer("disconnect");
        if let Some(flag) = &self.shutdown {
            flag.store(true, Ordering::Relaxed);
        }
        self.clear_reconnect();
        self.stop_tx();
        self.shutdown = None;
        self.engine_rx = None;
        self.handle = None;
        self.connecting = false;
        self.status = "disconnected".into();
        self.sync_cat_server();
    }

    /// Unkey the radio (if needed) and release the microphone.
    ///
    /// `tx_keyed()` also covers an external rigctld PTT, so teardown releases
    /// the radio even when the local `ptt` flag was never set.
    fn stop_tx(&mut self) {
        let was_keyed = self.tx_keyed();
        #[cfg(not(target_arch = "wasm32"))]
        self.cancel_voice_tx("");
        self.ptt = false;
        #[cfg(not(target_arch = "wasm32"))]
        self.vox.reset();
        if was_keyed {
            if let Some(handle) = &self.handle {
                handle.set_transmit(false);
                self.push_log(format!("> {}", scu_cat::transmit(false)));
            }
        }
        self.tx_input = None;
        self.tx_input_status.clear();
        self.sync_audio_enabled();
        self.flush_audio();
    }

    fn ensure_audio(&mut self) {
        if self.audio.is_some() {
            return;
        }
        match AudioOutput::with_device(self.settings.rx_device.clone()) {
            Ok(output) => {
                output.set_volume(self.settings.volume);
                output.set_enabled(!self.settings.muted && !self.tx_keyed());
                output.set_stereo(self.settings.stereo);
                self.audio = Some(output);
            }
            Err(e) => {
                self.status = format!("audio unavailable: {e}");
            }
        }
    }

    /// Reopen local playback after the output device changes. Does nothing
    /// before a session exists; `connect` opens it with the new setting.
    fn reopen_rx_output(&mut self) {
        if self.audio.is_none() && self.handle.is_none() {
            return;
        }
        self.audio = None;
        self.ensure_audio();
        self.sync_audio_enabled();
        self.sync_audio_sinks();
    }

    /// Rebuild the fan-out list the engine writes RX frames to: the local
    /// playback device plus, when enabled, the streaming loopback device.
    fn sync_audio_sinks(&self) {
        let mut sinks = self.audio_sinks.lock().unwrap();
        sinks.clear();
        if let Some(audio) = &self.audio {
            sinks.push(audio.sink());
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(stream) = &self.rx_stream {
            sinks.push(stream.sink());
        }
    }

    /// RX playback is silenced while muted or transmitting (avoids the mic
    /// picking up the speakers).
    fn sync_audio_enabled(&self) {
        if let Some(audio) = &self.audio {
            audio.set_enabled(!self.settings.muted && !self.tx_keyed());
        }
    }

    /// Drop audio that is already queued for playback, so stale or gated-silent
    /// frames don't play out after a mute or PTT change.
    fn flush_audio(&self) {
        if let Some(audio) = &self.audio {
            audio.flush();
        }
    }

    /// Start or stop the external CAT server to match the current settings and
    /// connection state.
    #[cfg(not(target_arch = "wasm32"))]
    fn sync_cat_server(&mut self) {
        let enabled = self.settings.cat_server_enabled && self.handle.is_some();
        if !enabled {
            self.cat_server.stop();
            return;
        }
        if self.cat_server.running() {
            return;
        }
        let Some(handle) = self.handle.clone() else {
            return;
        };
        self.cat_server.start(handle, self.settings.cat_server_port);
    }

    #[cfg(target_arch = "wasm32")]
    fn sync_cat_server(&mut self) {}

    /// Reconcile audio gating when an external rigctld client keys the radio:
    /// the app must enable whichever TX audio source is active.
    #[cfg(not(target_arch = "wasm32"))]
    fn reconcile_external_ptt(&mut self) {
        let external = self.cat_server.external_ptt_active();
        if external == self.external_ptt_seen {
            return;
        }
        self.external_ptt_seen = external;
        self.sync_tx_sources();
        self.sync_audio_enabled();
    }

    /// `true` when the radio should be transmitting, whether keyed locally
    /// (button/space/VOX) or by an external rigctld client.
    fn tx_keyed(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.ptt || self.cat_server.external_ptt_active()
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.ptt
        }
    }

    /// Side-rail section for the built-in rigctld server.
    #[cfg(not(target_arch = "wasm32"))]
    fn ui_cat_server(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "Radio Server (CAT)");
        ui.label(
            egui::RichText::new(
                "Expose the radio to WSJT-X, fldigi, N1MM and other Hamlib clients over the network.",
            )
            .small()
            .color(theme::text_faint()),
        );

        let mut enabled = self.settings.cat_server_enabled;
        if ui
            .checkbox(&mut enabled, "Enable rigctld server")
            .on_hover_text("Serve the rigctld protocol so external software can control the radio")
            .changed()
        {
            self.settings.cat_server_enabled = enabled;
            save_settings(&self.settings);
            self.sync_cat_server();
        }

        ui.horizontal(|ui| {
            ui.label("Port");
            let mut port = self.settings.cat_server_port;
            if ui
                .add(egui::DragValue::new(&mut port).range(1..=65535).speed(1.0))
                .changed()
            {
                self.settings.cat_server_port = port;
                save_settings(&self.settings);
            }
        });

        let mut split_control = self.settings.cat_server_split_control;
        if ui
            .checkbox(&mut split_control, "Allow clients to control split / VFO")
            .on_hover_text(
                "Off (default): clients can tune and key the radio, but VFO and split \
                 requests are not sent to it. Fine for WSJT-X with Split Operation set \
                 to None or Fake It.\nOn: forward them to the radio. Needed for WSJT-X \
                 Split Operation: Rig.",
            )
            .changed()
        {
            self.settings.cat_server_split_control = split_control;
            save_settings(&self.settings);
            self.cat_server.set_split_control(split_control);
        }

        let status = self.cat_server.status();
        if status.running {
            ui.label(
                egui::RichText::new(format!(
                    "Listening on 127.0.0.1:{} ({} client{})",
                    status.port,
                    status.clients,
                    if status.clients == 1 { "" } else { "s" }
                ))
                .strong()
                .color(theme::rx_green()),
            );
            ui.label(
                egui::RichText::new("Point clients at Hamlib NET rigctl / rigctld")
                    .small()
                    .color(theme::text_faint()),
            );
        } else {
            ui.label(egui::RichText::new("Stopped").color(theme::text_dim()));
        }
        if let Some(error) = &status.error {
            ui.label(
                egui::RichText::new(error)
                    .small()
                    .color(theme::warn_amber()),
            );
        }
    }

    /// Side-rail section for routing RX audio to a loopback device so external
    /// software (WSJT-X, fldigi, …) can share the radio's audio.
    #[cfg(not(target_arch = "wasm32"))]
    fn ui_audio_streaming(&mut self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new(
            egui::RichText::new("AUDIO STREAMING")
                .small()
                .strong()
                .color(theme::accent()),
        )
        .id_salt("audio-streaming")
        .default_open(self.settings.rx_stream_enabled)
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(
                    "Bridge RX to a virtual device (BlackHole, Loopback, Common-Radio, VB-Cable).",
                )
                .small()
                .color(theme::text_faint()),
            );

            // RX: radio -> loopback -> external app.
            let mut rx_enabled = self.settings.rx_stream_enabled;
            if ui
                .checkbox(&mut rx_enabled, "Stream RX to a device")
                .on_hover_text(
                    "Play decoded RX audio to a virtual device the external app records from",
                )
                .changed()
            {
                self.settings.rx_stream_enabled = rx_enabled;
                save_settings(&self.settings);
                self.sync_rx_stream();
            }
            if let Some(choice) = device_combo(
                ui,
                "rx-stream-device",
                "Loopback device",
                &self.output_devices,
                &self.settings.rx_stream_device,
            ) {
                self.settings.rx_stream_device = choice;
                save_settings(&self.settings);
                if self.settings.rx_stream_enabled {
                    self.sync_rx_stream();
                }
            }
        });
    }

    /// Side-rail section for voice-operated transmit.
    #[cfg(not(target_arch = "wasm32"))]
    fn ui_vox(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "VOX (audio keying)");
        let mut enabled = self.settings.vox_enabled;
        if ui
            .checkbox(&mut enabled, "Enable VOX")
            .on_hover_text("Key the transmitter from the audio level instead of PTT")
            .changed()
        {
            self.settings.vox_enabled = enabled;
            if !enabled {
                self.vox.reset();
                self.set_ptt(self.manual_ptt(ui.ctx()) || self.voice_tx_keyed());
            }
            save_settings(&self.settings);
        }
        if !self.settings.vox_enabled {
            return;
        }

        let level = self.tx_level();
        ui.add(
            egui::ProgressBar::new((level as f32 / 32767.0).clamp(0.0, 1.0))
                .desired_height(10.0)
                .fill(if self.tx_keyed() {
                    theme::tx_red()
                } else {
                    theme::rx_green()
                })
                .text(if self.tx_keyed() { "TX" } else { "RX" }),
        );
        ui.label(
            egui::RichText::new(format!(
                "Input {level} / threshold {}",
                self.settings.vox_threshold
            ))
            .small()
            .color(theme::text_faint()),
        );

        let mut threshold = self.settings.vox_threshold as i32;
        let response = ui.add(egui::Slider::new(&mut threshold, 0..=32767).text("Threshold"));
        let wheeled = widgets::scroll_value(ui, &response, &mut threshold, 100, 0, 32767);
        if response.changed() || wheeled {
            self.settings.vox_threshold = threshold as u16;
            save_settings(&self.settings);
        }
        let mut attack = self.settings.vox_attack_ms as i32;
        let response = ui.add(egui::Slider::new(&mut attack, 0..=1000).text("Attack (ms)"));
        let wheeled = widgets::scroll_value(ui, &response, &mut attack, 10, 0, 1000);
        if response.changed() || wheeled {
            self.settings.vox_attack_ms = attack as u32;
            save_settings(&self.settings);
        }
        let mut hang = self.settings.vox_hang_ms as i32;
        let response = ui.add(egui::Slider::new(&mut hang, 0..=3000).text("Hang (ms)"));
        let wheeled = widgets::scroll_value(ui, &response, &mut hang, 10, 0, 3000);
        if response.changed() || wheeled {
            self.settings.vox_hang_ms = hang as u32;
            save_settings(&self.settings);
        }
        ui.label(
            egui::RichText::new("Uses whichever TX audio source is active (mic or loopback).")
                .small()
                .color(theme::text_faint()),
        );
    }

    /// Whether the loopback (external-software) preset is the active TX source.
    fn tx_use_stream(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.settings.tx_stream_enabled
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// Device and capture gain for the active TX preset.
    fn active_tx_config(&self) -> MicConfig {
        if self.tx_use_stream() {
            MicConfig {
                device: self.settings.tx_stream_device.clone(),
                gain: self.settings.tx_stream_gain,
            }
        } else {
            MicConfig {
                device: self.settings.mic_device.clone(),
                gain: self.settings.mic_gain,
            }
        }
    }

    /// Open the active TX capture source and route its encoded audio to the
    /// session. Called once a session handle is available.
    fn ensure_tx_input(&mut self, handle: ScuHandle) {
        if self.tx_input.is_some() {
            return;
        }
        let sink: TxAudioSink = Box::new(move |body: &[u8]| handle.send_tx_audio(body));
        let config = self.active_tx_config();
        match MicInput::new(config, sink) {
            Ok(input) => {
                self.tx_input_status = format!(
                    "{} ({} Hz, {} ch)",
                    input.info().device_name,
                    input.info().sample_rate,
                    input.info().channels
                );
                self.tx_input = Some(input);
                self.sync_tx_sources();
            }
            Err(e) => self.tx_input_status = format!("unavailable: {e}"),
        }
    }

    /// Follow the active mode's preferred TX source when enabled: USB uses the
    /// microphone and the DATA modes use the loopback preset. Other modes leave
    /// the current source untouched.
    fn apply_tx_source_for_mode(&mut self, mode: Mode) {
        if !self.settings.follow_mode_tx_source {
            return;
        }
        let use_stream = if mode == Mode::Usb {
            false
        } else if mode.is_data() {
            true
        } else {
            return;
        };
        if self.settings.tx_stream_enabled == use_stream {
            return;
        }
        self.settings.tx_stream_enabled = use_stream;
        save_settings(&self.settings);
        #[cfg(not(target_arch = "wasm32"))]
        self.reopen_tx_input();
    }

    /// Reopen the TX capture source after a preset or device change.
    #[cfg(not(target_arch = "wasm32"))]
    fn reopen_tx_input(&mut self) {
        self.tx_input = None;
        self.tx_input_status.clear();
        if let Some(handle) = self.handle.clone() {
            self.ensure_tx_input(handle);
        }
    }

    /// Gate the active TX capture source on the transmit state.
    ///
    /// While a voice message is playing the microphone must stay gated off so
    /// the two audio sources never mix on air.
    fn sync_tx_sources(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        let keyed = self.tx_keyed() && !self.voice_tx_keyed();
        #[cfg(target_arch = "wasm32")]
        let keyed = self.tx_keyed();
        if let Some(input) = &self.tx_input {
            input.set_enabled(keyed);
        }
    }

    /// (Re)build the RX streaming output to match settings: open a loopback
    /// device and add it to the engine's sink fan-out, or drop it.
    #[cfg(not(target_arch = "wasm32"))]
    fn sync_rx_stream(&mut self) {
        self.rx_stream = None;
        if self.settings.rx_stream_enabled {
            match AudioOutput::with_device(self.settings.rx_stream_device.clone()) {
                Ok(output) => {
                    output.set_enabled(true);
                    output.set_volume(1.0);
                    self.rx_stream = Some(output);
                }
                Err(e) => self.status = format!("RX stream unavailable: {e}"),
            }
        }
        self.sync_audio_sinks();
    }

    /// Current peak level of the active TX audio source.
    #[cfg(not(target_arch = "wasm32"))]
    fn tx_level(&self) -> u16 {
        self.tx_input.as_ref().map(MicInput::level).unwrap_or(0)
    }

    /// Whether a manual PTT source (button, space or global hotkey) is active.
    #[cfg(not(target_arch = "wasm32"))]
    fn manual_ptt(&self, ctx: &egui::Context) -> bool {
        if self.handle.is_none() {
            return false;
        }
        let space =
            ctx.memory(|m| m.focused().is_none()) && ctx.input(|i| i.key_down(egui::Key::Space));
        space || self.ptt_held || self.hotkeys.is_pressed()
    }

    #[cfg(target_arch = "wasm32")]
    fn manual_ptt(&self, ctx: &egui::Context) -> bool {
        if self.handle.is_none() {
            return false;
        }
        let space =
            ctx.memory(|m| m.focused().is_none()) && ctx.input(|i| i.key_down(egui::Key::Space));
        space || self.ptt_held
    }

    /// Advance the VOX state machine and key/unkey the transmitter.
    ///
    /// This must reconcile against manual PTT rather than drive `ptt` on its
    /// own: otherwise a VOX release would cut off a held PTT, and the UI pass
    /// (which renders `ptt_held`) would fight this one every frame.
    #[cfg(not(target_arch = "wasm32"))]
    fn update_vox(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        let dt = now.duration_since(self.vox_last).as_millis().min(500) as u32;
        self.vox_last = now;

        let manual = self.manual_ptt(ctx);
        // A voice-message playback owns the transmitter: VOX must not key from
        // ambient audio during the message, and must not keep the radio keyed
        // once it ends.
        let voice_keyed = self.voice_tx_keyed();
        if !self.settings.vox_enabled || self.handle.is_none() || voice_keyed {
            if self.vox.keyed() {
                self.vox.reset();
            }
            self.set_ptt(manual || voice_keyed);
            return;
        }

        let config = VoxConfig {
            threshold: self.settings.vox_threshold,
            attack_ms: self.settings.vox_attack_ms,
            hang_ms: self.settings.vox_hang_ms,
        };
        let level = self.tx_level();
        self.vox.update(level, &config, dt);
        self.set_ptt(manual || self.vox.keyed());
    }

    /// Key (`on = true`) or unkey the transmitter and gate TX capture.
    fn set_ptt(&mut self, on: bool) {
        if self.ptt == on {
            return;
        }
        self.ptt = on;
        self.sync_tx_sources();
        self.sync_audio_enabled();
        self.flush_audio();
        if let Some(handle) = &self.handle {
            handle.set_transmit(on);
            self.push_log(format!("> {}", scu_cat::transmit(on)));
        }
    }

    fn initial_queries(&self) {
        if let Some(handle) = &self.handle {
            for cmd in [
                // `VS;` first, then `MD0;`/`MD1;`: on the FTDX10 the `MD` P1
                // digit is relative to the operating VFO, so the active VFO
                // needs to be known to route the two answers.
                "ID;",
                "FA;",
                "FB;",
                "VS;",
                "MD0;",
                "MD1;",
                "FT;",
                "ST;",
                "SH0;",
                "IS0;",
                "SM0;",
                "PS;",
                "PC;",
                "MG;",
                "AC;",
                "RT;",
                "XT;",
                "NB0;",
                "NR0;",
                "BC0;",
                "NA0;",
                "RF0;",
                "NL0;",
                "RL0;",
                "GT0;",
                "PA0;",
                "RA0;",
                "RG0;",
                "SQ0;",
                "TX;",
                "AI1;",
                "SS05;",
                "SS06;",
                "SS01;",
                "SS04;",
                "EX040202;",
            ] {
                handle.send_cat(cmd);
            }
        }
    }

    /// Drain messages from the session engine. Audio never comes through here
    /// (the engine feeds it straight to the audio sink).
    fn drain_engine(&mut self) {
        let mut messages = Vec::new();
        if let Some(rx) = &self.engine_rx {
            while let Ok(message) = rx.try_recv() {
                messages.push(message);
            }
        }
        for message in messages {
            self.on_engine_msg(message);
        }
    }

    fn on_engine_msg(&mut self, message: EngineMsg) {
        match message {
            EngineMsg::Handle(handle) => {
                self.tx_input_devices = MicInput::devices();
                self.ensure_tx_input(handle.clone());
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.output_devices = AudioOutput::devices();
                    self.sync_rx_stream();
                }
                self.handle = Some(handle);
                self.connecting = false;
                self.clear_reconnect();
                self.power_session.on_connected();
                self.scope_centered_sent = false;
                self.meters = [None; 10];
                self.meter_peak = [0.0; 10];
                self.status = "connected".into();
                self.initial_queries();
                self.sync_cat_server();
            }
            EngineMsg::Event(event) => self.handle_event(event),
            EngineMsg::Failed(error) => {
                self.connecting = false;
                self.engine_rx = None;
                self.shutdown = None;
                self.stop_tx();
                self.status = format!("connect failed: {error}");
                self.sync_cat_server();
                self.schedule_reconnect();
            }
            EngineMsg::Stopped => {
                self.log_audio_buffer("engine stopped");
                self.connecting = false;
                self.engine_rx = None;
                self.shutdown = None;
                if self.handle.is_some() {
                    self.status = "disconnected".into();
                }
                // Release PTT while the session handle can still send `TX0;`.
                self.stop_tx();
                self.handle = None;
                self.sync_cat_server();
                self.schedule_reconnect();
            }
        }
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::Connected { session_id } => {
                self.status = format!("connected (session 0x{session_id:02X})");
                self.initial_queries();
            }
            Event::Radio(model) => {
                // `ID;` answers are surfaced as a model, not a raw CAT frame;
                // reconstruct the frame so the bridge can satisfy rigctld.
                #[cfg(not(target_arch = "wasm32"))]
                self.cat_server.apply(&format!("ID{:04};", model.id()));
                self.radio = Some(model);
            }
            Event::Cat(text) => self.on_cat(&text),
            Event::Audio(_) => {}
            Event::Scope(body) => {
                let line = scu_scope::decode(&body);
                self.waterfall.push(&line.bins);
                self.update_spectrum_range(&line.bins);
                self.latest_bins = line.bins;
            }
            Event::Error(message) => self.push_log(format!("! {message}")),
            Event::Disconnected(reason) => {
                self.log_audio_buffer("remote disconnect");
                self.status = format!("disconnected: {reason}");
                // Tear the engine down here as well as via `Stopped`: the session
                // is already dead, and leaving `engine_rx` set would make
                // `connect()` bail out (see its `engine_rx.is_some()` guard).
                if let Some(flag) = &self.shutdown {
                    flag.store(true, Ordering::Relaxed);
                }
                self.stop_tx();
                self.handle = None;
                self.engine_rx = None;
                self.shutdown = None;
                self.connecting = false;
                self.radio_tx = false;
                self.sync_cat_server();
                self.schedule_reconnect();
            }
        }
    }

    fn on_cat(&mut self, text: &str) {
        // The radio streams meters continuously; let the user freeze the
        // console so the frames they care about aren't pushed out.
        if !self.cat_paused {
            self.push_log(text.to_string());
        }
        let settling = self
            .vfo_switch_ignore_until
            .is_some_and(|until| Instant::now() < until);
        let command = scu_cat::split(text).map(|frame| frame.command);
        // Drop the crossed pre/post-switch `SH`/`IS`/`NL`/`RL` frames (those
        // commands are P1=0-fixed on the FTDX10 and get broadcast for whichever
        // VFO is operating, so a stale one would be filed under the new VFO).
        // `MD` is per-VFO and tagged with the VFO it describes, so its answers
        // are never ambiguous and are applied normally.
        if settling && matches!(command, Some("SH" | "IS" | "NL" | "RL")) {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.cat_server.apply(text);
        let Some(frame) = scu_cat::split(text) else {
            return;
        };
        match frame.command {
            "FA" => {
                if let Some(hz) = scu_cat::parse_frequency(text) {
                    self.frequency = hz;
                    // Don't clobber the field while the user is typing in it.
                    if !self.freq_editing[0] {
                        self.freq_input[0] = freq_input_text(hz);
                    }
                    self.finish_recentre(false);
                }
            }
            "FB" => {
                if let Some(hz) = scu_cat::parse_frequency(text) {
                    self.frequency_b = hz;
                    if !self.freq_editing[1] {
                        self.freq_input[1] = freq_input_text(hz);
                    }
                    self.finish_recentre(true);
                }
            }
            "VS" => {
                if self
                    .vfo_reply_guard
                    .is_some_and(|at| at.elapsed() < Duration::from_millis(500))
                {
                    return;
                }
                if let Some(sub) = scu_cat::parse_vfo(text) {
                    if sub != self.rx_sub {
                        tracing::info!(vfo_b = sub, "radio receive VFO changed");
                        // Switched by the radio or a rigctld client, not by us.
                        self.begin_vfo_switch(sub, false);
                    }
                }
            }
            "FT" => {
                if let Some(tx_sub) = scu_cat::parse_tx_vfo(text) {
                    if Some(tx_sub) != self.tx_sub {
                        tracing::info!(tx_sub, "radio TX VFO changed");
                        self.push_log(format!("< {text}"));
                    }
                    self.tx_sub = Some(tx_sub);
                }
            }
            "ST" => {
                if let Some(on) = scu_cat::parse_split(text) {
                    // Ignore a reply that raced the split command we just sent.
                    if self
                        .split_reply_guard
                        .is_some_and(|at| at.elapsed() < Duration::from_millis(500))
                    {
                        return;
                    }
                    // Split the operator did not ask for: on the FTDX10 that
                    // sends transmit to the VFO opposite the receive one, which
                    // is the surprise offset at transmit time. Clear it and do
                    // not let it light the SPLIT control. Disabled while clients
                    // are allowed to control split (for WSJT-X Rig split).
                    if on && !self.split_requested && !self.settings.cat_server_split_control {
                        if let Some(handle) = &self.handle {
                            handle.send_cat(scu_cat::set_split(false));
                            tracing::warn!("radio enabled split on its own; clearing it");
                        }
                        self.push_log(format!("< {text} (not requested; clearing)"));
                        self.split = false;
                        self.split_reply_guard = Some(Instant::now());
                        return;
                    }
                    if on != self.split {
                        tracing::info!(split = on, "radio split changed");
                        self.push_log(format!("< {text}"));
                    }
                    self.split = on;
                }
            }
            "RT" => {
                if let Some(on) = scu_cat::parse_rit(text) {
                    self.rit_on = on;
                }
            }
            "XT" => {
                if let Some(on) = scu_cat::parse_xit(text) {
                    self.xit_on = on;
                }
            }
            "CF" => {
                if let Some(hz) = scu_cat::parse_clarifier_offset(text) {
                    self.clarifier_offset_hz = hz;
                }
            }
            "NB" => {
                if let Some(on) = scu_cat::parse_noise_blanker(text) {
                    self.noise_blanker = on;
                }
            }
            "NR" => {
                if let Some(on) = scu_cat::parse_noise_reduction(text) {
                    self.noise_reduction = on;
                }
            }
            "BC" => {
                if let Some(on) = scu_cat::parse_auto_notch(text) {
                    self.auto_notch = on;
                }
            }
            "NA" => {
                if let Some(on) = scu_cat::parse_narrow(text) {
                    self.narrow = on;
                }
            }
            "RF" => {
                if let Some(filter) = scu_cat::parse_roofing_filter(text) {
                    self.roofing_filter = Some(filter);
                }
            }
            // `NL`, `RL`, `SH` and `IS` all have P1 fixed to `0` on the FTDX10:
            // their replies describe the *operating* VFO, never a fixed
            // VFO-A/B. Filing them by the P1 digit would always land on VFO-A,
            // leaving VFO-B stuck on its defaults, so they follow the VFO that
            // is receiving now (each is re-read when the VFO changes). `PA` and
            // `RA` are handled above as global state instead.
            "NL" => {
                if let Some(level) = scu_cat::parse_noise_blanker_level(text) {
                    self.noise_blanker_level[self.rx_sub as usize] = level;
                }
            }
            "RL" => {
                if let Some(level) = scu_cat::parse_noise_reduction_level(text) {
                    self.noise_reduction_level[self.rx_sub as usize] = level;
                }
            }
            "PA" => {
                if let Some(preamp) = scu_cat::parse_preamp(text) {
                    self.preamp = Some(preamp);
                }
            }
            "RA" => {
                if let Some(code) = scu_cat::parse_attenuator(text) {
                    self.attenuator = code;
                }
            }
            "SH" => {
                if let Some(code) = scu_cat::parse_if_width(text) {
                    self.if_width[self.rx_sub as usize] = code;
                }
            }
            "IS" => {
                if let Some(hz) = scu_cat::parse_if_shift(text) {
                    self.if_shift_hz[self.rx_sub as usize] = hz;
                }
            }
            "GT" => {
                if let Some(agc) = scu_cat::parse_agc(text) {
                    self.agc = Some(agc);
                }
            }
            "RG" => {
                if let Some(value) = scu_cat::parse_rf_gain(text) {
                    self.rf_gain = value;
                }
            }
            "SQ" => {
                if let Some(value) = scu_cat::parse_squelch(text) {
                    self.squelch = value;
                }
            }
            "MD" => {
                // FTDX10 quirk: `MD P1` is relative to the *operating* VFO
                // (`MD0` = the active VFO, `MD1` = the other one), not fixed to
                // VFO-A/VFO-B like `FA`/`FB`. Translate the digit through the
                // known active VFO so each VFO gets its own mode.
                if let Some(mode) = scu_cat::parse_mode(text) {
                    let p1 = frame_vfo_sub(text, false);
                    let sub = md_vfo_sub(p1, self.rx_sub);
                    self.mode[sub as usize] = Some(mode);
                    if sub == self.rx_sub {
                        self.apply_tx_source_for_mode(mode);
                    }
                }
            }
            "PC" => {
                if let Some(watts) = scu_cat::parse_power(text) {
                    self.tx_power = watts.clamp(scu_cat::POWER_MIN_W, scu_cat::POWER_MAX_W);
                }
            }
            "PS" => {
                if let Some(on) = scu_cat::parse_radio_power(text) {
                    self.radio_power = Some(on);
                    if self.power_session.on_power_reported(on)
                        && self.connected()
                        && self.power_reconnect_at.is_none()
                    {
                        tracing::info!(
                            "radio powered on; reconnecting to refresh audio/scope channels"
                        );
                        self.power_reconnect_at = Some(Instant::now() + POWER_ON_RECONNECT_DELAY);
                        self.status = "radio powered on; reinitialising session...".into();
                    }
                }
            }
            "MG" => {
                if let Some(percent) = scu_cat::parse_mic_gain(text) {
                    self.radio_mic_gain = percent.min(scu_cat::MIC_GAIN_MAX);
                }
            }
            "AC" => {
                if let Some(on) = scu_cat::parse_atu(text) {
                    self.atu_on = on;
                }
            }
            "TX" => {
                if let Some(on) = scu_cat::parse_transmit(text) {
                    self.radio_tx = on;
                }
            }
            "SM" => {
                if let Some(value) = scu_cat::parse_smeter(text) {
                    self.smeter = value;
                }
            }
            "RM" => {
                if let Some((index, value)) = scu_cat::parse_meter(text) {
                    if let Some(slot) = self.meters.get_mut(index as usize) {
                        *slot = Some(value.min(255) as u8);
                    }
                }
            }
            "SS" => self.on_scope_settings(text),
            "EX" => {
                if let Some(center) = scu_cat::parse_scope_center(text) {
                    if self.scope_center != Some(center) {
                        tracing::info!(center = center.label(), "scope centre reference");
                    }
                    self.scope_center = Some(center);
                }
            }
            _ => {}
        }
    }

    fn on_scope_settings(&mut self, text: &str) {
        if let Some(level) = scu_cat::parse_scope_peak(text) {
            self.scope_peak = level;
            return;
        }
        if let Some(db) = scu_cat::parse_scope_level(text) {
            self.scope_level_db = db;
            return;
        }
        if let Some(index) = scu_cat::parse_scope_span_index(text) {
            if let Some(span) = scu_cat::SCOPE_SPANS_HZ.get(index) {
                self.span_hz = *span;
            }
            return;
        }
        if let Some(mode) = scu_cat::parse_scope_mode(text) {
            self.scope_mode = Some(mode);
            // A FIX/CURSOR scope won't track the VFO; switch to CENTER once.
            if self.settings.follow_vfo && !mode.is_center() && !self.scope_centered_sent {
                self.scope_centered_sent = true;
                if let Some(handle) = &self.handle {
                    handle.send_cat(&scu_cat::set_scope_mode(mode.with_center().code()));
                }
            }
        }
    }

    fn set_span(&mut self, index: usize) {
        let Some(hz) = scu_cat::SCOPE_SPANS_HZ.get(index).copied() else {
            return;
        };
        self.span_hz = hz;
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_scope_span(index as u8));
        }
    }

    fn set_scope_peak(&mut self, level: u8) {
        self.scope_peak = level.clamp(scu_cat::SCOPE_PEAK_MIN, scu_cat::SCOPE_PEAK_MAX);
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_scope_peak(self.scope_peak));
        }
    }

    fn set_scope_level_db(&mut self, db: f32) {
        let db = (db.clamp(scu_cat::SCOPE_LEVEL_MIN_DB, scu_cat::SCOPE_LEVEL_MAX_DB)
            / scu_cat::SCOPE_LEVEL_STEP_DB)
            .round()
            * scu_cat::SCOPE_LEVEL_STEP_DB;
        self.scope_level_db = if db == 0.0 { 0.0 } else { db };
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_scope_level(self.scope_level_db));
        }
    }

    fn set_scope_follow_vfo(&mut self, follow: bool) {
        self.settings.follow_vfo = follow;
        save_settings(&self.settings);
        if follow {
            if let Some(mode) = self.scope_mode {
                if let Some(handle) = &self.handle {
                    handle.send_cat(&scu_cat::set_scope_mode(mode.with_center().code()));
                }
            }
        }
    }

    fn push_log(&mut self, line: String) {
        self.cat_log.push(line);
        if self.cat_log.len() > 2000 {
            let excess = self.cat_log.len() - 2000;
            self.cat_log.drain(0..excess);
        }
    }

    /// Parse and apply whatever is typed in `sub`'s entry field.
    fn apply_frequency_for(&mut self, sub: bool) {
        if let Some(hz) = parse_frequency_text(&self.freq_input[sub as usize]) {
            self.send_frequency(sub, hz);
        }
    }

    /// Store, display and send a new frequency on the active VFO.
    fn commit_frequency(&mut self, hz: u64) {
        self.send_frequency(self.rx_sub, hz);
    }

    /// Store and send a frequency for a specific VFO.
    fn send_frequency(&mut self, sub: bool, hz: u64) {
        if hz == 0 || hz > 999_999_990 {
            return;
        }
        if sub {
            self.frequency_b = hz;
        } else {
            self.frequency = hz;
        }
        self.freq_input[sub as usize] = scu_cat::format_hz(hz);
        self.freq_editing[sub as usize] = false;
        let command = if sub {
            scu_cat::set_frequency_b(hz)
        } else {
            scu_cat::set_frequency(hz)
        };
        if let Some(handle) = &self.handle {
            handle.send_cat(&command);
        }
    }

    /// Nudge the active VFO by whole tuning steps (used by the +/− keys).
    fn step_frequency(&mut self, steps: i64) {
        self.step_frequency_on(self.rx_sub, steps);
    }

    /// Nudge a specific VFO by whole tuning steps (used by the scroll wheel on
    /// each VFO card).
    fn step_frequency_on(&mut self, sub: bool, steps: i64) {
        let step = self.settings.freq_step_hz.max(1) as i64;
        let current = if sub {
            self.frequency_b
        } else {
            self.frequency
        };
        let next = (current as i64 + steps * step).clamp(0, 999_999_990) as u64;
        if next != current {
            self.send_frequency(sub, next);
        }
    }

    /// Restore `sub`'s entry field to the radio's current frequency.
    fn reset_frequency_input_for(&mut self, sub: bool) {
        let hz = if sub {
            self.frequency_b
        } else {
            self.frequency
        };
        self.freq_input[sub as usize] = freq_input_text(hz);
        self.freq_editing[sub as usize] = false;
    }

    /// Set the active receive VFO's mode (keyboard shortcuts).
    fn set_mode(&mut self, mode: Mode) {
        self.set_mode_for(self.rx_sub, mode);
    }

    /// Set `sub`'s mode, apply it locally and send it to the radio.
    ///
    /// The FTDX10's `MD` P1 selects the active (`0`) or inactive (`1`) VFO
    /// rather than a fixed VFO-A/VFO-B, so the target is translated against the
    /// currently-active VFO. This still lets the inactive VFO's mode be changed.
    fn set_mode_for(&mut self, sub: bool, mode: Mode) {
        // Apply locally so the dropdown updates immediately; the radio's `MD`
        // echo (or the next poll) confirms it.
        self.mode[sub as usize] = Some(mode);
        if sub == self.rx_sub {
            self.apply_tx_source_for_mode(mode);
        }
        if let Some(handle) = &self.handle {
            let p1 = md_vfo_sub(sub, self.rx_sub);
            handle.send_cat(&scu_cat::set_mode_vfo(p1, mode));
        }
    }

    /// Operating mode of the active receive VFO.
    fn active_mode(&self) -> Option<Mode> {
        self.mode[self.rx_sub as usize]
    }

    /// IF width code of the active receive VFO.
    fn active_if_width(&self) -> u8 {
        self.if_width[self.rx_sub as usize]
    }

    /// Resolved IF bandwidth of the active VFO in Hz, honouring the mode
    /// default when the radio reports the `SH` code as `0`.
    fn active_if_width_hz(&self) -> Option<u16> {
        let model = self.radio.unwrap_or(RadioModel::Ftdx10);
        scu_cat::if_width_hz(model, self.active_mode()?, self.active_if_width())
    }

    /// IF shift (Hz) of the active receive VFO.
    fn active_if_shift_hz(&self) -> i32 {
        self.if_shift_hz[self.rx_sub as usize]
    }

    /// Audio passband `(low_hz, high_hz)` of the active VFO relative to its
    /// carrier, or `None` when the mode has no IF filter.
    fn active_passband_hz(&self) -> Option<(i32, i32)> {
        let model = self.radio.unwrap_or(RadioModel::Ftdx10);
        scu_cat::if_passband_hz(
            model,
            self.active_mode()?,
            self.active_if_width(),
            self.active_if_shift_hz(),
        )
    }

    /// How far the scope screen's centre sits from the VFO carrier, in Hz.
    /// Carrier-centred scope data is RF-referenced, so its centre is the VFO
    /// itself. Filter-centred data is offset by the active filter's centre.
    fn scope_center_offset_hz(&self) -> f64 {
        if self.scope_center == Some(ScopeCenter::Filter) {
            if let Some((low, high)) = self.active_passband_hz() {
                return (low + high) as f64 / 2.0;
            }
        }
        0.0
    }

    /// Frequency of the VFO currently selected for receive.
    fn active_frequency(&self) -> u64 {
        if self.rx_sub {
            self.frequency_b
        } else {
            self.frequency
        }
    }

    fn select_rx_vfo(&mut self, sub: bool) {
        if self.rx_sub == sub {
            return;
        }
        if let Some(handle) = &self.handle {
            let command = scu_cat::select_vfo(sub);
            handle.send_cat(command);
            tracing::info!(command, "app select VFO");
            self.push_log(format!("> {command}"));
        }
        // `rx_sub` is set optimistically just below; ignore the `VS` replies
        // that race the command so a stale one cannot flip it back.
        self.vfo_reply_guard = Some(Instant::now());
        self.begin_vfo_switch(sub, true);
    }

    /// Record that the operating VFO changed. `SH`/`IS` are P1=0-fixed on the
    /// FTDX10 and the radio broadcasts crossed values around the switch, so
    /// those frames are ignored for a short settle window and the per-VFO state
    /// is re-read afterwards (see [`Self::maybe_refresh_vfo`]).
    ///
    /// `local` is `true` when this app initiated the switch. Only then is the
    /// cached frequency re-sent afterwards; for a switch made by the radio or a
    /// rigctld client (WSJT-X), the cached value may be older than what that
    /// client just set, so the frequencies are re-read instead and the scope is
    /// recentred from the fresh reply ([`Self::finish_recentre`]).
    fn begin_vfo_switch(&mut self, sub: bool, local: bool) {
        self.rx_sub = sub;
        if let Some(mode) = self.mode[sub as usize] {
            self.apply_tx_source_for_mode(mode);
        }
        self.recentre_pending = None;
        self.vfo_switch_local = local;
        // The waterfall history belongs to the previous VFO's frequency; drop
        // it so the display doesn't look stuck on the old centre.
        self.waterfall.clear();
        self.vfo_switch_ignore_until = Some(Instant::now() + VFO_SWITCH_SETTLE);
        self.vfo_switch_refresh = true;
    }

    /// Once the settle window after a VFO switch closes, re-read the per-VFO
    /// state and re-assert the active frequency so the radio's native scope
    /// recentres. Modes are read for both VFOs (`MD0`/`MD1` each address one
    /// VFO), so the radio is the source of truth for whichever mode each VFO
    /// holds and no app-side mode memory or re-apply is needed.
    fn maybe_refresh_vfo(&mut self) {
        if !self.vfo_switch_refresh {
            return;
        }
        if self
            .vfo_switch_ignore_until
            .is_some_and(|until| Instant::now() < until)
        {
            return;
        }
        self.vfo_switch_refresh = false;
        self.vfo_switch_ignore_until = None;
        let cf = if self.rx_sub { "CF101;" } else { "CF001;" };
        if let Some(handle) = &self.handle {
            for command in ["MD0;", "MD1;", "FT;", "SH0;", "IS0;", "NL0;", "RL0;", cf] {
                handle.send_cat(command);
            }
            // The native scope follows a *tune*, not the CAT VFO select, so
            // re-asserting the active VFO's frequency forces it to recentre.
            // Skipped for switches we did not initiate: our cached frequency
            // may predate a change made by a rigctld client, and writing it back
            // would detune the radio. Re-read both VFOs instead.
            let hz = self.active_frequency();
            if !self.vfo_switch_local {
                // Re-read both VFOs; the scope is recentred from the fresh
                // reply (see `finish_recentre`), never from our cached value.
                handle.send_cat("FA;");
                handle.send_cat("FB;");
                self.recentre_pending = Some(Instant::now());
            } else if hz != 0 {
                let set = if self.rx_sub {
                    scu_cat::set_frequency_b(hz)
                } else {
                    scu_cat::set_frequency(hz)
                };
                handle.send_cat(&set);
            }
            // Belt and braces: make sure the scope is back in CENTER/follow.
            if self.settings.follow_vfo {
                if let Some(mode) = self.scope_mode {
                    handle.send_cat(&scu_cat::set_scope_mode(mode.with_center().code()));
                }
            }
        }
    }

    /// Complete a scope recentre queued by a switch we did not initiate.
    ///
    /// Called when a fresh `FA`/`FB` reply for VFO `sub` has just been stored.
    /// The radio's scope follows a *tune*, so the active VFO's frequency is
    /// written back, but only the value the radio itself just reported: a
    /// cached value could predate a change made by a rigctld client and detune
    /// the radio. Never done while transmitting.
    fn finish_recentre(&mut self, sub: bool) {
        let Some(since) = self.recentre_pending else {
            return;
        };
        if since.elapsed() > Duration::from_secs(2) || self.tx_keyed() {
            self.recentre_pending = None;
            return;
        }
        if sub != self.rx_sub {
            return;
        }
        self.recentre_pending = None;
        let hz = self.active_frequency();
        if hz == 0 {
            return;
        }
        if let Some(handle) = &self.handle {
            let set = if sub {
                scu_cat::set_frequency_b(hz)
            } else {
                scu_cat::set_frequency(hz)
            };
            handle.send_cat(&set);
        }
    }

    /// Power the transceiver up (`on = true`) or put it into standby.
    ///
    /// The SCU-LAN10 stays reachable while the radio is off, so this is the
    /// only way to bring it up remotely.
    fn set_radio_power(&mut self, on: bool) {
        self.radio_power = Some(on);
        if on {
            // Anything set up during the handshake while the radio was off
            // (audio/scope streams, initial CAT queries) must be redone once
            // the transceiver answers.
            self.power_session.on_power_on_requested();
        }
        let command = scu_cat::set_radio_power(on);
        if let Some(handle) = &self.handle {
            handle.send_cat(command);
            self.push_log(format!("> {command}"));
        }
    }

    fn set_split(&mut self, on: bool) {
        self.split = on;
        self.split_requested = on;
        if let Some(handle) = &self.handle {
            let command = scu_cat::set_split(on);
            handle.send_cat(command);
            tracing::info!(command, "app set split");
            self.push_log(format!("> {command}"));
        }
        self.split_reply_guard = Some(Instant::now());
    }

    fn copy_a_to_b(&mut self) {
        if let Some(handle) = &self.handle {
            handle.send_cat(scu_cat::copy_a_to_b());
        }
    }

    fn copy_b_to_a(&mut self) {
        if let Some(handle) = &self.handle {
            handle.send_cat(scu_cat::copy_b_to_a());
        }
    }

    fn set_rit(&mut self, on: bool) {
        self.rit_on = on;
        if let Some(handle) = &self.handle {
            handle.send_cat(scu_cat::set_rit(on));
        }
    }

    fn set_xit(&mut self, on: bool) {
        self.xit_on = on;
        if let Some(handle) = &self.handle {
            handle.send_cat(scu_cat::set_xit(on));
        }
    }

    /// Set the shared clarifier offset for the active VFO.
    fn set_clarifier_offset(&mut self, hz: i32) {
        self.clarifier_offset_hz = scu_cat::clamp_clarifier_hz(hz);
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_clarifier_offset(
                self.rx_sub,
                self.clarifier_offset_hz,
            ));
        }
    }

    fn clear_clarifier(&mut self) {
        self.clarifier_offset_hz = 0;
        if let Some(handle) = &self.handle {
            handle.send_cat(scu_cat::clear_clarifier());
        }
    }

    fn set_noise_blanker(&mut self, on: bool) {
        self.noise_blanker = on;
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_noise_blanker(on));
        }
    }

    fn set_noise_reduction(&mut self, on: bool) {
        self.noise_reduction = on;
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_noise_reduction(on));
        }
    }

    fn set_auto_notch(&mut self, on: bool) {
        self.auto_notch = on;
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_auto_notch(on));
        }
    }

    fn set_narrow(&mut self, on: bool) {
        self.narrow = on;
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_narrow(on));
        }
    }

    fn set_roofing_filter(&mut self, filter: RoofingFilter) {
        self.roofing_filter = Some(filter);
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_roofing_filter(filter));
        }
    }

    /// Set the noise blanker level (`NL`) for the active VFO.
    ///
    /// `NL` is P1=0-fixed on the FTDX10, so it always addresses the VFO the
    /// radio is operating (the one selected with `VS`); only the cached state
    /// is kept per VFO here.
    fn set_noise_blanker_level(&mut self, level: u8) {
        let sub = self.rx_sub;
        self.noise_blanker_level[sub as usize] = level;
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_noise_blanker_level(level));
        }
    }

    /// Set the noise reduction (DNR) level (`RL`) for the active VFO.
    ///
    /// `RL` is P1=0-fixed on the FTDX10, so it always addresses the VFO the
    /// radio is operating (the one selected with `VS`); only the cached state
    /// is kept per VFO here.
    fn set_noise_reduction_level(&mut self, level: u8) {
        let sub = self.rx_sub;
        self.noise_reduction_level[sub as usize] = level;
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_noise_reduction_level(level));
        }
    }

    /// Set the receiver front-end stage (`PA`).
    fn set_preamp(&mut self, preamp: Preamp) {
        self.preamp = Some(preamp);
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_preamp(preamp));
        }
    }

    /// Set the attenuator step (`RA`).
    fn set_attenuator(&mut self, code: u8) {
        self.attenuator = code;
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_attenuator(code));
        }
    }

    fn set_agc(&mut self, agc: Agc) {
        self.agc = Some(agc);
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_agc(agc));
        }
    }

    fn set_rf_gain(&mut self, value: u8) {
        self.rf_gain = value;
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_rf_gain(value));
        }
    }

    fn set_squelch(&mut self, value: u8) {
        self.squelch = value;
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_squelch(value));
        }
    }

    fn send_cat_input(&mut self) {
        let mut command = self.cat_input.trim().to_string();
        if command.is_empty() {
            return;
        }
        if !command.ends_with(';') {
            command.push(';');
        }
        if let Some(handle) = &self.handle {
            handle.send_cat(&command);
            self.push_log(format!("> {command}"));
        }
        self.cat_input.clear();
    }

    fn poll(&mut self) {
        if self.handle.is_none() {
            return;
        }
        if self.last_poll.elapsed() >= Duration::from_secs(1) {
            self.last_poll = Instant::now();
            // `MD0;`/`MD1;` are relative to the operating VFO, so `VS;` is
            // polled first to keep that association current.
            let cf = if self.rx_sub { "CF101;" } else { "CF001;" };
            if let Some(handle) = &self.handle {
                for cmd in [
                    "FA;",
                    "FB;",
                    "VS;",
                    "MD0;",
                    "MD1;",
                    "FT;",
                    "ST;",
                    "SH0;",
                    "IS0;",
                    cf,
                    "SM0;",
                    "PC;",
                    "PS;",
                    "MG;",
                    "AC;",
                    "RT;",
                    "XT;",
                    "NB0;",
                    "NR0;",
                    "BC0;",
                    "NA0;",
                    "NL0;",
                    "NL1;",
                    "RL0;",
                    "RL1;",
                    "GT0;",
                    "PA0;",
                    "RA0;",
                    "RG0;",
                    "SQ0;",
                    "TX;",
                    "SS05;",
                    "SS01;",
                    "SS04;",
                    "EX040202;",
                    "RM3;",
                    "RM4;",
                    "RM5;",
                    "RM6;",
                    "RM7;",
                    "RM8;",
                    "RM9;",
                ] {
                    handle.send_cat(cmd);
                }
            }
        }
    }

    /// Build the switch connection properties from the current settings.
    #[cfg(not(target_arch = "wasm32"))]
    fn antenna_config(&self) -> AntennaConfig {
        AntennaConfig {
            host: self.settings.antenna_host.clone(),
            port: self.settings.antenna_port,
            username: self.settings.antenna_username.clone(),
            password: self.settings.antenna_password.clone(),
        }
    }

    /// Poll the antenna switch state on an interval while it is enabled. Runs
    /// independently of the radio session, so it works while disconnected.
    #[cfg(not(target_arch = "wasm32"))]
    fn poll_antenna(&mut self, ctx: &egui::Context) {
        self.antenna.drain();
        if !self.settings.antenna_enabled || self.antenna.in_flight() {
            return;
        }
        if self.antenna.take_confirm_due() {
            self.antenna
                .request(self.antenna_config(), AntennaAction::Poll, ctx.clone());
            return;
        }
        let interval = Duration::from_secs(self.settings.antenna_poll_secs.max(1) as u64);
        let due = self
            .antenna
            .since_last_attempt()
            .map(|elapsed| elapsed >= interval)
            .unwrap_or(true);
        if due {
            self.antenna
                .request(self.antenna_config(), AntennaAction::Poll, ctx.clone());
        }
    }

    /// Move the antenna one step up or down. The port is updated optimistically
    /// so the panel reacts instantly; the switch's answer corrects it.
    #[cfg(not(target_arch = "wasm32"))]
    fn antenna_step(&mut self, up: bool, ctx: &egui::Context) {
        let ports = self.settings.antenna_ports.max(1);
        if let Some(current) = self.antenna.current {
            let next = if up {
                current % ports + 1
            } else {
                (current + ports - 2) % ports + 1
            };
            self.antenna.current = Some(next);
        }
        self.antenna.confirm_soon();
        let action = if up {
            AntennaAction::Up
        } else {
            AntennaAction::Down
        };
        self.antenna
            .request(self.antenna_config(), action, ctx.clone());
    }

    /// Select a specific antenna port. The selection is shown optimistically
    /// before the switch confirms it.
    #[cfg(not(target_arch = "wasm32"))]
    fn antenna_set(&mut self, port: u8, ctx: &egui::Context) {
        self.antenna.current = Some(port);
        self.antenna.confirm_soon();
        self.antenna
            .request(self.antenna_config(), AntennaAction::Set(port), ctx.clone());
    }

    /// Read the switch status immediately, regardless of the poll interval.
    #[cfg(not(target_arch = "wasm32"))]
    fn refresh_antenna(&mut self, ctx: &egui::Context) {
        self.antenna
            .request(self.antenna_config(), AntennaAction::Poll, ctx.clone());
    }

    /// Linear t (0..1 in the pane) for a true offset from the scope centre.
    fn scope_pane_t(&self, true_offset_hz: f64) -> f32 {
        (0.5 + true_offset_hz / scope_axis_span_hz(self.span_hz)) as f32
    }

    /// RF frequency (Hz) at pane position `t` (0..1).
    fn scope_hz_at(&self, t: f64) -> f64 {
        let center = self.active_frequency() as f64 + self.scope_center_offset_hz();
        center + (t - 0.5) * scope_axis_span_hz(self.span_hz)
    }

    /// Update the auto-scale bounds from a fresh sweep. The floor drops fast and
    /// the ceiling rises fast so the trace immediately uses the full pane, but
    /// both recover slowly so the display doesn't breathe on every sweep. The
    /// native scope packs its useful amplitude range into the lower half, so a
    /// fixed `1 - raw/255` mapping would leave the top half of the pane empty.
    fn update_spectrum_range(&mut self, bins: &[f32]) {
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for &magnitude in bins {
            lo = lo.min(magnitude);
            hi = hi.max(magnitude);
        }
        if !lo.is_finite() || !hi.is_finite() {
            return;
        }

        const ATTACK: f32 = 0.5;
        const RELEASE: f32 = 0.02;

        if !self.spectrum_lo.is_finite() {
            self.spectrum_lo = lo;
        } else {
            let rate = if lo < self.spectrum_lo {
                ATTACK
            } else {
                RELEASE
            };
            self.spectrum_lo += (lo - self.spectrum_lo) * rate;
        }
        if !self.spectrum_hi.is_finite() {
            self.spectrum_hi = hi;
        } else {
            let rate = if hi > self.spectrum_hi {
                ATTACK
            } else {
                RELEASE
            };
            self.spectrum_hi += (hi - self.spectrum_hi) * rate;
        }
    }

    fn paint_spectrum(&self, painter: &egui::Painter, rect: egui::Rect) {
        painter.rect_filled(rect, 0.0, theme::inset_bg());
        let midline = egui::Stroke::new(1.0, theme::outline());
        painter.line_segment(
            [
                egui::pos2(rect.left(), rect.center().y),
                egui::pos2(rect.right(), rect.center().y),
            ],
            midline,
        );

        if self.latest_bins.len() < 2 {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "waiting for scope data...",
                egui::FontId::proportional(16.0),
                theme::text_dim(),
            );
            return;
        }

        // Auto-scale the trace to the observed magnitude range (with a little
        // headroom) so the noise floor sits near the bottom and signals use the
        // full height, regardless of the band's absolute level.
        let span = (self.spectrum_hi - self.spectrum_lo).max(1e-3);
        let lo = self.spectrum_lo - span * 0.05;
        let denom = (span * 1.1).max(1e-3);

        let n = self.latest_bins.len();
        let mut points = Vec::with_capacity(n);
        for (i, &magnitude) in self.latest_bins.iter().enumerate() {
            let x = rect.left() + rect.width() * i as f32 / (n - 1) as f32;
            let t = ((magnitude - lo) / denom).clamp(0.0, 1.0);
            let y = rect.bottom() - t * rect.height();
            points.push(egui::pos2(x, y));
        }

        let fill_color = theme::spectrum_orange().gamma_multiply(0.15);
        let mut mesh = egui::Mesh::with_texture(egui::TextureId::default());
        mesh.reserve_vertices(n * 2);
        mesh.reserve_triangles((n - 1) * 2);
        for &p in &points {
            mesh.colored_vertex(p, fill_color);
        }
        for &p in &points {
            mesh.colored_vertex(egui::pos2(p.x, rect.bottom()), fill_color);
        }
        for i in 0..(n - 1) {
            let a = i as u32;
            let b = (i + 1) as u32;
            let c = (n + i + 1) as u32;
            let d = (n + i) as u32;
            mesh.add_triangle(a, b, c);
            mesh.add_triangle(a, c, d);
        }
        painter.add(egui::Shape::mesh(mesh));

        painter.add(egui::Shape::line(
            points,
            egui::Stroke::new(1.2, theme::spectrum_orange()),
        ));
    }

    /// Spots visible in `rect` along with their pane x coordinate, sorted left
    /// to right.
    #[cfg(not(target_arch = "wasm32"))]
    fn dx_visible_spots(&self, rect: egui::Rect) -> Vec<(&DxSpot, f32)> {
        if !self.settings.dx_overlay_enabled
            || self.active_frequency() == 0
            || self.span_hz <= 0.0
            || rect.width() <= 0.0
        {
            return Vec::new();
        }
        let center = self.active_frequency() as f64 + self.scope_center_offset_hz();
        let left_hz = self.scope_hz_at(0.0);
        let right_hz = self.scope_hz_at(1.0);
        let now = scu_wavelog::unix_now();
        let max_age_secs = u64::from(self.settings.dx_max_age_minutes) * 60;
        let mut spots: Vec<(&DxSpot, f32)> = self
            .dx_cluster
            .spots()
            .iter()
            .filter_map(|spot| {
                let hz = spot.frequency_hz as f64;
                if hz < left_hz || hz > right_hz {
                    return None;
                }
                if max_age_secs > 0 {
                    if let Some(when) = spot.when_unix {
                        if now.saturating_sub(when) > max_age_secs {
                            return None;
                        }
                    }
                }
                let x = (rect.left() + rect.width() * self.scope_pane_t(hz - center))
                    .clamp(rect.left(), rect.right());
                Some((spot, x))
            })
            .collect();
        spots.sort_by(|a, b| a.1.total_cmp(&b.1));
        spots
    }

    /// Draw DX cluster spot markers, callsign labels and the hover tooltip on
    /// the spectrum/waterfall. No-op on the browser build for now.
    fn paint_dx_spots(&self, painter: &egui::Painter, rect: egui::Rect) {
        #[cfg(not(target_arch = "wasm32"))]
        self.paint_dx_spots_native(painter, rect);
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (painter, rect);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn paint_dx_spots_native(&self, painter: &egui::Painter, rect: egui::Rect) {
        let visible = self.dx_visible_spots(rect);
        if visible.is_empty() {
            return;
        }
        let pointer = painter
            .ctx()
            .input(|i| i.pointer.hover_pos())
            .filter(|pos| rect.contains(*pos));
        let hovered = pointer.and_then(|pos| {
            visible
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| (a.1 - pos.x).abs().total_cmp(&(b.1 - pos.x).abs()))
                .and_then(|(index, (_, x))| ((*x - pos.x).abs() <= DX_SPOT_HIT_PX).then_some(index))
        });

        let base_color = theme::freq_cyan();
        for (index, (_, x)) in visible.iter().enumerate() {
            let is_hovered = hovered == Some(index);
            let color = if is_hovered {
                theme::warn_amber()
            } else {
                base_color
            };
            let line_alpha = if is_hovered { 0.9 } else { 0.32 };
            painter.line_segment(
                [egui::pos2(*x, rect.top()), egui::pos2(*x, rect.bottom())],
                egui::Stroke::new(
                    if is_hovered { 1.5 } else { 1.0 },
                    color.gamma_multiply(line_alpha),
                ),
            );
            // A small top marker makes the spot position readable even when a
            // label lane is unavailable.
            painter.line_segment(
                [
                    egui::pos2((*x - 3.0).max(rect.left()), rect.top() + 1.5),
                    egui::pos2((*x + 3.0).min(rect.right()), rect.top() + 1.5),
                ],
                egui::Stroke::new(2.5, color),
            );
        }

        if self.settings.dx_show_labels {
            let lane_count = (((rect.height() - 10.0) / 15.0).floor() as usize).clamp(1, 4);
            let mut lane_end = vec![f32::NEG_INFINITY; lane_count];
            let font = egui::FontId::monospace(10.0);
            for (index, (spot, x)) in visible.iter().enumerate() {
                if spot.spotted.is_empty() {
                    continue;
                }
                let is_hovered = hovered == Some(index);
                let text_color = if is_hovered {
                    theme::warn_amber()
                } else {
                    theme::text()
                };
                let call_galley =
                    painter.layout_no_wrap(spot.spotted.clone(), font.clone(), text_color);
                let code = spot.country_code();
                let show_flag = code
                    .as_deref()
                    .is_some_and(|code| self.flags.can_paint(code));
                let code_galley = if show_flag {
                    None
                } else {
                    code.as_ref().map(|code| {
                        painter.layout_no_wrap(
                            code.clone(),
                            egui::FontId::monospace(9.0),
                            theme::on_accent(),
                        )
                    })
                };
                let badge_w = if show_flag {
                    crate::flags::FLAG_DRAW_W
                } else {
                    code_galley
                        .as_ref()
                        .map(|galley| galley.size().x + 6.0)
                        .unwrap_or(0.0)
                };
                let badge_gap = if show_flag || code_galley.is_some() {
                    3.0
                } else {
                    0.0
                };
                let width = 4.0 + badge_w + badge_gap + call_galley.size().x + 4.0;
                let left = (*x - width / 2.0).clamp(
                    rect.left() + 2.0,
                    (rect.right() - width - 2.0).max(rect.left() + 2.0),
                );
                let Some(lane) = lane_end.iter().position(|end| left > *end + 4.0) else {
                    continue;
                };
                let y = rect.top() + 5.0 + lane as f32 * 15.0;
                if y + 14.0 > rect.bottom() {
                    continue;
                }
                lane_end[lane] = left + width;
                let chip = egui::Rect::from_min_size(egui::pos2(left, y), egui::vec2(width, 14.0));
                let bg = theme::inset_bg();
                painter.rect_filled(
                    chip,
                    2.0,
                    egui::Color32::from_rgba_unmultiplied(bg.r(), bg.g(), bg.b(), 215),
                );
                let mut cursor = left + 4.0;
                if show_flag {
                    let flag_rect = egui::Rect::from_min_size(
                        egui::pos2(cursor, y + 1.0),
                        egui::vec2(crate::flags::FLAG_DRAW_W, crate::flags::FLAG_DRAW_H),
                    );
                    if let Some(code) = code.as_deref() {
                        let _ = self.flags.paint(painter, flag_rect, code);
                    }
                    cursor += badge_w + badge_gap;
                } else if let Some(code_galley) = code_galley {
                    let badge = egui::Rect::from_min_size(
                        egui::pos2(cursor, y + 1.0),
                        egui::vec2(badge_w, 12.0),
                    );
                    painter.rect_filled(badge, 2.0, theme::accent());
                    let code_offset = (12.0 - code_galley.size().y).max(0.0) / 2.0;
                    painter.galley(
                        egui::pos2(cursor + 3.0, y + 1.0 + code_offset),
                        code_galley,
                        theme::on_accent(),
                    );
                    cursor += badge_w + badge_gap;
                }
                painter.galley(egui::pos2(cursor, y + 1.0), call_galley, text_color);
            }
        }

        let Some(pos) = pointer else {
            return;
        };
        let Some(index) = hovered else {
            return;
        };
        let (spot, _) = visible[index];
        paint_dx_tooltip(painter, rect, pos, spot);
    }

    /// Find the DX spot whose marker is within the click/hover threshold of
    /// `x` inside `rect`. Returns `(frequency_hz, callsign)`.
    fn dx_spot_at(&self, rect: egui::Rect, x: f32) -> Option<(u64, String, Option<Mode>)> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let visible = self.dx_visible_spots(rect);
            visible
                .iter()
                .min_by(|(_, a), (_, b)| (*a - x).abs().total_cmp(&(*b - x).abs()))
                .and_then(|(spot, spot_x)| {
                    ((*spot_x - x).abs() <= DX_SPOT_HIT_PX).then(|| {
                        (
                            spot.frequency_hz,
                            spot.spotted.clone(),
                            dx_table::spot_radio_mode(spot),
                        )
                    })
                })
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (rect, x);
            None
        }
    }

    /// Frequency ribbon drawn next to the waterfall in the style of kiwisdr: a
    /// solid bar carrying tick marks and frequency labels, with the passband
    /// bracket across its top.
    fn paint_frequency_scale(&self, painter: &egui::Painter, scale_rect: egui::Rect) {
        painter.rect_filled(scale_rect, 0.0, theme::card_bg());
        painter.line_segment(
            [
                egui::pos2(scale_rect.left(), scale_rect.bottom()),
                egui::pos2(scale_rect.right(), scale_rect.bottom()),
            ],
            egui::Stroke::new(1.0, theme::outline()),
        );

        if self.active_frequency() == 0 || self.span_hz <= 0.0 {
            return;
        }

        let center = self.active_frequency() as f64 + self.scope_center_offset_hz();
        let left_hz = self.scope_hz_at(0.0);
        let right_hz = self.scope_hz_at(1.0);
        let span = (right_hz - left_hz).max(1.0);
        let x_for =
            |hz: f64| scale_rect.left() + scale_rect.width() * self.scope_pane_t(hz - center);

        let target = (scale_rect.width() / 100.0).max(2.0) as f64;
        let step = nice_step(span / target);
        let first = (left_hz / step).ceil() * step;
        let font = egui::FontId::monospace(10.0);
        let tick = egui::Stroke::new(1.0, theme::text_faint());

        // Minor ticks, close enough to read a value off a screenshot but never
        // tighter than `MIN_MINOR_PX`. On a 100 kHz span this lands on 1 kHz.
        const MIN_MINOR_PX: f32 = 10.0;
        let max_minor = (scale_rect.width() / MIN_MINOR_PX).max(2.0) as f64;
        let minor = nice_step_floor(span / max_minor);
        if minor < step {
            let minor_tick = egui::Stroke::new(1.0, theme::outline());
            let mut hz = (left_hz / minor).ceil() * minor;
            let mut guard = 0;
            while hz <= right_hz + minor * 1e-3 && guard < 4096 {
                let x = x_for(hz);
                painter.line_segment(
                    [
                        egui::pos2(x, scale_rect.top() + 16.5),
                        egui::pos2(x, scale_rect.top() + 19.0),
                    ],
                    minor_tick,
                );
                hz += minor;
                guard += 1;
            }
        }

        let mut hz = first;
        let mut guard = 0;
        while hz <= right_hz + step * 1e-3 && guard < 128 {
            let x = x_for(hz);
            painter.line_segment(
                [
                    egui::pos2(x, scale_rect.top() + 14.0),
                    egui::pos2(x, scale_rect.top() + 19.0),
                ],
                tick,
            );
            painter.text(
                egui::pos2(x, scale_rect.bottom() - 2.0),
                egui::Align2::CENTER_BOTTOM,
                format_hz_label(hz),
                font.clone(),
                theme::text(),
            );
            hz += step;
            guard += 1;
        }

        self.paint_passband(painter, scale_rect);
    }

    /// Center-tuned (carrier) marker drawn through a pane as a vertical line at
    /// the middle, where the active VFO sits.
    fn paint_carrier(&self, painter: &egui::Painter, full_rect: egui::Rect) {
        if self.active_frequency() == 0 || self.span_hz <= 0.0 {
            return;
        }
        // The carrier sits at the pane centre for a carrier-centred scope; for a
        // filter-centred one it is offset by the scope centre reference.
        let offset = self.scope_center_offset_hz();
        let x = full_rect.left() + full_rect.width() * self.scope_pane_t(-offset);
        painter.line_segment(
            [
                egui::pos2(x, full_rect.top()),
                egui::pos2(x, full_rect.bottom()),
            ],
            egui::Stroke::new(1.0, theme::warn_amber()),
        );
    }

    /// Passband bracket drawn across the top of the frequency ribbon, spanning
    /// the audio frequencies the IF filter passes with the carrier at the pane
    /// centre. Amber while too narrow to resolve, green once zoomed in past
    /// [`PASSBAND_GREEN_MIN_PX`], echoing kiwisdr.
    fn paint_passband(&self, painter: &egui::Painter, rect: egui::Rect) {
        let Some((low_hz, high_hz)) = self.active_passband_hz() else {
            return;
        };
        if self.active_frequency() == 0 || self.span_hz <= 0.0 {
            return;
        }
        // `low_hz`/`high_hz` are relative to the carrier; the pane centre is the
        // scope centre, which is offset from the carrier in FILTER mode.
        let offset = self.scope_center_offset_hz();
        let x_for = |hz: i32| rect.left() + rect.width() * self.scope_pane_t(hz as f64 - offset);
        let raw_left = x_for(low_hz);
        let raw_right = x_for(high_hz);
        if raw_right < rect.left() || raw_left > rect.right() {
            return;
        }
        let left = raw_left.max(rect.left());
        let right = raw_right.min(rect.right());

        let color = if right - left >= PASSBAND_GREEN_MIN_PX {
            theme::spectrum_orange()
        } else {
            theme::warn_amber()
        };
        let y = rect.top() + 7.0;
        let cap = 5.0;
        let stroke = egui::Stroke::new(1.5, color);
        painter.line_segment([egui::pos2(left, y), egui::pos2(right, y)], stroke);
        painter.line_segment(
            [egui::pos2(left, y - cap), egui::pos2(left, y + cap)],
            stroke,
        );
        painter.line_segment(
            [egui::pos2(right, y - cap), egui::pos2(right, y + cap)],
            stroke,
        );
    }

    /// Current IF width and roofing filter, overlaid in the waterfall corner so
    /// the operator can see what the passband bracket represents.
    fn paint_scope_info(&self, painter: &egui::Painter, rect: egui::Rect) {
        let width = match self.active_if_width_hz() {
            Some(hz) if hz >= 1000 => format!("{:.1} kHz", hz as f64 / 1000.0),
            Some(hz) => format!("{hz} Hz"),
            None => "--".to_string(),
        };
        let rfil = self
            .roofing_filter
            .map(|filter| filter.label())
            .unwrap_or("--");
        if width == "--" && rfil == "--" {
            return;
        }
        let span = if self.span_hz >= 1_000_000.0 {
            format!("{:.1} MHz", self.span_hz / 1_000_000.0)
        } else {
            format!("{:.0} kHz", self.span_hz / 1_000.0)
        };
        let ctr = self
            .scope_center
            .map(|center| center.label())
            .unwrap_or("--");
        let text = format!("IF {width}   RFIL {rfil}   SPAN {span}   CTR {ctr}");

        let font = egui::FontId::monospace(11.0);
        let galley = painter.layout_no_wrap(text, font, theme::text());
        let pad = egui::vec2(5.0, 3.0);
        let chip = galley.size() + pad * 2.0;
        let pos = egui::pos2(rect.left() + 6.0, rect.bottom() - 6.0 - chip.y);
        let bg_rect = egui::Rect::from_min_size(pos, chip);
        let bg = theme::card_bg();
        let bg = egui::Color32::from_rgba_unmultiplied(bg.r(), bg.g(), bg.b(), 210);
        painter.rect_filled(bg_rect, 3.0, bg);
        painter.galley(pos + pad, galley, theme::text());
    }

    fn ui_top(&mut self, root: &mut egui::Ui) {
        egui::Panel::top(egui::Id::new("top"))
            .frame(theme::top_bar_frame())
            .show(root, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("SCU-LAN10")
                            .strong()
                            .color(theme::accent()),
                    );
                    ui.separator();

                    let mut config_changed = false;
                    ui.label(
                        egui::RichText::new("HOST")
                            .small()
                            .color(theme::text_faint()),
                    );
                    config_changed |= ui
                        .add(egui::TextEdit::singleline(&mut self.config.host).desired_width(120.0))
                        .changed();
                    ui.label(
                        egui::RichText::new("PORT")
                            .small()
                            .color(theme::text_faint()),
                    );
                    config_changed |= ui
                        .add(
                            egui::DragValue::new(&mut self.config.base_port)
                                .range(1..=65535)
                                .speed(1.0),
                        )
                        .changed();
                    #[cfg(target_arch = "wasm32")]
                    {
                        ui.label(
                            egui::RichText::new("BRIDGE")
                                .small()
                                .color(theme::text_faint()),
                        );
                        let mut bridge = self.config.bridge_url.clone().unwrap_or_default();
                        if ui
                            .add(egui::TextEdit::singleline(&mut bridge).desired_width(160.0))
                            .changed()
                        {
                            self.config.bridge_url = Some(bridge);
                            config_changed = true;
                        }
                    }
                    ui.label(
                        egui::RichText::new("USER")
                            .small()
                            .color(theme::text_faint()),
                    );
                    config_changed |= ui
                        .add(
                            egui::TextEdit::singleline(&mut self.config.username)
                                .desired_width(90.0),
                        )
                        .changed();
                    ui.label(
                        egui::RichText::new("PASS")
                            .small()
                            .color(theme::text_faint()),
                    );
                    config_changed |= ui
                        .add(
                            egui::TextEdit::singleline(&mut self.config.password)
                                .password(true)
                                .desired_width(90.0),
                        )
                        .changed();
                    if config_changed {
                        save_config(&self.config);
                    }

                    ui.separator();
                    if self.connected() {
                        if ui
                            .add(egui::Button::new(
                                egui::RichText::new("Disconnect")
                                    .strong()
                                    .color(theme::tx_red()),
                            ))
                            .clicked()
                        {
                            self.disconnect();
                        }
                    } else if ui
                        .add_enabled(
                            !self.connecting,
                            egui::Button::new(egui::RichText::new("Connect").strong()),
                        )
                        .clicked()
                    {
                        let ctx = ui.ctx().clone();
                        self.clear_reconnect();
                        self.connect(ctx);
                    }

                    if ui
                        .add(egui::Button::new(egui::RichText::new("Settings")))
                        .on_hover_text("Show appearance and meter options")
                        .clicked()
                    {
                        self.show_settings = !self.show_settings;
                    }

                    ui.separator();
                    ui.menu_button("Layouts", |ui| self.layouts_menu(ui));
                    ui.menu_button("Panels", |ui| self.panels_menu(ui));
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        let popped = self.is_popped(Pane::DxCluster);
                        let label = if popped {
                            "DX Cluster (floating)"
                        } else {
                            "DX Cluster"
                        };
                        let tip = if popped {
                            "Focus the floating DX Cluster window"
                        } else {
                            "Open the DX Cluster table in its own window (popped out)"
                        };
                        if ui
                            .add(egui::Button::new(egui::RichText::new(label).small()))
                            .on_hover_text(tip)
                            .clicked()
                        {
                            if popped {
                                let viewport_id =
                                    egui::ViewportId::from_hash_of(("scu-popout", Pane::DxCluster));
                                ui.ctx().send_viewport_cmd_to(
                                    viewport_id,
                                    egui::ViewportCommand::Focus,
                                );
                            } else {
                                self.request_popout(Pane::DxCluster);
                            }
                        }
                        let popped = self.is_popped(Pane::Swl);
                        let label = if popped { "SWL (floating)" } else { "SWL" };
                        let tip = if popped {
                            "Focus the floating SWL window"
                        } else {
                            "Open the shortwave broadcast table in its own window"
                        };
                        if ui
                            .add(egui::Button::new(egui::RichText::new(label).small()))
                            .on_hover_text(tip)
                            .clicked()
                        {
                            if popped {
                                let viewport_id =
                                    egui::ViewportId::from_hash_of(("scu-popout", Pane::Swl));
                                ui.ctx().send_viewport_cmd_to(
                                    viewport_id,
                                    egui::ViewportCommand::Focus,
                                );
                            } else {
                                self.request_popout(Pane::Swl);
                            }
                        }
                    }
                    ui.menu_button(
                        format!("Theme: {}", self.settings.theme_kind.label()),
                        |ui| self.theme_menu(ui),
                    );
                    ui.menu_button(format!("Scale: {}", self.settings.ui_scale.label()), |ui| {
                        self.scale_menu(ui)
                    });
                    ui.separator();

                    ui.label(egui::RichText::new(&self.status).color(self.status_color()));
                    #[cfg(not(target_arch = "wasm32"))]
                    if self.settings.wavelog_enabled {
                        let (color, text, tip) = self.wavelog_badge();
                        ui.separator();
                        ui.label(egui::RichText::new(text).small().color(color))
                            .on_hover_text(tip);
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    if self.settings.dx_overlay_enabled {
                        let (color, text, tip) = self.dx_cluster_badge();
                        ui.separator();
                        ui.label(egui::RichText::new(text).small().color(color))
                            .on_hover_text(tip);
                    }
                    if let Some(note) = self.active_notice() {
                        ui.separator();
                        ui.label(egui::RichText::new(note).small().color(theme::warn_amber()));
                    }

                    if let Some(radio) = self.radio {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                egui::RichText::new(radio.name())
                                    .monospace()
                                    .color(theme::text_dim()),
                            );
                        });
                    }
                });
            });
    }

    /// Colour-coded connection status text.
    fn status_color(&self) -> egui::Color32 {
        if self.status.starts_with("connected") {
            theme::rx_green()
        } else if self.status.contains("failed")
            || self.status.contains("unavailable")
            || self.status.starts_with("disconnected:")
        {
            theme::tx_red()
        } else {
            theme::text_dim()
        }
    }

    /// Operate pane: transmit key, ATU tune and the quick operate toggles.
    fn pane_operate(&mut self, ui: &mut egui::Ui) {
        let mut ptt_held = false;
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ptt_held = self.ptt_button(ui);
                if self.tune_button(ui) {
                    self.start_atu_tune();
                }
            });
            ui.add_space(10.0);
            ui.separator();
            ui.add_space(6.0);
            ui.vertical(|ui| {
                self.quick_toggles(ui);
                ui.add_space(6.0);
                self.ui_tx_power(ui);
                ui.add_space(6.0);
                self.vfo_switch_buttons(ui);
            });
        });
        if self.settings.show_tx_mic_gain {
            ui.add_space(6.0);
            self.ui_radio_mic_gain(ui);
        }
        self.ptt_held = ptt_held;
    }

    /// Antenna pane: controls for the external LAN antenna switch. Independent
    /// of the radio session.
    #[cfg(not(target_arch = "wasm32"))]
    fn pane_antenna(&mut self, ui: &mut egui::Ui) {
        if !self.settings.antenna_enabled {
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new("Antenna switch control is disabled.").color(theme::text_dim()),
            );
            ui.label(
                egui::RichText::new("Enable it in Settings \u{203a} Antenna.")
                    .small()
                    .color(theme::text_faint()),
            );
            return;
        }

        theme::section(ui, "Antenna");
        let current = self.antenna.current;
        let ports = self.settings.antenna_ports;
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Current").color(theme::text_dim()));
            let text = current
                .map(|port| port.to_string())
                .unwrap_or_else(|| "--".to_string());
            ui.label(egui::RichText::new(text).strong().color(theme::accent()));
            if !self.antenna.band.is_empty() {
                ui.label(
                    egui::RichText::new(&self.antenna.band)
                        .small()
                        .color(theme::text_faint()),
                );
            }
            if ui
                .add(egui::Button::new("Refresh").small())
                .on_hover_text("Refresh the switch status now")
                .clicked()
            {
                self.refresh_antenna(&ctx);
            }
            if self.antenna.in_flight() {
                ui.spinner();
            }
        });

        ui.horizontal_wrapped(|ui| {
            for port in 1..=ports {
                if toggle_chip(ui, current == Some(port), &port.to_string()) {
                    self.antenna_set(port, &ctx);
                }
            }
        });

        ui.horizontal(|ui| {
            if ui
                .button("ANT UP")
                .on_hover_text("Move to the next antenna port")
                .clicked()
            {
                self.antenna_step(true, &ctx);
            }
            if ui
                .button("ANT DOWN")
                .on_hover_text("Move to the previous antenna port")
                .clicked()
            {
                self.antenna_step(false, &ctx);
            }
        });

        if let Some(err) = self.antenna.error.clone() {
            ui.label(egui::RichText::new(err).small().color(theme::tx_red()));
        }
    }

    // ---- Voice TX (recorded message playback) --------------------------------

    /// Whether a voice-message playback currently owns the transmitter.
    #[cfg(not(target_arch = "wasm32"))]
    fn voice_tx_keyed(&self) -> bool {
        self.voice_tx.playback.is_some()
    }

    /// Advance the voice-message state machine and pick up dropped files.
    #[cfg(not(target_arch = "wasm32"))]
    fn tick_voice_tx(&mut self, ctx: &egui::Context) {
        // Files dropped anywhere on the window are added to the playlist.
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() {
            let mut added = 0;
            let mut rejected = 0;
            for path in dropped {
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if matches!(ext.as_str(), "wav" | "wave" | "flac") {
                    if self.voice_tx.add_audio_path(path) {
                        added += 1;
                    }
                } else {
                    rejected += 1;
                }
            }
            if added > 0 {
                self.voice_tx.playlist.save();
                self.voice_tx.status = format!("Added {added} message(s).");
            }
            if rejected > 0 {
                self.voice_tx.status =
                    format!("Ignored {rejected} unsupported file(s) (use WAV or FLAC).");
            }
        }

        // Local preview monitoring (independent of the radio session).
        if let Some(session) = &self.voice_tx.preview {
            session.preview.set_volume(self.settings.volume);
            session.preview.set_gain(self.settings.voice_tx_gain);
        }
        if self
            .voice_tx
            .preview
            .as_ref()
            .is_some_and(|s| s.preview.done())
        {
            let name = self
                .voice_tx
                .preview
                .as_ref()
                .and_then(|s| self.voice_tx.playlist.entries.get(s.index))
                .map(|entry| entry.display_name())
                .unwrap_or_default();
            self.stop_preview(&format!("Preview finished {name}"));
        }

        if self.voice_tx.playback.is_none() {
            return;
        }
        // Safety handover: a manual or external key-up takes over from a playing
        // message instead of mixing with it.
        if self.manual_ptt(ctx) || self.cat_server.external_ptt_active() {
            self.cancel_voice_tx("Interrupted: transmitter keyed manually");
            return;
        }
        if self.handle.is_none() {
            self.cancel_voice_tx("");
            return;
        }

        let now = Instant::now();
        let mut start_clip = None;
        let mut finished = false;
        if let Some(pb) = &mut self.voice_tx.playback {
            match &pb.phase {
                PlaybackPhase::LeadIn { until } if now >= *until => {
                    start_clip = pb.prepared.take();
                    if start_clip.is_none() {
                        finished = true;
                    }
                }
                PlaybackPhase::Streaming(tx) if tx.done() => finished = true,
                _ => {}
            }
        }
        if let Some(clip) = start_clip {
            let Some(handle) = self.handle.clone() else {
                self.cancel_voice_tx("");
                return;
            };
            let sink: TxAudioSink = Box::new(move |body: &[u8]| handle.send_tx_audio(body));
            let tx = FileTx::start(
                clip,
                self.settings.voice_tx_gain,
                self.settings.voice_tx_tail_ms,
                sink,
            );
            if let Some(pb) = &mut self.voice_tx.playback {
                pb.phase = PlaybackPhase::Streaming(tx);
            }
        } else if finished {
            let name = self
                .voice_tx
                .playback
                .as_ref()
                .and_then(|pb| self.voice_tx.playlist.entries.get(pb.index))
                .map(|entry| entry.display_name())
                .unwrap_or_default();
            self.cancel_voice_tx(&format!("Finished {name}"));
        }
    }

    /// Key the transmitter and queue a playlist entry for transmission.
    #[cfg(not(target_arch = "wasm32"))]
    fn start_voice_tx(&mut self, index: usize) {
        if self.voice_tx.playback.is_some() {
            return;
        }
        if self.handle.is_none() {
            self.voice_tx.status = "Connect to the radio first.".into();
            return;
        }
        if self.tx_keyed() {
            self.voice_tx.status = "Release PTT before transmitting a message.".into();
            return;
        }
        let Some(entry) = self.voice_tx.playlist.entries.get(index).cloned() else {
            return;
        };
        let path = entry.path_buf();
        if !path.is_file() {
            self.voice_tx.status = format!("Missing file: {}", path.display());
            return;
        }
        match decode_file(&path) {
            Ok(clip) => {
                let prepared = clip.into_prepared();
                if prepared.frames() == 0 {
                    self.voice_tx.status = "File contains no audio.".into();
                    return;
                }
                let audio_frames = prepared.frames() as u64;
                let lead_ms = self.settings.voice_tx_lead_ms as u64;
                self.stop_preview("");
                self.voice_tx.playback = Some(Playback {
                    index,
                    prepared: Some(prepared),
                    phase: PlaybackPhase::LeadIn {
                        until: Instant::now() + Duration::from_millis(lead_ms),
                    },
                    audio_frames,
                });
                self.voice_tx.status = format!("Transmitting {}...", entry.display_name());
                self.push_log(format!("> TX voice message: {}", entry.display_name()));
            }
            Err(e) => {
                self.voice_tx.status = format!("Cannot play {}: {e}", entry.display_name());
            }
        }
    }

    /// Stop any voice-message playback and optionally set the status line.
    #[cfg(not(target_arch = "wasm32"))]
    fn cancel_voice_tx(&mut self, message: &str) {
        if let Some(mut pb) = self.voice_tx.playback.take() {
            if let PlaybackPhase::Streaming(tx) = &mut pb.phase {
                tx.stop();
            }
            self.voice_tx.status = message.to_string();
        }
    }

    /// Play a playlist entry locally through the RX output without keying TX.
    #[cfg(not(target_arch = "wasm32"))]
    fn start_preview(&mut self, index: usize) {
        self.stop_preview("");
        let Some(entry) = self.voice_tx.playlist.entries.get(index).cloned() else {
            return;
        };
        let path = entry.path_buf();
        if !path.is_file() {
            self.voice_tx.status = format!("Missing file: {}", path.display());
            return;
        }
        match decode_file(&path) {
            Ok(clip) => {
                let prepared = clip.into_prepared();
                if prepared.frames() == 0 {
                    self.voice_tx.status = "File contains no audio.".into();
                    return;
                }
                match Preview::start(
                    prepared,
                    self.settings.voice_tx_gain,
                    self.settings.volume,
                    self.settings.rx_device.clone(),
                ) {
                    Ok(preview) => {
                        self.voice_tx.preview = Some(PreviewSession { index, preview });
                        self.voice_tx.status =
                            format!("Previewing {} (local only)", entry.display_name());
                    }
                    Err(e) => {
                        self.voice_tx.status = format!("Preview unavailable: {e}");
                    }
                }
            }
            Err(e) => {
                self.voice_tx.status = format!("Cannot play {}: {e}", entry.display_name());
            }
        }
    }

    /// Stop local preview monitoring and optionally set the status line.
    #[cfg(not(target_arch = "wasm32"))]
    fn stop_preview(&mut self, message: &str) {
        if let Some(mut session) = self.voice_tx.preview.take() {
            session.preview.stop();
            self.voice_tx.status = message.to_string();
        }
    }

    /// Voice TX panel: playlist, playback controls and the record dialog opener.
    #[cfg(not(target_arch = "wasm32"))]
    fn pane_voice_tx(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "Record & TX");
        ui.label(
            egui::RichText::new(
                "Transmit pre-recorded WAV/FLAC messages on air using the current mode. \
                 Starting a message keys the transmitter.",
            )
            .small()
            .color(theme::text_faint()),
        );

        let mut start: Option<usize> = None;
        let mut stop = false;
        let mut remove: Option<usize> = None;
        let mut preview_play: Option<usize> = None;
        let mut preview_stop = false;

        ui.horizontal_wrapped(|ui| {
            if IconButton::new(Icon::Add)
                .tooltip("Add WAV or FLAC files to the playlist (or drop them on the window)")
                .show(ui)
                .clicked()
            {
                if let Some(files) = rfd::FileDialog::new()
                    .add_filter("Audio (WAV, FLAC)", &["wav", "flac", "wave"])
                    .pick_files()
                {
                    let added = self.voice_tx.add_paths(files);
                    if added > 0 {
                        self.voice_tx.playlist.save();
                        self.voice_tx.status = format!("Added {added} message(s).");
                    }
                }
            }
            if IconButton::new(Icon::Record)
                .tooltip("Record a message")
                .show(ui)
                .clicked()
            {
                self.voice_tx.show_record_dialog = true;
                if self.voice_tx.record_device.is_none() {
                    self.voice_tx.record_device = self.settings.mic_device.clone();
                }
                self.tx_input_devices = MicInput::devices();
            }
        });

        if !self.voice_tx.status.is_empty() {
            ui.label(
                egui::RichText::new(&self.voice_tx.status)
                    .small()
                    .color(theme::text_faint()),
            );
        }

        let mut gain = self.settings.voice_tx_gain;
        let response = ui.add(
            egui::Slider::new(&mut gain, 0.0..=4.0)
                .text("Playback gain")
                .logarithmic(true),
        );
        let wheeled = widgets::scroll_value(ui, &response, &mut gain, 0.05, 0.0, 4.0);
        if response.changed() || wheeled {
            self.settings.voice_tx_gain = gain;
            if let Some(PlaybackPhase::Streaming(tx)) =
                self.voice_tx.playback.as_ref().map(|p| &p.phase)
            {
                tx.set_gain(gain);
            }
            if let Some(session) = &self.voice_tx.preview {
                session.preview.set_gain(gain);
            }
            save_settings(&self.settings);
        }

        egui::CollapsingHeader::new("Timing").show(ui, |ui| {
            let mut lead = self.settings.voice_tx_lead_ms as i32;
            let response = ui.add(egui::Slider::new(&mut lead, 0..=2000).text("Lead-in (ms)"));
            let wheeled = widgets::scroll_value(ui, &response, &mut lead, 10, 0, 2000);
            if response.changed() || wheeled {
                self.settings.voice_tx_lead_ms = lead as u32;
                save_settings(&self.settings);
            }
            let mut tail = self.settings.voice_tx_tail_ms as i32;
            let response = ui.add(egui::Slider::new(&mut tail, 0..=2000).text("Tail (ms)"));
            let wheeled = widgets::scroll_value(ui, &response, &mut tail, 10, 0, 2000);
            if response.changed() || wheeled {
                self.settings.voice_tx_tail_ms = tail as u32;
                save_settings(&self.settings);
            }
        });

        ui.add_space(4.0);
        let entries = self.voice_tx.playlist.entries.clone();
        if entries.is_empty() {
            ui.label(
                egui::RichText::new("No messages yet. Add WAV/FLAC files or record one.")
                    .small()
                    .color(theme::text_faint()),
            );
        }
        let active_index = self.voice_tx.playback.as_ref().map(|p| p.index);
        let progress = self
            .voice_tx
            .playback
            .as_ref()
            .map(|p| p.progress_fraction())
            .unwrap_or(0.0);
        let preview_index = self.voice_tx.preview.as_ref().map(|s| s.index);
        let preview_progress = self
            .voice_tx
            .preview
            .as_ref()
            .map(|s| s.preview.progress_fraction())
            .unwrap_or(0.0);
        let preview_total_ms = self
            .voice_tx
            .preview
            .as_ref()
            .map(|s| s.preview.duration_ms())
            .unwrap_or(0);
        for (index, entry) in entries.iter().enumerate() {
            let exists = entry.exists();
            let is_active = active_index == Some(index);
            let is_previewing = preview_index == Some(index);
            ui.horizontal(|ui| {
                // Local monitor play/stop: never keys the transmitter.
                if is_previewing {
                    if IconButton::new(Icon::Stop)
                        .tooltip("Stop local preview")
                        .tint(theme::rx_green())
                        .show(ui)
                        .clicked()
                    {
                        preview_stop = true;
                    }
                } else if IconButton::new(Icon::Play)
                    .tooltip(if exists {
                        "Listen locally (no transmit)"
                    } else {
                        "File not found"
                    })
                    .enabled(exists)
                    .show(ui)
                    .clicked()
                {
                    preview_play = Some(index);
                }
                // On-air transmit start/stop.
                if is_active {
                    if IconButton::new(Icon::Stop)
                        .tooltip("Stop transmitting")
                        .tint(theme::tx_red())
                        .show(ui)
                        .clicked()
                    {
                        stop = true;
                    }
                } else if IconButton::new(Icon::Broadcast)
                    .tooltip(if !exists {
                        "File not found"
                    } else if active_index.is_some() {
                        "Another message is transmitting"
                    } else {
                        "Transmit on air"
                    })
                    .enabled(exists && active_index.is_none())
                    .show(ui)
                    .clicked()
                {
                    start = Some(index);
                }
                ui.label(entry.display_name());
                if let Some(ms) = self.voice_tx.durations.get(index).copied().flatten() {
                    ui.label(egui::RichText::new(format_duration(ms)).small().weak());
                }
                if !exists {
                    ui.label(
                        egui::RichText::new("missing")
                            .small()
                            .color(theme::tx_red()),
                    );
                }
                if !is_active
                    && IconButton::new(Icon::Cross)
                        .tooltip("Remove from playlist")
                        .show(ui)
                        .clicked()
                {
                    remove = Some(index);
                }
            });
            if is_active {
                if let Some(pb) = &self.voice_tx.playback {
                    let total_ms = pb.duration_ms();
                    let elapsed_ms = (progress as f64 * total_ms as f64) as u64;
                    ui.add(
                        egui::ProgressBar::new(progress)
                            .desired_width(ui.available_width())
                            .text(format!(
                                "{} / {}",
                                format_duration(elapsed_ms),
                                format_duration(total_ms)
                            )),
                    );
                }
            } else if is_previewing {
                let elapsed_ms = (preview_progress as f64 * preview_total_ms as f64) as u64;
                ui.add(
                    egui::ProgressBar::new(preview_progress)
                        .desired_width(ui.available_width())
                        .text(format!(
                            "Preview {} / {}",
                            format_duration(elapsed_ms),
                            format_duration(preview_total_ms)
                        )),
                );
            }
        }

        if preview_stop {
            self.stop_preview("Stopped preview");
        }
        if let Some(index) = preview_play {
            self.start_preview(index);
        }
        if stop {
            self.cancel_voice_tx("Stopped");
        }
        if let Some(index) = start {
            self.start_voice_tx(index);
        }
        if let Some(index) = remove {
            if active_index != Some(index) {
                self.voice_tx.pending_remove = Some(index);
            }
        }
    }

    /// Remove a playlist entry, optionally deleting its file from disk.
    #[cfg(not(target_arch = "wasm32"))]
    fn remove_voice_tx_entry(&mut self, index: usize, delete_file: bool) {
        let Some(entry) = self.voice_tx.playlist.entries.get(index).cloned() else {
            return;
        };
        if delete_file {
            let path = entry.path_buf();
            if path.exists() {
                if let Err(e) = std::fs::remove_file(&path) {
                    self.voice_tx.status =
                        format!("Could not delete {}: {e}", entry.display_name());
                    return;
                }
            }
        }
        let preview_index = self.voice_tx.preview.as_ref().map(|s| s.index);
        if preview_index == Some(index) {
            self.stop_preview("");
        } else if preview_index.is_some_and(|p| p > index) {
            if let Some(session) = &mut self.voice_tx.preview {
                session.index -= 1;
            }
        }
        self.voice_tx.remove(index);
        self.voice_tx.playlist.save();
        self.voice_tx.status = if delete_file {
            format!("Removed {} and deleted its file", entry.display_name())
        } else {
            format!("Removed {} (file kept)", entry.display_name())
        };
    }

    /// Confirmation shown when removing an entry from the playlist: keep the
    /// underlying file on disk or delete it too.
    #[cfg(not(target_arch = "wasm32"))]
    fn ui_remove_dialog(&mut self, ctx: &egui::Context) {
        let Some(index) = self.voice_tx.pending_remove else {
            return;
        };
        let Some(entry) = self.voice_tx.playlist.entries.get(index).cloned() else {
            self.voice_tx.pending_remove = None;
            return;
        };
        let mut open = true;
        let mut keep = false;
        let mut delete = false;
        let mut cancel = false;
        egui::Window::new("Remove from playlist")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(format!(
                    "Remove \"{}\" from the playlist?",
                    entry.display_name()
                ));
                ui.label(
                    egui::RichText::new("Do you want to keep the audio file on disk?")
                        .small()
                        .color(theme::text_faint()),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui
                        .button("Keep file")
                        .on_hover_text("Remove it from the playlist only; the file stays on disk")
                        .clicked()
                    {
                        keep = true;
                    }
                    if ui
                        .button("Delete file")
                        .on_hover_text("Remove it from the playlist and delete the file from disk")
                        .clicked()
                    {
                        delete = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if keep || delete {
            self.voice_tx.pending_remove = None;
            self.remove_voice_tx_entry(index, delete);
        } else if cancel || !open {
            self.voice_tx.pending_remove = None;
        }
    }

    /// Modal "Record message" dialog.
    #[cfg(not(target_arch = "wasm32"))]
    fn ui_record_dialog(&mut self, ctx: &egui::Context) {
        if !self.voice_tx.show_record_dialog {
            return;
        }
        let mut open = true;
        let mut start_record = false;
        let mut stop_save = false;
        let mut discard = false;
        egui::Window::new("Record message")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                let recording = self.voice_tx.recorder.is_some();
                ui.label(
                    egui::RichText::new(
                        "Records 16 kHz mono 16-bit WAV into the app voice folder.",
                    )
                    .small()
                    .color(theme::text_faint()),
                );
                let devices = self.tx_input_devices.clone();
                ui.add_enabled_ui(!recording, |ui| {
                    if let Some(choice) = device_combo(
                        ui,
                        "record-device",
                        "Input",
                        &devices,
                        &self.voice_tx.record_device,
                    ) {
                        self.voice_tx.record_device = choice;
                    }
                    ui.horizontal(|ui| {
                        ui.label("Name");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.voice_tx.record_name)
                                .hint_text("e.g. cq-call")
                                .desired_width(220.0),
                        );
                    });
                });
                if recording {
                    if let Some(rec) = &self.voice_tx.recorder {
                        let level = rec.level() as f32 / 32767.0;
                        ui.add(
                            egui::ProgressBar::new(level)
                                .desired_width(280.0)
                                .text("Input level"),
                        );
                        ui.label(format!(
                            "Recording... {} ({} Hz, {} ch)",
                            format_duration(rec.elapsed_ms()),
                            rec.info().sample_rate,
                            rec.info().channels
                        ));
                    }
                }
                if let Some(err) = self.voice_tx.record_error.clone() {
                    ui.colored_label(theme::tx_red(), err);
                }
                ui.horizontal(|ui| {
                    if recording {
                        if IconButton::new(Icon::Check)
                            .tooltip("Stop & save")
                            .tint(theme::rx_green())
                            .show(ui)
                            .clicked()
                        {
                            stop_save = true;
                        }
                        if IconButton::new(Icon::Cross)
                            .tooltip("Discard recording")
                            .tint(theme::tx_red())
                            .show(ui)
                            .clicked()
                        {
                            discard = true;
                        }
                    } else if IconButton::new(Icon::Record)
                        .tooltip("Start recording")
                        .tint(theme::tx_red())
                        .show(ui)
                        .clicked()
                    {
                        start_record = true;
                    }
                });
                if let Some(dir) = crate::voicetx::voice_dir() {
                    ui.label(
                        egui::RichText::new(format!("Saved to {}", dir.display()))
                            .small()
                            .weak(),
                    );
                }
            });
        if start_record {
            self.start_recording();
        }
        if stop_save {
            self.stop_recording(true);
        }
        if discard {
            self.stop_recording(false);
        }
        if !open {
            // Closing the window mid-recording discards the partial file.
            if let Some(rec) = self.voice_tx.recorder.take() {
                rec.cancel();
            }
            self.voice_tx.show_record_dialog = false;
            self.voice_tx.record_error = None;
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn start_recording(&mut self) {
        if self.voice_tx.recorder.is_some() {
            return;
        }
        self.voice_tx.record_error = None;
        let Some(path) = new_recording_path(&self.voice_tx.record_name) else {
            self.voice_tx.record_error = Some("Cannot resolve the app config directory.".into());
            return;
        };
        match Recorder::start(self.voice_tx.record_device.clone(), &path) {
            Ok(rec) => self.voice_tx.recorder = Some(rec),
            Err(e) => self.voice_tx.record_error = Some(format!("Cannot record: {e}")),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn stop_recording(&mut self, save: bool) {
        let Some(rec) = self.voice_tx.recorder.take() else {
            return;
        };
        if save {
            match rec.stop() {
                Ok(path) => {
                    self.voice_tx.add_paths([path]);
                    self.voice_tx.playlist.save();
                    self.voice_tx.record_name.clear();
                    self.voice_tx.record_error = None;
                }
                Err(e) => self.voice_tx.record_error = Some(format!("Recording failed: {e}")),
            }
        } else {
            rec.cancel();
        }
    }

    /// One VFO read-out pane, sized to the available width.
    fn pane_vfo(&mut self, ui: &mut egui::Ui, sub: bool) {
        self.vfo_card(ui, sub);
    }

    /// VFO switch/copy buttons, shown under the transmit controls.
    fn vfo_switch_buttons(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui
                .add_enabled(self.handle.is_some(), egui::Button::new("A/B").small())
                .on_hover_text("Switch the operating VFO (VFO-A / VFO-B)")
                .clicked()
            {
                self.select_rx_vfo(!self.rx_sub);
            }
            if ui
                .add_enabled(self.handle.is_some(), egui::Button::new("A->B").small())
                .on_hover_text("Copy VFO-A to VFO-B")
                .clicked()
            {
                self.copy_a_to_b();
            }
            if ui
                .add_enabled(self.handle.is_some(), egui::Button::new("B->A").small())
                .on_hover_text("Copy VFO-B to VFO-A")
                .clicked()
            {
                self.copy_b_to_a();
            }
        });
    }

    /// DX cluster table view (native only).
    #[cfg(not(target_arch = "wasm32"))]
    fn pane_dx_cluster(&mut self, ui: &mut egui::Ui) {
        dx_table::ui(self, ui, 1.0);
    }

    /// Shortwave broadcast table view (native only).
    #[cfg(not(target_arch = "wasm32"))]
    fn pane_swl(&mut self, ui: &mut egui::Ui) {
        swl_table::ui(self, ui, 1.0);
    }

    /// Standalone spectrum pane, kept for custom layouts.
    fn pane_spectrum(&mut self, ui: &mut egui::Ui) {
        let size = ui.available_size();
        let (response, painter) = ui.allocate_painter(
            egui::Vec2::new(size.x, size.y.max(80.0)),
            egui::Sense::click(),
        );
        self.paint_spectrum(&painter, response.rect);
        self.paint_dx_spots(&painter, response.rect);
        self.tune_interaction(&response, &painter, response.rect, true);
    }

    /// Standalone waterfall pane, kept for custom layouts.
    fn pane_waterfall(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.waterfall.update_texture(&ctx);
        let size = egui::Vec2::new(ui.available_width(), ui.available_height().max(80.0));
        let (response, painter) = ui.allocate_painter(size, egui::Sense::click());
        let full = response.rect;
        let scale_h = SCALE_BAR_H.min(full.height() * 0.5);
        let scale_rect =
            egui::Rect::from_min_max(full.min, egui::pos2(full.right(), full.top() + scale_h));
        let plot_rect =
            egui::Rect::from_min_max(egui::pos2(full.left(), full.top() + scale_h), full.max);

        self.waterfall.paint(&painter, plot_rect);
        self.paint_dx_spots(&painter, plot_rect);
        self.paint_scope_info(&painter, plot_rect);
        self.paint_frequency_scale(&painter, scale_rect);
        self.paint_carrier(&painter, full);
        self.tune_interaction(&response, &painter, plot_rect, true);
    }

    /// Combined panadapter pane: the frequency ribbon sits between the
    /// spectrum trace and the waterfall. The waterfall (with its ribbon) lives
    /// in a natively resizable bottom panel, so dragging the separator adjusts
    /// how the height is split between the two. Either half can be hidden from
    /// the Scope settings pane.
    fn pane_panadapter(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.waterfall.update_texture(&ctx);
        let full = ui.available_rect_before_wrap();

        let show_spectrum = self.settings.show_spectrum;
        let show_waterfall = self.settings.show_waterfall;

        if !show_spectrum && !show_waterfall {
            ui.allocate_rect(full, egui::Sense::hover());
            let painter = ui.painter_at(full);
            painter.rect_filled(full, 0.0, theme::inset_bg());
            painter.text(
                full.center(),
                egui::Align2::CENTER_CENTER,
                "Enable Spectrum or Waterfall in the Scope panel",
                egui::FontId::proportional(14.0),
                theme::text_dim(),
            );
            return;
        }

        if !show_waterfall {
            // Spectrum only: no split, fill the pane. DX spots are only drawn
            // on the waterfall part of the panadapter, so there is no spot
            // overlay (or spot hit-testing) here.
            let (response, painter) = ui.allocate_painter(full.size(), egui::Sense::click());
            self.paint_spectrum(&painter, response.rect);
            self.tune_interaction(&response, &painter, response.rect, false);
            return;
        }

        if !show_spectrum {
            // Waterfall only: ribbon on top, texture below.
            let (response, painter) = ui.allocate_painter(full.size(), egui::Sense::click());
            let rect = response.rect;
            let scale_h = SCALE_BAR_H.min(rect.height() * 0.5);
            let scale_rect =
                egui::Rect::from_min_max(rect.min, egui::pos2(rect.right(), rect.top() + scale_h));
            let plot_rect =
                egui::Rect::from_min_max(egui::pos2(rect.left(), rect.top() + scale_h), rect.max);
            self.waterfall.paint(&painter, plot_rect);
            self.paint_dx_spots(&painter, plot_rect);
            self.paint_scope_info(&painter, plot_rect);
            self.paint_frequency_scale(&painter, scale_rect);
            self.paint_carrier(&painter, rect);
            self.tune_interaction(&response, &painter, plot_rect, true);
            return;
        }

        // Both visible: the waterfall (with its ribbon) lives in a resizable
        // bottom panel whose separator is the native drag handle; the spectrum
        // fills the remaining top area.
        let panel_id = ui.id().with("panadapter-waterfall");
        // Forget egui's cached panel height each frame so `panadapter_split`
        // stays the source of truth. On the first frame of a session, applying
        // the UI zoom factor forces egui to lay out against a placeholder 10k
        // screen; the panel caches that huge height and clamps every later
        // frame to the maximum, so a restarted app always showed the spectrum
        // squashed to its minimum height instead of restoring the saved split.
        ctx.data_mut(|d| d.remove::<egui::PanelState>(panel_id));
        let min_h = (SCALE_BAR_H + 40.0).min(full.height() * 0.5);
        let max_h = (full.height() - 40.0).max(min_h);
        let split = self.settings.panadapter_split.clamp(0.0, 1.0);
        let default_h = (full.height() * (1.0 - split)).clamp(min_h, max_h);

        let panel = egui::Panel::bottom(panel_id)
            .resizable(true)
            .default_size(default_h)
            .min_size(min_h)
            .max_size(max_h)
            .show_separator_line(true)
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                let (response, painter) =
                    ui.allocate_painter(ui.available_size(), egui::Sense::click());
                let rect = response.rect;
                let scale_h = SCALE_BAR_H.min(rect.height() * 0.5);
                let scale_rect = egui::Rect::from_min_max(
                    rect.min,
                    egui::pos2(rect.right(), rect.top() + scale_h),
                );
                let plot_rect = egui::Rect::from_min_max(
                    egui::pos2(rect.left(), rect.top() + scale_h),
                    rect.max,
                );
                self.waterfall.paint(&painter, plot_rect);
                self.paint_dx_spots(&painter, plot_rect);
                self.paint_scope_info(&painter, plot_rect);
                self.paint_frequency_scale(&painter, scale_rect);
                self.tune_interaction(&response, &painter, plot_rect, true);
            });

        // Persist the divider position once the separator drag ends, so the
        // split is restored on the next launch.
        if panel.response.rect.height() > 0.0
            && ctx
                .read_response(panel_id.with("__resize"))
                .is_some_and(|r| r.drag_stopped())
        {
            let share = (1.0 - panel.response.rect.height() / full.height()).clamp(0.0, 1.0);
            if (share - self.settings.panadapter_split).abs() > f32::EPSILON {
                self.settings.panadapter_split = share;
                save_settings(&self.settings);
            }
        }

        let (response, painter) = ui.allocate_painter(ui.available_size(), egui::Sense::click());
        self.paint_spectrum(&painter, response.rect);
        // DX cluster spots are shown on the waterfall half only.
        self.tune_interaction(&response, &painter, response.rect, false);

        // Carrier line through the whole pane, drawn on top of both halves.
        self.paint_carrier(&ui.painter_at(full), full);
    }

    /// Tab title for a pane, with live VFO state for the VFO panes.
    pub(crate) fn pane_tab_title(&self, pane: Pane) -> String {
        match pane {
            Pane::VfoA => self.vfo_pane_title(false),
            Pane::VfoB => self.vfo_pane_title(true),
            _ => pane.title().to_string(),
        }
    }

    fn vfo_pane_title(&self, sub: bool) -> String {
        let letter = if sub { "B" } else { "A" };
        let mut title = format!("VFO {letter}");
        if self.rx_sub == sub {
            // U+2022 (bullet): U+25CF is missing from the bundled fonts and
            // renders as a missing-glyph box.
            title.push_str(" \u{2022}");
        }
        if self.tx_on(sub) {
            title.push_str(" TX");
        }
        title
    }

    /// Render one dock pane.
    pub(crate) fn render_pane(&mut self, pane: Pane, ui: &mut egui::Ui, _theme: theme::Theme) {
        let scrolls = !matches!(
            pane,
            Pane::Panadapter
                | Pane::Spectrum
                | Pane::Waterfall
                | Pane::VfoA
                | Pane::VfoB
                | Pane::DxCluster
                | Pane::Swl
        );
        if scrolls {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| self.render_pane_inner(pane, ui));
        } else {
            self.render_pane_inner(pane, ui);
        }
    }

    fn render_pane_inner(&mut self, pane: Pane, ui: &mut egui::Ui) {
        match pane {
            Pane::VfoA => self.pane_vfo(ui, false),
            Pane::VfoB => self.pane_vfo(ui, true),
            Pane::Operate => self.pane_operate(ui),
            Pane::Panadapter => self.pane_panadapter(ui),
            Pane::Spectrum => self.pane_spectrum(ui),
            Pane::Waterfall => self.pane_waterfall(ui),
            Pane::Radio => self.pane_radio(ui),
            Pane::Tuning => self.pane_tuning(ui),
            Pane::Clarifier => self.pane_clarifier(ui),
            Pane::Dsp => self.pane_dsp(ui),
            Pane::Receiver => self.pane_receiver(ui),
            Pane::Meters => self.pane_meters(ui),
            Pane::Scope => self.pane_scope(ui),
            Pane::DxCluster => {
                #[cfg(not(target_arch = "wasm32"))]
                self.pane_dx_cluster(ui);
                #[cfg(target_arch = "wasm32")]
                ui.label("Not available in the browser build.");
            }
            Pane::Swl => {
                #[cfg(not(target_arch = "wasm32"))]
                self.pane_swl(ui);
                #[cfg(target_arch = "wasm32")]
                ui.label("Not available in the browser build.");
            }
            Pane::Audio => self.pane_audio(ui),
            Pane::CatConsole => self.pane_cat_console(ui),
            Pane::CatServer => {
                #[cfg(not(target_arch = "wasm32"))]
                self.ui_cat_server(ui);
                #[cfg(target_arch = "wasm32")]
                ui.label("Not available in the browser build.");
            }
            Pane::Vox => {
                #[cfg(not(target_arch = "wasm32"))]
                self.ui_vox(ui);
                #[cfg(target_arch = "wasm32")]
                ui.label("Not available in the browser build.");
            }
            Pane::Antenna => {
                #[cfg(not(target_arch = "wasm32"))]
                self.pane_antenna(ui);
                #[cfg(target_arch = "wasm32")]
                ui.label("Not available in the browser build.");
            }
            Pane::VoiceTx => {
                #[cfg(not(target_arch = "wasm32"))]
                self.pane_voice_tx(ui);
                #[cfg(target_arch = "wasm32")]
                ui.label("Not available in the browser build.");
            }
            Pane::Unsupported => {
                ui.label("This panel is no longer supported.");
            }
        }
    }

    /// Big red/green push-to-talk key. Returns `true` while held down.
    fn ptt_button(&self, ui: &mut egui::Ui) -> bool {
        let on = self.tx_keyed();
        let fill = if on {
            theme::tx_red()
        } else {
            egui::Color32::from_rgb(48, 54, 64)
        };
        let stroke = if on {
            theme::tx_red()
        } else {
            theme::outline()
        };
        let text_color = if on {
            theme::on_accent()
        } else {
            theme::text()
        };
        let label = if on { "TX" } else { "PTT" };
        let button = egui::Button::new(
            egui::RichText::new(label)
                .strong()
                .size(19.0)
                .color(text_color),
        )
        .min_size(egui::Vec2::new(84.0, 52.0))
        .fill(fill)
        .stroke(egui::Stroke::new(1.5, stroke));
        ui.add_enabled(self.handle.is_some(), button)
            .on_hover_text("Push to talk (or hold space)")
            .is_pointer_button_down_on()
    }

    /// Runs an ATU tuning cycle. The radio tuner is enabled first if needed.
    fn start_atu_tune(&mut self) {
        if let Some(handle) = &self.handle {
            if !self.atu_on {
                self.atu_on = true;
                handle.send_cat(&scu_cat::set_atu(true));
            }
            handle.send_cat(scu_cat::start_tune());
            self.push_log(format!("> {}", scu_cat::start_tune()));
        }
    }

    fn toggle_atu(&mut self) {
        self.atu_on = !self.atu_on;
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_atu(self.atu_on));
        }
        self.show_notice(if self.atu_on { "ATU ON" } else { "ATU OFF" });
    }

    fn tune_button(&self, ui: &mut egui::Ui) -> bool {
        let on = self.atu_on;
        let fill = if on {
            theme::tx_red()
        } else {
            egui::Color32::from_rgb(48, 54, 64)
        };
        let stroke = if on {
            theme::tx_red()
        } else {
            theme::outline()
        };
        let text_color = if on {
            theme::on_accent()
        } else {
            theme::text()
        };
        let button = egui::Button::new(
            egui::RichText::new("TUNE")
                .strong()
                .size(19.0)
                .color(text_color),
        )
        .min_size(egui::Vec2::new(84.0, 52.0))
        .fill(fill)
        .stroke(egui::Stroke::new(1.5, stroke));
        ui.add_enabled(self.handle.is_some(), button)
            .on_hover_text("Start an ATU tuning cycle (keys a carrier) [Shift+T]")
            .clicked()
    }

    /// One VFO read-out card (Main = VFO-A, Sub = VFO-B).
    fn vfo_card(&mut self, ui: &mut egui::Ui, sub: bool) {
        let active = self.rx_sub == sub;
        let border = if active {
            theme::accent()
        } else {
            theme::outline()
        };
        let name = if sub { "SUB" } else { "MAIN" };
        let vfo = if sub { "B" } else { "A" };

        egui::Frame::new()
            .fill(theme::card_bg())
            .stroke(egui::Stroke::new(if active { 1.5 } else { 1.0 }, border))
            .corner_radius(6)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                // The frame has already reserved room for its inner margin and
                // stroke, so size the content to the width available *inside*
                // it. Using the outer width overflows to the right and clips
                // the border off at the pane edge.
                let width = ui.available_width();
                // Keep the frequency inside the card at any window width.
                let freq_size = (width / 7.5).clamp(18.0, 30.0);
                ui.set_width(width);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(name)
                            .strong()
                            .size(14.0)
                            .color(if active {
                                theme::accent()
                            } else {
                                theme::text_dim()
                            }),
                    );
                    ui.label(
                        egui::RichText::new(format!("VFO {vfo}"))
                            .small()
                            .color(theme::text_faint()),
                    );
                    // A bounded right-aligned cluster; an unbounded
                    // right-to-left layout would swallow all remaining width.
                    let status_width = if self.atu_on { 118.0 } else { 78.0 };
                    ui.allocate_ui_with_layout(
                        egui::Vec2::new(status_width, 20.0),
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            let (fill, text_color) = if active {
                                (theme::rx_green(), theme::on_accent())
                            } else {
                                (theme::button_bg(), theme::text_dim())
                            };
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("RX")
                                            .small()
                                            .strong()
                                            .color(text_color),
                                    )
                                    .fill(fill)
                                    .min_size(egui::Vec2::new(42.0, 20.0)),
                                )
                                .on_hover_text("Receive on this VFO")
                                .clicked()
                            {
                                self.select_rx_vfo(sub);
                            }
                            if self.atu_on {
                                egui::Frame::new()
                                    .fill(theme::tx_red())
                                    .corner_radius(3)
                                    .inner_margin(egui::Margin::symmetric(5, 1))
                                    .show(ui, |ui| {
                                        ui.label(
                                            egui::RichText::new("ATU")
                                                .small()
                                                .strong()
                                                .color(theme::on_accent()),
                                        );
                                    })
                                    .response
                                    .on_hover_text("The radio's antenna tuner is enabled");
                            }
                            if self.tx_on(sub) {
                                ui.label(
                                    egui::RichText::new("TX")
                                        .small()
                                        .strong()
                                        .color(theme::tx_red()),
                                );
                            }
                        },
                    );
                });

                // The big read-out doubles as an inline editor: it shows the
                // plain cyan digits until clicked, then becomes a text field.
                let idx = sub as usize;
                let freq = if sub {
                    self.frequency_b
                } else {
                    self.frequency
                };
                let edit_id = ui.make_persistent_id(("vfo-freq", idx));
                if self.freq_editing[idx] {
                    let response = ui
                        .add(
                            egui::TextEdit::singleline(&mut self.freq_input[idx])
                                .id(edit_id)
                                .font(egui::FontId::monospace(freq_size))
                                .text_color(if active {
                                    theme::freq_cyan()
                                } else {
                                    theme::text_dim()
                                })
                                .desired_width(width)
                                .frame(egui::Frame::NONE)
                                .margin(egui::Margin::ZERO),
                        )
                        .on_hover_text("Enter to apply, Esc to cancel, scroll to tune");

                    if std::mem::take(&mut self.focus_freq[idx]) {
                        ui.memory_mut(|m| m.request_focus(response.id));
                        select_all_text(
                            ui.ctx(),
                            response.id,
                            self.freq_input[idx].chars().count(),
                        );
                    }
                    if response.gained_focus() {
                        select_all_text(
                            ui.ctx(),
                            response.id,
                            self.freq_input[idx].chars().count(),
                        );
                    }
                    if response.lost_focus() {
                        // Enter applies; clicking away does too.
                        self.apply_frequency_for(sub);
                        self.freq_editing[idx] = false;
                    }
                    if response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        self.reset_frequency_input_for(sub);
                        self.freq_editing[idx] = false;
                        response.surrender_focus();
                    }
                    if response.hovered() {
                        let steps = scroll_steps(ui);
                        if steps != 0 {
                            self.step_frequency_on(sub, steps);
                        }
                    }
                } else {
                    let response = ui
                        .add(
                            egui::Label::new(
                                egui::RichText::new(scu_cat::format_hz(freq))
                                    .monospace()
                                    .strong()
                                    .size(freq_size)
                                    .color(if active {
                                        theme::freq_cyan()
                                    } else {
                                        theme::text_dim()
                                    }),
                            )
                            .sense(egui::Sense::click()),
                        )
                        .on_hover_text("Click to edit, or scroll to tune this VFO");
                    if response.clicked() {
                        self.freq_input[idx] = freq_input_text(freq);
                        self.freq_editing[idx] = true;
                        ui.memory_mut(|m| m.request_focus(edit_id));
                    }
                    if response.hovered() {
                        let steps = scroll_steps(ui);
                        if steps != 0 {
                            self.step_frequency_on(sub, steps);
                        }
                    }
                }

                // The S-meter lives with the VFO it belongs to: bright green on
                // the active receive VFO, greyed out otherwise.
                ui.add_space(3.0);
                let (s_fill, s_text) = if active {
                    (theme::rx_green(), theme::text())
                } else {
                    (theme::button_bg(), theme::text_faint())
                };
                ui.add(
                    egui::ProgressBar::new(MeterKind::S.fraction(self.smeter))
                        .desired_width(width)
                        .desired_height(16.0)
                        .fill(s_fill)
                        .corner_radius(theme::current().radius)
                        .text(
                            egui::RichText::new(MeterKind::S.format(self.smeter))
                                .strong()
                                .color(s_text),
                        ),
                )
                .on_hover_text(if active {
                    "S-meter (active receive VFO)"
                } else {
                    "S-meter (this VFO is not receiving)"
                });

                ui.horizontal(|ui| {
                    // Mode selector for *this* VFO. `MD` addresses the VFO
                    // directly, so the inactive VFO can be changed too.
                    let current = self.mode[sub as usize];
                    let mut selected = current;
                    let response = ui
                        .add_enabled_ui(self.handle.is_some(), |ui| {
                            egui::ComboBox::from_id_salt(("vfo-mode", idx))
                                .selected_text(current.map(|m| m.label()).unwrap_or("--"))
                                .width(92.0)
                                .show_ui(ui, |ui| {
                                    for mode in Mode::ALL {
                                        ui.selectable_value(
                                            &mut selected,
                                            Some(mode),
                                            mode.label(),
                                        );
                                    }
                                })
                                .response
                        })
                        .inner;
                    let index = selected
                        .and_then(|mode| Mode::ALL.iter().position(|m| *m == mode))
                        .unwrap_or(0);
                    if let Some(next) = widgets::scroll_index(ui, &response, index, Mode::ALL.len())
                    {
                        selected = Some(Mode::ALL[next]);
                    }
                    if selected != current {
                        if let Some(mode) = selected {
                            self.set_mode_for(sub, mode);
                        }
                    }
                    let band = if sub {
                        self.frequency_b
                    } else {
                        self.frequency
                    };
                    let band = scu_cat::band_for_hz(band)
                        .map(|band| band.name)
                        .unwrap_or("--");
                    let sub_label = if self.split {
                        format!("SPLIT \u{00b7} {band}")
                    } else {
                        format!("{band} \u{00b7} {}", span_label(self.span_hz))
                    };
                    ui.label(
                        egui::RichText::new(sub_label)
                            .small()
                            .color(theme::text_faint()),
                    );
                });
            });
    }

    /// Whether VFO `sub` is currently the transmit VFO.
    fn tx_on(&self, sub: bool) -> bool {
        if !self.tx_keyed() {
            return false;
        }
        let tx_sub = if self.split {
            !self.rx_sub
        } else {
            self.rx_sub
        };
        tx_sub == sub
    }

    /// Compact operate toggles next to the VFO cards.
    fn quick_toggles(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(148.0);
        theme::section(ui, "Operate");

        let (text, fill) = if self.tx_keyed() {
            ("TX  ON AIR", theme::tx_red())
        } else {
            ("RX  STANDBY", theme::rx_green())
        };
        ui.add(
            egui::Button::new(egui::RichText::new(text).strong().color(theme::on_accent()))
                .fill(fill)
                .min_size(egui::Vec2::new(148.0, 26.0)),
        );

        ui.horizontal_wrapped(|ui| {
            if toggle_chip(ui, self.split, "SPLIT") {
                self.set_split(!self.split);
            }
            if toggle_chip(ui, self.rit_on, "RIT") {
                self.set_rit(!self.rit_on);
            }
            if toggle_chip(ui, self.xit_on, "XIT") {
                self.set_xit(!self.xit_on);
            }
            if atu_chip(ui, self.atu_on) {
                self.toggle_atu();
            }
        });
    }

    /// Radio pane: power state and receive-VFO selection.
    fn pane_radio(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("RIG")
                    .small()
                    .strong()
                    .color(theme::accent()),
            );
            let radio = self
                .radio
                .map(|r| r.name())
                .unwrap_or_else(|| "unknown".to_string());
            ui.label(egui::RichText::new(radio).color(theme::text_dim()));
        });

        theme::section(ui, "Power");
        ui.horizontal(|ui| {
            let (state, color) = match self.radio_power {
                Some(true) => ("ON", theme::rx_green()),
                Some(false) => ("STANDBY", theme::tx_red()),
                None => ("UNKNOWN", theme::text_dim()),
            };
            ui.label(egui::RichText::new(state).strong().color(color));
            let action = if self.radio_power == Some(true) {
                "Power off"
            } else {
                "Power on"
            };
            if ui
                .add_enabled(self.connected(), egui::Button::new(action))
                .on_hover_text(
                    "The SCU-LAN10 stays reachable while the radio is in \
                     standby; use this to power it on or off remotely.",
                )
                .clicked()
            {
                self.set_radio_power(self.radio_power != Some(true));
            }
        });

        theme::section(ui, "VFO");
        ui.horizontal(|ui| {
            ui.label("Receive");
            if ui.selectable_label(!self.rx_sub, "A / Main").clicked() {
                self.select_rx_vfo(false);
            }
            if ui.selectable_label(self.rx_sub, "B / Sub").clicked() {
                self.select_rx_vfo(true);
            }
        });
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(format!("A {}", scu_cat::format_hz(self.frequency)))
                    .monospace()
                    .color(theme::text_dim()),
            );
            ui.label(
                egui::RichText::new(format!("B {}", scu_cat::format_hz(self.frequency_b)))
                    .monospace()
                    .color(theme::text_dim()),
            );
        });
    }

    /// Tuning pane: step size and up/down.
    fn pane_tuning(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "Tuning");
        ui.label(
            egui::RichText::new("Type directly on either VFO card above")
                .small()
                .color(theme::text_faint()),
        );
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("Step")
                    .small()
                    .color(theme::text_faint()),
            );
            let mut step = self.settings.freq_step_hz;
            let response = egui::ComboBox::from_id_salt("freq-step")
                .selected_text(step_label(self.settings.freq_step_hz))
                .width(88.0)
                .show_ui(ui, |ui| {
                    for (value, label) in FREQ_STEPS {
                        ui.selectable_value(&mut step, value, label);
                    }
                })
                .response;
            let index = FREQ_STEPS
                .iter()
                .position(|(value, _)| *value == step)
                .unwrap_or(0);
            if let Some(next) = widgets::scroll_index(ui, &response, index, FREQ_STEPS.len()) {
                step = FREQ_STEPS[next].0;
            }
            if step != self.settings.freq_step_hz {
                self.settings.freq_step_hz = step;
                save_settings(&self.settings);
            }
            if ui.button("-").on_hover_text("Tune down one step").clicked() {
                self.step_frequency(-1);
            }
            if ui.button("+").on_hover_text("Tune up one step").clicked() {
                self.step_frequency(1);
            }
        });
    }

    /// Clarifier pane. The FTDX10 has one offset shared by RIT and XIT.
    fn pane_clarifier(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "Clarifier (RIT/XIT)");
        ui.horizontal(|ui| {
            let mut rit = self.rit_on;
            if ui.checkbox(&mut rit, "RIT").changed() {
                self.set_rit(rit);
            }
            let mut xit = self.xit_on;
            if ui.checkbox(&mut xit, "XIT").changed() {
                self.set_xit(xit);
            }
            if ui.button("Clear").clicked() {
                self.clear_clarifier();
            }
        });
        let mut offset = self.clarifier_offset_hz;
        let response = ui
            .add(
                egui::Slider::new(&mut offset, -9990..=9990)
                    .step_by(10.0)
                    .text("Clarifier offset")
                    .suffix(" Hz"),
            )
            .on_hover_text("One offset, shared by RIT and XIT");
        let wheeled = widgets::scroll_value(ui, &response, &mut offset, 10, -9990, 9990);
        if response.changed() || wheeled {
            self.set_clarifier_offset(offset);
        }
    }

    /// DSP pane.
    fn pane_dsp(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "DSP");
        let mut nb = self.noise_blanker;
        if ui.checkbox(&mut nb, "Noise blanker").changed() {
            self.set_noise_blanker(nb);
        }
        let sub = self.rx_sub as usize;
        let mut nb_level = self.noise_blanker_level[sub] as i32;
        let response = ui.add(
            egui::Slider::new(&mut nb_level, 1..=scu_cat::NOISE_BLANKER_LEVEL_MAX as i32)
                .text("NB level"),
        );
        let wheeled = widgets::scroll_value(
            ui,
            &response,
            &mut nb_level,
            1,
            1,
            scu_cat::NOISE_BLANKER_LEVEL_MAX as i32,
        );
        if response.changed() || wheeled {
            self.set_noise_blanker_level(nb_level as u8);
        }
        let mut nr = self.noise_reduction;
        if ui.checkbox(&mut nr, "Noise reduction").changed() {
            self.set_noise_reduction(nr);
        }
        let mut nr_level = self.noise_reduction_level[sub] as i32;
        let response = ui
            .add(
                egui::Slider::new(&mut nr_level, 1..=scu_cat::NOISE_REDUCTION_LEVEL_MAX as i32)
                    .text("DNR level"),
            )
            .on_hover_text("On the FTDX10 this selects the DNR algorithm (1-15)");
        let wheeled = widgets::scroll_value(
            ui,
            &response,
            &mut nr_level,
            1,
            1,
            scu_cat::NOISE_REDUCTION_LEVEL_MAX as i32,
        );
        if response.changed() || wheeled {
            self.set_noise_reduction_level(nr_level as u8);
        }
        let mut notch = self.auto_notch;
        if ui.checkbox(&mut notch, "Auto notch").changed() {
            self.set_auto_notch(notch);
        }
        let mut narrow = self.narrow;
        if ui.checkbox(&mut narrow, "Narrow filter").changed() {
            self.set_narrow(narrow);
        }
    }

    /// Receiver pane: AGC, RF gain and squelch.
    fn pane_receiver(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "Receiver");
        let current_agc = self.agc;
        let mut selected_agc = current_agc;
        let response = egui::ComboBox::from_id_salt("agc")
            .selected_text(format!(
                "AGC {}",
                current_agc.map(|a| a.label()).unwrap_or("--")
            ))
            .show_ui(ui, |ui| {
                for agc in Agc::ALL {
                    ui.selectable_value(&mut selected_agc, Some(agc), agc.label());
                }
            })
            .response;
        let index = selected_agc
            .and_then(|agc| Agc::ALL.iter().position(|a| *a == agc))
            .unwrap_or(0);
        if let Some(next) = widgets::scroll_index(ui, &response, index, Agc::ALL.len()) {
            selected_agc = Some(Agc::ALL[next]);
        }
        if selected_agc != current_agc {
            if let Some(agc) = selected_agc {
                self.set_agc(agc);
            }
        }
        let current_preamp = self.preamp;
        let mut selected_preamp = current_preamp;
        let response = egui::ComboBox::from_id_salt("preamp")
            .selected_text(format!(
                "Preamp {}",
                current_preamp.map(|p| p.label()).unwrap_or("--")
            ))
            .show_ui(ui, |ui| {
                for preamp in Preamp::ALL {
                    ui.selectable_value(&mut selected_preamp, Some(preamp), preamp.label());
                }
            })
            .response;
        let index = selected_preamp
            .and_then(|preamp| Preamp::ALL.iter().position(|p| *p == preamp))
            .unwrap_or(0);
        if let Some(next) = widgets::scroll_index(ui, &response, index, Preamp::ALL.len()) {
            selected_preamp = Some(Preamp::ALL[next]);
        }
        if selected_preamp != current_preamp {
            if let Some(preamp) = selected_preamp {
                self.set_preamp(preamp);
            }
        }
        let current_att = self.attenuator;
        let att_label = if current_att == 0 {
            "Off".to_string()
        } else {
            format!("{} dB", scu_cat::ATTENUATOR_STEPS_DB[current_att as usize])
        };
        let mut selected_att = current_att;
        let response = egui::ComboBox::from_id_salt("attenuator")
            .selected_text(format!("ATT {att_label}"))
            .show_ui(ui, |ui| {
                for (code, db) in scu_cat::ATTENUATOR_STEPS_DB.iter().enumerate() {
                    let label = if *db == 0 {
                        "Off".to_string()
                    } else {
                        format!("{db} dB")
                    };
                    ui.selectable_value(&mut selected_att, code as u8, label);
                }
            })
            .response;
        if let Some(next) = widgets::scroll_index(
            ui,
            &response,
            current_att as usize,
            scu_cat::ATTENUATOR_STEPS_DB.len(),
        ) {
            selected_att = next as u8;
        }
        if selected_att != current_att {
            self.set_attenuator(selected_att);
        }
        let mut rf_gain = self.rf_gain as i32;
        let response = ui
            .add(egui::Slider::new(&mut rf_gain, 0..=scu_cat::RF_GAIN_MAX as i32).text("RF gain"));
        let wheeled = widgets::scroll_value(
            ui,
            &response,
            &mut rf_gain,
            1,
            0,
            scu_cat::RF_GAIN_MAX as i32,
        );
        if response.changed() || wheeled {
            self.set_rf_gain(rf_gain as u8);
        }
        let mut squelch = self.squelch as i32;
        let response = ui
            .add(egui::Slider::new(&mut squelch, 0..=scu_cat::SQUELCH_MAX as i32).text("Squelch"));
        let wheeled = widgets::scroll_value(
            ui,
            &response,
            &mut squelch,
            1,
            0,
            scu_cat::SQUELCH_MAX as i32,
        );
        if response.changed() || wheeled {
            self.set_squelch(squelch as u8);
        }

        theme::section(ui, "Filter");
        let current_roofing = self.roofing_filter;
        let mut selected_roofing = current_roofing;
        ui.horizontal(|ui| {
            ui.label("Roofing filter");
            let response = egui::ComboBox::from_id_salt("roofing-filter")
                .selected_text(current_roofing.map(|f| f.label()).unwrap_or("--"))
                .show_ui(ui, |ui| {
                    for filter in RoofingFilter::ALL {
                        ui.selectable_value(&mut selected_roofing, Some(filter), filter.label());
                    }
                })
                .response;
            let index = selected_roofing
                .and_then(|filter| RoofingFilter::ALL.iter().position(|f| *f == filter))
                .unwrap_or(0);
            if let Some(next) =
                widgets::scroll_index(ui, &response, index, RoofingFilter::ALL.len())
            {
                selected_roofing = Some(RoofingFilter::ALL[next]);
            }
        });
        if selected_roofing != current_roofing {
            if let Some(filter) = selected_roofing {
                self.set_roofing_filter(filter);
            }
        }
        let options = self.current_if_width_options();
        let current_width = self.active_if_width();
        // The radio resolves a default width to a concrete code on its own, so
        // keep the combo on "Default" (code 0) while that is what the user
        // picked, even though `if_width` already holds the resolved code.
        let selection = if self.if_width_default[self.rx_sub as usize] {
            0
        } else {
            current_width
        };
        let width_label = self.if_width_label(selection);
        ui.horizontal(|ui| {
            ui.label("IF width");
            match &options {
                Some(options) => {
                    let mut choice = selection;
                    let response = egui::ComboBox::from_id_salt("if-width")
                        .selected_text(width_label.clone())
                        .show_ui(ui, |ui| {
                            for (code, hz) in options {
                                let label = if *code == 0 {
                                    "Default".to_string()
                                } else if *hz >= 1000 {
                                    format!("{:.1} kHz", *hz as f64 / 1000.0)
                                } else {
                                    format!("{hz} Hz")
                                };
                                ui.selectable_value(&mut choice, *code, label);
                            }
                        })
                        .response;
                    let index = options
                        .iter()
                        .position(|(code, _)| *code == choice)
                        .unwrap_or(0);
                    if let Some(next) = widgets::scroll_index(ui, &response, index, options.len()) {
                        choice = options[next].0;
                    }
                    if choice != selection {
                        self.set_if_width(choice);
                    }
                }
                None => {
                    ui.label(
                        egui::RichText::new("not available in this mode")
                            .small()
                            .color(theme::text_faint()),
                    );
                }
            }
        });

        let current_shift = self.active_if_shift_hz();
        let mut shift = current_shift;
        let response = ui.add(
            egui::Slider::new(
                &mut shift,
                scu_cat::IF_SHIFT_MIN_HZ..=scu_cat::IF_SHIFT_MAX_HZ,
            )
            .step_by(scu_cat::IF_SHIFT_STEP_HZ as f64)
            .text("IF shift")
            .suffix(" Hz"),
        );
        let wheeled = widgets::scroll_value(
            ui,
            &response,
            &mut shift,
            scu_cat::IF_SHIFT_STEP_HZ,
            scu_cat::IF_SHIFT_MIN_HZ,
            scu_cat::IF_SHIFT_MAX_HZ,
        );
        if response.changed() || wheeled {
            let next = scu_cat::clamp_if_shift_hz(shift);
            if next != current_shift {
                self.set_if_shift_hz(next);
            }
        }
    }

    /// Meters pane.
    fn pane_meters(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "Meters");
        let now = ui.input(|i| i.time);
        for index in 0..self.meters.len() {
            if !self.settings.visible_meters.contains(&(index as u8)) {
                continue;
            }
            let Some(raw) = self.meters[index] else {
                continue;
            };
            let kind = MeterKind::from_rm_index(index as u8);
            // Meters that only mean something while keyed read zero during
            // receive, matching the radio's front panel. IDD, VDD and the PA
            // temperature stay live (the final-amp bias/current is valid on RX).
            let tx_only = matches!(
                kind,
                MeterKind::Comp | MeterKind::Alc | MeterKind::Power | MeterKind::Swr
            );
            let raw = if tx_only && !(self.tx_keyed() || self.radio_tx) {
                0
            } else {
                raw
            };
            let frac = kind.fraction(raw);

            // Peak-hold: latch the high-water mark, hold it briefly, then let
            // it fall back without ever dropping below the live reading.
            let peak = &mut self.meter_peak[index];
            let at = &mut self.meter_peak_at[index];
            if frac >= *peak {
                *peak = frac;
                *at = now;
            } else if now - *at > 0.8 {
                let decay = 0.35 * (now - *at) as f32;
                *peak = (*peak - decay).max(frac);
            }

            let label = kind.label();
            let value = kind.format(raw);
            ui.add(LinearMeter {
                label: Some(&label),
                value: &value,
                fraction: frac,
                scale: scale_for(kind),
                peak: Some(*peak),
                dim: false,
                height: 15.0,
            });
            ui.add_space(1.0);
        }
    }

    /// Scope & waterfall settings pane.
    fn pane_scope(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "Scope & Waterfall");
        let mut selected_span: Option<usize> = None;
        ui.horizontal(|ui| {
            ui.label("Span");
            let response = egui::ComboBox::from_id_salt("span")
                .selected_text(span_label(self.span_hz))
                .show_ui(ui, |ui| {
                    for (index, span) in scu_cat::SCOPE_SPANS_HZ.iter().enumerate() {
                        let selected = (self.span_hz - span).abs() < 0.5;
                        if ui.selectable_label(selected, span_label(*span)).clicked() {
                            selected_span = Some(index);
                        }
                    }
                })
                .response;
            let index = self.span_index().unwrap_or(7);
            if let Some(next) =
                widgets::scroll_index(ui, &response, index, scu_cat::SCOPE_SPANS_HZ.len())
            {
                selected_span = Some(next);
            }
        });
        if let Some(index) = selected_span {
            self.set_span(index);
        }

        let mut follow = self.settings.follow_vfo;
        if ui
            .checkbox(&mut follow, "Scope follows VFO")
            .on_hover_text("Set the radio's scope to CENTER mode so the waterfall tracks tuning")
            .changed()
        {
            self.set_scope_follow_vfo(follow);
        }

        ui.horizontal(|ui| {
            ui.label("Peak");
            let mut peak = self.scope_peak;
            let response = egui::ComboBox::from_id_salt("scope_peak")
                .selected_text(format!("LV{peak}"))
                .show_ui(ui, |ui| {
                    for level in scu_cat::SCOPE_PEAK_MIN..=scu_cat::SCOPE_PEAK_MAX {
                        ui.selectable_value(&mut peak, level, format!("LV{level}"));
                    }
                })
                .response
                .on_hover_text(
                    "Radio S.MENU PEAK: signal color density (SS01). \
                     This changes the scope data sent over the network.",
                );
            let index = (peak - scu_cat::SCOPE_PEAK_MIN) as usize;
            let count = (scu_cat::SCOPE_PEAK_MAX - scu_cat::SCOPE_PEAK_MIN + 1) as usize;
            if let Some(next) = widgets::scroll_index(ui, &response, index, count) {
                peak = scu_cat::SCOPE_PEAK_MIN + next as u8;
            }
            if peak != self.scope_peak {
                self.set_scope_peak(peak);
            }
        });
        ui.horizontal(|ui| {
            ui.label("Display");
            let mut spectrum = self.settings.show_spectrum;
            if ui
                .checkbox(&mut spectrum, "Spectrum")
                .on_hover_text("Show or hide the spectrum trace")
                .changed()
            {
                self.settings.show_spectrum = spectrum;
                save_settings(&self.settings);
            }
            let mut waterfall = self.settings.show_waterfall;
            if ui
                .checkbox(&mut waterfall, "Waterfall")
                .on_hover_text("Show or hide the waterfall")
                .changed()
            {
                self.settings.show_waterfall = waterfall;
                save_settings(&self.settings);
            }
        });

        ui.horizontal(|ui| {
            ui.label("Colormap");
            let mut colormap = self.waterfall.colormap;
            let response = egui::ComboBox::from_id_salt("colormap")
                .selected_text(colormap.label())
                .show_ui(ui, |ui| {
                    for map in Colormap::ALL {
                        ui.selectable_value(&mut colormap, map, map.label());
                    }
                })
                .response;
            let index = Colormap::ALL
                .iter()
                .position(|map| *map == colormap)
                .unwrap_or(0);
            if let Some(next) = widgets::scroll_index(ui, &response, index, Colormap::ALL.len()) {
                colormap = Colormap::ALL[next];
            }
            if colormap != self.waterfall.colormap {
                self.waterfall.colormap = colormap;
                self.settings.waterfall_colormap = colormap;
                save_settings(&self.settings);
            }
        });
        let response = ui
            .add(
                egui::Slider::new(
                    &mut self.scope_level_db,
                    scu_cat::SCOPE_LEVEL_MIN_DB..=scu_cat::SCOPE_LEVEL_MAX_DB,
                )
                .step_by(scu_cat::SCOPE_LEVEL_STEP_DB as f64)
                .text("Level"),
            )
            .on_hover_text(
                "Radio S.MENU LEVEL: scope reference level in dB (SS04). \
                 Adjust this when changing bands or span.",
            );
        let wheeled = widgets::scroll_value(
            ui,
            &response,
            &mut self.scope_level_db,
            scu_cat::SCOPE_LEVEL_STEP_DB,
            scu_cat::SCOPE_LEVEL_MIN_DB,
            scu_cat::SCOPE_LEVEL_MAX_DB,
        );
        if response.changed() || wheeled {
            self.set_scope_level_db(self.scope_level_db);
        }
        let response = ui
            .add(egui::Slider::new(&mut self.waterfall.black_level, 0.0..=0.9).text("Black"))
            .on_hover_text("Local waterfall floor; does not change the radio");
        let wheeled = widgets::scroll_value(
            ui,
            &response,
            &mut self.waterfall.black_level,
            0.02,
            0.0,
            0.9,
        );
        if response.changed() || wheeled {
            self.settings.waterfall_black_level = self.waterfall.black_level;
            save_settings(&self.settings);
        }
        let response = ui
            .add(egui::Slider::new(&mut self.waterfall.gain, 0.2..=4.0).text("Gain"))
            .on_hover_text("Local waterfall contrast; does not change the radio");
        let wheeled =
            widgets::scroll_value(ui, &response, &mut self.waterfall.gain, 0.05, 0.2, 4.0);
        if response.changed() || wheeled {
            self.settings.waterfall_gain = self.waterfall.gain;
            save_settings(&self.settings);
        }
        if ui.button("Clear").clicked() {
            self.waterfall.clear();
        }
    }

    /// Audio pane: every audio path in one place, split by direction.
    fn pane_audio(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "Reception");
        ui.horizontal(|ui| {
            let mut muted = self.settings.muted;
            if ui.checkbox(&mut muted, "Mute").changed() {
                self.settings.muted = muted;
                self.sync_audio_enabled();
                self.flush_audio();
                save_settings(&self.settings);
            }
            let response =
                ui.add(egui::Slider::new(&mut self.settings.volume, 0.0..=1.5).text("Volume"));
            let wheeled =
                widgets::scroll_value(ui, &response, &mut self.settings.volume, 0.02, 0.0, 1.5);
            if response.changed() || wheeled {
                if let Some(audio) = &self.audio {
                    audio.set_volume(self.settings.volume);
                }
                save_settings(&self.settings);
            }
        });

        #[cfg(not(target_arch = "wasm32"))]
        if let Some(choice) = device_combo(
            ui,
            "rx-output-device",
            "Output",
            &self.output_devices,
            &self.settings.rx_device,
        ) {
            self.settings.rx_device = choice;
            save_settings(&self.settings);
            self.reopen_rx_output();
        }

        #[cfg(not(target_arch = "wasm32"))]
        if ui
            .button("Rescan audio devices")
            .on_hover_text("Refresh the list of playback and capture devices")
            .clicked()
        {
            self.output_devices = AudioOutput::devices();
            self.tx_input_devices = MicInput::devices();
        }

        let mut stereo = self.settings.stereo;
        if ui
            .checkbox(&mut stereo, "Stereo (ch1 -> right)")
            .on_hover_text("Off: duplicate the receiver channel to both outputs")
            .changed()
        {
            self.settings.stereo = stereo;
            if let Some(audio) = &self.audio {
                audio.set_stereo(stereo);
            }
            save_settings(&self.settings);
        }

        ui.add_space(8.0);
        theme::section(ui, "Transmission");
        self.ui_tx_input(ui);

        #[cfg(not(target_arch = "wasm32"))]
        {
            ui.add_space(6.0);
            self.ui_vox(ui);
            ui.add_space(6.0);
            self.ui_audio_streaming(ui);
        }
    }

    /// RF transmit power, sent to the radio over CAT.
    fn ui_tx_power(&mut self, ui: &mut egui::Ui) {
        let mut power = self.tx_power as i32;
        let response = ui.add(
            egui::Slider::new(
                &mut power,
                scu_cat::POWER_MIN_W as i32..=scu_cat::POWER_MAX_W as i32,
            )
            .text("Power")
            .suffix(" W"),
        );
        let wheeled = widgets::scroll_value(
            ui,
            &response,
            &mut power,
            1,
            scu_cat::POWER_MIN_W as i32,
            scu_cat::POWER_MAX_W as i32,
        );
        if response.changed() || wheeled {
            self.tx_power = power as u16;
            if let Some(handle) = &self.handle {
                handle.send_cat(&scu_cat::set_power(self.tx_power));
            }
        }
    }

    /// Radio microphone gain, sent to the radio over CAT (`MG`).
    fn ui_radio_mic_gain(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "TX mic gain");
        let mut mic_gain = self.radio_mic_gain as i32;
        let response = ui.add(
            egui::Slider::new(&mut mic_gain, 0..=scu_cat::MIC_GAIN_MAX as i32)
                .text("Gain")
                .suffix(" %"),
        );
        let wheeled = widgets::scroll_value(
            ui,
            &response,
            &mut mic_gain,
            1,
            0,
            scu_cat::MIC_GAIN_MAX as i32,
        );
        if response.changed() || wheeled {
            self.radio_mic_gain = mic_gain as u8;
            if let Some(handle) = &self.handle {
                handle.send_cat(&scu_cat::set_mic_gain(self.radio_mic_gain));
            }
        }
    }

    /// TX capture source: a microphone/loopback preset plus the device and
    /// capture gain for the active preset.
    fn ui_tx_input(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "TX Input");

        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut use_stream = self.settings.tx_stream_enabled;
            ui.horizontal(|ui| {
                ui.label("Source");
                ui.radio_value(&mut use_stream, false, "Microphone");
                ui.radio_value(&mut use_stream, true, "Loopback")
                    .on_hover_text("Capture from a virtual device (WSJT-X, fldigi, …)");
            });
            if use_stream != self.settings.tx_stream_enabled {
                self.settings.tx_stream_enabled = use_stream;
                save_settings(&self.settings);
                self.reopen_tx_input();
            }
            let mut follow = self.settings.follow_mode_tx_source;
            if ui
                .checkbox(&mut follow, "Auto-select source by mode")
                .on_hover_text(
                    "USB selects Microphone; DATA modes select Loopback. Other modes keep the current source.",
                )
                .changed()
            {
                self.settings.follow_mode_tx_source = follow;
                save_settings(&self.settings);
                if follow {
                    if let Some(mode) = self.active_mode() {
                        self.apply_tx_source_for_mode(mode);
                    }
                }
            }
        }

        let use_stream = self.tx_use_stream();
        #[cfg(not(target_arch = "wasm32"))]
        {
            let devices = self.tx_input_devices.clone();
            let current = if use_stream {
                self.settings.tx_stream_device.clone()
            } else {
                self.settings.mic_device.clone()
            };
            if let Some(choice) = device_combo(ui, "tx-input-device", "Device", &devices, &current)
            {
                if use_stream {
                    self.settings.tx_stream_device = choice;
                } else {
                    self.settings.mic_device = choice;
                }
                save_settings(&self.settings);
                self.reopen_tx_input();
            }
        }

        let mut gain = if use_stream {
            self.settings.tx_stream_gain
        } else {
            self.settings.mic_gain
        };
        let response = ui.add(
            egui::Slider::new(&mut gain, 0.0..=10.0)
                .text("Capture gain")
                .logarithmic(true),
        );
        let wheeled = widgets::scroll_value(ui, &response, &mut gain, 0.1, 0.0, 10.0);
        if response.changed() || wheeled {
            if use_stream {
                self.settings.tx_stream_gain = gain;
            } else {
                self.settings.mic_gain = gain;
            }
            if let Some(input) = &self.tx_input {
                input.set_gain(gain);
            }
            save_settings(&self.settings);
        }

        if !self.tx_input_status.is_empty() {
            ui.label(egui::RichText::new(&self.tx_input_status).small().weak());
        }
    }

    /// CAT console pane.
    fn pane_cat_console(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "CAT Console");
        ui.horizontal(|ui| {
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.cat_input)
                    .desired_width(180.0)
                    .hint_text("e.g. IF;"),
            );
            if ui.button("Send").clicked()
                || (response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
            {
                self.send_cat_input();
            }
        });
        ui.horizontal(|ui| {
            ui.label("Filter");
            ui.add(
                egui::TextEdit::singleline(&mut self.cat_filter)
                    .desired_width(100.0)
                    .hint_text("e.g. MD"),
            )
            .on_hover_text("Show only lines containing this text (case-insensitive)");
            if ui.button("Clear").clicked() {
                self.cat_log.clear();
            }
            ui.checkbox(&mut self.cat_paused, "Pause")
                .on_hover_text("Freeze the console so incoming frames don't push lines out");
            if ui.button("Copy").clicked() {
                let filter = self.cat_filter.trim().to_ascii_lowercase();
                let lines: Vec<&str> = self
                    .cat_log
                    .iter()
                    .filter(|line| filter.is_empty() || line.to_ascii_lowercase().contains(&filter))
                    .map(String::as_str)
                    .collect();
                let count = lines.len();
                ui.ctx().copy_text(lines.join("\n"));
                self.notice = Some((
                    format!("Copied {count} CAT line(s) to clipboard"),
                    Instant::now(),
                ));
            }
            #[cfg(not(target_arch = "wasm32"))]
            if ui.button("Save").clicked() {
                let filter = self.cat_filter.trim().to_ascii_lowercase();
                let text: String = self
                    .cat_log
                    .iter()
                    .filter(|line| filter.is_empty() || line.to_ascii_lowercase().contains(&filter))
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n");
                let path = std::env::current_dir()
                    .unwrap_or_else(|_| std::path::PathBuf::from("."))
                    .join("cat-log.txt");
                self.notice = Some(match std::fs::write(&path, text) {
                    Ok(()) => (
                        format!("Saved CAT log to {}", path.display()),
                        Instant::now(),
                    ),
                    Err(e) => (format!("Could not save CAT log: {e}"), Instant::now()),
                });
            }
        });
        let filter = self.cat_filter.trim().to_ascii_lowercase();
        egui::ScrollArea::vertical()
            .max_height(240.0)
            .stick_to_bottom(!self.cat_paused)
            .show(ui, |ui| {
                for line in &self.cat_log {
                    if filter.is_empty() || line.to_ascii_lowercase().contains(&filter) {
                        ui.label(egui::RichText::new(line).monospace().small());
                    }
                }
            });
    }

    /// Floating settings window, split into tabs: appearance, meters, panes,
    /// logging and debug.
    fn ui_settings(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let mut open = self.show_settings;
        egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(340.0)
            .default_height(400.0)
            .min_width(300.0)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for tab in SettingsTab::ALL {
                        if ui
                            .selectable_label(self.settings_tab == tab, tab.label())
                            .clicked()
                        {
                            self.settings_tab = tab;
                        }
                    }
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.settings_tab {
                        SettingsTab::Appearance => self.settings_appearance(ui),
                        SettingsTab::Connection => self.settings_connection(ui),
                        SettingsTab::Meters => self.settings_meters(ui),
                        SettingsTab::Antenna => self.settings_antenna(ui),
                        SettingsTab::Wavelog => self.settings_wavelog(ui),
                        SettingsTab::Shortwave => self.settings_swl(ui),
                        SettingsTab::Keys => self.settings_keys(ui),
                        SettingsTab::Panes => self.settings_panes(ui),
                        SettingsTab::Logging => self.settings_logging(ui),
                        SettingsTab::Debug => self.settings_debug(ui),
                    });
            });
        self.show_settings = open;
    }

    /// Appearance tab: palette, UI size and accessibility options.
    fn settings_appearance(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "Theme");
        ui.horizontal_wrapped(|ui| {
            for kind in theme::ThemeKind::ALL {
                if ui
                    .selectable_label(self.settings.theme_kind == kind, kind.label())
                    .clicked()
                {
                    self.settings.theme_kind = kind;
                    save_settings(&self.settings);
                }
            }
        });

        theme::section(ui, "UI size");
        ui.horizontal_wrapped(|ui| {
            for scale in theme::UiScale::ALL {
                if ui
                    .selectable_label(self.settings.ui_scale == scale, scale.label())
                    .clicked()
                {
                    self.settings.ui_scale = scale;
                    save_settings(&self.settings);
                }
            }
        });

        theme::section(ui, "Accessibility");
        let mut high_contrast = self.settings.high_contrast;
        if ui
            .checkbox(&mut high_contrast, "High contrast")
            .on_hover_text("Boost text and border contrast")
            .changed()
        {
            self.settings.high_contrast = high_contrast;
            save_settings(&self.settings);
        }
        let mut large_targets = self.settings.large_targets;
        if ui
            .checkbox(&mut large_targets, "Large targets")
            .on_hover_text("Enlarge control hit areas")
            .changed()
        {
            self.settings.large_targets = large_targets;
            save_settings(&self.settings);
        }
    }

    /// Connection tab: session start-up and reconnect behaviour.
    fn settings_connection(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "Startup");
        let mut auto_connect = self.settings.auto_connect;
        if ui
            .checkbox(&mut auto_connect, "Connect automatically on start")
            .on_hover_text("Open a session on launch, and reconnect with backoff if it drops")
            .changed()
        {
            self.settings.auto_connect = auto_connect;
            if !auto_connect {
                self.clear_reconnect();
            }
            save_settings(&self.settings);
        }
        ui.label(
            egui::RichText::new("The radio address is set in the connection bar at the top.")
                .small()
                .weak(),
        );
    }

    /// Meters tab: which `RM` meters are shown.
    fn settings_meters(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "Visible meters");
        ui.label(
            egui::RichText::new("Choose which meters appear in the Meters pane.")
                .small()
                .color(theme::text_faint()),
        );
        for index in METER_INDICES {
            let kind = MeterKind::from_rm_index(index);
            let mut on = self.settings.visible_meters.contains(&index);
            if ui.checkbox(&mut on, kind.label()).changed() {
                if on {
                    if !self.settings.visible_meters.contains(&index) {
                        self.settings.visible_meters.push(index);
                    }
                } else {
                    self.settings.visible_meters.retain(|&i| i != index);
                }
                self.settings.visible_meters.sort_unstable();
                save_settings(&self.settings);
            }
        }
    }

    /// Antenna tab: enable the LAN antenna switch and set its connection
    /// properties. When enabled, the switch controls appear in the Antenna pane.
    fn settings_antenna(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "LAN antenna switch");
        ui.label(
            egui::RichText::new(
                "Tailored to the MS-S6AB; it may also work with any switch driven by \
                 the MS-AB controller. The switch exposes a small HTTP interface \
                 (/ant/up, /ant/down, /ant?val=N) protected by HTTP basic auth.",
            )
            .small()
            .color(theme::text_faint()),
        );
        let mut enabled = self.settings.antenna_enabled;
        if ui
            .checkbox(&mut enabled, "Enable antenna switch control")
            .on_hover_text("Show the antenna switch controls in the Antenna pane")
            .changed()
        {
            self.settings.antenna_enabled = enabled;
            save_settings(&self.settings);
        }

        ui.add_enabled_ui(enabled, |ui| {
            let mut changed = false;
            egui::Grid::new("antenna-connection")
                .num_columns(2)
                .spacing([10.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Host");
                    changed |= ui
                        .add(
                            egui::TextEdit::singleline(&mut self.settings.antenna_host)
                                .desired_width(160.0)
                                .hint_text("192.168.1.165"),
                        )
                        .changed();
                    ui.end_row();

                    ui.label("Port");
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut self.settings.antenna_port)
                                .range(1..=65535)
                                .speed(1.0),
                        )
                        .changed();
                    ui.end_row();

                    ui.label("User");
                    changed |= ui
                        .add(
                            egui::TextEdit::singleline(&mut self.settings.antenna_username)
                                .desired_width(160.0),
                        )
                        .changed();
                    ui.end_row();

                    ui.label("Password");
                    changed |= ui
                        .add(
                            egui::TextEdit::singleline(&mut self.settings.antenna_password)
                                .password(true)
                                .desired_width(160.0),
                        )
                        .changed();
                    ui.end_row();

                    ui.label("Ports");
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut self.settings.antenna_ports)
                                .range(1..=16)
                                .speed(1.0),
                        )
                        .on_hover_text("How many antenna ports the switch exposes")
                        .changed();
                    ui.end_row();

                    ui.label("Poll");
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut self.settings.antenna_poll_secs)
                                .range(1..=3600)
                                .speed(1.0)
                                .suffix(" s"),
                        )
                        .on_hover_text("How often to read the switch state")
                        .changed();
                    ui.end_row();
                });
            if changed {
                save_settings(&self.settings);
            }
        });

        #[cfg(not(target_arch = "wasm32"))]
        {
            theme::section(ui, "Status");
            let (text, color) = if let Some(err) = &self.antenna.error {
                (err.clone(), theme::tx_red())
            } else if let Some(current) = self.antenna.current {
                let band = if self.antenna.band.is_empty() {
                    String::new()
                } else {
                    format!(" \u{00b7} {}", self.antenna.band)
                };
                (format!("Port {current}{band}"), theme::rx_green())
            } else {
                ("Not read yet".to_string(), theme::text_dim())
            };
            ui.label(egui::RichText::new(text).color(color));
        }
        #[cfg(target_arch = "wasm32")]
        ui.label(
            egui::RichText::new("Antenna switch control is not available in the browser build.")
                .small()
                .color(theme::text_faint()),
        );
    }

    /// Wavelog tab: native radio bridge settings, Test, Apply and status.
    fn settings_wavelog(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "Wavelog radio bridge");
        ui.label(
            egui::RichText::new(
                "Publish live frequency, mode, split and power to Wavelog. The optional \
                 callback lets a spot click in the Wavelog browser page tune this radio.",
            )
            .small()
            .color(theme::text_faint()),
        );

        #[cfg(target_arch = "wasm32")]
        {
            ui.label(
                egui::RichText::new(
                    "Wavelog integration and the DX cluster overlay are not available \
                     in the browser build.",
                )
                .color(theme::text_dim()),
            );
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            let ctx = ui.ctx().clone();
            let mut dirty = false;
            let mut enabled = self.settings.wavelog_enabled;
            if ui
                .checkbox(&mut enabled, "Enable Wavelog integration")
                .changed()
            {
                self.settings.wavelog_enabled = enabled;
                dirty = true;
            }

            ui.add_enabled_ui(enabled, |ui| {
                egui::Grid::new("wavelog-connection")
                    .num_columns(2)
                    .spacing([10.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("URL");
                        dirty |= ui
                            .add(
                                egui::TextEdit::singleline(&mut self.settings.wavelog_url)
                                    .desired_width(220.0)
                                    .hint_text("https://log.example.com/index.php"),
                            )
                            .changed();
                        ui.end_row();

                        ui.label("API key");
                        ui.horizontal(|ui| {
                            dirty |= ui
                                .add(
                                    egui::TextEdit::singleline(&mut self.settings.wavelog_key)
                                        .password(!self.wavelog_show_key)
                                        .desired_width(180.0)
                                        .hint_text("v1 key or wl2_… token"),
                                )
                                .changed();
                            let label = if self.wavelog_show_key {
                                "Hide"
                            } else {
                                "Show"
                            };
                            if ui.small_button(label).clicked() {
                                self.wavelog_show_key = !self.wavelog_show_key;
                            }
                        });
                        ui.end_row();

                        ui.label("Radio name");
                        dirty |= ui
                            .add(
                                egui::TextEdit::singleline(&mut self.settings.wavelog_radio_name)
                                    .desired_width(220.0)
                                    .hint_text("SCU-LAN10"),
                            )
                            .changed();
                        ui.end_row();
                    });
                ui.label(
                    egui::RichText::new(
                        "Include /index.php in the URL. v2 tokens (wl2_…) need the \
                         radio:write scope. A new radio name creates a new row in Wavelog's \
                         Hardware Interfaces.",
                    )
                    .small()
                    .color(theme::text_faint()),
                );

                theme::section(ui, "Click-to-tune callback");
                dirty |= ui
                    .checkbox(
                        &mut self.settings.wavelog_qsy_enabled,
                        "Accept QSY callbacks (HTTP, loopback only)",
                    )
                    .changed();
                ui.add_enabled_ui(self.settings.wavelog_qsy_enabled, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Port");
                        dirty |= ui
                            .add(
                                egui::DragValue::new(&mut self.settings.wavelog_qsy_port)
                                    .range(1..=65535)
                                    .speed(1.0),
                            )
                            .changed();
                    });
                    dirty |= ui
                        .checkbox(
                            &mut self.settings.wavelog_set_mode_on_qsy,
                            "Set mode on QSY",
                        )
                        .changed();
                    ui.label(
                        egui::RichText::new(format!(
                            "In Wavelog → Hardware Interfaces → Edit, set the radio's CAT URL \
                             to http://127.0.0.1:{} (v1 keys get this set automatically).",
                            self.settings.wavelog_qsy_port
                        ))
                        .small()
                        .color(theme::text_faint()),
                    );
                });
            });

            if dirty {
                self.wavelog_apply_pending = true;
                save_settings(&self.settings);
            }

            ui.horizontal(|ui| {
                let apply_label = if self.wavelog_apply_pending {
                    "Apply changes"
                } else {
                    "Apply"
                };
                if ui.button(apply_label).clicked() {
                    self.apply_wavelog_settings(&ctx);
                }
                let test_label = if self.wavelog.testing {
                    "Testing…"
                } else {
                    "Test connection"
                };
                if ui
                    .add_enabled(!self.wavelog.testing, egui::Button::new(test_label))
                    .clicked()
                {
                    let config = self.wavelog_config_from_settings();
                    self.wavelog.test(config, ctx.clone());
                }
            });
            if self.wavelog_apply_pending {
                ui.label(
                    egui::RichText::new("Changes are saved but not active until you click Apply.")
                        .small()
                        .color(theme::warn_amber()),
                );
            }

            theme::section(ui, "Status");
            if let Some(result) = &self.wavelog.test_result {
                match result {
                    Ok(text) => {
                        ui.label(egui::RichText::new(text).small().color(theme::rx_green()))
                    }
                    Err(error) => {
                        ui.label(egui::RichText::new(error).small().color(theme::tx_red()))
                    }
                };
            }
            if let Some(config) = self.wavelog.active() {
                ui.label(
                    egui::RichText::new(format!(
                        "Pushing radio \"{}\" to {}",
                        config.radio_name, config.url
                    ))
                    .small()
                    .color(theme::rx_green()),
                );
                if config.qsy_enabled {
                    if self.wavelog.listener_running() {
                        ui.label(
                            egui::RichText::new(format!(
                                "QSY callback listening on http://127.0.0.1:{}",
                                self.wavelog.listener_port()
                            ))
                            .small()
                            .color(theme::rx_green()),
                        );
                    } else if let Some(error) = &self.wavelog.listener_error {
                        ui.label(
                            egui::RichText::new(format!("QSY callback error: {error}"))
                                .small()
                                .color(theme::tx_red()),
                        );
                    }
                } else {
                    ui.label(
                        egui::RichText::new("QSY callback disabled")
                            .small()
                            .color(theme::text_dim()),
                    );
                }
                if let Some(at) = self.wavelog.last_push {
                    let secs = at.elapsed().as_secs();
                    let when = if secs < 2 {
                        "just now".to_string()
                    } else if secs < 60 {
                        format!("{secs}s ago")
                    } else {
                        format!("{}m ago", secs / 60)
                    };
                    ui.label(
                        egui::RichText::new(format!("Last status update: {when}"))
                            .small()
                            .color(theme::text_dim()),
                    );
                } else if self.wavelog.last_error.is_none() {
                    ui.label(
                        egui::RichText::new("Waiting for radio state…")
                            .small()
                            .color(theme::text_dim()),
                    );
                }
            } else if enabled {
                ui.label(
                    egui::RichText::new("Not running")
                        .small()
                        .color(theme::text_dim()),
                );
            } else {
                ui.label(
                    egui::RichText::new("Disabled")
                        .small()
                        .color(theme::text_dim()),
                );
            }
            if let Some(error) = &self.wavelog.last_error {
                ui.label(egui::RichText::new(error).small().color(theme::tx_red()));
            }

            ui.add_space(10.0);
            theme::section(ui, "DX cluster overlay & table");
            ui.label(
                egui::RichText::new(
                    "Poll recent DX spots from Wavelog's DX cluster cache for the panadapter \
                     overlay and the DX Cluster table pane. Click a marker or table row to \
                     tune to the spotted frequency.",
                )
                .small()
                .color(theme::text_faint()),
            );

            let mut dx_dirty = false;
            let mut dx_enabled = self.settings.dx_overlay_enabled;
            if ui
                .checkbox(&mut dx_enabled, "Enable DX cluster overlay and table feed")
                .changed()
            {
                self.settings.dx_overlay_enabled = dx_enabled;
                dx_dirty = true;
            }
            ui.add_enabled_ui(dx_enabled, |ui| {
                egui::Grid::new("dx-cluster")
                    .num_columns(2)
                    .spacing([10.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Cache URL");
                        dx_dirty |= ui
                            .add(
                                egui::TextEdit::singleline(&mut self.settings.dx_cache_url)
                                    .desired_width(220.0)
                                    .hint_text("https://dxc.wavelog.org/dxcache"),
                            )
                            .changed();
                        ui.end_row();

                        ui.label("Max age");
                        ui.horizontal(|ui| {
                            dx_dirty |= ui
                                .add(
                                    egui::DragValue::new(&mut self.settings.dx_max_age_minutes)
                                        .range(0..=720)
                                        .speed(1.0),
                                )
                                .changed();
                            ui.label("min (0 = no limit)");
                        });
                        ui.end_row();

                        ui.label("Poll every");
                        ui.horizontal(|ui| {
                            dx_dirty |= ui
                                .add(
                                    egui::DragValue::new(&mut self.settings.dx_poll_secs)
                                        .range(10..=600)
                                        .speed(1.0),
                                )
                                .changed();
                            ui.label("s");
                        });
                        ui.end_row();
                    });
                dx_dirty |= ui
                    .checkbox(
                        &mut self.settings.dx_show_labels,
                        "Show callsign labels and flags",
                    )
                    .changed();
                ui.label(
                    egui::RichText::new(
                        "Use your Wavelog instance's Global Options → DXCluster → \
                         Provider of DXClusterCache URL. The default public cache \
                         (dxc.wavelog.org/dxcache) needs no API key.",
                    )
                    .small()
                    .color(theme::text_faint()),
                );
            });
            if dx_dirty {
                self.dx_cluster_apply_pending = true;
                save_settings(&self.settings);
            }
            ui.horizontal(|ui| {
                let label = if self.dx_cluster_apply_pending {
                    "Apply DX overlay changes"
                } else {
                    "Apply DX overlay"
                };
                if ui.button(label).clicked() {
                    self.apply_dx_cluster_settings(&ctx);
                }
            });
            if self.dx_cluster_apply_pending {
                ui.label(
                    egui::RichText::new(
                        "Changes are saved but not active until you click Apply DX overlay.",
                    )
                    .small()
                    .color(theme::warn_amber()),
                );
            }
            if let Some(config) = self.dx_cluster.active() {
                let count = self.dx_cluster.spots().len();
                let status = format!("Polling {} · {count} spot(s)", config.cache_url);
                ui.label(egui::RichText::new(status).small().color(theme::rx_green()));
                if let Some(at) = self.dx_cluster.last_update {
                    let secs = at.elapsed().as_secs();
                    let when = if secs < 2 {
                        "just now".to_string()
                    } else if secs < 60 {
                        format!("{secs}s ago")
                    } else {
                        format!("{}m ago", secs / 60)
                    };
                    ui.label(
                        egui::RichText::new(format!("Last spot fetch: {when}"))
                            .small()
                            .color(theme::text_dim()),
                    );
                } else if self.dx_cluster.last_error.is_none() {
                    ui.label(
                        egui::RichText::new("Waiting for first spot fetch…")
                            .small()
                            .color(theme::text_dim()),
                    );
                }
            } else if dx_enabled {
                ui.label(
                    egui::RichText::new("Not running")
                        .small()
                        .color(theme::text_dim()),
                );
            } else {
                ui.label(
                    egui::RichText::new("Disabled")
                        .small()
                        .color(theme::text_dim()),
                );
            }
            if let Some(error) = &self.dx_cluster.last_error {
                ui.label(egui::RichText::new(error).small().color(theme::tx_red()));
            }
        }
    }

    /// Shortwave tab: EiBi schedule source, refresh interval and status.
    fn settings_swl(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "Shortwave (SWL) schedule");
        ui.label(
            egui::RichText::new(
                "Show broadcast stations on air right now from the free EiBi shortwave \
                 schedule. Open the SWL window from the top bar; click a row to tune \
                 the radio to that station in AM mode.",
            )
            .small()
            .color(theme::text_faint()),
        );

        #[cfg(target_arch = "wasm32")]
        {
            ui.label(
                egui::RichText::new("Shortwave schedules are not available in the browser build.")
                    .color(theme::text_dim()),
            );
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            let ctx = ui.ctx().clone();
            let mut dirty = false;
            egui::Grid::new("swl-schedule")
                .num_columns(2)
                .spacing([10.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Schedule URL");
                    dirty |= ui
                        .add(
                            egui::TextEdit::singleline(&mut self.settings.swl_schedule_url)
                                .desired_width(230.0)
                                .hint_text("http://www.eibispace.de/dx/sked-{season}.csv"),
                        )
                        .changed();
                    ui.end_row();

                    ui.label("Refresh every");
                    ui.horizontal(|ui| {
                        dirty |= ui
                            .add(
                                egui::DragValue::new(&mut self.settings.swl_refresh_minutes)
                                    .range(1..=1440)
                                    .speed(1.0),
                            )
                            .changed();
                        ui.label("min");
                    });
                    ui.end_row();
                });
            ui.label(
                egui::RichText::new(
                    "{season} is replaced with the current EiBi season code (e.g. b26) on \
                     each fetch, so the URL keeps working across season changes.",
                )
                .small()
                .color(theme::text_faint()),
            );
            if dirty {
                self.swl_apply_pending = true;
                save_settings(&self.settings);
            }
            ui.horizontal(|ui| {
                let label = if self.swl_apply_pending {
                    "Apply SWL changes"
                } else {
                    "Apply SWL"
                };
                if ui.button(label).clicked() {
                    self.apply_swl_settings(&ctx);
                }
            });
            if self.swl_apply_pending {
                ui.label(
                    egui::RichText::new(
                        "Changes are saved but not active until you click Apply SWL.",
                    )
                    .small()
                    .color(theme::warn_amber()),
                );
            }

            theme::section(ui, "Status");
            if let Some(config) = self.swl.active() {
                let count = self.swl.stations().len();
                let season = self
                    .swl
                    .season()
                    .map(|season| format!(" · EiBi {}", season.to_uppercase()))
                    .unwrap_or_default();
                ui.label(
                    egui::RichText::new(format!(
                        "Fetching {} · {count} schedule entries{season}",
                        config.schedule_url
                    ))
                    .small()
                    .color(theme::rx_green()),
                );
                if let Some(at) = self.swl.last_update {
                    let secs = at.elapsed().as_secs();
                    let when = if secs < 2 {
                        "just now".to_string()
                    } else if secs < 60 {
                        format!("{secs}s ago")
                    } else {
                        format!("{}m ago", secs / 60)
                    };
                    ui.label(
                        egui::RichText::new(format!("Last schedule fetch: {when}"))
                            .small()
                            .color(theme::text_dim()),
                    );
                } else if self.swl.last_error.is_none() {
                    ui.label(
                        egui::RichText::new("Waiting for first schedule fetch…")
                            .small()
                            .color(theme::text_dim()),
                    );
                }
            } else {
                ui.label(
                    egui::RichText::new(
                        "Starts when the SWL window is opened (or click Apply SWL to start now).",
                    )
                    .small()
                    .color(theme::text_dim()),
                );
            }
            if let Some(error) = &self.swl.last_error {
                ui.label(egui::RichText::new(error).small().color(theme::tx_red()));
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn wavelog_config_from_settings(&self) -> crate::wavelog_link::WavelogLinkConfig {
        crate::wavelog_link::WavelogLinkConfig {
            url: self.settings.wavelog_url.clone(),
            key: self.settings.wavelog_key.clone(),
            radio_name: self.settings.wavelog_radio_name.clone(),
            qsy_enabled: self.settings.wavelog_qsy_enabled,
            qsy_port: self.settings.wavelog_qsy_port,
            set_mode_on_qsy: self.settings.wavelog_set_mode_on_qsy,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn apply_wavelog_settings(&mut self, ctx: &egui::Context) {
        save_settings(&self.settings);
        self.wavelog_apply_pending = false;
        let config = self
            .settings
            .wavelog_enabled
            .then(|| self.wavelog_config_from_settings());
        self.wavelog.apply(config, self.handle.is_some(), ctx);
    }

    /// Drain Wavelog events, apply QSY requests and publish the current radio
    /// snapshot. Runs every frame after the CAT state has been updated.
    #[cfg(not(target_arch = "wasm32"))]
    fn poll_wavelog(&mut self, ctx: &egui::Context) {
        if !self.wavelog_initialized {
            self.wavelog_initialized = true;
            if self.settings.wavelog_enabled {
                let config = self.wavelog_config_from_settings();
                self.wavelog.apply(Some(config), self.handle.is_some(), ctx);
            }
        }
        for request in self.wavelog.drain() {
            if self.handle.is_some() {
                self.apply_wavelog_qsy(request);
            }
        }
        let connected = self.handle.is_some();
        self.wavelog.set_connected(connected);
        let snapshot = self.wavelog_snapshot();
        self.wavelog.publish_snapshot(snapshot);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn dx_cluster_config_from_settings(&self) -> crate::dxcluster_link::DxClusterConfig {
        crate::dxcluster_link::DxClusterConfig {
            cache_url: self.settings.dx_cache_url.clone(),
            max_age_minutes: self.settings.dx_max_age_minutes,
            poll_secs: self.settings.dx_poll_secs,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn apply_dx_cluster_settings(&mut self, ctx: &egui::Context) {
        save_settings(&self.settings);
        self.dx_cluster_apply_pending = false;
        let config = self
            .settings
            .dx_overlay_enabled
            .then(|| self.dx_cluster_config_from_settings());
        self.dx_cluster.apply(config, ctx);
    }

    /// Poll the DX cluster cache for the active band and drain results. Runs
    /// every frame after the CAT state has been updated.
    #[cfg(not(target_arch = "wasm32"))]
    fn poll_dx_cluster(&mut self, ctx: &egui::Context) {
        if !self.dx_cluster_initialized {
            self.dx_cluster_initialized = true;
            if self.settings.dx_overlay_enabled {
                let config = self.dx_cluster_config_from_settings();
                self.dx_cluster.apply(Some(config), ctx);
            }
        }
        self.dx_cluster.drain();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn swl_config_from_settings(&self) -> crate::swl_link::SwlConfig {
        crate::swl_link::SwlConfig {
            schedule_url: self.settings.swl_schedule_url.clone(),
            refresh_minutes: self.settings.swl_refresh_minutes,
        }
    }

    /// Whether the SWL table pane is currently open (docked or floating).
    #[cfg(not(target_arch = "wasm32"))]
    fn swl_pane_visible(&self) -> bool {
        self.is_popped(Pane::Swl) || layout::pane_open(&self.layouts.draft, Pane::Swl)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn apply_swl_settings(&mut self, ctx: &egui::Context) {
        save_settings(&self.settings);
        self.swl_apply_pending = false;
        self.swl_initialized = true;
        let config = self.swl_config_from_settings();
        self.swl.apply(Some(config), ctx);
    }

    /// Start (lazily) and poll the shortwave schedule worker, draining results.
    #[cfg(not(target_arch = "wasm32"))]
    fn poll_swl(&mut self, ctx: &egui::Context) {
        if !self.swl_initialized && self.swl_pane_visible() {
            self.swl_initialized = true;
            let config = self.swl_config_from_settings();
            self.swl.apply(Some(config), ctx);
        }
        if self.swl_initialized {
            self.swl.drain();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn wavelog_snapshot(&self) -> Option<WavelogRadioSnapshot> {
        self.handle.as_ref()?;
        let rx_sub = self.rx_sub;
        let rx_frequency_hz = if rx_sub {
            self.frequency_b
        } else {
            self.frequency
        };
        let rx_mode = self.mode[rx_sub as usize]?;
        if rx_frequency_hz == 0 || rx_frequency_hz > 999_999_990 {
            return None;
        }
        if self.split {
            let tx_sub = !rx_sub;
            let tx_frequency_hz = if tx_sub {
                self.frequency_b
            } else {
                self.frequency
            };
            let tx_mode = self.mode[tx_sub as usize]?;
            if tx_frequency_hz == 0 || tx_frequency_hz > 999_999_990 {
                return None;
            }
            Some(WavelogRadioSnapshot {
                tx_frequency_hz,
                tx_mode,
                rx_frequency_hz: Some(rx_frequency_hz),
                rx_mode: Some(rx_mode),
                power_w: self.tx_power,
            })
        } else {
            Some(WavelogRadioSnapshot {
                tx_frequency_hz: rx_frequency_hz,
                tx_mode: rx_mode,
                rx_frequency_hz: None,
                rx_mode: None,
                power_w: self.tx_power,
            })
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn apply_wavelog_qsy(&mut self, request: QsyRequest) {
        if self.handle.is_none() {
            return;
        }
        let hz = request.frequency_hz;
        self.send_frequency(self.rx_sub, hz);
        if self.settings.wavelog_set_mode_on_qsy {
            let raw_mode = request
                .mode
                .as_deref()
                .map(str::trim)
                .filter(|mode| !mode.is_empty());
            let mode = raw_mode
                .and_then(|name| mode_from_wavelog(name, hz))
                .unwrap_or_else(|| default_qsy_mode(hz));
            self.set_mode_for(self.rx_sub, mode);
        }
        tracing::info!(frequency_hz = hz, mode = ?request.mode, "Wavelog QSY");
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn wavelog_badge(&self) -> (egui::Color32, &'static str, String) {
        if let Some(error) = self
            .wavelog
            .last_error
            .as_ref()
            .or(self.wavelog.listener_error.as_ref())
        {
            return (theme::tx_red(), "Wavelog !", error.clone());
        }
        if let Some(config) = self.wavelog.active() {
            if let Some(at) = self.wavelog.last_push {
                let secs = at.elapsed().as_secs();
                let when = if secs < 2 {
                    "just now".to_string()
                } else if secs < 60 {
                    format!("{secs}s ago")
                } else {
                    format!("{}m ago", secs / 60)
                };
                let qsy = if config.qsy_enabled && self.wavelog.listener_running() {
                    format!(" · QSY :{}", self.wavelog.listener_port())
                } else {
                    String::new()
                };
                (
                    theme::rx_green(),
                    "Wavelog",
                    format!("Last radio status update: {when}{qsy}"),
                )
            } else {
                (
                    theme::warn_amber(),
                    "Wavelog …",
                    "Waiting for radio state to publish".to_string(),
                )
            }
        } else {
            (
                theme::tx_red(),
                "Wavelog !",
                self.wavelog
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "Wavelog integration is not running".to_string()),
            )
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn dx_cluster_badge(&self) -> (egui::Color32, &'static str, String) {
        if let Some(error) = &self.dx_cluster.last_error {
            return (theme::tx_red(), "DX !", error.clone());
        }
        if self.dx_cluster.active().is_none() {
            return (
                theme::tx_red(),
                "DX !",
                "DX cluster poller is not running".to_string(),
            );
        }
        if self.dx_cluster.last_update.is_some() {
            let count = self.dx_cluster.spots().len();
            (
                theme::rx_green(),
                "DX",
                format!("{count} cached DX spot(s)"),
            )
        } else {
            (
                theme::warn_amber(),
                "DX …",
                "Fetching DX cluster spots…".to_string(),
            )
        }
    }

    /// Keys tab: the system-wide PTT/MOX shortcut.
    fn settings_keys(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "Global PTT (MOX)");
        ui.label(
            egui::RichText::new(
                "Hold the shortcut to key the transmitter from any application, \
                 even when this window is not focused. Release to return to receive.",
            )
            .small()
            .color(theme::text_faint()),
        );

        #[cfg(target_arch = "wasm32")]
        {
            ui.label(
                egui::RichText::new("Global shortcuts are not available in the browser build.")
                    .color(theme::text_dim()),
            );
            return;
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            let current = self.settings.ptt_hotkey.clone();
            ui.horizontal(|ui| {
                ui.label("Shortcut");
                let text = current
                    .as_deref()
                    .map(hotkeys::display)
                    .unwrap_or_else(|| "Not set".to_string());
                let color = if current.is_some() {
                    theme::accent()
                } else {
                    theme::text_dim()
                };
                ui.label(egui::RichText::new(text).monospace().strong().color(color));
            });

            if self.hotkeys.backend() == "wayland" {
                if let Some(trigger) = self.hotkeys.trigger_description() {
                    ui.horizontal(|ui| {
                        ui.label("Bound by desktop:");
                        ui.label(
                            egui::RichText::new(trigger)
                                .monospace()
                                .color(theme::accent()),
                        );
                    });
                }
                ui.label(
                    egui::RichText::new(
                        "On Wayland the desktop environment owns the shortcut: the \
                         recorded key is a suggestion, and the final binding is managed \
                         in System Settings (Shortcuts).",
                    )
                    .small()
                    .color(theme::text_faint()),
                );
            }

            if self.recording_hotkey {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Press a key combination\u{2026}")
                            .strong()
                            .color(theme::warn_amber()),
                    );
                    if ui.button("Cancel").clicked() {
                        self.recording_hotkey = false;
                    }
                });
                ui.label(
                    egui::RichText::new(
                        "Use a modifier (Ctrl / Alt / Shift / Cmd) or a function key. Esc cancels.",
                    )
                    .small()
                    .color(theme::text_faint()),
                );
            } else {
                ui.horizontal(|ui| {
                    if ui
                        .button("Record")
                        .on_hover_text("Capture the next key combination")
                        .clicked()
                    {
                        self.recording_hotkey = true;
                    }
                    if ui
                        .add_enabled(current.is_some(), egui::Button::new("Clear"))
                        .on_hover_text("Remove the global shortcut")
                        .clicked()
                    {
                        self.settings.ptt_hotkey = None;
                        save_settings(&self.settings);
                        self.hotkeys.apply(None);
                    }
                });
            }

            if let Some(err) = self.hotkeys.error() {
                ui.label(egui::RichText::new(err).small().color(theme::tx_red()));
            }
            if self.hotkeys.is_pressed() {
                ui.label(
                    egui::RichText::new("Keyed by global shortcut")
                        .small()
                        .color(theme::rx_green()),
                );
            }
        }
    }

    /// While the Keys tab is recording, turn the next key press into a global
    /// shortcut (or cancel on Esc).
    #[cfg(not(target_arch = "wasm32"))]
    fn capture_hotkey(&mut self, ctx: &egui::Context) {
        let mut captured: Option<Option<String>> = None;
        ctx.input(|input| {
            for event in &input.events {
                let egui::Event::Key {
                    key,
                    physical_key,
                    pressed: true,
                    repeat: false,
                    modifiers,
                } = event
                else {
                    continue;
                };
                if *key == egui::Key::Escape {
                    captured = Some(None);
                    break;
                }
                let key = physical_key.unwrap_or(*key);
                if let Some(spec) = hotkeys::capture(key, modifiers) {
                    captured = Some(Some(spec));
                    break;
                }
            }
        });

        if let Some(result) = captured {
            self.recording_hotkey = false;
            if let Some(spec) = result {
                self.settings.ptt_hotkey = Some(spec);
                save_settings(&self.settings);
                self.hotkeys.apply(self.settings.ptt_hotkey.as_deref());
            }
        }
    }

    /// Panes tab: add/remove optional panels and reset the arrangement.
    fn settings_panes(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "Optional panes");
        let mut show = layout::pane_open(&self.layouts.draft, Pane::CatConsole)
            || self.is_popped(Pane::CatConsole);
        if ui
            .checkbox(&mut show, "CAT console")
            .on_hover_text("Add or remove the CAT command log pane")
            .changed()
        {
            self.set_pane_shown(Pane::CatConsole, show);
            self.settings.show_cat_console = show;
            save_settings(&self.settings);
        }
        ui.label(
            egui::RichText::new("Use the Panels menu in the toolbar for every other pane.")
                .small()
                .color(theme::text_faint()),
        );

        theme::section(ui, "Operate pane");
        let mut show_mic_gain = self.settings.show_tx_mic_gain;
        if ui
            .checkbox(&mut show_mic_gain, "Radio mic gain")
            .on_hover_text("Show the radio's TX microphone gain control in the Operate pane")
            .changed()
        {
            self.settings.show_tx_mic_gain = show_mic_gain;
            save_settings(&self.settings);
        }

        theme::section(ui, "Layout");
        if ui
            .button("Reset arrangement to default")
            .on_hover_text("Discard the current arrangement and relayout the panes")
            .clicked()
        {
            self.reset_layout();
        }
    }

    /// Logging tab: console verbosity, applied to the tracing subscriber.
    fn settings_logging(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "Console log level");
        let before = self.settings.log_level;
        let response = egui::ComboBox::from_id_salt("log-level")
            .selected_text(self.settings.log_level.label())
            .width(160.0)
            .show_ui(ui, |ui| {
                for level in LogLevel::ALL {
                    ui.selectable_value(&mut self.settings.log_level, level, level.label());
                }
            })
            .response;
        let index = LogLevel::ALL
            .iter()
            .position(|level| *level == self.settings.log_level)
            .unwrap_or(0);
        if let Some(next) = widgets::scroll_index(ui, &response, index, LogLevel::ALL.len()) {
            self.settings.log_level = LogLevel::ALL[next];
        }
        if self.settings.log_level != before {
            crate::logging::set_level(self.settings.log_level.filter());
            save_settings(&self.settings);
        }

        ui.label(
            egui::RichText::new(
                "Controls how much the app writes to the console. Debug and Trace \
                 are useful when diagnosing a connection or protocol issue.",
            )
            .small()
            .color(theme::text_faint()),
        );
        #[cfg(target_arch = "wasm32")]
        ui.label(
            egui::RichText::new("The browser build keeps its console logger at its default level.")
                .small()
                .color(theme::text_faint()),
        );
    }

    /// Debug tab: live diagnostics. The Meters section lists the raw 0-255 ADC
    /// reading behind each gauge alongside the value it calibrates to, which is
    /// what you need when a needle looks wrong.
    fn settings_debug(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "Meters");
        ui.label(
            egui::RichText::new("Raw readings as reported by the radio, before calibration.")
                .small()
                .color(theme::text_faint()),
        );
        egui::Grid::new("debug-meters")
            .num_columns(3)
            .spacing([18.0, 3.0])
            .striped(true)
            .show(ui, |ui| {
                for header in ["Meter", "Raw", "Value"] {
                    ui.label(
                        egui::RichText::new(header)
                            .small()
                            .strong()
                            .color(theme::text_dim()),
                    );
                }
                ui.end_row();

                let row = |ui: &mut egui::Ui, kind: MeterKind, raw: Option<u8>| {
                    ui.label(egui::RichText::new(kind.label()).monospace());
                    match raw {
                        Some(raw) => {
                            ui.label(egui::RichText::new(raw.to_string()).monospace());
                            ui.label(
                                egui::RichText::new(kind.format(raw))
                                    .monospace()
                                    .color(theme::text_dim()),
                            );
                        }
                        None => {
                            let faint = theme::text_faint();
                            ui.label(egui::RichText::new("--").monospace().color(faint));
                            ui.label(egui::RichText::new("--").monospace().color(faint));
                        }
                    }
                    ui.end_row();
                };

                row(ui, MeterKind::S, Some(self.smeter));
                for index in METER_INDICES {
                    let kind = MeterKind::from_rm_index(index);
                    row(ui, kind, self.meters[index as usize]);
                }
            });
    }

    /// Click-to-tune plus a hover frequency readout over a spectrum/waterfall area.
    fn tune_interaction(
        &mut self,
        response: &egui::Response,
        painter: &egui::Painter,
        rect: egui::Rect,
        dx_spots: bool,
    ) {
        if self.active_frequency() == 0 || rect.width() <= 0.0 {
            return;
        }
        let hz_at = |x: f32| {
            let t = ((x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64;
            self.scope_hz_at(t)
        };

        let shift = response.ctx.input(|i| i.modifiers.shift);
        let hover_spot = dx_spots
            .then(|| {
                response
                    .hover_pos()
                    .and_then(|pos| self.dx_spot_at(rect, pos.x))
            })
            .flatten();

        if hover_spot.is_none() {
            if let Some(pos) = response.hover_pos() {
                let stroke = egui::Stroke::new(1.0, theme::text_dim());
                painter.line_segment(
                    [
                        egui::pos2(pos.x, rect.top()),
                        egui::pos2(pos.x, rect.bottom()),
                    ],
                    stroke,
                );
                // With shift held the readout previews the nearest kHz, matching
                // what a shift-click will tune to.
                let label = if shift {
                    format!(
                        "{} (1 kHz)",
                        format_hz_label(snap_hz(hz_at(pos.x), 1_000) as f64)
                    )
                } else {
                    format_hz_label(hz_at(pos.x))
                };
                painter.text(
                    egui::pos2((pos.x + 4.0).min(rect.right() - 140.0), rect.top() + 3.0),
                    egui::Align2::LEFT_TOP,
                    label,
                    egui::FontId::monospace(12.0),
                    theme::warn_amber(),
                );
            }

            response.clone().on_hover_text(
                "Click to tune • Shift-click to snap to the nearest kHz • Scroll the VFO to step",
            );
        } else {
            response
                .clone()
                .on_hover_cursor(egui::CursorIcon::PointingHand);
        }

        if response.clicked() {
            if let Some(pos) = response.interact_pointer_pos() {
                let spot = dx_spots.then(|| self.dx_spot_at(rect, pos.x)).flatten();
                if let Some((hz, call, mode)) = spot {
                    self.tune_to_dx_spot(hz, &call, mode);
                } else {
                    let hz = hz_at(pos.x);
                    self.tune_to_hz(hz, shift);
                }
            }
        }
    }

    /// Tune to a DX cluster spot and switch the active VFO to the mode the
    /// cluster reported for it (when one is available).
    fn tune_to_dx_spot(&mut self, hz: u64, callsign: &str, mode: Option<Mode>) {
        if hz == 0 {
            return;
        }
        let snapped = snap_hz(hz as f64, 10);
        if snapped != self.active_frequency() {
            self.tune_to_hz(hz as f64, false);
        }
        if let Some(mode) = mode {
            self.set_mode_for(self.rx_sub, mode);
        }
        let mode_text = mode
            .map(|mode| format!(" · {}", mode.label()))
            .unwrap_or_default();
        self.show_notice(format!(
            "DX spot {callsign} → {}{mode_text}",
            scu_cat::format_hz(snapped)
        ));
    }

    /// Tune to a shortwave broadcast station and put the active VFO in AM.
    #[cfg(not(target_arch = "wasm32"))]
    fn tune_to_swl(&mut self, hz: u64, station: &str) {
        if hz == 0 {
            return;
        }
        let snapped = snap_hz(hz as f64, 10);
        if snapped != self.active_frequency() {
            self.tune_to_hz(hz as f64, false);
        }
        self.set_mode_for(self.rx_sub, Mode::Am);
        self.show_notice(format!(
            "SWL {station} → {} · AM",
            scu_cat::format_hz(snapped)
        ));
    }

    fn tune_to_hz(&mut self, hz: f64, snap_khz: bool) {
        if hz <= 0.0 {
            return;
        }
        // A plain click keeps 10 Hz resolution (the scope bin resolution is
        // coarser than that); shift-click snaps to a whole kHz.
        let step = if snap_khz { 1_000 } else { 10 };
        let hz = snap_hz(hz, step);
        if hz == self.active_frequency() {
            return;
        }
        self.commit_frequency(hz);
    }
}

impl eframe::App for ScuApp {
    /// Runs every frame, even when the window is hidden or unfocused, so the
    /// session keeps polling and the UI keeps receiving engine messages.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.started {
            self.started = true;
            if self.settings.auto_connect {
                self.connect(ctx.clone());
            }
        }
        self.drain_engine();
        if let Some(at) = self.power_reconnect_at {
            if Instant::now() >= at && !self.connecting {
                self.power_reconnect_at = None;
                if self.engine_rx.is_some() {
                    self.disconnect();
                    self.connect(ctx.clone());
                }
            }
        }
        if let Some(at) = self.reconnect_at {
            if !self.connecting && self.engine_rx.is_none() && Instant::now() >= at {
                self.connect(ctx.clone());
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.poll_antenna(ctx);
        self.maybe_refresh_vfo();
        #[cfg(not(target_arch = "wasm32"))]
        self.cat_server
            .set_split_control(self.settings.cat_server_split_control);
        self.poll();
        #[cfg(not(target_arch = "wasm32"))]
        self.poll_wavelog(ctx);
        #[cfg(not(target_arch = "wasm32"))]
        self.poll_dx_cluster(ctx);
        #[cfg(not(target_arch = "wasm32"))]
        self.poll_swl(ctx);
        #[cfg(not(target_arch = "wasm32"))]
        self.reconcile_external_ptt();
        #[cfg(not(target_arch = "wasm32"))]
        self.tick_voice_tx(ctx);
        #[cfg(not(target_arch = "wasm32"))]
        self.update_vox(ctx);
        self.maybe_save_layout();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.apply_appearance(&ctx);
        #[cfg(not(target_arch = "wasm32"))]
        self.remember_window_state(&ctx);
        self.handle_shortcuts(&ctx);
        self.ui_top(ui);

        // The Operate pane sets this while rendering; reset before the tree.
        self.ptt_held = false;
        egui::CentralPanel::default().show(ui, |ui| {
            if self.layouts.draft.is_empty() {
                ui.vertical_centered(|ui| {
                    ui.add_space(40.0);
                    ui.label("All panels are closed.");
                    if ui.button("Reset to default layout").clicked() {
                        self.reset_layout();
                    }
                });
                return;
            }
            let mut tree = std::mem::replace(
                &mut self.layouts.draft,
                egui_tiles::Tree::empty(layout::TREE_ID),
            );
            {
                let theme = self.theme;
                let mut behavior = layout::FlexBehavior { app: self, theme };
                tree.ui(&mut behavior, ui);
            }
            self.layouts.draft = tree;
        });

        // Pop-out requests were queued while the tree was borrowed; apply them
        // now, then draw the floating windows.
        self.process_popouts();
        self.process_close_requests();
        self.render_popped(&ctx);

        #[cfg(not(target_arch = "wasm32"))]
        let keyed = self.manual_ptt(&ctx)
            || self.voice_tx_keyed()
            || (self.settings.vox_enabled && self.vox.keyed());
        #[cfg(target_arch = "wasm32")]
        let keyed = self.manual_ptt(&ctx);
        self.set_ptt(keyed);

        #[cfg(not(target_arch = "wasm32"))]
        if self.recording_hotkey {
            self.capture_hotkey(&ctx);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if !self.show_settings {
            self.recording_hotkey = false;
        }
        self.ui_settings(&ctx);
        self.ui_layout_prompt(&ctx);
        #[cfg(not(target_arch = "wasm32"))]
        self.ui_record_dialog(&ctx);
        #[cfg(not(target_arch = "wasm32"))]
        self.ui_remove_dialog(&ctx);
        self.ui_shortcuts_help(&ctx);
        ctx.request_repaint_after(Duration::from_millis(16));
    }

    /// Release the transmitter when the window is closed, so the radio does
    /// not stay keyed after the app exits.
    #[cfg(not(target_arch = "wasm32"))]
    fn on_exit(&mut self) {
        self.stop_tx();
        self.wavelog.stop();
        self.dx_cluster.stop();
        self.swl.stop();
        // Persist the latest DX Cluster / SWL popout size if it was still open.
        save_settings(&self.settings);
    }
}

impl ScuApp {
    fn connected(&self) -> bool {
        self.handle.is_some()
    }

    /// Track the main window's user-chosen size and maximized state so they can
    /// be restored on the next launch (flushed by `on_exit` / any settings save).
    #[cfg(not(target_arch = "wasm32"))]
    fn remember_window_state(&mut self, ctx: &egui::Context) {
        let viewport = ctx.input(|i| i.viewport().clone());
        if let Some(maximized) = viewport.maximized {
            self.settings.window_maximized = maximized;
        }
        // Ignore transient fullscreen/minimized sizes and the monitor-sized
        // inner rect of a maximized window; keep the last normal window size.
        let normal = viewport.fullscreen != Some(true)
            && viewport.maximized != Some(true)
            && viewport.minimized != Some(true);
        if let Some(rect) = viewport.inner_rect.filter(|_| normal) {
            let size = [rect.width(), rect.height()];
            if size[0].is_finite()
                && size[1].is_finite()
                && size[0] > 0.0
                && size[1] > 0.0
                && self.settings.window_size != Some(size)
            {
                self.settings.window_size = Some(size);
            }
        }
    }

    /// Push theme/scale/accessibility changes to egui when any of them change.
    fn apply_appearance(&mut self, ctx: &egui::Context) {
        let current = (
            self.settings.theme_kind,
            self.settings.ui_scale,
            self.settings.high_contrast,
            self.settings.large_targets,
        );
        if self.applied_appearance == Some(current) {
            return;
        }
        self.theme = theme::Theme::for_kind(self.settings.theme_kind);
        theme::apply(
            ctx,
            self.theme,
            self.settings.ui_scale,
            self.settings.high_contrast,
            self.settings.large_targets,
        );
        self.applied_appearance = Some(current);
    }

    pub(crate) fn mark_layout_dirty(&mut self) {
        self.layout_dirty = true;
    }

    /// When a named preset is active, keep its stored tree in step with edits.
    fn sync_active_preset(&mut self) {
        let id = self.layouts.active_id.clone();
        if let Some(preset) = self.layouts.presets.iter_mut().find(|p| p.id == id) {
            preset.tree = self.layouts.draft.clone();
        }
    }

    /// Persist the layout once the user stops rearranging it.
    fn maybe_save_layout(&mut self) {
        if !self.layout_dirty {
            return;
        }
        if self.last_layout_save.elapsed() < Duration::from_millis(500) {
            return;
        }
        self.persist_layout_now();
    }

    /// Persist the layout right away (used when presets are added, renamed or
    /// deleted, where waiting for the debounce risks losing the change).
    fn persist_layout_now(&mut self) {
        self.sync_active_preset();
        self.layouts.save();
        self.layout_dirty = false;
        self.last_layout_save = Instant::now();
    }

    fn reset_layout(&mut self) {
        let default = layout::default_tree();
        self.layouts.active_id = layout::DEFAULT_ID.to_string();
        if let Some(preset) = self
            .layouts
            .presets
            .iter_mut()
            .find(|p| p.id == layout::DEFAULT_ID)
        {
            preset.tree = default.clone();
        }
        self.layouts.draft = default;
        self.layouts.sync_popped_visibility();
        self.mark_layout_dirty();
    }

    fn switch_layout(&mut self, id: &str) {
        if id == self.layouts.active_id {
            // Already here: regenerating the tree would discard the user's
            // edits (the old code did exactly that for Default/Dashboard).
            return;
        }
        // Fold any edits into the layout we are leaving before loading another,
        // so a panel change is never lost by a layout switch.
        self.sync_active_preset();
        let Some(preset) = self.layouts.presets.iter().find(|p| p.id == id) else {
            return;
        };
        self.layouts.active_id = preset.id.clone();
        self.layouts.draft = preset.tree.clone();
        self.layouts.sync_popped_visibility();
        self.mark_layout_dirty();
    }

    fn save_current_as(&mut self, name: &str) {
        let mut n = self.layouts.presets.len() + 1;
        let mut id = format!("layout-{n}");
        while self.layouts.presets.iter().any(|p| p.id == id) {
            n += 1;
            id = format!("layout-{n}");
        }
        self.layouts.presets.push(layout::Preset {
            id: id.clone(),
            name: name.to_string(),
            tree: self.layouts.draft.clone(),
        });
        self.layouts.active_id = id;
        self.persist_layout_now();
    }

    fn rename_preset(&mut self, id: &str, name: &str) {
        if let Some(preset) = self.layouts.presets.iter_mut().find(|p| p.id == id) {
            preset.name = name.to_string();
        }
        self.persist_layout_now();
    }

    fn delete_preset(&mut self, id: &str) {
        self.layouts.presets.retain(|p| p.id != id);
        layout::delete_user_layout(id);
        if self.layouts.active_id == id {
            self.switch_layout(layout::DEFAULT_ID);
        }
        self.persist_layout_now();
    }

    /// Whether `pane` is currently floating in its own window.
    pub(crate) fn is_popped(&self, pane: Pane) -> bool {
        self.layouts.popped.contains(&pane)
    }

    /// Queue a pane to be popped out after the current tree render.
    pub(crate) fn request_popout(&mut self, pane: Pane) {
        if !self.popout_requests.contains(&pane) {
            self.popout_requests.push(pane);
        }
    }

    /// Queue a pane to be hidden in place after the current tree render.
    pub(crate) fn request_close_pane(&mut self, pane: Pane) {
        if !self.close_requests.contains(&pane) {
            self.close_requests.push(pane);
        }
    }

    /// Move a pane out of the dock tree and into its own window.
    fn process_popouts(&mut self) {
        if self.popout_requests.is_empty() {
            return;
        }
        for pane in std::mem::take(&mut self.popout_requests) {
            if !self.layouts.popped.contains(&pane) {
                self.layouts.popped.push(pane);
            }
        }
        // The pane stays in the tree as a hidden tile; docking will reveal it
        // again in the exact container it came from.
        self.layouts.sync_popped_visibility();
        self.mark_layout_dirty();
    }

    /// Hide panes whose tab was closed, keeping their tile in the tree.
    fn process_close_requests(&mut self) {
        for pane in std::mem::take(&mut self.close_requests) {
            self.set_pane_shown(pane, false);
        }
    }

    /// Show or hide one pane. Showing a hidden pane restores the slot it had
    /// before it was hidden; hiding keeps the tile so a later show returns to
    /// the same place.
    fn set_pane_shown(&mut self, pane: Pane, shown: bool) {
        self.layouts.popped.retain(|p| *p != pane);
        layout::set_pane_open(&mut self.layouts.draft, pane, shown);
        self.mark_layout_dirty();
    }

    /// Return a floating pane to the dock tree, restoring the slot it occupied
    /// before it was popped out.
    fn dock_pane(&mut self, pane: Pane) {
        self.set_pane_shown(pane, true);
    }

    /// Draw each floating pane in its own OS window (an embedded window on the
    /// web, where multi-viewport is unavailable).
    fn render_popped(&mut self, ctx: &egui::Context) {
        let popped = self.layouts.popped.clone();
        for pane in popped {
            let viewport_id = egui::ViewportId::from_hash_of(("scu-popout", pane));
            // The DX Cluster and SWL tables have many columns; give their
            // windows enough room on open that every column is visible without
            // scrolling, reusing the size each window was last closed at.
            let (initial_size, min_size) = match pane {
                Pane::DxCluster => {
                    let size = self
                        .settings
                        .dx_popout_size
                        .map(|[w, h]| [w.max(700.0), h.max(300.0)])
                        .unwrap_or([980.0, 560.0]);
                    (size, [700.0, 300.0])
                }
                Pane::Swl => {
                    let size = self
                        .settings
                        .swl_popout_size
                        .map(|[w, h]| [w.max(700.0), h.max(300.0)])
                        .unwrap_or([980.0, 560.0]);
                    (size, [700.0, 300.0])
                }
                _ => ([420.0, 360.0], [260.0, 180.0]),
            };
            let builder = egui::ViewportBuilder::default()
                .with_title(format!("SCU-LAN10 \u{2014} {}", pane.title()))
                .with_inner_size(initial_size)
                .with_min_inner_size(min_size);
            let theme = self.theme;
            let mut dock = false;
            let mut close_requested = false;
            let mut viewport_size: Option<[f32; 2]> = None;
            #[cfg(not(target_arch = "wasm32"))]
            let mut popout_scale = match pane {
                Pane::DxCluster => self.settings.dx_popout_scale,
                Pane::Swl => self.settings.swl_popout_scale,
                _ => 1.0,
            }
            .clamp(0.5, 2.5);
            let table_popout = matches!(pane, Pane::DxCluster | Pane::Swl);
            ctx.show_viewport_immediate(viewport_id, builder, |ui, _class| {
                if table_popout {
                    viewport_size = ui
                        .ctx()
                        .input(|i| i.viewport().inner_rect)
                        .map(|rect| [rect.width(), rect.height()]);
                }
                if ui.ctx().input(|i| i.viewport().close_requested()) {
                    close_requested = true;
                }
                egui::Panel::top(egui::Id::new(("scu-popout-bar", pane)))
                    .frame(theme::top_bar_frame())
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(pane.title())
                                    .strong()
                                    .color(theme::text()),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .button("Dock")
                                        .on_hover_text("Return this panel to the main window")
                                        .clicked()
                                    {
                                        dock = true;
                                    }
                                    #[cfg(not(target_arch = "wasm32"))]
                                    {
                                        if table_popout {
                                            egui::ComboBox::from_id_salt((
                                                "table-popout-scale",
                                                pane,
                                            ))
                                            .selected_text(format!(
                                                "{}%",
                                                (popout_scale * 100.0).round() as i32
                                            ))
                                            .width(64.0)
                                            .show_ui(
                                                ui,
                                                |ui| {
                                                    for option in DX_POPOUT_SCALES {
                                                        ui.selectable_value(
                                                            &mut popout_scale,
                                                            option,
                                                            format!(
                                                                "{}%",
                                                                (option * 100.0).round() as i32
                                                            ),
                                                        );
                                                    }
                                                },
                                            );
                                            ui.label(
                                                egui::RichText::new("Scale")
                                                    .small()
                                                    .color(theme::text_dim()),
                                            );
                                        }
                                    }
                                },
                            );
                        });
                    });
                egui::CentralPanel::default().show(ui, |ui| {
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        if pane == Pane::DxCluster {
                            apply_local_ui_scale(ui, popout_scale);
                            dx_table::ui(self, ui, popout_scale);
                            return;
                        }
                        if pane == Pane::Swl {
                            apply_local_ui_scale(ui, popout_scale);
                            swl_table::ui(self, ui, popout_scale);
                            return;
                        }
                    }
                    self.render_pane(pane, ui, theme);
                });
            });
            if table_popout {
                if let Some([width, height]) = viewport_size {
                    let rounded = [width.round(), height.round()];
                    if rounded[0] > 0.0 && rounded[1] > 0.0 {
                        if pane == Pane::DxCluster && self.settings.dx_popout_size != Some(rounded)
                        {
                            self.settings.dx_popout_size = Some(rounded);
                        } else if pane == Pane::Swl
                            && self.settings.swl_popout_size != Some(rounded)
                        {
                            self.settings.swl_popout_size = Some(rounded);
                        }
                    }
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let scale_changed = if pane == Pane::DxCluster {
                        let changed = (self.settings.dx_popout_scale - popout_scale).abs() > 1e-4;
                        if changed {
                            self.settings.dx_popout_scale = popout_scale;
                        }
                        changed
                    } else if pane == Pane::Swl {
                        let changed = (self.settings.swl_popout_scale - popout_scale).abs() > 1e-4;
                        if changed {
                            self.settings.swl_popout_scale = popout_scale;
                        }
                        changed
                    } else {
                        false
                    };
                    if scale_changed {
                        save_settings(&self.settings);
                    }
                }
            }
            if dock {
                self.dock_pane(pane);
                if table_popout {
                    save_settings(&self.settings);
                }
            } else if close_requested {
                if table_popout {
                    // Closing a floating table window should just close it, not
                    // re-dock it into the main window. Leave the pane hidden so
                    // the toolbar button / Panels menu can reopen it.
                    self.set_pane_shown(pane, false);
                    save_settings(&self.settings);
                } else {
                    self.dock_pane(pane);
                }
            }
        }
    }

    /// The Layouts toolbar menu.
    fn layouts_menu(&mut self, ui: &mut egui::Ui) {
        let active = self.layouts.active_id.clone();
        if ui
            .selectable_label(active == layout::DEFAULT_ID, "Default")
            .clicked()
        {
            self.switch_layout(layout::DEFAULT_ID);
            ui.close();
        }
        if ui
            .selectable_label(active == layout::DASHBOARD_ID, "Dashboard")
            .clicked()
        {
            self.switch_layout(layout::DASHBOARD_ID);
            ui.close();
        }
        let user_presets = self.layouts.user_presets().count();
        if user_presets > 0 {
            ui.separator();
        }

        let presets: Vec<layout::Preset> = self.layouts.user_presets().cloned().collect();
        for preset in presets {
            let mark = if active == preset.id { "\u{2022} " } else { "" };
            let label = format!("{mark}{}", preset.name);
            ui.menu_button(label, |ui| {
                if ui.button("Switch to").clicked() {
                    self.switch_layout(&preset.id);
                    ui.close();
                }
                if ui.button("Rename…").clicked() {
                    self.layout_prompt_input = preset.name.clone();
                    self.layout_prompt_focus = true;
                    self.layout_prompt = Some(LayoutPrompt::Rename(preset.id.clone()));
                    ui.close();
                }
                if ui.button("Delete").clicked() {
                    self.delete_preset(&preset.id);
                    ui.close();
                }
            });
        }

        ui.separator();
        if ui.button("Save current as…").clicked() {
            let suggested = format!("Layout {}", user_presets + 1);
            self.layout_prompt_input = suggested.clone();
            self.layout_prompt_focus = true;
            self.layout_prompt = Some(LayoutPrompt::SaveAs);
            ui.close();
        }
        if ui.button("Reset to default").clicked() {
            self.reset_layout();
            ui.close();
        }
    }

    /// The Panels toolbar menu: show/hide each available pane.
    fn panels_menu(&mut self, ui: &mut egui::Ui) {
        for pane in Pane::ALL {
            if !pane.available(true) {
                continue;
            }
            let popped = self.is_popped(pane);
            let open = popped || layout::pane_open(&self.layouts.draft, pane);
            let label = if popped {
                format!("{} (floating)", pane.title())
            } else {
                pane.title().to_string()
            };
            if ui.selectable_label(open, label).clicked() {
                if popped {
                    // Docking restores the slot the pane was popped from.
                    self.dock_pane(pane);
                } else {
                    // Disabling keeps the pane's tile so re-enabling restores
                    // its place; enabling a pane with no slot falls back to the
                    // active tab set.
                    self.set_pane_shown(pane, !open);
                }
            }
        }
    }

    /// The Theme toolbar menu.
    fn theme_menu(&mut self, ui: &mut egui::Ui) {
        for kind in theme::ThemeKind::ALL {
            if ui
                .selectable_label(self.settings.theme_kind == kind, kind.label())
                .clicked()
            {
                self.settings.theme_kind = kind;
                save_settings(&self.settings);
                ui.close();
            }
        }
    }

    /// The Scale toolbar menu.
    fn scale_menu(&mut self, ui: &mut egui::Ui) {
        for scale in theme::UiScale::ALL {
            if ui
                .selectable_label(self.settings.ui_scale == scale, scale.label())
                .clicked()
            {
                self.settings.ui_scale = scale;
                save_settings(&self.settings);
                ui.close();
            }
        }
    }

    /// Modal prompt for naming a layout (save-as or rename).
    fn ui_layout_prompt(&mut self, ctx: &egui::Context) {
        let Some(prompt) = self.layout_prompt.clone() else {
            return;
        };
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        let title = match &prompt {
            LayoutPrompt::SaveAs => "Save layout",
            LayoutPrompt::Rename(_) => "Rename layout",
        };
        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label("Name");
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.layout_prompt_input).desired_width(220.0),
                );
                // Focus the field once when the prompt opens, so the user can
                // start typing immediately.
                if self.layout_prompt_focus {
                    response.request_focus();
                }
                if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    confirm = true;
                }
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    cancel = true;
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        self.layout_prompt_focus = false;

        if confirm {
            let name = self.layout_prompt_input.trim().to_string();
            if !name.is_empty() {
                match prompt {
                    LayoutPrompt::SaveAs => self.save_current_as(&name),
                    LayoutPrompt::Rename(id) => self.rename_preset(&id, &name),
                }
            }
            self.layout_prompt = None;
        } else if cancel || !open {
            self.layout_prompt = None;
        }
    }

    // ---- Keyboard shortcuts -------------------------------------------------

    /// A fresh transient shortcut message, if one is still within its window.
    fn active_notice(&self) -> Option<String> {
        self.notice.as_ref().and_then(|(message, at)| {
            (at.elapsed() < Duration::from_secs(4)).then(|| message.clone())
        })
    }

    fn show_notice(&mut self, message: impl Into<String>) {
        self.notice = Some((message.into(), Instant::now()));
    }

    /// This frame's key presses that resolve to a shortcut.
    fn collect_shortcuts(ctx: &egui::Context) -> Vec<(shortcuts::Chord, shortcuts::Action)> {
        ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|event| {
                    let egui::Event::Key {
                        key,
                        physical_key,
                        pressed,
                        repeat,
                        modifiers,
                    } = event
                    else {
                        return None;
                    };
                    if !pressed {
                        return None;
                    }
                    let chord = shortcuts::Chord {
                        key: *key,
                        physical: *physical_key,
                        shift: modifiers.shift,
                        alt: modifiers.alt,
                        ctrl: modifiers.ctrl,
                        command: modifiers.command,
                        repeat: *repeat,
                    };
                    shortcuts::resolve(&chord).map(|action| (chord, action))
                })
                .collect()
        })
    }

    /// Dispatch keyboard shortcuts. Runs before the panels so that a frequency
    /// editor can take focus in the same frame.
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        // While capturing a global shortcut the keymap is suspended so the
        // pressed combination is not also dispatched as a command.
        #[cfg(not(target_arch = "wasm32"))]
        if self.recording_hotkey {
            return;
        }

        let escape = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let presses = Self::collect_shortcuts(ctx);

        // While the help overlay is open it owns the keyboard: Esc or the help
        // chord closes it, and everything else is swallowed.
        if self.show_shortcuts {
            if escape
                || presses
                    .iter()
                    .any(|(_, a)| *a == shortcuts::Action::ToggleHelp)
            {
                self.show_shortcuts = false;
            }
            return;
        }

        // The layout name prompt owns the keyboard until it closes.
        if self.layout_prompt.is_some() {
            return;
        }

        // Never steal keys while a text widget has focus (host, credentials,
        // the frequency editor, the CAT console, ...).
        if ctx.memory(|m| m.focused().is_some()) {
            return;
        }

        if escape && ctx.input(|i| i.viewport().fullscreen.unwrap_or(false)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }

        for (chord, action) in presses {
            if chord.repeat && !action.is_repeatable() {
                continue;
            }
            match action {
                shortcuts::Action::ToggleHelp => self.show_shortcuts = true,
                other => self.apply_shortcut(ctx, other),
            }
        }
    }

    /// Apply a resolved shortcut action.
    fn apply_shortcut(&mut self, ctx: &egui::Context, action: shortcuts::Action) {
        use shortcuts::Action;
        match action {
            Action::TuneUp => self.step_frequency(1),
            Action::TuneDown => self.step_frequency(-1),
            Action::TuneUp10 => self.step_frequency(10),
            Action::TuneDown10 => self.step_frequency(-10),
            Action::TuneUp100 => self.step_frequency(100),
            Action::TuneDown100 => self.step_frequency(-100),
            Action::FineTuneUp => self.nudge_active_hz(1),
            Action::FineTuneDown => self.nudge_active_hz(-1),
            Action::FineTuneUp50 => self.nudge_active_hz(50),
            Action::FineTuneDown50 => self.nudge_active_hz(-50),
            Action::SwitchVfo => self.select_rx_vfo(!self.rx_sub),
            Action::CopyAToB => self.copy_a_to_b(),
            Action::BandDown => self.cycle_band(false),
            Action::BandUp => self.cycle_band(true),
            Action::FocusFrequency => self.focus_frequency_entry(),
            Action::Mode(mode) => self.set_mode(mode),
            Action::IfWidthNarrower => self.cycle_if_width(-1),
            Action::IfWidthWider => self.cycle_if_width(1),
            Action::IfWidthDefault => self.restore_default_if_width(),
            Action::IfShiftUp => self.nudge_if_shift(20),
            Action::IfShiftDown => self.nudge_if_shift(-20),
            Action::IfShiftUpFast => self.nudge_if_shift(100),
            Action::IfShiftDownFast => self.nudge_if_shift(-100),
            Action::ScopeZoomIn | Action::ScopeNarrower => self.cycle_span(-1, false),
            Action::ScopeZoomOut | Action::ScopeWider => self.cycle_span(1, false),
            Action::ScopeZoomInExtreme => self.cycle_span(-1, true),
            Action::ScopeZoomOutExtreme => self.cycle_span(1, true),
            Action::ToggleVfoB => self.toggle_pane(Pane::VfoB),
            Action::ToggleFullscreen => self.toggle_fullscreen(ctx),
            Action::VolumeDown => self.nudge_volume(-0.05),
            Action::VolumeUp => self.nudge_volume(0.05),
            Action::ToggleMute => self.toggle_mute(),
            Action::ToggleAtu => self.toggle_atu(),
            Action::AtuTune => self.start_atu_tune(),
            Action::ToggleHelp => self.show_shortcuts = true,
            Action::Unavailable(message) => self.show_notice(message),
        }
    }

    /// Nudge a VFO by an absolute number of Hz (fine tune).
    fn nudge_active_hz(&mut self, delta_hz: i64) {
        let current = self.active_frequency();
        let next = (current as i64 + delta_hz).clamp(0, 999_999_990) as u64;
        if next != current {
            self.send_frequency(self.rx_sub, next);
        }
    }

    /// Move the active VFO to the previous (`up = false`) or next band.
    fn cycle_band(&mut self, up: bool) {
        let count = scu_cat::HF_BANDS.len();
        let next = match scu_cat::nearest_band_index(self.active_frequency()) {
            Some(index) if up => (index + 1) % count,
            Some(index) => (index + count - 1) % count,
            None if up => 0,
            None => count - 1,
        };
        let band = scu_cat::HF_BANDS[next];
        self.send_frequency(self.rx_sub, band.calling_hz);
        self.show_notice(format!("Band {}", band.name));
    }

    /// Put the active VFO's frequency editor into text-edit mode and focus it.
    fn focus_frequency_entry(&mut self) {
        let index = self.rx_sub as usize;
        let hz = if self.rx_sub {
            self.frequency_b
        } else {
            self.frequency
        };
        self.freq_input[index] = freq_input_text(hz);
        self.freq_editing[index] = true;
        self.focus_freq[index] = true;
    }

    /// Mode-aware `(code, Hz)` table for the active VFO, if it has one.
    fn current_if_width_options(&self) -> Option<Vec<(u8, u16)>> {
        let model = self.radio.unwrap_or(RadioModel::Ftdx10);
        scu_cat::if_width_options(model, self.active_mode()?)
    }

    /// Human label for an `SH` code on the active mode.
    fn if_width_label(&self, code: u8) -> String {
        if code == 0 {
            return "Default".to_string();
        }
        match self
            .current_if_width_options()
            .and_then(|options| options.into_iter().find(|(c, _)| *c == code))
            .map(|(_, hz)| hz)
        {
            Some(hz) if hz >= 1000 => format!("{:.1} kHz", hz as f64 / 1000.0),
            Some(hz) if hz > 0 => format!("{hz} Hz"),
            _ => format!("Code {code}"),
        }
    }

    fn set_if_width(&mut self, code: u8) {
        let sub = self.rx_sub as usize;
        self.if_width[sub] = code;
        self.if_width_default[sub] = code == 0;
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_if_width(code));
        }
        self.show_notice(format!("IF width {}", self.if_width_label(code)));
    }

    /// Step through the non-default IF widths for the current mode.
    fn cycle_if_width(&mut self, delta: i32) {
        let Some(codes) = self.current_if_width_options().map(|options| {
            options
                .into_iter()
                .map(|(code, _)| code)
                .filter(|code| *code != 0)
                .collect::<Vec<_>>()
        }) else {
            self.show_notice("IF width not available in this mode");
            return;
        };
        if codes.is_empty() {
            return;
        }
        let current = self.active_if_width();
        let next = match codes.iter().position(|code| *code == current) {
            Some(index) => (index as i32 + delta).clamp(0, codes.len() as i32 - 1) as usize,
            None if delta < 0 => 0,
            None => codes.len() - 1,
        };
        self.set_if_width(codes[next]);
    }

    fn restore_default_if_width(&mut self) {
        if self.current_if_width_options().is_none() {
            self.show_notice("IF width not available in this mode");
            return;
        }
        self.set_if_width(0);
    }

    /// Store and send an IF shift for the active VFO.
    fn set_if_shift_hz(&mut self, hz: i32) {
        self.if_shift_hz[self.rx_sub as usize] = hz;
        if let Some(handle) = &self.handle {
            handle.send_cat(&scu_cat::set_if_shift(hz));
        }
        self.show_notice(format!("IF shift {hz:+} Hz"));
    }

    fn nudge_if_shift(&mut self, delta_hz: i32) {
        let current = self.active_if_shift_hz();
        let next = scu_cat::clamp_if_shift_hz(current + delta_hz);
        if next != current {
            self.set_if_shift_hz(next);
        }
    }

    fn span_index(&self) -> Option<usize> {
        scu_cat::SCOPE_SPANS_HZ
            .iter()
            .position(|span| (self.span_hz - span).abs() < 0.5)
    }

    /// Step the scope span. `extreme` jumps to the narrowest / widest span.
    fn cycle_span(&mut self, delta: i32, extreme: bool) {
        let count = scu_cat::SCOPE_SPANS_HZ.len() as i32;
        let current = self.span_index().unwrap_or(7) as i32;
        let next = if extreme {
            if delta < 0 {
                0
            } else {
                count - 1
            }
        } else {
            (current + delta).clamp(0, count - 1)
        };
        self.set_span(next as usize);
        self.show_notice(format!("Span {}", span_label(self.span_hz)));
    }

    /// Show or hide one dock pane (also docks it if it is floating), keeping a
    /// hidden pane's slot so it can be shown again in the same place.
    fn toggle_pane(&mut self, pane: Pane) {
        if self.is_popped(pane) {
            self.dock_pane(pane);
            return;
        }
        let open = layout::pane_open(&self.layouts.draft, pane);
        self.set_pane_shown(pane, !open);
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        let full = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!full));
    }

    fn nudge_volume(&mut self, delta: f32) {
        let next = (self.settings.volume + delta).clamp(0.0, 1.5);
        if (next - self.settings.volume).abs() < f32::EPSILON {
            return;
        }
        self.settings.volume = next;
        if let Some(audio) = &self.audio {
            audio.set_volume(next);
        }
        save_settings(&self.settings);
        self.show_notice(format!("Volume {:.0}%", next * 100.0));
    }

    fn toggle_mute(&mut self) {
        self.log_audio_buffer("mute toggle");
        self.settings.muted = !self.settings.muted;
        self.sync_audio_enabled();
        self.flush_audio();
        save_settings(&self.settings);
        self.show_notice(if self.settings.muted {
            "Muted"
        } else {
            "Unmuted"
        });
    }

    /// The `?` / `h` keyboard-shortcuts overlay.
    fn ui_shortcuts_help(&mut self, ctx: &egui::Context) {
        if !self.show_shortcuts {
            return;
        }
        let response = egui::Modal::new(egui::Id::new("shortcuts-help")).show(ctx, |ui| {
            ui.set_max_width(560.0);
            ui.heading("Keyboard shortcuts");
            ui.label(
                egui::RichText::new(
                    "Shortcuts are ignored while typing in a text field. Esc closes this dialog.",
                )
                .small()
                .color(theme::text_faint()),
            );
            ui.separator();
            egui::ScrollArea::vertical()
                .max_height(460.0)
                .show(ui, |ui| {
                    let mut group = "";
                    for row in shortcuts::HELP_ROWS {
                        if row.group != group {
                            group = row.group;
                            theme::section(ui, group);
                        }
                        ui.horizontal(|ui| {
                            ui.add_sized(
                                [150.0, 18.0],
                                egui::Label::new(
                                    egui::RichText::new(row.keys)
                                        .monospace()
                                        .strong()
                                        .color(theme::accent()),
                                ),
                            );
                            ui.label(row.action);
                            if let Some(note) = row.note {
                                ui.label(
                                    egui::RichText::new(format!("({note})"))
                                        .small()
                                        .color(theme::text_dim()),
                                );
                            }
                        });
                    }
                });
        });
        if response.should_close() {
            self.show_shortcuts = false;
        }
    }
}

/// Background session engine.
///
/// Owns the [`ScuClient`], feeds audio frames directly to the [`AudioSink`]
/// (never blocked by UI repaints), and forwards everything else to the UI over
/// a channel. The same future runs on a Tokio thread natively and under
/// `spawn_local` in the browser.
fn start_engine(
    config: ConnectConfig,
    sinks: Arc<std::sync::Mutex<Vec<AudioSink>>>,
    tx: std::sync::mpsc::Sender<EngineMsg>,
    shutdown: Arc<AtomicBool>,
    ctx: egui::Context,
) -> Result<(), std::io::Error> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::thread::Builder::new()
            .name("scu-engine".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = tx.send(EngineMsg::Failed(error.to_string()));
                        return;
                    }
                };
                runtime.block_on(engine_future(config, sinks, tx, shutdown, ctx));
            })
            .map(|_| ())
    }

    #[cfg(target_arch = "wasm32")]
    {
        wasm_bindgen_futures::spawn_local(engine_future(config, sinks, tx, shutdown, ctx));
        Ok(())
    }
}

async fn engine_future(
    config: ConnectConfig,
    sinks: Arc<std::sync::Mutex<Vec<AudioSink>>>,
    tx: std::sync::mpsc::Sender<EngineMsg>,
    shutdown: Arc<AtomicBool>,
    ctx: egui::Context,
) {
    let mut client = match ScuClient::connect(config).await {
        Ok(client) => client,
        Err(error) => {
            let _ = tx.send(EngineMsg::Failed(error.to_string()));
            return;
        }
    };

    if tx.send(EngineMsg::Handle(client.handle())).is_err() {
        return;
    }

    loop {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        match scu_client::timeout(Duration::from_millis(250), client.recv()).await {
            Some(Some(Event::Audio(frame))) => {
                for sink in sinks.lock().unwrap().iter() {
                    sink.push((*frame).clone());
                }
            }
            Some(Some(event)) => {
                let disconnected = matches!(event, Event::Disconnected(_));
                if tx.send(EngineMsg::Event(event)).is_err() {
                    break;
                }
                // Wake the UI even when it is unfocused or occluded.
                ctx.request_repaint();
                if disconnected {
                    break;
                }
            }
            Some(None) => break,
            None => {}
        }
    }

    let _ = tx.send(EngineMsg::Stopped);
}

/// The VFO (0 = A/Main, 1 = B/Sub) a CAT response is about, from its P1 digit.
/// Falls back to `fallback` when the frame has no payload.
fn frame_vfo_sub(frame: &str, fallback: bool) -> bool {
    scu_cat::split(frame)
        .and_then(|parsed| parsed.payload.chars().next())
        .map(|digit| digit == '1')
        .unwrap_or(fallback)
}

/// Translate an `MD` P1 digit into the physical VFO it describes (0 = A, 1 = B).
///
/// On the FTDX10 `MD P1` is relative to the operating VFO: `0` addresses the
/// active VFO and `1` the inactive one (unlike `FA`/`FB`, which are fixed to
/// VFO-A/VFO-B). `active_sub` is the current `rx_sub`; XOR-ing the relative
/// digit with it recovers the physical VFO, and symmetrically maps a target VFO
/// back to the digit to send.
fn md_vfo_sub(p1_is_one: bool, active_sub: bool) -> bool {
    active_sub ^ p1_is_one
}

fn span_label(span: f64) -> String {
    if span >= 1_000_000.0 {
        format!("{:.1} MHz", span / 1_000_000.0)
    } else {
        format!("{:.0} kHz", span / 1_000.0)
    }
}

/// A labelled combo box for choosing an audio device (or the system default).
/// Returns the new selection when the user changes it.
#[cfg(not(target_arch = "wasm32"))]
fn device_combo(
    ui: &mut egui::Ui,
    id: &str,
    label: &str,
    devices: &[String],
    current: &Option<String>,
) -> Option<Option<String>> {
    let mut choice = None;
    let current_index = current
        .as_ref()
        .and_then(|name| devices.iter().position(|device| device == name))
        .map(|index| index + 1)
        .unwrap_or(0);
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(label)
                .small()
                .color(theme::text_faint()),
        );
        let text = current
            .clone()
            .unwrap_or_else(|| "System default".to_string());
        let response = egui::ComboBox::from_id_salt(id)
            .selected_text(text)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(current.is_none(), "System default")
                    .clicked()
                {
                    choice = Some(None);
                }
                for name in devices {
                    let selected = current.as_deref() == Some(name.as_str());
                    if ui.selectable_label(selected, name).clicked() {
                        choice = Some(Some(name.clone()));
                    }
                }
            })
            .response;
        if let Some(next) = widgets::scroll_index(ui, &response, current_index, devices.len() + 1) {
            choice = Some(if next == 0 {
                None
            } else {
                Some(devices[next - 1].clone())
            });
        }
    });
    choice
}

/// A compact toggle button that lights up with the accent colour when `on`.
fn toggle_chip(ui: &mut egui::Ui, on: bool, label: &str) -> bool {
    let fill = if on {
        theme::accent()
    } else {
        theme::button_bg()
    };
    let stroke = if on {
        theme::accent()
    } else {
        theme::outline()
    };
    let text_color = if on {
        theme::on_accent()
    } else {
        theme::text_dim()
    };
    ui.add(
        egui::Button::new(
            egui::RichText::new(label)
                .small()
                .strong()
                .color(text_color),
        )
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, stroke))
        .min_size(egui::Vec2::new(44.0, 24.0)),
    )
    .clicked()
}

/// The ATU toggle. Stays deliberately loud while enabled so it is not left on
/// by mistake across bands.
fn atu_chip(ui: &mut egui::Ui, on: bool) -> bool {
    let (label, fill, stroke, text_color) = if on {
        (
            "ATU ON",
            theme::tx_red(),
            theme::tx_red(),
            theme::on_accent(),
        )
    } else {
        (
            "ATU",
            theme::button_bg(),
            theme::outline(),
            theme::text_dim(),
        )
    };
    ui.add(
        egui::Button::new(
            egui::RichText::new(label)
                .small()
                .strong()
                .color(text_color),
        )
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, stroke))
        .min_size(egui::Vec2::new(52.0, 24.0)),
    )
    .on_hover_text(if on {
        "ATU enabled: the tuner stays inline and retunes on other bands. Click to bypass."
    } else {
        "Enable the radio's internal ATU"
    })
    .clicked()
}

/// Tuning steps offered by the frequency entry control.
const FREQ_STEPS: [(u64, &str); 8] = [
    (1, "1 Hz"),
    (10, "10 Hz"),
    (100, "100 Hz"),
    (1_000, "1 kHz"),
    (2_500, "2.5 kHz"),
    (5_000, "5 kHz"),
    (10_000, "10 kHz"),
    (100_000, "100 kHz"),
];

fn step_label(step: u64) -> &'static str {
    FREQ_STEPS
        .iter()
        .find(|(value, _)| *value == step)
        .map(|(_, label)| *label)
        .unwrap_or("custom")
}

/// Text to show in the frequency entry field (`""` while unknown).
fn freq_input_text(hz: u64) -> String {
    if hz == 0 {
        String::new()
    } else {
        scu_cat::format_hz(hz)
    }
}

/// Parse operator-style frequency text into Hz.
///
/// Separators (`.`, `,`, space, `_`) are ignored. Accepted forms:
/// * `14.265.160` → 14265160 (MHz.kHz.Hz)
/// * `14.265`     → 14265000 (MHz with a decimal fraction)
/// * `14.`        → 14000000 (whole MHz)
/// * `14265160`   → 14265160 (whole Hz, 7+ digits)
/// * `14265`      → 14265000 (kHz, up to 6 digits)
fn parse_frequency_text(text: &str) -> Option<u64> {
    let cleaned: String = text
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let digits: String = cleaned.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }

    let groups: Vec<&str> = cleaned.split('.').filter(|g| !g.is_empty()).collect();
    let hz = match groups.len() {
        0 | 1 => {
            let value: u64 = digits.parse().ok()?;
            if cleaned.contains('.') {
                value * 1_000_000
            } else if digits.len() <= 6 {
                value * 1_000
            } else {
                value
            }
        }
        // MHz.kHz — "14.265" means 14.265 MHz.
        2 => {
            let mhz: u64 = groups[0].parse().ok()?;
            let fraction = format!("{:0<6}", groups[1]);
            let sub: u64 = fraction.get(..6)?.parse().ok()?;
            mhz * 1_000_000 + sub
        }
        // Three (or more) dotted groups: the digits read as whole Hz.
        _ => digits.parse().ok()?,
    };
    (hz > 0 && hz <= 999_999_990).then_some(hz)
}

/// Select the entire contents of the text field with the given id.
fn select_all_text(ctx: &egui::Context, id: egui::Id, len: usize) {
    if let Some(mut state) = egui::widgets::text_edit::TextEditState::load(ctx, id) {
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(len),
            )));
        state.store(ctx, id);
    }
}

/// Number of tuning steps implied by this frame's mouse-wheel input, read from
/// the raw events so it works without smoothing/decay.
fn scroll_steps(ui: &egui::Ui) -> i64 {
    ui.input(|i| {
        i.events
            .iter()
            .filter_map(|event| match event {
                egui::Event::MouseWheel { unit, delta, .. } => Some(match unit {
                    egui::MouseWheelUnit::Line => delta.y,
                    egui::MouseWheelUnit::Point => delta.y / 50.0,
                    egui::MouseWheelUnit::Page => delta.y * 10.0,
                }),
                _ => None,
            })
            .sum::<f32>()
            .round() as i64
    })
}

/// Apply a local UI scale to a sub-tree (fonts and spacing), without touching
/// the global egui zoom factor used by the main window.
#[cfg(not(target_arch = "wasm32"))]
fn apply_local_ui_scale(ui: &mut egui::Ui, scale: f32) {
    if (scale - 1.0).abs() < f32::EPSILON {
        return;
    }
    let mut style = ui.style().as_ref().clone();
    for font in style.text_styles.values_mut() {
        font.size *= scale;
    }
    let spacing = &mut style.spacing;
    spacing.item_spacing *= scale;
    spacing.button_padding *= scale;
    spacing.interact_size *= scale;
    spacing.indent *= scale;
    spacing.slider_width *= scale;
    spacing.combo_width *= scale;
    spacing.text_edit_width *= scale;
    spacing.icon_width *= scale;
    spacing.icon_width_inner *= scale;
    spacing.icon_spacing *= scale;
    ui.set_style(style);
}

#[cfg(not(target_arch = "wasm32"))]
fn paint_dx_tooltip(painter: &egui::Painter, rect: egui::Rect, pointer: egui::Pos2, spot: &DxSpot) {
    let mode = if !spot.submode.is_empty() {
        spot.submode.as_str()
    } else {
        spot.mode.as_str()
    };
    let mut lines = Vec::new();
    let mut title = String::new();
    if let Some(code) = spot.country_code() {
        title.push_str(&code);
        title.push_str("  ");
    }
    title.push_str(&spot.spotted);
    if !mode.is_empty() {
        title.push_str(&format!("  {mode}"));
    }
    lines.push(title);

    let mut meta = vec![format_hz_label(spot.frequency_hz as f64)];
    if !spot.band.is_empty() {
        meta.push(spot.band.clone());
    }
    lines.push(meta.join("  ·  "));

    let mut info = Vec::new();
    if !spot.spotter.is_empty() {
        info.push(format!("de {}", spot.spotter));
    }
    if !spot.source.is_empty() {
        info.push(spot.source.clone());
    }
    if let Some(age) = format_dx_age(spot.when_unix) {
        info.push(age);
    }
    if !spot.entity.is_empty() {
        if spot.continent.is_empty() {
            info.push(spot.entity.clone());
        } else {
            info.push(format!("{} ({})", spot.entity, spot.continent));
        }
    }
    if !info.is_empty() {
        lines.push(info.join("  ·  "));
    }

    let mut refs = Vec::new();
    for (label, value) in [
        ("POTA", &spot.pota_ref),
        ("SOTA", &spot.sota_ref),
        ("IOTA", &spot.iota_ref),
        ("WWFF", &spot.wwff_ref),
    ] {
        if !value.is_empty() {
            refs.push(format!("{label} {value}"));
        }
    }
    if spot.is_contest {
        refs.push(if spot.contest_name.is_empty() {
            "Contest".to_string()
        } else {
            format!("Contest: {}", spot.contest_name)
        });
    }
    if !refs.is_empty() {
        lines.push(refs.join("  ·  "));
    }

    if !spot.message.is_empty() {
        lines.push(spot.message.chars().take(72).collect());
    }
    lines.push("Click marker to tune".to_string());

    let galley = painter.layout(
        lines.join("\n"),
        egui::FontId::proportional(11.0),
        theme::text(),
        300.0,
    );
    let pad = egui::vec2(6.0, 4.0);
    let size = galley.size() + pad * 2.0;
    let mut origin = pointer + egui::vec2(10.0, 12.0);
    if origin.x + size.x > rect.right() {
        origin.x = pointer.x - size.x - 10.0;
    }
    if origin.y + size.y > rect.bottom() {
        origin.y = pointer.y - size.y - 8.0;
    }
    origin.x = origin.x.max(rect.left() + 2.0);
    origin.y = origin.y.max(rect.top() + 2.0);
    let box_rect = egui::Rect::from_min_size(origin, size);
    let bg = theme::card_bg();
    let bg = egui::Color32::from_rgba_unmultiplied(bg.r(), bg.g(), bg.b(), 240);
    painter.rect(
        box_rect,
        4.0,
        bg,
        egui::Stroke::new(1.0, theme::outline()),
        egui::StrokeKind::Inside,
    );
    painter.galley(origin + pad, galley, theme::text());
}

#[cfg(not(target_arch = "wasm32"))]
fn format_dx_age(when_unix: Option<u64>) -> Option<String> {
    let when = when_unix?;
    let age = scu_wavelog::unix_now().saturating_sub(when);
    Some(if age < 60 {
        format!("{age}s ago")
    } else if age < 3600 {
        format!("{}m ago", age / 60)
    } else {
        format!("{}h{}m ago", age / 3600, (age % 3600) / 60)
    })
}

/// Round a frequency to the nearest multiple of `step` Hz.
fn snap_hz(hz: f64, step: u64) -> u64 {
    (hz / step as f64).round().max(0.0) as u64 * step
}

/// Full-frequency readout (`MHz.kHz.Hz`, e.g. `14.270.005`), so the scope shows
/// the exact Hz the radio will tune to rather than a rounded MHz value.
fn format_hz_label(hz: f64) -> String {
    scu_cat::format_hz(snap_hz(hz, 1))
}

/// Round `raw` down to the previous 1 / 2 / 5 x 10^n step, for minor ticks that
/// always sit inside the labelled spacing.
fn nice_step_floor(raw: f64) -> f64 {
    if raw <= 0.0 {
        return 1.0;
    }
    let base = 10f64.powf(raw.log10().floor());
    let frac = raw / base;
    let mult = if frac >= 5.0 {
        5.0
    } else if frac >= 2.0 {
        2.0
    } else {
        1.0
    };
    mult * base
}

/// Round `raw` up to the next 1 / 2 / 5 x 10^n step, for readable tick spacing.
fn nice_step(raw: f64) -> f64 {
    if raw <= 0.0 {
        return 1.0;
    }
    let base = 10f64.powf(raw.log10().floor());
    let frac = raw / base;
    let mult = if frac <= 1.0 {
        1.0
    } else if frac <= 2.0 {
        2.0
    } else if frac <= 5.0 {
        5.0
    } else {
        10.0
    };
    mult * base
}

fn config_default_freq() -> u64 {
    0
}

#[cfg(not(target_arch = "wasm32"))]
fn config_path() -> Option<PathBuf> {
    Some(crate::paths::config_dir()?.join("config.toml"))
}

#[cfg(not(target_arch = "wasm32"))]
fn load_config() -> Option<ConnectConfig> {
    let path = config_path()?;
    let text = std::fs::read_to_string(path).ok()?;
    toml::from_str(&text).ok()
}

#[cfg(not(target_arch = "wasm32"))]
fn save_config(config: &ConnectConfig) {
    let Some(path) = config_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = toml::to_string_pretty(config) {
        let _ = std::fs::write(path, text);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn settings_path() -> Option<PathBuf> {
    Some(crate::paths::config_dir()?.join("settings.toml"))
}

/// Initial main-window inner size and maximized flag from the saved settings.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn initial_window_state() -> ([f32; 2], bool) {
    const DEFAULT_SIZE: [f32; 2] = [1280.0, 820.0];
    const MIN_SIZE: [f32; 2] = [900.0, 600.0];
    let settings = load_settings().unwrap_or_default();
    let size = settings
        .window_size
        .filter(|size| {
            size.iter().all(|v| v.is_finite()) && size[0] >= MIN_SIZE[0] && size[1] >= MIN_SIZE[1]
        })
        .unwrap_or(DEFAULT_SIZE);
    (size, settings.window_maximized)
}

#[cfg(not(target_arch = "wasm32"))]
fn load_settings() -> Option<AppSettings> {
    let path = settings_path()?;
    let text = std::fs::read_to_string(path).ok()?;
    toml::from_str(&text).ok()
}

#[cfg(not(target_arch = "wasm32"))]
fn save_settings(settings: &AppSettings) {
    let Some(path) = settings_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = toml::to_string_pretty(settings) {
        let _ = std::fs::write(path, text);
    }
}

#[cfg(target_arch = "wasm32")]
const CONFIG_KEY: &str = "scu-client-config";

#[cfg(target_arch = "wasm32")]
fn load_config() -> Option<ConnectConfig> {
    let window = web_sys::window()?;
    let storage = window.local_storage().ok()??;
    let text = storage.get_item(CONFIG_KEY).ok()??;
    toml::from_str(&text).ok()
}

#[cfg(target_arch = "wasm32")]
fn save_config(config: &ConnectConfig) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Ok(Some(storage)) = window.local_storage() else {
        return;
    };
    if let Ok(text) = toml::to_string_pretty(config) {
        let _ = storage.set_item(CONFIG_KEY, &text);
    }
}

#[cfg(target_arch = "wasm32")]
const SETTINGS_KEY: &str = "scu-client-settings";

#[cfg(target_arch = "wasm32")]
fn load_settings() -> Option<AppSettings> {
    let window = web_sys::window()?;
    let storage = window.local_storage().ok()??;
    let text = storage.get_item(SETTINGS_KEY).ok()??;
    toml::from_str(&text).ok()
}

#[cfg(target_arch = "wasm32")]
fn save_settings(settings: &AppSettings) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Ok(Some(storage)) = window.local_storage() else {
        return;
    };
    if let Ok(text) = toml::to_string_pretty(settings) {
        let _ = storage.set_item(SETTINGS_KEY, &text);
    }
}

#[cfg(test)]
mod tests {
    use super::parse_frequency_text as parse;
    use super::{
        format_hz_label, frame_vfo_sub, md_vfo_sub, scope_axis_span_hz, snap_hz, PowerSessionState,
    };

    #[test]
    fn powering_on_after_an_off_session_reconnects_once() {
        let mut state = PowerSessionState::default();
        // Connected while the radio was off.
        state.on_connected();
        assert!(!state.on_power_reported(false));
        assert!(!state.on_power_reported(false));
        // The radio comes up: reconnect exactly once.
        assert!(state.on_power_reported(true));
        assert!(!state.on_power_reported(true));
    }

    #[test]
    fn power_on_requested_from_the_app_reconnects_when_radio_answers() {
        let mut state = PowerSessionState::default();
        state.on_power_on_requested();
        assert!(state.on_power_reported(true));
        assert!(!state.on_power_reported(true));
    }

    #[test]
    fn normal_on_session_does_not_reconnect() {
        let mut state = PowerSessionState::default();
        state.on_connected();
        assert!(!state.on_power_reported(true));
    }

    #[test]
    fn scope_axis_uses_measured_uniform_span() {
        assert_eq!(scope_axis_span_hz(100_000.0), 107_500.0);
    }

    #[test]
    fn cat_frames_route_to_their_vfo() {
        // The helper backs `MD`, whose P1 digit is relative (0 = the operating
        // VFO). The P1-fixed commands (`SH`/`IS`/`PA`/`RA`/`NL`/`RL`) bypass
        // it and always follow the operating VFO.
        assert!(!frame_vfo_sub("MD01;", true));
        assert!(frame_vfo_sub("MD12;", false));
        // No payload falls back to the caller's active VFO.
        assert!(frame_vfo_sub("MD;", true));
    }

    #[test]
    fn md_p1_is_relative_to_the_operating_vfo() {
        // FTDX10: `MD0` addresses the active VFO, `MD1` the inactive one. So
        // with VFO-B active, `MD0` is VFO-B and `MD1` is VFO-A...
        assert!(md_vfo_sub(false, true)); // MD0, B active -> VFO-B
        assert!(!md_vfo_sub(true, true)); // MD1, B active -> VFO-A
                                          // ...and with VFO-A active the mapping flips.
        assert!(!md_vfo_sub(false, false)); // MD0, A active -> VFO-A
        assert!(md_vfo_sub(true, false)); // MD1, A active -> VFO-B

        // The transform is its own inverse: mapping a target VFO to a digit
        // round-trips back to that VFO.
        for active in [false, true] {
            for target in [false, true] {
                let p1 = md_vfo_sub(target, active);
                assert_eq!(md_vfo_sub(p1, active), target);
            }
        }
    }

    #[test]
    fn snap_hz_rounds_to_step() {
        assert_eq!(snap_hz(14_270_005.4, 1_000), 14_270_000);
        assert_eq!(snap_hz(14_270_540.0, 1_000), 14_271_000);
        assert_eq!(snap_hz(14_270_004.9, 10), 14_270_000);
        assert_eq!(snap_hz(-5.0, 10), 0);
    }

    #[test]
    fn hz_label_shows_full_frequency() {
        assert_eq!(format_hz_label(14_270_004.6), "14.270.005");
        assert_eq!(format_hz_label(7_074_000.0), "7.074.000");
        assert_eq!(format_hz_label(531_000.0), "0.531.000");
    }

    #[test]
    fn dotted_triplet_reads_as_hz() {
        assert_eq!(parse("14.265.160"), Some(14_265_160));
        assert_eq!(parse("145.500.000"), Some(145_500_000));
        assert_eq!(parse("1.900.000"), Some(1_900_000));
    }

    #[test]
    fn mhz_shorthand() {
        assert_eq!(parse("14.265"), Some(14_265_000));
        assert_eq!(parse("7.074"), Some(7_074_000));
        assert_eq!(parse("50.125"), Some(50_125_000));
        assert_eq!(parse("14."), Some(14_000_000));
    }

    #[test]
    fn integers_infer_a_unit() {
        // 7+ digits are whole Hz.
        assert_eq!(parse("14265160"), Some(14_265_160));
        assert_eq!(parse("7100000"), Some(7_100_000));
        // Up to 6 digits are treated as kHz.
        assert_eq!(parse("14265"), Some(14_265_000));
        assert_eq!(parse("7007"), Some(7_007_000));
    }

    #[test]
    fn separators_are_ignored() {
        assert_eq!(parse("14 265 160"), Some(14_265_160));
        assert_eq!(parse("14,265"), Some(14_265_000));
        assert_eq!(parse(" 14.265 "), Some(14_265_000));
    }

    #[test]
    fn rejects_unusable_input() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("   "), None);
        assert_eq!(parse("abc"), None);
        assert_eq!(parse("0"), None);
        assert_eq!(parse("0.000.000"), None);
    }
}
