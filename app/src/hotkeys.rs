//! System-wide global hotkey for PTT / MOX.
//!
//! Two backends, chosen at startup:
//! * **X11** — the `global-hotkey` crate (`XGrabKey`), driven by a listener
//!   thread on the platform event channel.
//! * **Wayland** — the XDG `GlobalShortcuts` desktop portal. The compositor
//!   owns the binding and reports press/release through the `Activated` and
//!   `Deactivated` signals; the app only suggests a `preferred_trigger`.
//!
//! The shortcut is held to transmit: pressing keys the radio and releasing
//! unkeys it. A background thread consumes the platform event source, updates
//! an atomic pressed flag and wakes the UI so the change is applied even while
//! another application is focused.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui;
use global_hotkey::{
    hotkey::{Code, HotKey, Modifiers},
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
};

use ashpd::desktop::global_shortcuts::{BindShortcutsOptions, GlobalShortcuts, NewShortcut};
use ashpd::desktop::{CreateSessionOptions, Session};
use ashpd::AppID;
use futures_util::StreamExt;

/// Stable portal application id (matches the macOS bundle identifier). KDE uses
/// this to persist the binding under a named component instead of a transient
/// D-Bus unique name.
const APP_ID: &str = "com.fabiojvalente.scu-app";
/// Stable shortcut id within the portal session, used to match signals.
const SHORTCUT_ID: &str = "ptt";

/// Owns the platform hotkey registration and tracks its pressed state.
pub struct HotkeyManager {
    /// Whether the active hotkey is currently held down.
    pressed: Arc<AtomicBool>,
    backend: Backend,
}

enum Backend {
    X11(X11Backend),
    Wayland(WaylandBackend),
}

struct X11Backend {
    manager: Option<GlobalHotKeyManager>,
    hotkey: Option<HotKey>,
    /// Id of the active hotkey, shared with the listener thread.
    id: Arc<Mutex<Option<u32>>>,
    error: Option<String>,
}

struct WaylandBackend {
    /// Last portal error, shared with the worker thread.
    error: Arc<Mutex<Option<String>>>,
    /// Human-readable trigger reported by the compositor (e.g. "Ctrl+Alt+P").
    trigger: Arc<Mutex<Option<String>>>,
    /// Commands sent to the long-lived portal worker.
    tx: tokio::sync::mpsc::UnboundedSender<WaylandCmd>,
}

enum WaylandCmd {
    Bind { spec: String },
    Clear,
}

impl HotkeyManager {
    /// Create the manager and start the backend. Must be called on the main
    /// thread (the X11 event loop runs there for `global-hotkey`).
    pub fn new(ctx: egui::Context) -> Self {
        let pressed = Arc::new(AtomicBool::new(false));
        let backend = if is_wayland() {
            Backend::Wayland(WaylandBackend::new(Arc::clone(&pressed), ctx))
        } else {
            Backend::X11(X11Backend::new(Arc::clone(&pressed), ctx))
        };
        Self { pressed, backend }
    }

    /// Replace the registered hotkey. `spec` is the canonical string produced by
    /// [`HotKey::to_string`], or `None` to clear it.
    pub fn apply(&mut self, spec: Option<&str>) {
        self.pressed.store(false, Ordering::Relaxed);
        match &mut self.backend {
            Backend::X11(x11) => x11.apply(spec),
            Backend::Wayland(wayland) => wayland.apply(spec),
        }
    }

    /// Whether the PTT hotkey is currently held down.
    pub fn is_pressed(&self) -> bool {
        self.pressed.load(Ordering::Relaxed)
    }

    /// Last registration error, if any.
    pub fn error(&self) -> Option<String> {
        match &self.backend {
            Backend::X11(x11) => x11.error.clone(),
            Backend::Wayland(wayland) => wayland.error.lock().unwrap().clone(),
        }
    }

    /// The active backend: `"x11"` or `"wayland"`.
    pub fn backend(&self) -> &'static str {
        match &self.backend {
            Backend::X11(_) => "x11",
            Backend::Wayland(_) => "wayland",
        }
    }

    /// The trigger the compositor actually bound (Wayland only). `None` on X11
    /// or until the portal has answered.
    pub fn trigger_description(&self) -> Option<String> {
        match &self.backend {
            Backend::Wayland(wayland) => wayland.trigger.lock().unwrap().clone(),
            Backend::X11(_) => None,
        }
    }
}

impl X11Backend {
    fn new(pressed: Arc<AtomicBool>, ctx: egui::Context) -> Self {
        let id = Arc::new(Mutex::new(None));

        let listener_pressed = Arc::clone(&pressed);
        let listener_id = Arc::clone(&id);
        std::thread::spawn(move || {
            while let Ok(event) = GlobalHotKeyEvent::receiver().recv() {
                if *listener_id.lock().unwrap() == Some(event.id) {
                    listener_pressed.store(event.state == HotKeyState::Pressed, Ordering::Relaxed);
                    ctx.request_repaint();
                }
            }
        });

        match GlobalHotKeyManager::new() {
            Ok(manager) => Self {
                manager: Some(manager),
                hotkey: None,
                id,
                error: None,
            },
            Err(err) => Self {
                manager: None,
                hotkey: None,
                id,
                error: Some(err.to_string()),
            },
        }
    }

    fn apply(&mut self, spec: Option<&str>) {
        *self.id.lock().unwrap() = None;
        if let (Some(manager), Some(old)) = (&self.manager, self.hotkey.take()) {
            let _ = manager.unregister(old);
        }
        self.error = None;

        let Some(spec) = spec else {
            return;
        };
        let hotkey: HotKey = match spec.parse() {
            Ok(hotkey) => hotkey,
            Err(err) => {
                self.error = Some(err.to_string());
                return;
            }
        };
        let Some(manager) = &self.manager else {
            return;
        };
        match manager.register(hotkey) {
            Ok(()) => {
                *self.id.lock().unwrap() = Some(hotkey.id());
                self.hotkey = Some(hotkey);
            }
            Err(err) => self.error = Some(err.to_string()),
        }
    }
}

impl WaylandBackend {
    fn new(pressed: Arc<AtomicBool>, ctx: egui::Context) -> Self {
        let error = Arc::new(Mutex::new(None));
        let trigger = Arc::new(Mutex::new(None));
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();

        let worker_error = Arc::clone(&error);
        let worker_trigger = Arc::clone(&trigger);
        let worker_pressed = Arc::clone(&pressed);
        let spawn = std::thread::Builder::new()
            .name("scu-hotkeys-portal".into())
            .spawn(move || wayland_worker(rx, worker_pressed, worker_error, worker_trigger, ctx));
        if let Err(err) = spawn {
            *error.lock().unwrap() = Some(format!("failed to start portal worker: {err}"));
        }

        Self { error, trigger, tx }
    }

    fn apply(&mut self, spec: Option<&str>) {
        let cmd = match spec {
            Some(spec) => WaylandCmd::Bind {
                spec: spec.to_string(),
            },
            None => WaylandCmd::Clear,
        };
        let _ = self.tx.send(cmd);
    }
}

/// Long-lived portal worker: owns the D-Bus connection and event loop, applies
/// (re)bindings from the UI thread, and mirrors the compositor's press/release
/// signals into the shared pressed flag.
fn wayland_worker(
    mut rx: tokio::sync::mpsc::UnboundedReceiver<WaylandCmd>,
    pressed: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
    trigger: Arc<Mutex<Option<String>>>,
    ctx: egui::Context,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            *error.lock().unwrap() = Some(format!("portal runtime: {err}"));
            return;
        }
    };

    runtime.block_on(async move {
        // Register a stable host app id before any other portal call so the
        // portal attributes the shortcut to us. The portal frontend requires an
        // installed `<app-id>.desktop` to resolve the app id (`make desktop`).
        let mut registration_error = None;
        if let Ok(app_id) = AppID::try_from(APP_ID) {
            if let Err(err) = ashpd::register_host_app(app_id).await {
                registration_error = Some(err.to_string());
            }
        }

        let portal = match GlobalShortcuts::new().await {
            Ok(portal) => portal,
            Err(err) => {
                *error.lock().unwrap() =
                    Some(format!("GlobalShortcuts portal unavailable: {err}"));
                return;
            }
        };

        let mut activated = match portal.receive_activated().await {
            Ok(stream) => stream,
            Err(err) => {
                *error.lock().unwrap() = Some(format!("cannot listen for shortcuts: {err}"));
                return;
            }
        };
        let mut deactivated = match portal.receive_deactivated().await {
            Ok(stream) => stream,
            Err(err) => {
                *error.lock().unwrap() = Some(format!("cannot listen for shortcuts: {err}"));
                return;
            }
        };

        let mut session: Option<Session<GlobalShortcuts>> = None;

        loop {
            tokio::select! {
                cmd = rx.recv() => {
                    match cmd {
                        None => break,
                        Some(WaylandCmd::Clear) => {
                            pressed.store(false, Ordering::Relaxed);
                            *error.lock().unwrap() = None;
                            *trigger.lock().unwrap() = None;
                            if let Some(session) = session.take() {
                                let _ = session.close().await;
                            }
                        }
                        Some(WaylandCmd::Bind { spec }) => {
                            // A session can only bind once; start a fresh one.
                            if let Some(session) = session.take() {
                                let _ = session.close().await;
                            }
                            pressed.store(false, Ordering::Relaxed);
                            *error.lock().unwrap() = None;
                            *trigger.lock().unwrap() = None;
                            match bind_shortcut(&portal, &spec, registration_error.as_deref()).await {
                                Ok((new_session, description)) => {
                                    session = Some(new_session);
                                    *trigger.lock().unwrap() = description;
                                }
                                Err(err) => *error.lock().unwrap() = Some(err),
                            }
                            ctx.request_repaint();
                        }
                    }
                }
                Some(activation) = activated.next() => {
                    if activation.shortcut_id() == SHORTCUT_ID {
                        pressed.store(true, Ordering::Relaxed);
                        ctx.request_repaint();
                    }
                }
                Some(activation) = deactivated.next() => {
                    if activation.shortcut_id() == SHORTCUT_ID {
                        pressed.store(false, Ordering::Relaxed);
                        ctx.request_repaint();
                    }
                }
                else => break,
            }
        }
    });
}

/// Create a session and bind the shortcut, returning the session to keep alive
/// and the compositor-reported trigger description, if any.
async fn bind_shortcut(
    portal: &GlobalShortcuts,
    spec: &str,
    registration_error: Option<&str>,
) -> Result<(Session<GlobalShortcuts>, Option<String>), String> {
    let hotkey: HotKey = spec
        .parse::<HotKey>()
        .map_err(|err| err.to_string())?;
    let trigger = to_xdg_trigger(hotkey);

    let session = portal
        .create_session(CreateSessionOptions::default())
        .await
        .map_err(|err| {
            let mut message = format!("cannot create shortcut session: {err}");
            if let Some(reg) = registration_error {
                message.push_str(&format!(
                    " (app id '{APP_ID}' was rejected: {reg}; install a matching \
                     {APP_ID}.desktop entry, or run `make desktop`)"
                ));
            }
            message
        })?;
    let shortcut =
        NewShortcut::new(SHORTCUT_ID, "Push-to-talk (transmit)").preferred_trigger(trigger.as_str());
    let request = portal
        .bind_shortcuts(&session, &[shortcut], None, BindShortcutsOptions::default())
        .await
        .map_err(|err| format!("cannot bind shortcut: {err}"))?;
    let response = request
        .response()
        .map_err(|err| format!("shortcut binding rejected: {err}"))?;
    let description = response
        .shortcuts()
        .first()
        .map(|shortcut| shortcut.trigger_description().to_string());
    Ok((session, description))
}

/// Convert a [`HotKey`] into an XDG Shortcuts Specification trigger string
/// (`Alt+P` -> `ALT+p`, `F13` -> `F13`, ...).
fn to_xdg_trigger(hotkey: HotKey) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if hotkey.mods.contains(Modifiers::CONTROL) {
        parts.push("CTRL");
    }
    if hotkey.mods.contains(Modifiers::ALT) {
        parts.push("ALT");
    }
    if hotkey.mods.contains(Modifiers::SHIFT) {
        parts.push("SHIFT");
    }
    // keyboard-types 0.7 (used by global-hotkey 0.8) keeps `SUPER` and `META`
    // as distinct bits; either spells the compositor's Logo key.
    if hotkey.mods.intersects(Modifiers::SUPER | Modifiers::META) {
        parts.push("LOGO");
    }
    let key = xdg_key_name(hotkey.key);
    parts.push(key.as_str());
    parts.join("+")
}

/// Map a keyboard-types [`Code`] to its xkbcommon keysym name (the XDG
/// Shortcuts Specification's key identifier, `XKB_KEY_*` without the prefix).
fn xdg_key_name(code: Code) -> String {
    match code {
        Code::Space => "space".into(),
        Code::Enter => "Return".into(),
        Code::Tab => "Tab".into(),
        Code::Escape => "Escape".into(),
        Code::Backspace => "BackSpace".into(),
        Code::Delete => "Delete".into(),
        Code::Insert => "Insert".into(),
        Code::Home => "Home".into(),
        Code::End => "End".into(),
        Code::PageUp => "Page_Up".into(),
        Code::PageDown => "Page_Down".into(),
        Code::ArrowUp => "Up".into(),
        Code::ArrowDown => "Down".into(),
        Code::ArrowLeft => "Left".into(),
        Code::ArrowRight => "Right".into(),
        Code::Minus => "minus".into(),
        Code::Equal => "equal".into(),
        Code::Comma => "comma".into(),
        Code::Period => "period".into(),
        Code::Slash => "slash".into(),
        Code::Semicolon => "semicolon".into(),
        Code::Quote => "apostrophe".into(),
        Code::Backslash => "backslash".into(),
        Code::Backquote => "grave".into(),
        Code::BracketLeft => "bracketleft".into(),
        Code::BracketRight => "bracketright".into(),
        Code::IntlBackslash => "backslash".into(),
        other => {
            let name = format!("{other:?}");
            if let Some(rest) = name.strip_prefix("Key") {
                rest.to_lowercase()
            } else if let Some(rest) = name.strip_prefix("Digit") {
                rest.to_string()
            } else {
                name
            }
        }
    }
}

/// True when the session is running under a Wayland compositor.
fn is_wayland() -> bool {
    let session_type = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    if session_type.eq_ignore_ascii_case("wayland") {
        return true;
    }
    if session_type.eq_ignore_ascii_case("x11") {
        return false;
    }
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// Build a canonical hotkey string from an egui key press, or `None` if the key
/// is unusable (an unknown code, or a printable key with no modifier, which
/// would otherwise be stolen from every application).
pub fn capture(key: egui::Key, modifiers: &egui::Modifiers) -> Option<String> {
    let mut mods = Modifiers::empty();
    if modifiers.shift {
        mods |= Modifiers::SHIFT;
    }
    if modifiers.alt {
        mods |= Modifiers::ALT;
    }
    if modifiers.ctrl {
        mods |= Modifiers::CONTROL;
    }
    if modifiers.command {
        mods |= Modifiers::SUPER;
    }

    let code = code_for(key)?;
    if mods.is_empty() && !is_function_key(code) {
        return None;
    }
    Some(HotKey::new(Some(mods), code).to_string())
}

/// Human-readable form of a canonical hotkey spec (`"alt+KeyP"` -> `"Alt+P"`).
pub fn display(spec: &str) -> String {
    let mut parts = Vec::new();
    for token in spec.split('+') {
        let pretty = match token {
            "shift" => "Shift".to_string(),
            "control" => "Ctrl".to_string(),
            "alt" => "Alt".to_string(),
            "super" | "meta" => "Cmd".to_string(),
            _ => token
                .strip_prefix("Key")
                .or_else(|| token.strip_prefix("Digit"))
                .unwrap_or(token)
                .to_string(),
        };
        parts.push(pretty);
    }
    parts.join(" + ")
}

fn is_function_key(code: Code) -> bool {
    matches!(
        code,
        Code::F1
            | Code::F2
            | Code::F3
            | Code::F4
            | Code::F5
            | Code::F6
            | Code::F7
            | Code::F8
            | Code::F9
            | Code::F10
            | Code::F11
            | Code::F12
            | Code::F13
            | Code::F14
            | Code::F15
            | Code::F16
            | Code::F17
            | Code::F18
            | Code::F19
            | Code::F20
            | Code::F21
            | Code::F22
            | Code::F23
            | Code::F24
    )
}

/// Map an egui key to a keyboard-types [`Code`]. Keys that are reported only as
/// a shifted glyph (or that have no physical equivalent) are ignored.
fn code_for(key: egui::Key) -> Option<Code> {
    use egui::Key;
    Some(match key {
        Key::A => Code::KeyA,
        Key::B => Code::KeyB,
        Key::C => Code::KeyC,
        Key::D => Code::KeyD,
        Key::E => Code::KeyE,
        Key::F => Code::KeyF,
        Key::G => Code::KeyG,
        Key::H => Code::KeyH,
        Key::I => Code::KeyI,
        Key::J => Code::KeyJ,
        Key::K => Code::KeyK,
        Key::L => Code::KeyL,
        Key::M => Code::KeyM,
        Key::N => Code::KeyN,
        Key::O => Code::KeyO,
        Key::P => Code::KeyP,
        Key::Q => Code::KeyQ,
        Key::R => Code::KeyR,
        Key::S => Code::KeyS,
        Key::T => Code::KeyT,
        Key::U => Code::KeyU,
        Key::V => Code::KeyV,
        Key::W => Code::KeyW,
        Key::X => Code::KeyX,
        Key::Y => Code::KeyY,
        Key::Z => Code::KeyZ,
        Key::Num0 => Code::Digit0,
        Key::Num1 => Code::Digit1,
        Key::Num2 => Code::Digit2,
        Key::Num3 => Code::Digit3,
        Key::Num4 => Code::Digit4,
        Key::Num5 => Code::Digit5,
        Key::Num6 => Code::Digit6,
        Key::Num7 => Code::Digit7,
        Key::Num8 => Code::Digit8,
        Key::Num9 => Code::Digit9,
        Key::F1 => Code::F1,
        Key::F2 => Code::F2,
        Key::F3 => Code::F3,
        Key::F4 => Code::F4,
        Key::F5 => Code::F5,
        Key::F6 => Code::F6,
        Key::F7 => Code::F7,
        Key::F8 => Code::F8,
        Key::F9 => Code::F9,
        Key::F10 => Code::F10,
        Key::F11 => Code::F11,
        Key::F12 => Code::F12,
        Key::F13 => Code::F13,
        Key::F14 => Code::F14,
        Key::F15 => Code::F15,
        Key::F16 => Code::F16,
        Key::F17 => Code::F17,
        Key::F18 => Code::F18,
        Key::F19 => Code::F19,
        Key::F20 => Code::F20,
        Key::F21 => Code::F21,
        Key::F22 => Code::F22,
        Key::F23 => Code::F23,
        Key::F24 => Code::F24,
        Key::Space => Code::Space,
        Key::Enter => Code::Enter,
        Key::Tab => Code::Tab,
        Key::Escape => Code::Escape,
        Key::Backspace => Code::Backspace,
        Key::Delete => Code::Delete,
        Key::Insert => Code::Insert,
        Key::Home => Code::Home,
        Key::End => Code::End,
        Key::PageUp => Code::PageUp,
        Key::PageDown => Code::PageDown,
        Key::ArrowUp => Code::ArrowUp,
        Key::ArrowDown => Code::ArrowDown,
        Key::ArrowLeft => Code::ArrowLeft,
        Key::ArrowRight => Code::ArrowRight,
        Key::Minus => Code::Minus,
        Key::Equals => Code::Equal,
        Key::Comma => Code::Comma,
        Key::Period => Code::Period,
        Key::Slash => Code::Slash,
        Key::Semicolon => Code::Semicolon,
        Key::Quote => Code::Quote,
        Key::Backslash => Code::Backslash,
        Key::Backtick => Code::Backquote,
        Key::OpenBracket => Code::BracketLeft,
        Key::CloseBracket => Code::BracketRight,
        Key::IntlBackslash => Code::IntlBackslash,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifier_chord_produces_a_spec() {
        let mods = egui::Modifiers {
            alt: true,
            ..Default::default()
        };
        assert_eq!(capture(egui::Key::P, &mods).as_deref(), Some("alt+KeyP"));
    }

    #[test]
    fn bare_printable_key_is_rejected() {
        assert!(capture(egui::Key::P, &egui::Modifiers::default()).is_none());
    }

    #[test]
    fn bare_function_key_is_allowed() {
        assert_eq!(
            capture(egui::Key::F13, &egui::Modifiers::default()).as_deref(),
            Some("F13")
        );
    }

    #[test]
    fn command_maps_to_super() {
        let mods = egui::Modifiers {
            command: true,
            ..Default::default()
        };
        assert_eq!(
            capture(egui::Key::Space, &mods).as_deref(),
            Some("super+Space")
        );
    }

    #[test]
    fn unmapped_key_is_rejected() {
        assert!(capture(egui::Key::Cut, &egui::Modifiers::default()).is_none());
    }

    #[test]
    fn trigger_maps_letter_and_modifier() {
        let hotkey: HotKey = "alt+KeyP".parse().unwrap();
        assert_eq!(to_xdg_trigger(hotkey), "ALT+p");
    }

    #[test]
    fn trigger_maps_super_to_logo() {
        let hotkey: HotKey = "super+Space".parse().unwrap();
        assert_eq!(to_xdg_trigger(hotkey), "LOGO+space");
    }

    #[test]
    fn trigger_keeps_function_key() {
        let hotkey: HotKey = "F13".parse().unwrap();
        assert_eq!(to_xdg_trigger(hotkey), "F13");
    }

    #[test]
    fn trigger_maps_special_keysyms() {
        let hotkey: HotKey = "control+Enter".parse().unwrap();
        assert_eq!(to_xdg_trigger(hotkey), "CTRL+Return");
    }
}
