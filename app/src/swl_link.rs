//! Native shortwave schedule polling for the SWL table view.
//!
//! The UI thread owns this controller. A single worker fetches the EiBi CSV
//! schedule (season resolved from the current date) and hands the parsed
//! broadcast entries back over an mpsc channel. Whether a station is on air at
//! this moment is evaluated locally in the UI, so the table stays current
//! between refreshes. The schedule itself only changes seasonally.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use eframe::egui;
use scu_swl::{SwScheduleClient, SwStation};

use web_time::Instant;

const MIN_REFRESH_MINS: u32 = 1;
const MAX_REFRESH_MINS: u32 = 1440;
/// Upper bound on each worker sleep so stop requests are noticed quickly.
const WAKE_SLICE: Duration = Duration::from_millis(250);
/// Retry quickly after a failed fetch instead of waiting the full refresh.
const ERROR_RETRY: Duration = Duration::from_secs(60);

/// Settings needed to run the shortwave schedule poller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwlConfig {
    /// URL template for the EiBi CSV schedule. `{season}` is replaced with the
    /// current season code (e.g. `b26`) on every fetch.
    pub schedule_url: String,
    /// How often to re-fetch the schedule, in minutes.
    pub refresh_minutes: u32,
}

impl SwlConfig {
    pub fn poll_interval(&self) -> Duration {
        Duration::from_secs(
            self.refresh_minutes
                .clamp(MIN_REFRESH_MINS, MAX_REFRESH_MINS) as u64
                * 60,
        )
    }
}

enum SwlEvent {
    Schedule {
        generation: u64,
        season: String,
        stations: Vec<SwStation>,
    },
    Error {
        generation: u64,
        error: String,
    },
}

/// UI-side owner of the shortwave schedule poller and its latest entries.
pub struct SwlController {
    tx: Sender<SwlEvent>,
    rx: Receiver<SwlEvent>,
    generation: u64,
    stop: Option<Arc<AtomicBool>>,
    wake: Option<Arc<(Mutex<()>, Condvar)>>,
    active: Option<SwlConfig>,
    stations: Vec<SwStation>,
    season: Option<String>,

    /// Time of the last successful schedule fetch.
    pub last_update: Option<Instant>,
    /// Last configuration or fetch error.
    pub last_error: Option<String>,
}

impl SwlController {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            generation: 0,
            stop: None,
            wake: None,
            active: None,
            stations: Vec::new(),
            season: None,
            last_update: None,
            last_error: None,
        }
    }

    /// The configuration of the currently running poller, if any.
    pub fn active(&self) -> Option<&SwlConfig> {
        self.active.as_ref()
    }

    /// Latest parsed broadcast schedule entries.
    pub fn stations(&self) -> &[SwStation] {
        &self.stations
    }

    /// Season code of the loaded schedule (e.g. `b26`).
    pub fn season(&self) -> Option<&str> {
        self.season.as_deref()
    }

    /// Start, restart, or stop the poller. `None` stops it.
    pub fn apply(&mut self, config: Option<SwlConfig>, ctx: &egui::Context) {
        self.stop_worker();
        let Some(config) = config else {
            return;
        };
        let client = match SwScheduleClient::new(config.schedule_url.clone()) {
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
            .name("scu-swl".into())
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
            self.last_error = Some(format!("failed to start SWL schedule worker: {error}"));
            return;
        }
        self.wake = Some(wake);
        self.stop = Some(stop);
        self.active = Some(config);
    }

    /// Stop the poller and clear its schedule.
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
        self.stations.clear();
        self.season = None;
        self.last_update = None;
        self.last_error = None;
    }

    /// Drain worker results into the UI state.
    pub fn drain(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                SwlEvent::Schedule {
                    generation,
                    season,
                    stations,
                } if generation == self.generation => {
                    self.stations = stations;
                    self.season = Some(season);
                    self.last_update = Some(Instant::now());
                    self.last_error = None;
                }
                SwlEvent::Error { generation, error } if generation == self.generation => {
                    self.last_error = Some(error);
                }
                _ => {}
            }
        }
    }
}

impl Default for SwlController {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SwlController {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

fn poll_loop(
    client: SwScheduleClient,
    config: SwlConfig,
    wake: Arc<(Mutex<()>, Condvar)>,
    stop: Arc<AtomicBool>,
    tx: Sender<SwlEvent>,
    generation: u64,
    ctx: egui::Context,
) {
    let interval = config.poll_interval();

    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }

        let result = client.fetch();
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let ok = result.is_ok();
        let event = match result {
            Ok(schedule) => SwlEvent::Schedule {
                generation,
                season: schedule.season,
                stations: schedule.stations,
            },
            Err(error) => SwlEvent::Error {
                generation,
                error: error.to_string(),
            },
        };
        let _ = tx.send(event);
        ctx.request_repaint();

        let delay = if ok {
            interval
        } else {
            interval.min(ERROR_RETRY)
        };
        let deadline = Instant::now() + delay;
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
        let mut config = SwlConfig {
            schedule_url: "http://www.eibispace.de/dx/sked-{season}.csv".into(),
            refresh_minutes: 0,
        };
        assert_eq!(config.poll_interval(), Duration::from_secs(60));
        config.refresh_minutes = 5000;
        assert_eq!(config.poll_interval(), Duration::from_secs(1440 * 60));
        config.refresh_minutes = 360;
        assert_eq!(config.poll_interval(), Duration::from_secs(360 * 60));
    }
}
