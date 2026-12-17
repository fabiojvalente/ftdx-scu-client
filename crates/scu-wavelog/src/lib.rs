//! Wavelog radio bridge.
//!
//! Two independent pieces:
//!
//! * [`api`] pushes live radio state to Wavelog over its HTTP API (v1 legacy
//!   keys and v2 `wl2_` tokens). It is outbound only.
//! * [`qsy`] is the optional loopback HTTP listener that receives Wavelog's
//!   click-to-tune callbacks (`GET /{hz}/{mode}`) from the browser.
//! * [`mode`] translates between Yaesu modes and the mode tokens Wavelog uses.
//! * [`snapshot`] is the pure radio-state model shared by the app and the API
//!   payload builders.
//! * [`spot`] polls Wavelog's DX cluster cache (DXClusterAPI) for panadapter
//!   spot overlays.

pub mod api;
pub mod mode;
pub mod qsy;
pub mod snapshot;
pub mod spot;

pub use api::{WavelogClient, WavelogConfig, WavelogError};
pub use mode::{default_qsy_mode, mode_from_wavelog, mode_to_wavelog};
pub use qsy::{
    handle_request, QsyAction, QsyListener, QsyListenerError, QsyOutcome, QsyRequest,
    DEFAULT_QSY_PORT,
};
pub use snapshot::{WavelogRadioSnapshot, HEARTBEAT_INTERVAL};
pub use spot::{parse_spots, unix_now, DxCacheClient, DxCacheError, DxSpot};
