//! Native DX cluster spot polling for the panadapter overlay and table view.
//!
//! The UI thread owns this controller. A single worker polls the DX cluster
//! cache (Wavelog's `dxcache_url`, default the public DXClusterAPI instance)
//! for all cached spots at the configured interval. Filtering by band, region,
//! mode and time happens locally in the UI, matching Wavelog's own bandmap.
//! Spots are handed back to the UI thread over an mpsc channel.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use eframe::egui;
use scu_wavelog::{unix_now, DxCacheClient, DxSpot};

use web_time::Instant;

const MIN_POLL_SECS: u32 = 10;
const MAX_POLL_SECS: u32 = 600;
/// Upper bound on each worker sleep so stop requests are noticed quickly.
const WAKE_SLICE: Duration = Duration::from_millis(250);

/// Settings needed to run the DX cluster spot poller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DxClusterConfig {
    /// Base URL of the DX cluster cache (e.g. `https://dxc.wavelog.org/dxcache`).
    pub cache_url: String,
    /// Drop spots older than this many minutes; `0` keeps everything.
    pub max_age_minutes: u32,
    /// How often to re-poll the cache, in seconds.
    pub poll_secs: u32,
}

impl DxClusterConfig {
    pub fn poll_interval(&self) -> Duration {
        Duration::from_secs(self.poll_secs.clamp(MIN_POLL_SECS, MAX_POLL_SECS) as u64)
    }
}

enum DxEvent {
    Spots { generation: u64, spots: Vec<DxSpot> },
    Error { generation: u64, error: String },
}

/// UI-side owner of the DX cluster poller and its latest spot list.
pub struct DxClusterController {
    tx: Sender<DxEvent>,
    rx: Receiver<DxEvent>,
    generation: u64,
    stop: Option<Arc<AtomicBool>>,
    wake: Option<Arc<(Mutex<()>, Condvar)>>,
    active: Option<DxClusterConfig>,
    spots: Vec<DxSpot>,

    /// Time of the last successful spot fetch.
    pub last_update: Option<Instant>,
    /// Last configuration or fetch error.
    pub last_error: Option<String>,
}

impl DxClusterController {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            generation: 0,
            stop: None,
            wake: None,
            active: None,
            spots: Vec::new(),
            last_update: None,
            last_error: None,
        }
    }

    /// The configuration of the currently running poller, if any.
    pub fn active(&self) -> Option<&DxClusterConfig> {
        self.active.as_ref()
    }

    /// Latest spot list (all bands, filtered by max age on arrival).
    pub fn spots(&self) -> &[DxSpot] {
        &self.spots
    }

    /// Start, restart, or stop the poller. `None` stops it.
    pub fn apply(&mut self, config: Option<DxClusterConfig>, ctx: &egui::Context) {
        self.stop_worker();
        let Some(config) = config else {
            return;
        };
        let client = match DxCacheClient::new(config.cache_url.clone()) {
            Ok(client) => client,
            Err(error) => {
                self.last_error = Some(error.to_string());
                return;
            }
        };

        let generation = self.generation;
        let wake = Arc::new((Mutex::new(()), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let tx = self.tx.clone();
        let worker_wake = Arc::clone(&wake);
        let worker_stop = Arc::clone(&stop);
        let worker_ctx = ctx.clone();
        let worker_config = config.clone();
        let spawn_result = thread::Builder::new()
            .name("scu-dxcluster".into())
            .spawn(move || {
                poll_loop(
                    client,
                    worker_config,
                    worker_wake,
                    worker_stop,
                    tx,
                    generation,
                    worker_ctx,
                )
            });
        if let Err(error) = spawn_result {
            self.last_error = Some(format!("failed to start DX cluster worker: {error}"));
            return;
        }
        self.wake = Some(wake);
        self.stop = Some(stop);
        self.active = Some(config);
    }

    /// Stop the poller and clear its spots.
    pub fn stop(&mut self) {
        self.stop_worker();
    }

    fn stop_worker(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(stop) = self.stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
        if let Some(wake) = self.wake.take() {
            wake.1.notify_all();
        }
        self.active = None;
        self.spots.clear();
        self.last_update = None;
        self.last_error = None;
    }

    /// Drain worker results into the UI state.
    pub fn drain(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                DxEvent::Spots { generation, spots } if generation == self.generation => {
                    let now = unix_now();
                    let max_age_secs = self
                        .active
                        .as_ref()
                        .map(|config| u64::from(config.max_age_minutes) * 60)
                        .unwrap_or(0);
                    let mut spots = spots;
                    if max_age_secs > 0 {
                        spots.retain(|spot| {
                            spot.when_unix
                                .is_none_or(|when| now.saturating_sub(when) <= max_age_secs)
                        });
                    }
                    self.spots = spots;
                    self.last_update = Some(Instant::now());
                    self.last_error = None;
                }
                DxEvent::Error { generation, error } if generation == self.generation => {
                    self.last_error = Some(error);
                }
                _ => {}
            }
        }
    }
}

impl Default for DxClusterController {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for DxClusterController {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

fn poll_loop(
    client: DxCacheClient,
    config: DxClusterConfig,
    wake: Arc<(Mutex<()>, Condvar)>,
    stop: Arc<AtomicBool>,
    tx: Sender<DxEvent>,
    generation: u64,
    ctx: egui::Context,
) {
    let interval = config.poll_interval();

    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }

        // Fetch every cached spot (all bands); the UI applies band/region/mode
        // filters locally, just like Wavelog's own DX cluster bandmap.
        let result = client.fetch_spots("");
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let event = match result {
            Ok(spots) => DxEvent::Spots { generation, spots },
            Err(error) => DxEvent::Error {
                generation,
                error: error.to_string(),
            },
        };
        let _ = tx.send(event);
        ctx.request_repaint();

        let deadline = Instant::now() + interval;
        while !stop.load(Ordering::Relaxed) {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = (deadline - now).min(WAKE_SLICE);
            wait(&wake, &stop, remaining);
        }
    }
}

fn wait(wake: &Arc<(Mutex<()>, Condvar)>, stop: &AtomicBool, timeout: Duration) {
    if stop.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(guard) = wake.0.lock() {
        let _ = wake.1.wait_timeout(guard, timeout);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_interval_is_clamped() {
        let mut config = DxClusterConfig {
            cache_url: "https://dxc.wavelog.org/dxcache".into(),
            max_age_minutes: 60,
            poll_secs: 1,
        };
        assert_eq!(config.poll_interval(), Duration::from_secs(10));
        config.poll_secs = 5000;
        assert_eq!(config.poll_interval(), Duration::from_secs(600));
        config.poll_secs = 45;
        assert_eq!(config.poll_interval(), Duration::from_secs(45));
    }
}
