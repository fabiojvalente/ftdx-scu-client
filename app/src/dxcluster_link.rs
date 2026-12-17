//! Native DX cluster spot polling for the panadapter overlay.
//!
//! The UI thread owns this controller. A single worker polls the DX cluster
//! cache (Wavelog's `dxcache_url`, default the public DXClusterAPI instance)
//! for the band of the active VFO, re-fetching immediately when the band
//! changes and otherwise once per configured poll interval. Spots are handed
//! back to the UI thread over an mpsc channel; painting and click handling stay
//! in [`crate::app`].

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
/// Upper bound on each worker sleep so band changes and stop requests are
/// noticed quickly even if a condvar notification is missed.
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

struct Shared {
    band: Option<String>,
}

enum DxEvent {
    Spots {
        generation: u64,
        band: String,
        spots: Vec<DxSpot>,
    },
    Error {
        generation: u64,
        band: String,
        error: String,
    },
}

/// UI-side owner of the DX cluster poller and its latest spot list.
pub struct DxClusterController {
    tx: Sender<DxEvent>,
    rx: Receiver<DxEvent>,
    generation: u64,
    stop: Option<Arc<AtomicBool>>,
    shared: Option<Arc<(Mutex<Shared>, Condvar)>>,
    active: Option<DxClusterConfig>,
    spots: Vec<DxSpot>,
    spots_band: String,
    requested_band: Option<String>,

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
            shared: None,
            active: None,
            spots: Vec::new(),
            spots_band: String::new(),
            requested_band: None,
            last_update: None,
            last_error: None,
        }
    }

    /// The configuration of the currently running poller, if any.
    pub fn active(&self) -> Option<&DxClusterConfig> {
        self.active.as_ref()
    }

    /// Latest spot list for the requested band.
    pub fn spots(&self) -> &[DxSpot] {
        &self.spots
    }

    /// Band currently requested from the cache, if any.
    pub fn requested_band(&self) -> Option<&str> {
        self.requested_band.as_deref()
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
        let shared = Arc::new((Mutex::new(Shared { band: None }), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let tx = self.tx.clone();
        let worker_shared = Arc::clone(&shared);
        let worker_stop = Arc::clone(&stop);
        let worker_ctx = ctx.clone();
        let worker_config = config.clone();
        let spawn_result = thread::Builder::new()
            .name("scu-dxcluster".into())
            .spawn(move || {
                poll_loop(
                    client,
                    worker_config,
                    worker_shared,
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
        self.shared = Some(shared);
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
        if let Some(shared) = self.shared.take() {
            let (_, cv) = &*shared;
            cv.notify_all();
        }
        self.active = None;
        self.spots.clear();
        self.spots_band.clear();
        self.requested_band = None;
        self.last_update = None;
        self.last_error = None;
    }

    /// Tell the worker which band the radio is on. Clears stale spots from the
    /// previous band when it changes.
    pub fn set_band(&mut self, band: Option<String>) {
        if self.active.is_none() {
            return;
        }
        let band = band.filter(|b| !b.is_empty());
        if self.requested_band == band {
            return;
        }
        self.requested_band = band.clone();
        self.spots.clear();
        self.spots_band.clear();
        self.last_update = None;
        self.last_error = None;
        if let Some(shared) = &self.shared {
            let (lock, cv) = &**shared;
            if let Ok(mut state) = lock.lock() {
                if state.band != band {
                    state.band = band;
                    cv.notify_all();
                }
            }
        }
    }

    /// Drain worker results into the UI state.
    pub fn drain(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                DxEvent::Spots {
                    generation,
                    band,
                    spots,
                } if generation == self.generation => {
                    if self.requested_band.as_deref() != Some(band.as_str()) {
                        continue;
                    }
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
                    self.spots_band = band;
                    self.last_update = Some(Instant::now());
                    self.last_error = None;
                }
                DxEvent::Error {
                    generation,
                    band,
                    error,
                } if generation == self.generation => {
                    if self.requested_band.as_deref() != Some(band.as_str()) {
                        continue;
                    }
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
    shared: Arc<(Mutex<Shared>, Condvar)>,
    stop: Arc<AtomicBool>,
    tx: Sender<DxEvent>,
    generation: u64,
    ctx: egui::Context,
) {
    let interval = config.poll_interval();
    let mut last_fetch: Option<Instant> = None;
    let mut fetched_band: Option<String> = None;

    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let band = match shared.0.lock() {
            Ok(state) => state.band.clone(),
            Err(_) => break,
        };
        let Some(band) = band else {
            wait(&shared, &stop, WAKE_SLICE);
            continue;
        };

        let now = Instant::now();
        let due = fetched_band.as_deref() != Some(band.as_str())
            || last_fetch.is_none_or(|at| now.duration_since(at) >= interval);
        if !due {
            wait(&shared, &stop, WAKE_SLICE);
            continue;
        }

        let result = client.fetch_spots(&band);
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let event = match result {
            Ok(spots) => DxEvent::Spots {
                generation,
                band: band.clone(),
                spots,
            },
            Err(error) => DxEvent::Error {
                generation,
                band: band.clone(),
                error: error.to_string(),
            },
        };
        let _ = tx.send(event);
        ctx.request_repaint();
        last_fetch = Some(Instant::now());
        fetched_band = Some(band);
    }
}

fn wait(shared: &Arc<(Mutex<Shared>, Condvar)>, stop: &AtomicBool, timeout: Duration) {
    if stop.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(guard) = shared.0.lock() {
        let _ = shared.1.wait_timeout(guard, timeout);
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
