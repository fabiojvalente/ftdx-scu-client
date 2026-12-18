//! Shortwave broadcast schedule support.
//!
//! Fetches the freely distributable [EiBi](http://www.eibispace.de/) CSV
//! schedule (`sked-{season}.csv`), normalizes broadcast entries and filters
//! them to the stations currently on air at a given UTC time. EiBi publishes a
//! new schedule at the start of each broadcast season (A = summer, B = winter),
//! so the default URL carries a `{season}` placeholder that is resolved from
//! the current date on every fetch.
//!
//! Only voice broadcast entries are exposed: utility stations (persistence
//! code 90+), inactive entries, and non-broadcast service codes (`-CW`, `-TS`,
//! `-HF`, ...) are skipped.

pub mod codes;

use std::io::Read;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use thiserror::Error;

/// Errors returned by the EiBi schedule client, with user-facing messages.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SwlError {
    #[error("invalid SWL schedule configuration: {0}")]
    Config(String),
    #[error("invalid SWL schedule URL: {0}")]
    InvalidUrl(String),
    #[error("SWL schedule returned an HTML page — check the schedule URL")]
    WrongUrl,
    #[error("SWL schedule returned HTTP {status}: {message}")]
    Http { status: u16, message: String },
    #[error("invalid SWL schedule response: {0}")]
    InvalidResponse(String),
    #[error("SWL schedule request failed: {0}")]
    Network(String),
}

/// One shortwave broadcast entry from the EiBi schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwStation {
    /// Frequency in Hz (EiBi lists kHz, sometimes with a tenth of a kHz).
    pub frequency_hz: u64,
    /// Start time in minutes after 00:00 UTC (0..1440).
    pub start_min: u16,
    /// End time in minutes after 00:00 UTC (0..1440; `1440` is 24:00).
    pub end_min: u16,
    /// Days of operation: bit 0 = Monday ... bit 6 = Sunday.
    pub days_mask: u8,
    /// Human-readable days label (`Daily`, `Irregular`, `Mo-Fr`, ...).
    pub days_label: String,
    /// ITU country code of the station's home country.
    pub country: String,
    /// Station / broadcaster name.
    pub station: String,
    /// Raw EiBi language code (may be a comma-separated list).
    pub language: String,
    /// Raw EiBi target-area code (or ITU country code).
    pub target: String,
    /// Raw transmitter-site code.
    pub site: String,
    /// Partial-season validity start (month, day), when EiBi gives one.
    pub valid_from: Option<(u8, u8)>,
    /// Partial-season validity end (month, day), when EiBi gives one.
    pub valid_to: Option<(u8, u8)>,
}

impl SwStation {
    /// Frequency in kHz as a float for display.
    pub fn frequency_khz(&self) -> f64 {
        self.frequency_hz as f64 / 1000.0
    }

    /// Shortwave broadcast meter band label (`49m`, ...), or `Other`.
    pub fn band(&self) -> &'static str {
        band_for_hz(self.frequency_hz)
    }

    /// Human-readable language name(s) for the raw EiBi language code.
    pub fn language_label(&self) -> String {
        let raw = self.language.trim();
        if raw.is_empty() {
            return "—".to_string();
        }
        let mut names = Vec::new();
        for part in raw.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let name = codes::language_name(part).unwrap_or(part);
            if !names.iter().any(|existing| existing == name) {
                names.push(name.to_string());
            }
        }
        if names.is_empty() {
            raw.to_string()
        } else {
            names.join(" / ")
        }
    }

    /// Human-readable country name for the station's ITU code.
    pub fn country_label(&self) -> &str {
        let raw = self.country.trim();
        if raw.is_empty() {
            return "—";
        }
        codes::country_name(raw).unwrap_or(raw)
    }

    /// Human-readable target area (falling back to an ITU country name).
    pub fn target_label(&self) -> String {
        let raw = self.target.trim();
        if raw.is_empty() {
            return "—".to_string();
        }
        if let Some(name) = codes::target_name(raw) {
            return name.to_string();
        }
        if let Some(name) = codes::country_name(raw) {
            return name.to_string();
        }
        raw.to_string()
    }

    /// Whether this entry is on air and valid at the given Unix timestamp.
    pub fn is_on_air_at(&self, unix_secs: u64) -> bool {
        let (weekday, minute) = utc_weekday_minute(unix_secs);
        if !self.valid_on(unix_secs) {
            return false;
        }
        let active_day = if self.end_min <= self.start_min {
            // Overnight schedule: the day code refers to the day the broadcast
            // starts. After midnight we are still on the previous day's entry.
            if minute >= self.start_min {
                Some(weekday)
            } else if minute < self.end_min {
                Some((weekday + 6) % 7)
            } else {
                None
            }
        } else if minute >= self.start_min && minute < self.end_min {
            Some(weekday)
        } else {
            None
        };
        active_day.is_some_and(|day| self.days_mask & (1 << day) != 0)
    }

    fn valid_on(&self, unix_secs: u64) -> bool {
        let (Some(from), Some(to)) = (self.valid_from, self.valid_to) else {
            return true;
        };
        let (_, month, day) = utc_date(unix_secs);
        let current = month_day_ordinal(month, day);
        let from = month_day_ordinal(from.0, from.1);
        let to = month_day_ordinal(to.0, to.1);
        if from <= to {
            current >= from && current <= to
        } else {
            // Range crosses the new year (e.g. Oct 25 - Mar 27).
            current >= from || current <= to
        }
    }
}

/// Parsed EiBi schedule for one broadcast season.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwSchedule {
    /// Resolved season code (e.g. `b26`).
    pub season: String,
    /// Broadcast entries in the schedule file.
    pub stations: Vec<SwStation>,
}

/// Shortwave broadcast meter bands, in ascending frequency order.
pub const SW_BANDS: &[(&str, u64, u64)] = &[
    ("120m", 2_300_000, 2_500_000),
    ("90m", 3_200_000, 3_400_000),
    ("75m", 3_900_000, 4_050_000),
    ("60m", 4_700_000, 5_100_000),
    ("49m", 5_800_000, 6_300_000),
    ("41m", 7_200_000, 7_600_000),
    ("31m", 9_300_000, 9_995_000),
    ("25m", 11_500_000, 12_200_000),
    ("22m", 13_500_000, 13_900_000),
    ("19m", 15_000_000, 15_900_000),
    ("16m", 17_400_000, 17_995_000),
    ("15m", 18_800_000, 19_100_000),
    ("13m", 21_450_000, 21_995_000),
    ("11m", 25_500_000, 26_200_000),
];

/// Meter band label for a frequency in Hz.
pub fn band_for_hz(hz: u64) -> &'static str {
    for (label, lo, hi) in SW_BANDS {
        if hz >= *lo && hz <= *hi {
            return label;
        }
    }
    "Other"
}

/// Current Unix timestamp in seconds.
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// EiBi season code for a Unix timestamp (`a26` summer, `b26` winter).
///
/// Broadcast seasons change on the last Sunday of March (A) and the last
/// Sunday of October (B). The year in the code is the year the season starts,
/// so January/February of 2027 still resolve to `b26`.
pub fn season_code(unix_secs: u64) -> String {
    let (year, month, day) = utc_date(unix_secs);
    let day = day as u32;
    let (letter, season_year) = match month {
        1 | 2 => ('b', year - 1),
        3 => {
            if day < last_sunday(year, 3) {
                ('b', year - 1)
            } else {
                ('a', year)
            }
        }
        4..=9 => ('a', year),
        10 => {
            if day < last_sunday(year, 10) {
                ('a', year)
            } else {
                ('b', year)
            }
        }
        11 | 12 => ('b', year),
        _ => ('b', year),
    };
    format!("{letter}{:02}", season_year.rem_euclid(100))
}

/// Replace the `{season}` placeholder in a schedule URL template.
pub fn resolve_schedule_url(template: &str, unix_secs: u64) -> String {
    template.trim().replace("{season}", &season_code(unix_secs))
}

/// Blocking EiBi schedule client. Cloneable; the inner ureq agent pools
/// connections.
#[derive(Clone)]
pub struct SwScheduleClient {
    template_url: String,
    agent: ureq::Agent,
}

impl SwScheduleClient {
    /// Validate the URL template and create a client. The default template is
    /// `http://www.eibispace.de/dx/sked-{season}.csv`.
    pub fn new(template_url: impl Into<String>) -> Result<Self, SwlError> {
        let template_url = template_url.into().trim().to_string();
        validate_template(&template_url)?;
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(20))
            .build();
        Ok(Self {
            template_url,
            agent,
        })
    }

    /// The URL template this client uses.
    pub fn template_url(&self) -> &str {
        &self.template_url
    }

    /// Resolved schedule URL for a Unix timestamp.
    pub fn schedule_url_at(&self, unix_secs: u64) -> String {
        resolve_schedule_url(&self.template_url, unix_secs)
    }

    /// Fetch and parse the current season's schedule.
    pub fn fetch(&self) -> Result<SwSchedule, SwlError> {
        let now = unix_now();
        let season = season_code(now);
        let url = self.schedule_url_at(now);
        let response = self
            .agent
            .get(&url)
            .set("Accept", "text/csv, text/plain")
            .set("User-Agent", "scu-app");
        let (status, bytes) = match response.call() {
            Ok(response) => {
                let status = response.status();
                let mut bytes = Vec::new();
                response
                    .into_reader()
                    .read_to_end(&mut bytes)
                    .map_err(|e| SwlError::Network(e.to_string()))?;
                (status, bytes)
            }
            Err(ureq::Error::Status(status, response)) => {
                let body = response.into_string().unwrap_or_default();
                (status, body.into_bytes())
            }
            Err(ureq::Error::Transport(error)) => return Err(SwlError::Network(error.to_string())),
        };
        if !(200..300).contains(&status) {
            return Err(swl_http_error(status, &bytes));
        }
        let text = decode_latin1(&bytes);
        if looks_like_html(&text) {
            return Err(SwlError::WrongUrl);
        }
        let stations = parse_schedule(&bytes)?;
        Ok(SwSchedule { season, stations })
    }
}

/// Parse an EiBi `sked-*.csv` file (Latin-1, semicolon separated).
pub fn parse_schedule(bytes: &[u8]) -> Result<Vec<SwStation>, SwlError> {
    let text = decode_latin1(bytes);
    let mut stations = Vec::new();
    for (index, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        if index == 0 && line.starts_with("kHz:") {
            continue;
        }
        if let Some(station) = parse_station_line(line) {
            stations.push(station);
        }
    }
    if stations.is_empty() {
        return Err(SwlError::InvalidResponse(
            "no shortwave broadcast entries found".into(),
        ));
    }
    Ok(stations)
}

fn parse_station_line(line: &str) -> Option<SwStation> {
    let mut fields = line.split(';');
    let freq_khz: f64 = fields.next()?.trim().parse().ok()?;
    if !freq_khz.is_finite() {
        return None;
    }
    let frequency_hz = (freq_khz * 1000.0).round() as u64;
    if !(2_300_000..=30_000_000).contains(&frequency_hz) {
        return None;
    }
    // Keep only channels inside the international shortwave broadcast meter
    // bands. EiBi also carries maritime, aeronautical and fixed-service
    // utility channels in the gaps outside these bands; those would swamp the
    // broadcast table with hundreds of unrelated entries.
    if band_for_hz(frequency_hz) == "Other" {
        return None;
    }
    let time = fields.next()?.trim();
    let days_raw = fields.next()?.trim();
    let country = fields.next()?.trim();
    let station = fields.next()?.trim();
    let language = fields.next()?.trim().to_string();
    let target = fields.next()?.trim();
    let site = fields.next()?.trim();
    let persistence = fields.next().unwrap_or("").trim();
    let start_date = fields.next().unwrap_or("").trim();
    let end_date = fields.next().unwrap_or("").trim();

    let persistence: i32 = if persistence.is_empty() {
        1
    } else {
        persistence.parse().ok()?
    };
    // Utility (90+), inactive (8), and non-voice service entries are not
    // useful as a shortwave broadcast tuning list.
    if persistence >= 90 || persistence == 8 || language.starts_with('-') {
        return None;
    }
    if station.is_empty() {
        return None;
    }
    let (start_min, end_min) = parse_time_range(time)?;
    let (days_mask, days_label) = parse_days(days_raw)?;
    let (valid_from, valid_to) = if persistence == 6 {
        (parse_ddmm(start_date), parse_ddmm(end_date))
    } else {
        (None, None)
    };

    Some(SwStation {
        frequency_hz,
        start_min,
        end_min,
        days_mask,
        days_label,
        country: country.to_string(),
        station: station.to_string(),
        language,
        target: target.to_string(),
        site: site.to_string(),
        valid_from,
        valid_to,
    })
}

fn parse_time_range(text: &str) -> Option<(u16, u16)> {
    let (start_text, end_text) = text.trim().split_once('-')?;
    let start = parse_hhmm(start_text, false)?;
    let end = parse_hhmm(end_text, true)?;
    if start >= 1440 || end > 1440 || start == end {
        return None;
    }
    Some((start, end))
}

fn parse_hhmm(text: &str, allow_2400: bool) -> Option<u16> {
    let text = text.trim();
    if text.len() != 4 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: u16 = text[..2].parse().ok()?;
    let minutes: u16 = text[2..].parse().ok()?;
    if minutes > 59 {
        return None;
    }
    if hours == 24 {
        if allow_2400 && minutes == 0 {
            return Some(1440);
        }
        return None;
    }
    if hours > 23 {
        return None;
    }
    Some(hours * 60 + minutes)
}

fn parse_days(raw: &str) -> Option<(u8, String)> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Some((0b0111_1111, "Daily".to_string()));
    }
    if raw.eq_ignore_ascii_case("irr") {
        return Some((0b0111_1111, "Irregular".to_string()));
    }
    let mut mask = 0u8;
    for part in raw.split(',') {
        parse_day_part(part.trim(), &mut mask)?;
    }
    if mask == 0 {
        return None;
    }
    Some((mask, raw.to_string()))
}

fn parse_day_part(part: &str, mask: &mut u8) -> Option<()> {
    if part.is_empty() {
        return None;
    }
    if part.bytes().all(|b| (b'1'..=b'7').contains(&b)) {
        for byte in part.bytes() {
            *mask |= 1 << (byte - b'1');
        }
        return Some(());
    }
    if let Some((left, right)) = part.split_once('-') {
        let start = day_index(left)?;
        let end = day_index(right)?;
        let mut day = start;
        loop {
            *mask |= 1 << day;
            if day == end {
                break;
            }
            day = (day + 1) % 7;
        }
        return Some(());
    }
    if let Some(day) = day_index(part) {
        *mask |= 1 << day;
        return Some(());
    }
    // Concatenated day names such as `SaSu` or `MoWe`.
    if part.len() >= 4 && part.len().is_multiple_of(2) && part.is_ascii() {
        let bytes = part.as_bytes();
        let mut any = false;
        for chunk in bytes.chunks(2) {
            let name = std::str::from_utf8(chunk).ok()?;
            *mask |= 1 << day_index(name)?;
            any = true;
        }
        if any {
            return Some(());
        }
    }
    None
}

/// Monday = 0 ... Sunday = 6.
fn day_index(name: &str) -> Option<u8> {
    Some(match name {
        "Mo" => 0,
        "Tu" => 1,
        "We" => 2,
        "Th" => 3,
        "Fr" => 4,
        "Sa" => 5,
        "Su" => 6,
        _ => return None,
    })
}

/// Parse an EiBi date in `DDMM` form (e.g. `0401` = 4 January) into
/// `(month, day)`.
fn parse_ddmm(text: &str) -> Option<(u8, u8)> {
    let digits: String = text.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() < 4 {
        return None;
    }
    let day: u8 = digits[..2].parse().ok()?;
    let month: u8 = digits[2..4].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some((month, day))
}

fn decode_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&byte| char::from(byte)).collect()
}

fn validate_template(template: &str) -> Result<(), SwlError> {
    if template.is_empty() {
        return Err(SwlError::InvalidUrl("URL is empty".into()));
    }
    let candidate = template.replace("{season}", "b26");
    let Some((scheme, rest)) = candidate.split_once("://") else {
        return Err(SwlError::InvalidUrl(
            "expected a URL starting with http:// or https://".into(),
        ));
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(SwlError::InvalidUrl(
            "expected a URL starting with http:// or https://".into(),
        ));
    }
    let host = rest.split('/').next().unwrap_or_default();
    if host.is_empty() {
        return Err(SwlError::InvalidUrl("missing host".into()));
    }
    if candidate.chars().any(char::is_whitespace) {
        return Err(SwlError::InvalidUrl(
            "URL must not contain whitespace".into(),
        ));
    }
    Ok(())
}

fn looks_like_html(text: &str) -> bool {
    let lower = text.trim_start().to_ascii_lowercase();
    lower.starts_with("<!doctype") || lower.starts_with("<html")
}

fn swl_http_error(status: u16, bytes: &[u8]) -> SwlError {
    let body = decode_latin1(bytes);
    if looks_like_html(&body) {
        return SwlError::WrongUrl;
    }
    let message = body.trim().chars().take(200).collect::<String>();
    let message = if message.is_empty() {
        "request failed".to_string()
    } else {
        message
    };
    SwlError::Http { status, message }
}

/// UTC date `(year, month, day)` for Unix seconds.
pub fn utc_date(unix_secs: u64) -> (i32, u8, u8) {
    let days = (unix_secs / 86_400) as i64;
    let (year, month, day) = civil_from_days(days);
    (year, month as u8, day as u8)
}

/// UTC weekday (Monday = 0 ... Sunday = 6) and minute of day.
pub fn utc_weekday_minute(unix_secs: u64) -> (u8, u16) {
    let days = (unix_secs / 86_400) as i64;
    // 1970-01-01 was a Thursday (Monday = 0 -> 3).
    let weekday = (days + 3).rem_euclid(7) as u8;
    let minute = ((unix_secs % 86_400) / 60) as u16;
    (weekday, minute)
}

fn days_in_month(year: i32, month: u8) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

fn last_sunday(year: i32, month: u8) -> u32 {
    let last_day = days_in_month(year, month);
    let days = days_from_civil(year, month, last_day);
    let weekday = (days + 3).rem_euclid(7) as u32; // Monday = 0
    let back = (weekday + 1) % 7;
    last_day - back
}

fn month_day_ordinal(month: u8, day: u8) -> u16 {
    const CUMULATIVE: [u16; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let month = month.clamp(1, 12) as usize;
    CUMULATIVE[month - 1] + u16::from(day)
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(year: i32, month: u8, day: u32) -> i64 {
    let year = i64::from(year);
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month = i64::from(month);
    let day = i64::from(day);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i32, i32, i32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = year + if month <= 2 { 1 } else { 0 };
    (year as i32, month as i32, day as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn station_line(line: &str) -> SwStation {
        parse_station_line(line).expect("valid station line")
    }

    fn utc_ts(year: i32, month: u8, day: u32, hour: u64, minute: u64) -> u64 {
        days_from_civil(year, month, day) as u64 * 86_400 + hour * 3600 + minute * 60
    }

    #[test]
    fn parses_and_normalizes_a_broadcast_line() {
        let line = "6070;1200-1300;Mo-Sa;ROU;Radio Bukarest;D;ROU;;2;;[0126]";
        let station = station_line(line);
        assert_eq!(station.frequency_hz, 6_070_000);
        assert_eq!(station.frequency_khz(), 6070.0);
        assert_eq!(station.start_min, 12 * 60);
        assert_eq!(station.end_min, 13 * 60);
        assert_eq!(station.days_mask, 0b0011_1111);
        assert_eq!(station.days_label, "Mo-Sa");
        assert_eq!(station.country, "ROU");
        assert_eq!(station.station, "Radio Bukarest");
        assert_eq!(station.language_label(), "German");
        assert_eq!(station.target_label(), "Romania");
        assert_eq!(station.band(), "49m");
    }

    #[test]
    fn skips_utility_inactive_and_non_broadcast_entries() {
        assert!(parse_station_line("5100;0000-2400;;USA;WBCQ;E;NAm;;1;;").is_some());
        assert!(parse_station_line("2500;0000-2400;;HWA;WWVH;-TS;USA;a;1;;").is_none());
        assert!(parse_station_line("11175;0000-2400;;USA;USAF HFDL;-HF;Glo;;1;;").is_none());
        assert!(parse_station_line("5000;0000-2400;;USA;Utility;E;NAm;;91;;").is_none());
        assert!(parse_station_line("5000;0000-2400;;USA;Inactive;E;NAm;;8;;").is_none());
        assert!(parse_station_line("549;0000-0900;;CHN;CNR5;M;TWN;pt;1;;").is_none());
        // Out-of-band maritime/utility channels are not broadcast bands.
        assert!(parse_station_line("6900;0000-2400;;USA;Pirate;E;NAm;;1;;").is_none());
    }

    #[test]
    fn parses_days_formats() {
        assert_eq!(parse_days("").unwrap().0, 0b0111_1111);
        assert_eq!(parse_days("irr").unwrap().1, "Irregular");
        assert_eq!(parse_days("156").unwrap().0, 0b0011_0001);
        assert_eq!(parse_days("Mo,Fr").unwrap().0, 0b0001_0001);
        assert_eq!(parse_days("Mo-Fr").unwrap().0, 0b0001_1111);
        assert_eq!(parse_days("We-Mo").unwrap().0, 0b0111_1101);
        assert_eq!(parse_days("SaSu").unwrap().0, 0b0110_0000);
        assert!(parse_days("alt").is_none());
        assert!(parse_days("24Dec").is_none());
        assert!(parse_days("1.Sa").is_none());
    }

    #[test]
    fn on_air_respects_time_day_and_overnight_wrap() {
        // Thursday 2026-12-17 23:55 UTC.
        let thursday_late = utc_ts(2026, 12, 17, 23, 55);
        let (weekday, minute) = utc_weekday_minute(thursday_late);
        assert_eq!(weekday, 3);
        assert_eq!(minute, 23 * 60 + 55);

        let evening = station_line("6070;2200-0100;Th;R Test;E;Eu;;1;;");
        assert!(evening.is_on_air_at(thursday_late));
        // Friday 00:30 belongs to Thursday's overnight entry.
        let friday_early = thursday_late + 35 * 60;
        assert!(evening.is_on_air_at(friday_early));
        // Friday 23:00 does not.
        assert!(!evening.is_on_air_at(thursday_late + 24 * 3600));

        let daytime = station_line("6070;1200-1300;Th;R Test;E;Eu;;1;;");
        assert!(!daytime.is_on_air_at(thursday_late));
        let thursday_noon = utc_ts(2026, 12, 17, 12, 30);
        assert!(daytime.is_on_air_at(thursday_noon));
    }

    #[test]
    fn partial_season_dates_are_honoured() {
        let station = station_line("5845;0000-0030;;CLN;Test;E;Eu;;6;0511;2703");
        assert_eq!(station.valid_from, Some((11, 5)));
        assert_eq!(station.valid_to, Some((3, 27)));
        // April is outside Nov 5 - Mar 27.
        assert!(!station.is_on_air_at(utc_ts(2027, 4, 1, 0, 10)));
        // December and January are inside.
        assert!(station.is_on_air_at(utc_ts(2026, 12, 17, 0, 10)));
        assert!(station.is_on_air_at(utc_ts(2027, 1, 15, 0, 10)));
    }

    #[test]
    fn season_codes_follow_last_sunday_switches() {
        // 2026-03-28 (day before last Sunday) -> b25.
        assert_eq!(season_code(utc_ts(2026, 3, 28, 0, 0)), "b25");
        // 2026-03-29 (last Sunday of March) -> a26.
        assert_eq!(season_code(utc_ts(2026, 3, 29, 0, 0)), "a26");
        // 2026-10-24 -> a26; 2026-10-25 -> b26.
        assert_eq!(season_code(utc_ts(2026, 10, 24, 0, 0)), "a26");
        assert_eq!(season_code(utc_ts(2026, 10, 25, 0, 0)), "b26");
        // January 2027 still belongs to winter 2026/2027.
        assert_eq!(season_code(utc_ts(2027, 1, 15, 0, 0)), "b26");
    }

    #[test]
    fn parses_latin1_and_resolves_template() {
        let bytes = b"kHz:75;Time(UTC):93;Days:59;ITU:49;Station:201;Lng:49;Target:62;Remarks:135;P:35;Start:60;Stop:60;\r\n6090;0000-2400;;B;R\xe1dio Clube do Par\xe1;P;B;s;1;;\r\n";
        let stations = parse_schedule(bytes).unwrap();
        assert_eq!(stations.len(), 1);
        assert_eq!(stations[0].station, "Rádio Clube do Pará");
        assert_eq!(stations[0].band(), "49m");
        assert_eq!(
            resolve_schedule_url(
                "http://www.eibispace.de/dx/sked-{season}.csv",
                utc_ts(2026, 12, 17, 0, 0)
            ),
            "http://www.eibispace.de/dx/sked-b26.csv"
        );
    }

    #[test]
    fn classifies_meter_bands() {
        assert_eq!(band_for_hz(6_070_000), "49m");
        assert_eq!(band_for_hz(9_580_000), "31m");
        assert_eq!(band_for_hz(15_420_000), "19m");
        assert_eq!(band_for_hz(26_200_000), "11m");
        assert_eq!(band_for_hz(2_310_000), "120m");
        assert_eq!(band_for_hz(5_200_000), "Other");
    }

    #[test]
    fn validates_schedule_url_templates() {
        assert!(SwScheduleClient::new("www.eibispace.de/dx/sked-{season}.csv").is_err());
        assert!(SwScheduleClient::new("ftp://www.eibispace.de/dx/sked-{season}.csv").is_err());
        assert!(SwScheduleClient::new("").is_err());
        let client = SwScheduleClient::new("http://www.eibispace.de/dx/sked-{season}.csv").unwrap();
        assert!(client
            .schedule_url_at(utc_ts(2026, 12, 17, 0, 0))
            .ends_with("/sked-b26.csv"));
    }
}
