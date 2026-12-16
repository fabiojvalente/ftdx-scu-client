//! Live radio state sent to Wavelog.

use std::time::Duration;

use scu_cat::Mode;

/// How often an unchanged snapshot is re-sent so Wavelog knows the radio is
/// still alive. Matches Wavelog Gate's 30-minute forced update.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// A radio state snapshot in Wavelog's terms.
///
/// For simplex, `tx_*` is the active receive VFO and `rx_*` is `None`.
/// For split, `tx_*` is the transmit VFO and `rx_*` is the receive VFO. This
/// matches Wavelog's radio fields (and the swap Wavelog Gate performs): the
/// plain `frequency` / `mode` fields are the TX side, `frequency_rx` /
/// `mode_rx` are the RX side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WavelogRadioSnapshot {
    pub tx_frequency_hz: u64,
    pub tx_mode: Mode,
    pub rx_frequency_hz: Option<u64>,
    pub rx_mode: Option<Mode>,
    /// Transmit power in watts, rounded to the radio's whole-watt CAT value.
    pub power_w: u16,
}

impl WavelogRadioSnapshot {
    /// `true` when this snapshot carries split RX fields.
    pub fn is_split(&self) -> bool {
        self.rx_frequency_hz.is_some() || self.rx_mode.is_some()
    }
}
