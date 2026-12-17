//! DX cluster spot cache client.
//!
//! Wavelog's DX cluster bandmap is backed by an external DXClusterAPI cache
//! (configured by Wavelog's `dxcache_url` option, default
//! `https://dxc.wavelog.org/dxcache`). This module polls that cache's public
//! JSON endpoints and normalizes both the legacy array response and the newer
//! `{"data": [...]}` envelope into [`DxSpot`] values.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use thiserror::Error;

/// Errors returned by the DX cluster cache client, with user-facing messages.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DxCacheError {
    #[error("invalid DX cache configuration: {0}")]
    Config(String),
    #[error("invalid DX cache URL: {0}")]
    InvalidUrl(String),
    #[error("DX cache returned an HTML page — check the cache URL")]
    WrongUrl,
    #[error("DX cache returned HTTP {status}: {message}")]
    Http { status: u16, message: String },
    #[error("invalid DX cache response: {0}")]
    InvalidResponse(String),
    #[error("DX cache request failed: {0}")]
    Network(String),
}

/// One DX cluster spot normalized for the panadapter overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DxSpot {
    /// Spotted (DX) callsign.
    pub spotted: String,
    /// Spotting callsign.
    pub spotter: String,
    /// Spot frequency in Hz (the cache reports kHz).
    pub frequency_hz: u64,
    /// Free-text comment from the cluster.
    pub message: String,
    /// Cluster source name (e.g. `DXFUN`, `pota`, `sota`).
    pub source: String,
    /// Band label reported by the cache (e.g. `20m`).
    pub band: String,
    /// Coarse mode category (`cw`, `phone`, `digi`).
    pub mode: String,
    /// Specific mode (`FT8`, `USB`, `CW`, ...).
    pub submode: String,
    /// Spot timestamp as Unix seconds, parsed from the ISO-8601 `when` field.
    pub when_unix: Option<u64>,
    /// DXCC entity of the spotted station.
    pub entity: String,
    /// Continent code of the spotted station.
    pub continent: String,
    /// Continent code of the spotting station.
    pub spotter_continent: String,
    /// Flag emoji of the spotted station, when provided.
    pub flag: String,
    /// DXCC id of the spotted station, when provided.
    pub dxcc_id: String,
    pub pota_ref: String,
    pub sota_ref: String,
    pub iota_ref: String,
    pub wwff_ref: String,
    pub is_contest: bool,
    pub contest_name: String,
}

impl DxSpot {
    /// Age of the spot in seconds at `now_unix`, or `None` when untimed.
    pub fn age_secs(&self, now_unix: u64) -> Option<u64> {
        self.when_unix.map(|when| now_unix.saturating_sub(when))
    }

    /// Country or subdivision code derived from the cache's flag emoji
    /// (`🇦🇹` -> `AT`, `🏴󠁧󠁢󠁳󠁣󠁴󠁿` -> `GB-SCT`), or `None` when no valid flag is present.
    pub fn country_code(&self) -> Option<String> {
        flag_country_code(&self.flag)
    }
}

/// Convert a Unicode flag emoji into its uppercase country/subdivision code.
///
/// Handles the two common encodings:
/// * two regional indicators (`🇦🇹` -> `AT`)
/// * a black-flag tag sequence (`🏴󠁧󠁢󠁳󠁣󠁴󠁿` -> `GB-SCT`)
pub fn flag_country_code(flag: &str) -> Option<String> {
    let mut chars = flag.chars();
    let first = chars.next()?;
    if first == '\u{1F3F4}' {
        let mut tag = String::new();
        loop {
            let c = chars.next()?;
            if c == '\u{E007F}' {
                break;
            }
            let code = c as u32;
            let letter = if (0xE0061..=0xE007A).contains(&code) {
                char::from_u32('a' as u32 + (code - 0xE0061))
            } else if (0xE0030..=0xE0039).contains(&code) {
                char::from_u32('0' as u32 + (code - 0xE0030))
            } else {
                None
            }?;
            tag.push(letter);
        }
        if chars.next().is_some() || tag.len() < 2 {
            return None;
        }
        let upper = tag.to_ascii_uppercase();
        if upper.len() > 2 {
            return Some(format!("{}-{}", &upper[..2], &upper[2..]));
        }
        return Some(upper);
    }

    let first = regional_indicator_letter(first)?;
    let second = regional_indicator_letter(chars.next()?)?;
    if chars.next().is_some() {
        return None;
    }
    Some(format!("{first}{second}"))
}

fn regional_indicator_letter(c: char) -> Option<char> {
    let code = c as u32;
    if (0x1F1E6..=0x1F1FF).contains(&code) {
        char::from_u32('A' as u32 + (code - 0x1F1E6))
    } else {
        None
    }
}

/// Current Unix timestamp in seconds.
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Blocking DX cluster cache client. Cloneable; the inner ureq agent pools
/// connections.
#[derive(Clone)]
pub struct DxCacheClient {
    base_url: String,
    agent: ureq::Agent,
}

impl DxCacheClient {
    /// Validate the base URL (e.g. `https://dxc.wavelog.org/dxcache`) and
    /// create a client.
    pub fn new(base_url: impl Into<String>) -> Result<Self, DxCacheError> {
        let base_url = base_url.into().trim().trim_end_matches('/').to_string();
        validate_url(&base_url)?;
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(10))
            .build();
        Ok(Self { base_url, agent })
    }

    /// The normalized base URL this client polls.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Fetch cached spots for one band (`"20m"`), or all cached spots when
    /// `band` is empty / `"All"`.
    pub fn fetch_spots(&self, band: &str) -> Result<Vec<DxSpot>, DxCacheError> {
        let band = band.trim();
        let url = if band.is_empty() || band.eq_ignore_ascii_case("all") {
            format!("{}/spots/", self.base_url)
        } else {
            if !band.chars().all(|c| c.is_ascii_alphanumeric()) {
                return Err(DxCacheError::Config(format!("invalid band name `{band}`")));
            }
            format!("{}/spots/{band}", self.base_url)
        };

        let response = self
            .agent
            .get(&url)
            .set("Accept", "application/json")
            .set("User-Agent", "scu-app");
        let (status, body) = match response.call() {
            Ok(response) => {
                let status = response.status();
                let body = response
                    .into_string()
                    .map_err(|e| DxCacheError::Network(e.to_string()))?;
                (status, body)
            }
            Err(ureq::Error::Status(status, response)) => {
                let body = response.into_string().unwrap_or_default();
                (status, body)
            }
            Err(ureq::Error::Transport(error)) => {
                return Err(DxCacheError::Network(error.to_string()))
            }
        };
        if !(200..300).contains(&status) {
            return Err(dx_http_error(status, &body));
        }
        if looks_like_html(&body) {
            return Err(DxCacheError::WrongUrl);
        }
        parse_spots(&body)
    }
}

/// Parse a DX cache response into spots.
///
/// Accepts both the legacy top-level array and the v2 `{"data": [...]}`
/// envelope. Malformed individual spots are skipped rather than failing the
/// whole batch.
pub fn parse_spots(body: &str) -> Result<Vec<DxSpot>, DxCacheError> {
    if body.trim().is_empty() {
        return Ok(Vec::new());
    }
    let value: Value =
        serde_json::from_str(body).map_err(|e| DxCacheError::InvalidResponse(e.to_string()))?;
    let items = if let Some(items) = value.as_array() {
        items
    } else if let Some(items) = value.get("data").and_then(Value::as_array) {
        items
    } else {
        return Err(DxCacheError::InvalidResponse(
            "expected an array of spots".into(),
        ));
    };
    Ok(items.iter().filter_map(spot_from_value).collect())
}

fn spot_from_value(value: &Value) -> Option<DxSpot> {
    if !value.is_object() {
        return None;
    }
    let spotted = string_field(value, "spotted");
    if spotted.is_empty() {
        return None;
    }
    let frequency_hz = frequency_hz(value.get("frequency")?)?;
    if frequency_hz == 0 {
        return None;
    }

    let dxcc_spotted = value.get("dxcc_spotted").filter(|v| v.is_object());
    let dxcc_spotter = value.get("dxcc_spotter").filter(|v| v.is_object());
    let add = value.get("add").filter(|v| v.is_object());

    let nested_str = |obj: Option<&Value>, key: &str| -> String {
        obj.and_then(|o| o.get(key))
            .map(value_to_string)
            .unwrap_or_default()
    };

    let entity = {
        let primary = nested_str(dxcc_spotted, "entity");
        if primary.is_empty() {
            nested_str(add, "entity")
        } else {
            primary
        }
    };
    let continent = {
        let primary = nested_str(dxcc_spotted, "cont");
        if primary.is_empty() {
            let dx = nested_str(add, "dxcont");
            if dx.is_empty() {
                nested_str(add, "decont")
            } else {
                dx
            }
        } else {
            primary
        }
    };
    let dxcc_id = {
        let primary = nested_str(dxcc_spotted, "dxcc_id");
        if primary.is_empty() {
            nested_str(add, "dxcc_id")
        } else {
            primary
        }
    };
    let spotter_continent = {
        let primary = nested_str(dxcc_spotter, "cont");
        if primary.is_empty() {
            nested_str(add, "decont")
        } else {
            primary
        }
    };
    let is_contest = dxcc_spotted
        .and_then(|o| o.get("isContest"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    Some(DxSpot {
        spotted,
        spotter: string_field(value, "spotter"),
        frequency_hz,
        message: string_field(value, "message"),
        source: string_field(value, "source"),
        band: string_field(value, "band"),
        mode: string_field(value, "mode"),
        submode: string_field(value, "submode"),
        when_unix: value
            .get("when")
            .and_then(Value::as_str)
            .and_then(parse_iso8601_utc),
        entity,
        continent,
        spotter_continent,
        flag: nested_str(dxcc_spotted, "flag"),
        dxcc_id,
        pota_ref: nested_str(dxcc_spotted, "pota_ref"),
        sota_ref: nested_str(dxcc_spotted, "sota_ref"),
        iota_ref: nested_str(dxcc_spotted, "iota_ref"),
        wwff_ref: nested_str(dxcc_spotted, "wwff_ref"),
        is_contest,
        contest_name: nested_str(dxcc_spotted, "contestName"),
    })
}

fn frequency_hz(value: &Value) -> Option<u64> {
    let raw = value
        .as_f64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<f64>().ok()))?;
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    // DXClusterAPI reports kHz. Treat values below 1 MHz as kHz so both the
    // cache and any future Hz-based source normalize to Hz. This matches
    // Wavelog's own `frequency < 1_000_000 => kHz` heuristic.
    let hz = if raw < 1_000_000.0 { raw * 1000.0 } else { raw };
    Some(hz.round() as u64)
}

fn string_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .map(value_to_string)
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn value_to_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        Value::Bool(true) => "true".to_string(),
        _ => String::new(),
    }
}

/// Parse an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SS[.fff][Z|±HH:MM]`)
/// into Unix seconds. Returns `None` for malformed input.
pub fn parse_iso8601_utc(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.len() < 19 || !text.is_ascii() {
        return None;
    }
    let bytes = text.as_bytes();
    let digit = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = &text[range];
        if part.chars().all(|c| c.is_ascii_digit()) {
            part.parse::<i64>().ok()
        } else {
            None
        }
    };

    if bytes[4] != b'-' || bytes[7] != b'-' || bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    if !matches!(bytes[10], b'T' | b't' | b' ') {
        return None;
    }

    let year = digit(0..4)?;
    let month = digit(5..7)?;
    let day = digit(8..10)?;
    let hour = digit(11..13)?;
    let minute = digit(14..16)?;
    let second = digit(17..19)?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }

    let mut rest = &text[19..];
    // Skip fractional seconds.
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction
            .bytes()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if digits == 0 {
            return None;
        }
        rest = &fraction[digits..];
    }

    // Timezone offset: Z, ±HH:MM, ±HHMM, or +HH. Missing means UTC.
    let offset_secs = if rest.is_empty() || rest.eq_ignore_ascii_case("z") {
        0
    } else {
        let sign = match rest.as_bytes()[0] {
            b'+' => 1i64,
            b'-' => -1i64,
            _ => return None,
        };
        let rest = &rest[1..];
        let (hours_text, minutes_text) = if let Some((h, m)) = rest.split_once(':') {
            (h, m)
        } else if rest.len() == 4 {
            (&rest[..2], &rest[2..])
        } else if rest.len() == 2 {
            (rest, "00")
        } else {
            return None;
        };
        let hours = hours_text.parse::<i64>().ok()?;
        let minutes = minutes_text.parse::<i64>().ok()?;
        if hours > 23 || minutes > 59 {
            return None;
        }
        sign * (hours * 3600 + minutes * 60)
    };

    let days = days_from_civil(year, month as u32, day as u32);
    let total = days * 86_400 + hour * 3600 + minute * 60 + second - offset_secs;
    u64::try_from(total).ok()
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's
/// algorithm).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month = month as i64;
    let day = day as i64;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn validate_url(url: &str) -> Result<(), DxCacheError> {
    if url.is_empty() {
        return Err(DxCacheError::InvalidUrl("URL is empty".into()));
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(DxCacheError::InvalidUrl(
            "expected a URL starting with http:// or https://".into(),
        ));
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(DxCacheError::InvalidUrl(
            "expected a URL starting with http:// or https://".into(),
        ));
    }
    let host = rest.split('/').next().unwrap_or_default();
    if host.is_empty() {
        return Err(DxCacheError::InvalidUrl("missing host".into()));
    }
    if url.chars().any(char::is_whitespace) {
        return Err(DxCacheError::InvalidUrl(
            "URL must not contain whitespace".into(),
        ));
    }
    Ok(())
}

fn looks_like_html(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("<html") || lower.contains("<!doctype")
}

fn dx_http_error(status: u16, body: &str) -> DxCacheError {
    if looks_like_html(body) {
        return DxCacheError::WrongUrl;
    }
    let message = if let Ok(json) = serde_json::from_str::<Value>(body) {
        json.get("error")
            .and_then(Value::as_str)
            .or_else(|| json.get("message").and_then(Value::as_str))
            .or_else(|| json.get("reason").and_then(Value::as_str))
            .map(str::to_string)
            .unwrap_or_else(|| body.trim().chars().take(200).collect())
    } else if body.trim().is_empty() {
        "request failed".to_string()
    } else {
        body.trim().chars().take(200).collect()
    };
    DxCacheError::Http { status, message }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    #[test]
    fn parses_legacy_array_and_enriched_fields() {
        let body = r#"[
            {
                "spotter": "SV2BZQ",
                "spotted": "OE1HLB",
                "frequency": 14075.8,
                "message": "FT8 -14 dB",
                "when": "2026-12-17T09:05:13.813Z",
                "source": "DXFUN",
                "band": "20m",
                "mode": "digi",
                "submode": "FT8",
                "dxcc_spotter": {"cont": "EU"},
                "dxcc_spotted": {
                    "cont": "EU",
                    "entity": "Austria",
                    "flag": "🇦🇹",
                    "dxcc_id": "206",
                    "pota_ref": "OE-0001",
                    "isContest": false
                }
            },
            {"spotted": "BAD", "frequency": "nope"},
            {"frequency": 14025, "spotted": ""}
        ]"#;
        let spots = parse_spots(body).unwrap();
        assert_eq!(spots.len(), 1);
        let spot = &spots[0];
        assert_eq!(spot.spotted, "OE1HLB");
        assert_eq!(spot.spotter, "SV2BZQ");
        assert_eq!(spot.frequency_hz, 14_075_800);
        assert_eq!(spot.entity, "Austria");
        assert_eq!(spot.continent, "EU");
        assert_eq!(spot.spotter_continent, "EU");
        assert_eq!(spot.dxcc_id, "206");
        assert_eq!(spot.pota_ref, "OE-0001");
        assert_eq!(spot.submode, "FT8");
        assert_eq!(spot.when_unix, Some(1_797_498_313));
    }

    #[test]
    fn parses_v2_envelope_and_add_fallback() {
        let body = r#"{
            "status": "success",
            "data": [{
                "spotter": "F5EAN",
                "spotted": "HB9G",
                "frequency": 14027,
                "message": "up1",
                "when": "2023-07-20T05:10:05.589Z",
                "add": {"decont": "EU", "dxcont": "EU", "entity": "SWITZERLAND"}
            }]
        }"#;
        let spots = parse_spots(body).unwrap();
        assert_eq!(spots.len(), 1);
        let spot = &spots[0];
        assert_eq!(spot.frequency_hz, 14_027_000);
        assert_eq!(spot.entity, "SWITZERLAND");
        assert_eq!(spot.continent, "EU");
        assert_eq!(spot.spotter_continent, "EU");
        assert!(spot.when_unix.is_some());
    }

    #[test]
    fn frequency_units_normalize_to_hz() {
        assert_eq!(frequency_hz(&Value::from(14250)), Some(14_250_000));
        assert_eq!(frequency_hz(&Value::from(14075.8)), Some(14_075_800));
        assert_eq!(frequency_hz(&Value::from("7074")), Some(7_074_000));
        assert_eq!(frequency_hz(&Value::from(144_174_000)), Some(144_174_000));
        assert_eq!(frequency_hz(&Value::from(0)), None);
        assert_eq!(frequency_hz(&Value::from("abc")), None);
    }

    #[test]
    fn parses_iso8601_timestamps() {
        assert_eq!(parse_iso8601_utc("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_iso8601_utc("2024-01-01T00:00:00Z"),
            Some(1_704_067_200)
        );
        // Same instant expressed with a +01:00 offset.
        assert_eq!(
            parse_iso8601_utc("2024-01-01T01:00:00+01:00"),
            Some(1_704_067_200)
        );
        assert_eq!(
            parse_iso8601_utc("2024-01-01T00:00:00.123456Z"),
            Some(1_704_067_200)
        );
        assert_eq!(parse_iso8601_utc("2024-13-01T00:00:00Z"), None);
        assert_eq!(parse_iso8601_utc("not a date"), None);
    }

    #[test]
    fn derives_country_code_from_flag_emoji() {
        assert_eq!(flag_country_code("🇦🇹").as_deref(), Some("AT"));
        assert_eq!(flag_country_code("🇺🇸").as_deref(), Some("US"));
        assert_eq!(flag_country_code("🇯🇵").as_deref(), Some("JP"));
        assert_eq!(flag_country_code(""), None);
        assert_eq!(flag_country_code("AT"), None);
        assert_eq!(flag_country_code("🇦"), None);
        assert_eq!(flag_country_code("🇦🇹🇺🇸"), None);
    }

    fn tag_flag(letters: &str) -> String {
        let mut flag = String::from("🏴");
        for letter in letters.chars() {
            flag.push(char::from_u32(0xE0000 + letter as u32).unwrap());
        }
        flag.push('\u{E007F}');
        flag
    }

    #[test]
    fn derives_subdivision_code_from_tag_flag() {
        assert_eq!(
            flag_country_code(&tag_flag("gbsct")).as_deref(),
            Some("GB-SCT")
        );
        assert_eq!(
            flag_country_code(&tag_flag("gbeng")).as_deref(),
            Some("GB-ENG")
        );
        assert_eq!(
            flag_country_code(&tag_flag("esct")).as_deref(),
            Some("ES-CT")
        );
        assert_eq!(flag_country_code("🏴"), None);
        assert_eq!(flag_country_code("🏴abc"), None);
    }

    #[test]
    fn spot_age_saturates_for_future_timestamps() {
        let spot = DxSpot {
            spotted: "DL1ABC".into(),
            spotter: String::new(),
            frequency_hz: 14_074_000,
            message: String::new(),
            source: String::new(),
            band: "20m".into(),
            mode: "digi".into(),
            submode: "FT8".into(),
            when_unix: Some(100),
            entity: String::new(),
            continent: String::new(),
            spotter_continent: String::new(),
            flag: String::new(),
            dxcc_id: String::new(),
            pota_ref: String::new(),
            sota_ref: String::new(),
            iota_ref: String::new(),
            wwff_ref: String::new(),
            is_contest: false,
            contest_name: String::new(),
        };
        assert_eq!(spot.age_secs(160), Some(60));
        assert_eq!(spot.age_secs(50), Some(0));
    }

    #[test]
    fn fetches_spots_from_cache() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
            let mut data = Vec::new();
            let mut chunk = [0u8; 1024];
            while !data.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => data.extend_from_slice(&chunk[..n]),
                }
            }
            let text = String::from_utf8_lossy(&data);
            let request_line = text.lines().next().unwrap_or("").to_string();
            let _ = tx.send(request_line);
            let body = r#"[{"spotter":"W1AW","spotted":"DL1ABC","frequency":14074,"when":"2026-12-17T09:00:00Z"}]"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        });

        let client = DxCacheClient::new(format!("http://127.0.0.1:{port}/dxcache/")).unwrap();
        assert_eq!(
            client.base_url(),
            format!("http://127.0.0.1:{port}/dxcache")
        );
        let spots = client.fetch_spots("20m").unwrap();
        assert_eq!(spots.len(), 1);
        assert_eq!(spots[0].spotted, "DL1ABC");
        let request_line = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(request_line, "GET /dxcache/spots/20m HTTP/1.1");
    }

    #[test]
    fn validates_cache_urls() {
        assert!(DxCacheClient::new("dxc.wavelog.org/dxcache").is_err());
        assert!(DxCacheClient::new("ftp://dxc.wavelog.org/dxcache").is_err());
        assert!(DxCacheClient::new("").is_err());
        assert!(DxCacheClient::new("https://dxc.wavelog.org/dxcache").is_ok());
    }
}
