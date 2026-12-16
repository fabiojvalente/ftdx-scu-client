//! Native Wavelog radio-bridge controller.
//!
//! The UI thread owns this controller. It runs:
//!
//! * an outbound push worker that debounces radio snapshots and posts them to
//!   Wavelog with retry/backoff and a 30-minute heartbeat;
//! * an optional loopback QSY HTTP listener for Wavelog's click-to-tune
//!   callback, whose requests are forwarded to the UI thread for CAT handling.
//!
//! Neither worker touches the radio directly: the UI publishes snapshots and
//! applies QSY requests through its normal CAT helpers.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;
use scu_wavelog::qsy::{QsyListener, QsyRequest};
use scu_wavelog::{WavelogClient, WavelogConfig, WavelogRadioSnapshot, HEARTBEAT_INTERVAL};

const DEBOUNCE: Duration = Duration::from_millis(500);
const INITIAL_RETRY: Duration = Duration::from_secs(1);
const MAX_RETRY: Duration = Duration::from_secs(60);
const IDLE_POLL: Duration = Duration::from_millis(200);
const PENDING_POLL: Duration = Duration::from_millis(50);

/// Settings needed to run the Wavelog bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WavelogLinkConfig {
    pub url: String,
    pub key: String,
    pub radio_name: String,
    pub qsy_enabled: bool,
    pub qsy_port: u16,
    pub set_mode_on_qsy: bool,
}

impl WavelogLinkConfig {
    fn client_config(&self) -> WavelogConfig {
        WavelogConfig {
            url: self.url.clone(),
            key: self.key.clone(),
            radio_name: self.radio_name.clone(),
            cat_url: self
                .qsy_enabled
                .then(|| format!("http://127.0.0.1:{}", self.qsy_port)),
        }
    }
}

struct PushShared {
    desired: Option<WavelogRadioSnapshot>,
    revision: u64,
    changed_at: Instant,
}

struct Pending {
    snapshot: WavelogRadioSnapshot,
    revision: u64,
    first_attempt: Option<Instant>,
}

enum WavelogEvent {
    PushResult {
        generation: u64,
        result: Result<(), String>,
    },
    TestResult(Result<String, String>),
    Qsy {
        generation: u64,
        request: QsyRequest,
    },
}

/// UI-side owner of the Wavelog workers and their status.
pub struct WavelogController {
    tx: Sender<WavelogEvent>,
    rx: Receiver<WavelogEvent>,
    generation: u64,
    stop: Option<Arc<AtomicBool>>,
    shared: Option<Arc<(Mutex<PushShared>, Condvar)>>,
    listener: Option<QsyListener>,
    connected: Arc<AtomicBool>,
    active: Option<WavelogLinkConfig>,
    listener_port: u16,
    listener_running: bool,
    last_published: Option<WavelogRadioSnapshot>,

    /// Time of the last successful radio-status upload.
    pub last_push: Option<Instant>,
    /// Last configuration, push, or connection error.
    pub last_error: Option<String>,
    /// Listener bind/startup error, if any.
    pub listener_error: Option<String>,
    /// Result of the most recent Test connection request.
    pub test_result: Option<Result<String, String>>,
    /// True while a Test connection request is in flight.
    pub testing: bool,
}

impl WavelogController {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            generation: 0,
            stop: None,
            shared: None,
            listener: None,
            connected: Arc::new(AtomicBool::new(false)),
            active: None,
            listener_port: scu_wavelog::DEFAULT_QSY_PORT,
            listener_running: false,
            last_published: None,
            last_push: None,
            last_error: None,
            listener_error: None,
            test_result: None,
            testing: false,
        }
    }

    /// The configuration of the currently running bridge, if any.
    pub fn active(&self) -> Option<&WavelogLinkConfig> {
        self.active.as_ref()
    }

    pub fn listener_running(&self) -> bool {
        self.listener_running
    }

    pub fn listener_port(&self) -> u16 {
        self.listener_port
    }

    /// Start, restart, or stop the bridge. `None` stops it.
    pub fn apply(
        &mut self,
        config: Option<WavelogLinkConfig>,
        connected: bool,
        ctx: &egui::Context,
    ) {
        self.stop_worker();
        self.last_error = None;
        self.last_push = None;
        self.listener_error = None;
        self.test_result = None;
        self.testing = false;
        self.connected.store(connected, Ordering::Relaxed);

        let Some(config) = config else {
            return;
        };
        self.listener_port = config.qsy_port;
        let client = match WavelogClient::new(config.client_config()) {
            Ok(client) => client,
            Err(error) => {
                self.last_error = Some(error.to_string());
                return;
            }
        };

        let generation = self.generation;
        let shared = Arc::new((
            Mutex::new(PushShared {
                desired: None,
                revision: 0,
                changed_at: Instant::now(),
            }),
            Condvar::new(),
        ));
        let stop = Arc::new(AtomicBool::new(false));
        let tx = self.tx.clone();
        let push_shared = Arc::clone(&shared);
        let push_stop = Arc::clone(&stop);
        let push_ctx = ctx.clone();
        let spawn_result = thread::Builder::new()
            .name("scu-wavelog-push".into())
            .spawn(move || push_loop(client, push_shared, push_stop, tx, generation, push_ctx));
        if let Err(error) = spawn_result {
            self.last_error = Some(format!("failed to start Wavelog push worker: {error}"));
            return;
        }
        self.shared = Some(shared);
        self.stop = Some(stop);

        if config.qsy_enabled {
            let connected_flag = Arc::clone(&self.connected);
            let tx_qsy = self.tx.clone();
            let ctx_qsy = ctx.clone();
            let on_request = move |request: QsyRequest| {
                let _ = tx_qsy.send(WavelogEvent::Qsy {
                    generation,
                    request,
                });
                ctx_qsy.request_repaint();
            };
            match QsyListener::start(config.qsy_port, connected_flag, on_request) {
                Ok(listener) => {
                    self.listener_port = listener.port();
                    self.listener = Some(listener);
                    self.listener_running = true;
                }
                Err(error) => {
                    self.listener_error = Some(error.to_string());
                }
            }
        }

        self.active = Some(config);
        self.last_published = None;
    }

    /// Stop the bridge and release the QSY port.
    pub fn stop(&mut self) {
        self.stop_worker();
        self.last_error = None;
        self.last_push = None;
        self.listener_error = None;
    }

    fn stop_worker(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(stop) = self.stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
        if let Some(shared) = self.shared.take() {
            let (_, cv) = &*shared;
            cv.notify_all();
        }
        if let Some(mut listener) = self.listener.take() {
            listener.stop();
        }
        self.active = None;
        self.listener_running = false;
        self.last_published = None;
    }

    /// Update whether the radio session is currently open (used by the QSY
    /// listener to return 503 instead of pretending to tune).
    pub fn set_connected(&mut self, connected: bool) {
        // No further action needed: the UI publishes `None` when the session
        // drops, which resets the push worker's last-success state.
        self.connected.store(connected, Ordering::Relaxed);
    }

    /// Publish the latest radio snapshot to the push worker.
    ///
    /// Cheap to call every UI frame: unchanged snapshots are ignored.
    pub fn publish_snapshot(&mut self, snapshot: Option<WavelogRadioSnapshot>) {
        if self.active.is_none() || self.last_published == snapshot {
            return;
        }
        self.last_published = snapshot.clone();
        let Some(shared) = &self.shared else {
            return;
        };
        let (lock, cv) = &**shared;
        if let Ok(mut state) = lock.lock() {
            if state.desired != snapshot {
                state.desired = snapshot;
                state.revision = state.revision.wrapping_add(1);
                state.changed_at = Instant::now();
                cv.notify_all();
            }
        }
    }

    /// Run a connectivity test on a worker thread without disturbing a running
    /// bridge.
    pub fn test(&mut self, config: WavelogLinkConfig, ctx: egui::Context) {
        if self.testing {
            return;
        }
        self.testing = true;
        self.test_result = None;
        let tx = self.tx.clone();
        let _ = thread::Builder::new()
            .name("scu-wavelog-test".into())
            .spawn(move || {
                let result = WavelogClient::new(config.client_config())
                    .and_then(|client| client.test_connection())
                    .map_err(|error| error.to_string());
                let _ = tx.send(WavelogEvent::TestResult(result));
                ctx.request_repaint();
            });
    }

    /// Drain worker events; returns any click-to-tune requests to apply.
    pub fn drain(&mut self) -> Vec<QsyRequest> {
        let mut requests = Vec::new();
        while let Ok(event) = self.rx.try_recv() {
            match event {
                WavelogEvent::PushResult { generation, result }
                    if generation == self.generation =>
                {
                    match result {
                        Ok(()) => {
                            self.last_push = Some(Instant::now());
                            self.last_error = None;
                        }
                        Err(error) => {
                            self.last_error = Some(error);
                        }
                    }
                }
                WavelogEvent::TestResult(result) => {
                    self.testing = false;
                    self.test_result = Some(result);
                }
                WavelogEvent::Qsy {
                    generation,
                    request,
                } if generation == self.generation => requests.push(request),
                _ => {}
            }
        }
        requests
    }
}

impl Default for WavelogController {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for WavelogController {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

fn push_loop(
    client: WavelogClient,
    shared: Arc<(Mutex<PushShared>, Condvar)>,
    stop: Arc<AtomicBool>,
    tx: Sender<WavelogEvent>,
    generation: u64,
    ctx: egui::Context,
) {
    let mut last_success: Option<WavelogRadioSnapshot> = None;
    let mut last_success_at: Option<Instant> = None;
    let mut pending: Option<Pending> = None;
    let mut retry = INITIAL_RETRY;

    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let now = Instant::now();
        let (desired, revision, changed_at) = match shared.0.lock() {
            Ok(state) => (state.desired.clone(), state.revision, state.changed_at),
            Err(_) => break,
        };

        let Some(snapshot) = desired else {
            // Radio disconnected: forget what was last sent so reconnecting
            // publishes the fresh state immediately instead of waiting for
            // the heartbeat.
            last_success = None;
            last_success_at = None;
            pending = None;
            retry = INITIAL_RETRY;
            wait(&shared, &stop, IDLE_POLL);
            continue;
        };

        let snapshot_changed = last_success.as_ref() != Some(&snapshot);
        if snapshot_changed {
            let needs_new_pending = pending
                .as_ref()
                .is_none_or(|p| p.snapshot != snapshot || p.revision != revision);
            if needs_new_pending {
                pending = Some(Pending {
                    snapshot: snapshot.clone(),
                    revision,
                    first_attempt: None,
                });
            }
        } else {
            // The desired state already matches Wavelog's last accepted state.
            // Drop any stale pending send unless a heartbeat is now due.
            if pending.as_ref().is_some_and(|p| p.snapshot != snapshot) {
                pending = None;
            }
            let heartbeat_due =
                last_success_at.is_none_or(|at| now.duration_since(at) >= HEARTBEAT_INTERVAL);
            if heartbeat_due && pending.is_none() {
                pending = Some(Pending {
                    snapshot: snapshot.clone(),
                    revision,
                    first_attempt: None,
                });
            }
        }

        let Some(pending_ref) = pending.as_ref() else {
            wait(&shared, &stop, IDLE_POLL);
            continue;
        };
        let debounce_until = if snapshot_changed {
            changed_at + DEBOUNCE
        } else {
            now
        };
        let retry_ready = pending_ref
            .first_attempt
            .is_none_or(|attempt| now >= attempt + retry);
        if now < debounce_until || !retry_ready {
            wait(&shared, &stop, PENDING_POLL);
            continue;
        }

        let snapshot_to_send = pending_ref.snapshot.clone();
        match client.update_radio(&snapshot_to_send) {
            Ok(()) => {
                last_success = Some(snapshot_to_send);
                last_success_at = Some(Instant::now());
                pending = None;
                retry = INITIAL_RETRY;
                let _ = tx.send(WavelogEvent::PushResult {
                    generation,
                    result: Ok(()),
                });
                ctx.request_repaint();
            }
            Err(error) => {
                let attempt_at = Instant::now();
                if let Some(pending) = pending.as_mut() {
                    pending.first_attempt = Some(attempt_at);
                }
                retry = (retry * 2).min(MAX_RETRY);
                let _ = tx.send(WavelogEvent::PushResult {
                    generation,
                    result: Err(error.to_string()),
                });
                ctx.request_repaint();
            }
        }
    }
}

fn wait(shared: &Arc<(Mutex<PushShared>, Condvar)>, stop: &AtomicBool, timeout: Duration) {
    if stop.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(guard) = shared.0.lock() {
        let _ = shared.1.wait_timeout(guard, timeout);
    }
}
