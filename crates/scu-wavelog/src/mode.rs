//! Translation between Yaesu modes and Wavelog's mode tokens.

use scu_cat::Mode;

/// Wavelog's SSB sideband convention (matches its bandmap helper): LSB below
/// 10 MHz, USB at and above it.
pub const SSB_THRESHOLD_HZ: u64 = 10_000_000;

/// Map a Yaesu mode to the token sent in radio status updates.
///
/// Wavelog normalizes rig-specific mode names to their ADIF equivalent before
/// storing them (`Cat::MODE_OVERRIDES` / `catmode()`): `USB-D` → `USB`,
/// `LSB-D` → `LSB`, `CW-R` → `CW`, `RTTY-R` → `RTTY`, `FMN` → `FM`, etc.
/// Its UI only knows those standard/`-D` data tokens, so sending Hamlib's
/// `PKTUSB`/`PKTLSB`/`PKTFM` leaves the Wavelog QSO mode dropdown blank.
/// Use Wavelog's data-submode tokens instead:
///
/// * DATA-U → `USB-D` (Wavelog stores/shows `USB`)
/// * DATA-L → `LSB-D` (Wavelog stores/shows `LSB`)
/// * DATA-FM / DATA-FM-N → `FM`
pub fn mode_to_wavelog(mode: Mode) -> &'static str {
    match mode {
        Mode::Lsb => "LSB",
        Mode::Usb => "USB",
        Mode::CwU => "CW",
        Mode::CwL => "CW-R",
        Mode::Fm => "FM",
        Mode::FmN => "FMN",
        Mode::Am => "AM",
        Mode::AmN => "AMN",
        Mode::RttyL => "RTTY",
        Mode::RttyU => "RTTY-R",
        Mode::DataL => "LSB-D",
        Mode::DataU => "USB-D",
        Mode::DataFm => "FM",
        Mode::Psk => "PSK",
        Mode::DataFmN => "FM",
    }
}

/// Fallback mode when Wavelog sends a QSY without a usable mode.
pub fn default_qsy_mode(freq_hz: u64) -> Mode {
    if freq_hz < SSB_THRESHOLD_HZ {
        Mode::Lsb
    } else {
        Mode::Usb
    }
}

/// Parse a Wavelog / Hamlib mode token into a Yaesu mode.
///
/// Wavelog's browser sends lowercase tokens (`usb`, `lsb`, `cw`, `fm`, `am`,
/// `rtty`, `pkt`, `dig`, `pktlsb`, `pktusb`, `pktfm`); the parser is
/// case-insensitive and also accepts the common Hamlib aliases.
///
/// Returns `None` for an unknown mode; callers can then leave the current mode
/// untouched or apply [`default_qsy_mode`].
pub fn mode_from_wavelog(name: &str, freq_hz: u64) -> Option<Mode> {
    let upper = name.trim().to_ascii_uppercase();
    Some(match upper.as_str() {
        "LSB" => Mode::Lsb,
        "USB" => Mode::Usb,
        "CW" | "CWU" | "CW-U" => Mode::CwU,
        "CW-R" | "CWR" | "CWL" | "CW-L" => Mode::CwL,
        "FM" => Mode::Fm,
        "FMN" | "FM-N" => Mode::FmN,
        "AM" => Mode::Am,
        "AMN" | "AM-N" => Mode::AmN,
        // Wavelog's plain `rtty` is LSB-side RTTY, matching rigctld's `RTTY`.
        "RTTY" | "RTTYL" | "RTTY-L" => Mode::RttyL,
        "RTTY-R" | "RTTYR" | "RTTY-U" | "RTTYU" => Mode::RttyU,
        "PKTLSB" | "LSB-D" | "LSB-D1" | "DATA-L" | "DATA-LSB" => Mode::DataL,
        "PKTUSB" | "USB-D" | "USB-D1" | "DATA-U" | "DATA-USB" => Mode::DataU,
        "PKTFM" | "FM-D" | "DATA-FM" => Mode::DataFm,
        "PKTFMN" | "DATA-FM-N" => Mode::DataFmN,
        "PSK" | "PSK-U" => Mode::Psk,
        // Wavelog's generic digital tokens. DATA-U is the usual sideband for
        // FT8/PSK on the bands people click from the bandmap.
        "DIG" | "DIGI" | "PKT" | "FT8" | "FT4" | "JT65" | "JS8" => Mode::DataU,
        "SSB" | "PHONE" => default_qsy_mode(freq_hz),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outbound_tokens_round_trip_for_unambiguous_modes() {
        for mode in Mode::ALL {
            // DATA-FM / DATA-FM-N share the standard FM token because Wavelog
            // has no FM-D override and would leave its mode dropdown blank.
            if matches!(mode, Mode::DataFm | Mode::DataFmN) {
                continue;
            }
            let token = mode_to_wavelog(mode);
            assert_eq!(
                mode_from_wavelog(token, 14_200_000),
                Some(mode),
                "token {token} should round-trip"
            );
        }
    }

    #[test]
    fn data_modes_use_wavelog_recognized_tokens() {
        // Wavelog's Cat::MODE_OVERRIDES and catmode() map these to USB/LSB;
        // PKTUSB/PKTLSB are not recognized and blank the QSO mode dropdown.
        assert_eq!(mode_to_wavelog(Mode::DataU), "USB-D");
        assert_eq!(mode_to_wavelog(Mode::DataL), "LSB-D");
        assert_eq!(mode_to_wavelog(Mode::DataFm), "FM");
        assert_eq!(mode_to_wavelog(Mode::DataFmN), "FM");
        assert_eq!(mode_from_wavelog("USB-D", 14_070_000), Some(Mode::DataU));
        assert_eq!(mode_from_wavelog("LSB-D", 7_070_000), Some(Mode::DataL));
    }

    #[test]
    fn parses_wavelog_browser_modes() {
        assert_eq!(mode_from_wavelog("lsb", 7_100_000), Some(Mode::Lsb));
        assert_eq!(mode_from_wavelog("usb", 14_200_000), Some(Mode::Usb));
        assert_eq!(mode_from_wavelog("cw", 14_020_000), Some(Mode::CwU));
        assert_eq!(mode_from_wavelog("FM", 145_500_000), Some(Mode::Fm));
        assert_eq!(mode_from_wavelog("am", 3_885_000), Some(Mode::Am));
        assert_eq!(mode_from_wavelog("rtty", 14_080_000), Some(Mode::RttyL));
        assert_eq!(mode_from_wavelog("pktlsb", 7_070_000), Some(Mode::DataL));
        assert_eq!(mode_from_wavelog("pktusb", 14_070_000), Some(Mode::DataU));
        assert_eq!(mode_from_wavelog("pktfm", 145_500_000), Some(Mode::DataFm));
        assert_eq!(mode_from_wavelog("dig", 14_070_000), Some(Mode::DataU));
        assert_eq!(mode_from_wavelog("pkt", 14_070_000), Some(Mode::DataU));
    }

    #[test]
    fn ssb_picks_sideband_from_frequency() {
        assert_eq!(mode_from_wavelog("ssb", 7_100_000), Some(Mode::Lsb));
        assert_eq!(mode_from_wavelog("ssb", 14_200_000), Some(Mode::Usb));
        assert_eq!(default_qsy_mode(3_700_000), Mode::Lsb);
        assert_eq!(default_qsy_mode(10_100_000), Mode::Usb);
    }

    #[test]
    fn unknown_mode_is_none() {
        assert_eq!(mode_from_wavelog("nonsense", 14_000_000), None);
        assert_eq!(mode_from_wavelog("", 14_000_000), None);
    }
}
