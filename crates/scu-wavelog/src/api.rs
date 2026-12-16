//! Outbound Wavelog HTTP client.
//!
//! Supports both Wavelog API generations:
//! * legacy v1 keys (`POST /api/radio`, key in the JSON body)
//! * v2 `wl2_…` tokens (`POST /api/v2/radio`, `Authorization: Bearer …`)
//!
//! Selection is automatic from the token prefix, mirroring Wavelog Gate.

use std::time::Duration;

use serde_json::{json, Value};
use thiserror::Error;

use crate::mode::mode_to_wavelog;
use crate::snapshot::WavelogRadioSnapshot;

/// Configuration for one Wavelog connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WavelogConfig {
    /// Full Wavelog URL including `/index.php`, without a trailing slash.
    pub url: String,
    /// v1 API key or v2 `wl2_…` token.
    pub key: String,
    /// Radio name used to upsert the row in Wavelog's Hardware Interfaces.
    pub radio_name: String,
    /// Optional v1 CAT callback URL (v2 does not allow writing `cat_url`).
    pub cat_url: Option<String>,
}

impl WavelogConfig {
    /// `true` when the configured token is a Wavelog API v2 token.
    pub fn is_v2(&self) -> bool {
        self.key.starts_with("wl2_")
    }
}

/// Errors returned by the Wavelog client, with user-facing messages.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum WavelogError {
    #[error("invalid Wavelog configuration: {0}")]
    Config(String),
    #[error("invalid Wavelog URL: {0}")]
    InvalidUrl(String),
    #[error("Wavelog returned an HTML page — check that the URL includes /index.php")]
    WrongUrl,
    #[error("Wavelog returned HTTP {status}: {message}")]
    Http { status: u16, message: String },
    #[error("Wavelog token is missing the `{0}` scope")]
    MissingScope(String),
    #[error("invalid Wavelog response: {0}")]
    InvalidResponse(String),
    #[error("Wavelog request failed: {0}")]
    Network(String),
}

/// Token metadata returned by `GET /api/v2/token`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenInfo {
    pub name: String,
    pub owner: String,
    pub scopes: Vec<String>,
}

/// Blocking Wavelog API client. Cloneable so one instance can be shared with
/// background workers; ureq's agent pools connections internally.
#[derive(Clone)]
pub struct WavelogClient {
    cfg: WavelogConfig,
    agent: ureq::Agent,
}

impl WavelogClient {
    /// Validate the configuration and create a client.
    pub fn new(mut cfg: WavelogConfig) -> Result<Self, WavelogError> {
        cfg.url = cfg.url.trim().trim_end_matches('/').to_string();
        cfg.key = cfg.key.trim().to_string();
        cfg.radio_name = cfg.radio_name.trim().to_string();
        validate_url(&cfg.url)?;
        if cfg.key.is_empty() {
            return Err(WavelogError::Config("API key is empty".into()));
        }
        if cfg.radio_name.is_empty() {
            return Err(WavelogError::Config("radio name is empty".into()));
        }
        if cfg.radio_name.len() > 250 {
            return Err(WavelogError::Config(
                "radio name must be at most 250 characters".into(),
            ));
        }
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(5))
            .build();
        Ok(Self { cfg, agent })
    }

    /// The validated configuration this client uses.
    pub fn config(&self) -> &WavelogConfig {
        &self.cfg
    }

    /// Push a radio snapshot to Wavelog.
    pub fn update_radio(&self, snapshot: &WavelogRadioSnapshot) -> Result<(), WavelogError> {
        let payload = radio_payload(&self.cfg, snapshot);
        let url = if self.cfg.is_v2() {
            format!("{}/api/v2/radio", self.cfg.url)
        } else {
            format!("{}/api/radio", self.cfg.url)
        };
        let body = serde_json::to_string(&payload)
            .map_err(|e| WavelogError::Config(format!("could not encode payload: {e}")))?;
        let (status, response) = self.post_json(&url, &body, self.cfg.is_v2())?;
        if !(200..300).contains(&status) {
            return Err(http_error(status, &response));
        }
        if looks_like_html(&response) {
            return Err(WavelogError::WrongUrl);
        }
        if let Ok(json) = serde_json::from_str::<Value>(&response) {
            if let Some(message) = json_error_message(&json) {
                return Err(WavelogError::Http { status, message });
            }
        }
        Ok(())
    }

    /// Verify URL, authentication and (for v2) the `radio:write` scope.
    pub fn test_connection(&self) -> Result<String, WavelogError> {
        if self.cfg.is_v2() {
            let info = self.token_info()?;
            if !info.scopes.iter().any(|scope| scope == "radio:write") {
                return Err(WavelogError::MissingScope("radio:write".into()));
            }
            let name = if info.name.is_empty() {
                "v2 token".to_string()
            } else {
                format!("v2 token \"{}\"", info.name)
            };
            Ok(format!("Connected: {name} has radio:write"))
        } else {
            let url = format!("{}/api/version", self.cfg.url);
            let body = json!({ "key": self.cfg.key }).to_string();
            let (status, response) = self.post_json(&url, &body, false)?;
            if !(200..300).contains(&status) {
                return Err(http_error(status, &response));
            }
            if looks_like_html(&response) {
                return Err(WavelogError::WrongUrl);
            }
            let json: Value = serde_json::from_str(&response)
                .map_err(|e| WavelogError::InvalidResponse(e.to_string()))?;
            if let Some(message) = json_error_message(&json) {
                return Err(WavelogError::Http { status, message });
            }
            let version = json
                .get("version")
                .and_then(Value::as_str)
                .unwrap_or("unknown version");
            Ok(format!("Connected: Wavelog {version}"))
        }
    }

    /// Fetch v2 token metadata (`GET /api/v2/token`). v2 tokens only.
    pub fn token_info(&self) -> Result<TokenInfo, WavelogError> {
        if !self.cfg.is_v2() {
            return Err(WavelogError::Config(
                "token info is only available for v2 tokens".into(),
            ));
        }
        let url = format!("{}/api/v2/token", self.cfg.url);
        let (status, response) = self.get_json(&url, true)?;
        if !(200..300).contains(&status) {
            return Err(http_error(status, &response));
        }
        if looks_like_html(&response) {
            return Err(WavelogError::WrongUrl);
        }
        let json: Value = serde_json::from_str(&response)
            .map_err(|e| WavelogError::InvalidResponse(e.to_string()))?;
        if let Some(message) = json_error_message(&json) {
            return Err(WavelogError::Http { status, message });
        }
        let data = json
            .get("data")
            .ok_or_else(|| WavelogError::InvalidResponse("missing data field".into()))?;
        let name = data
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let owner = data
            .get("owner")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let scopes = data
            .get("scopes")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        Ok(TokenInfo {
            name,
            owner,
            scopes,
        })
    }

    fn get_json(&self, url: &str, bearer: bool) -> Result<(u16, String), WavelogError> {
        let mut req = self
            .agent
            .get(url)
            .set("Accept", "application/json")
            .set("User-Agent", "scu-app");
        if bearer {
            req = req.set("Authorization", &format!("Bearer {}", self.cfg.key));
        }
        match req.call() {
            Ok(response) => {
                let status = response.status();
                let text = response
                    .into_string()
                    .map_err(|e| WavelogError::Network(e.to_string()))?;
                Ok((status, text))
            }
            Err(ureq::Error::Status(status, response)) => {
                let text = response.into_string().unwrap_or_default();
                Ok((status, text))
            }
            Err(ureq::Error::Transport(error)) => Err(WavelogError::Network(error.to_string())),
        }
    }

    fn post_json(
        &self,
        url: &str,
        body: &str,
        bearer: bool,
    ) -> Result<(u16, String), WavelogError> {
        let mut req = self
            .agent
            .post(url)
            .set("Accept", "application/json")
            .set("Content-Type", "application/json")
            .set("User-Agent", "scu-app");
        if bearer {
            req = req.set("Authorization", &format!("Bearer {}", self.cfg.key));
        }
        match req.send_string(body) {
            Ok(response) => {
                let status = response.status();
                let text = response
                    .into_string()
                    .map_err(|e| WavelogError::Network(e.to_string()))?;
                Ok((status, text))
            }
            Err(ureq::Error::Status(status, response)) => {
                let text = response.into_string().unwrap_or_default();
                Ok((status, text))
            }
            Err(ureq::Error::Transport(error)) => Err(WavelogError::Network(error.to_string())),
        }
    }
}

/// Build the JSON payload for `/api/radio` (v1) or `/api/v2/radio` (v2).
pub fn radio_payload(cfg: &WavelogConfig, snapshot: &WavelogRadioSnapshot) -> Value {
    let mut payload = json!({
        "radio": cfg.radio_name,
        "frequency": snapshot.tx_frequency_hz,
        "mode": mode_to_wavelog(snapshot.tx_mode),
    });
    let obj = payload
        .as_object_mut()
        .expect("radio payload is always a JSON object");
    if snapshot.power_w > 0 {
        obj.insert("power".into(), json!(snapshot.power_w));
    }
    if let Some(freq) = snapshot.rx_frequency_hz {
        obj.insert("frequency_rx".into(), json!(freq));
        if let Some(mode) = snapshot.rx_mode {
            obj.insert("mode_rx".into(), json!(mode_to_wavelog(mode)));
        }
    }
    if cfg.is_v2() {
        // v2 authenticates via the Authorization header and does not accept
        // cat_url through the API.
    } else {
        obj.insert("key".into(), json!(cfg.key));
        if let Some(cat_url) = &cfg.cat_url {
            obj.insert("cat_url".into(), json!(cat_url));
        }
    }
    payload
}

fn validate_url(url: &str) -> Result<(), WavelogError> {
    if url.is_empty() {
        return Err(WavelogError::InvalidUrl("URL is empty".into()));
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(WavelogError::InvalidUrl(
            "expected a URL starting with http:// or https://".into(),
        ));
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(WavelogError::InvalidUrl(
            "expected a URL starting with http:// or https://".into(),
        ));
    }
    let host = rest.split('/').next().unwrap_or_default();
    if host.is_empty() {
        return Err(WavelogError::InvalidUrl("missing host".into()));
    }
    if url.chars().any(char::is_whitespace) {
        return Err(WavelogError::InvalidUrl(
            "URL must not contain whitespace".into(),
        ));
    }
    Ok(())
}

fn looks_like_html(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("<html") || lower.contains("<!doctype")
}

fn json_error_message(json: &Value) -> Option<String> {
    if let Some(error) = json.get("error") {
        if !error.is_null() {
            if let Some(message) = error.get("message").and_then(Value::as_str) {
                if !message.is_empty() {
                    return Some(message.to_string());
                }
            }
            if let Some(code) = error.get("code").and_then(Value::as_str) {
                return Some(code.to_string());
            }
            return Some(error.to_string());
        }
    }
    let status = json.get("status").and_then(Value::as_str).unwrap_or("");
    if status.eq_ignore_ascii_case("failed") || status.eq_ignore_ascii_case("error") {
        if let Some(reason) = json.get("reason").and_then(Value::as_str) {
            if !reason.is_empty() {
                return Some(reason.to_string());
            }
        }
        if let Some(message) = json.get("message").and_then(Value::as_str) {
            if !message.is_empty() {
                return Some(message.to_string());
            }
        }
        return Some(status.to_string());
    }
    None
}

fn http_error(status: u16, body: &str) -> WavelogError {
    if looks_like_html(body) {
        return WavelogError::WrongUrl;
    }
    let message = if let Ok(json) = serde_json::from_str::<Value>(body) {
        json_error_message(&json)
            .or_else(|| {
                json.get("reason")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .or_else(|| {
                json.get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| body.trim().chars().take(200).collect())
    } else if body.trim().is_empty() {
        "request failed".to_string()
    } else {
        body.trim().chars().take(200).collect()
    };
    WavelogError::Http { status, message }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scu_cat::Mode;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    struct Captured {
        request_line: String,
        headers: String,
        body: String,
    }

    /// One-request HTTP server that captures the request and replies with a
    /// fixed status/body.
    fn one_shot_server(status: u16, response: &'static str) -> (String, mpsc::Receiver<Captured>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
            let mut data = Vec::new();
            let mut chunk = [0u8; 2048];
            let mut header_end = None;
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        data.extend_from_slice(&chunk[..n]);
                        if header_end.is_none() {
                            header_end = data
                                .windows(4)
                                .position(|window| window == b"\r\n\r\n")
                                .map(|pos| pos + 4);
                        }
                        if let Some(end) = header_end {
                            let header_text = String::from_utf8_lossy(&data[..end]);
                            let content_length = header_text
                                .lines()
                                .find_map(|line| {
                                    let (name, value) = line.split_once(':')?;
                                    name.eq_ignore_ascii_case("content-length")
                                        .then(|| value.trim().parse::<usize>().ok())
                                        .flatten()
                                })
                                .unwrap_or(0);
                            if data.len() >= end + content_length {
                                break;
                            }
                        }
                    }
                }
            }
            let text = String::from_utf8_lossy(&data).into_owned();
            let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
            let request_line = head.lines().next().unwrap_or("").to_string();
            let _ = tx.send(Captured {
                request_line,
                headers: head.to_ascii_lowercase(),
                body: body.to_string(),
            });
            let reply = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                response.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        });
        (format!("http://127.0.0.1:{port}/index.php"), rx)
    }

    fn cfg(key: &str) -> WavelogConfig {
        WavelogConfig {
            url: "https://log.example.com/index.php".into(),
            key: key.into(),
            radio_name: "SCU-TEST".into(),
            cat_url: Some("http://127.0.0.1:54321".into()),
        }
    }

    fn simplex() -> WavelogRadioSnapshot {
        WavelogRadioSnapshot {
            tx_frequency_hz: 14_225_000,
            tx_mode: Mode::Usb,
            rx_frequency_hz: None,
            rx_mode: None,
            power_w: 100,
        }
    }

    fn split() -> WavelogRadioSnapshot {
        WavelogRadioSnapshot {
            tx_frequency_hz: 7_100_000,
            tx_mode: Mode::Lsb,
            rx_frequency_hz: Some(7_074_000),
            rx_mode: Some(Mode::DataU),
            power_w: 50,
        }
    }

    #[test]
    fn validates_url_and_identity() {
        assert!(WavelogClient::new(WavelogConfig {
            url: "log.example.com".into(),
            ..cfg("wl-test")
        })
        .is_err());
        assert!(WavelogClient::new(WavelogConfig {
            url: "ftp://log.example.com".into(),
            ..cfg("wl-test")
        })
        .is_err());
        assert!(WavelogClient::new(WavelogConfig {
            url: "https://log.example.com/index.php".into(),
            key: "  ".into(),
            ..cfg("wl-test")
        })
        .is_err());
        assert!(WavelogClient::new(WavelogConfig {
            url: "https://log.example.com/index.php".into(),
            radio_name: "".into(),
            ..cfg("wl-test")
        })
        .is_err());
        let client = WavelogClient::new(cfg("wl-test")).unwrap();
        assert_eq!(client.config().url, "https://log.example.com/index.php");
    }

    #[test]
    fn detects_v2_tokens() {
        assert!(cfg("wl2_abc").is_v2());
        assert!(!cfg("wl_abc").is_v2());
    }

    #[test]
    fn v1_payload_has_key_and_cat_url() {
        let payload = radio_payload(&cfg("wl-test"), &simplex());
        assert_eq!(payload["key"], "wl-test");
        assert_eq!(payload["radio"], "SCU-TEST");
        assert_eq!(payload["frequency"], 14_225_000);
        assert_eq!(payload["mode"], "USB");
        assert_eq!(payload["power"], 100);
        assert_eq!(payload["cat_url"], "http://127.0.0.1:54321");
        assert!(payload.get("frequency_rx").is_none());
        assert!(payload.get("mode_rx").is_none());
    }

    #[test]
    fn v2_payload_uses_header_auth_and_no_cat_url() {
        let payload = radio_payload(&cfg("wl2_abc"), &split());
        assert!(payload.get("key").is_none());
        assert!(payload.get("cat_url").is_none());
        assert_eq!(payload["radio"], "SCU-TEST");
        // `frequency`/`mode` are the TX side in split, matching Wavelog.
        assert_eq!(payload["frequency"], 7_100_000);
        assert_eq!(payload["mode"], "LSB");
        assert_eq!(payload["frequency_rx"], 7_074_000);
        assert_eq!(payload["mode_rx"], "USB-D");
        assert_eq!(payload["power"], 50);
    }

    #[test]
    fn zero_power_is_omitted() {
        let mut snap = simplex();
        snap.power_w = 0;
        let payload = radio_payload(&cfg("wl-test"), &snap);
        assert!(payload.get("power").is_none());
    }

    #[test]
    fn classifies_html_as_wrong_url() {
        assert!(matches!(
            http_error(404, "<!DOCTYPE html><html>...</html>"),
            WavelogError::WrongUrl
        ));
    }

    #[test]
    fn extracts_wavelog_error_messages() {
        assert_eq!(
            http_error(
                401,
                r#"{"status":"failed","reason":"missing or invalid api key"}"#
            )
            .to_string(),
            "Wavelog returned HTTP 401: missing or invalid api key"
        );
        assert_eq!(
            http_error(
                403,
                r#"{"error":{"code":"insufficient_scope","message":"Token lacks radio:write"}}"#
            )
            .to_string(),
            "Wavelog returned HTTP 403: Token lacks radio:write"
        );
    }

    #[test]
    fn pushes_v1_radio_state() {
        let (url, rx) = one_shot_server(200, r#"{"status":"success"}"#);
        let client = WavelogClient::new(WavelogConfig {
            url,
            ..cfg("wl-test")
        })
        .unwrap();
        client.update_radio(&simplex()).unwrap();
        let captured = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(captured.request_line, "POST /index.php/api/radio HTTP/1.1");
        let body: Value = serde_json::from_str(&captured.body).unwrap();
        assert_eq!(body["key"], "wl-test");
        assert_eq!(body["radio"], "SCU-TEST");
        assert_eq!(body["frequency"], 14_225_000);
        assert_eq!(body["mode"], "USB");
        assert_eq!(body["cat_url"], "http://127.0.0.1:54321");
    }

    #[test]
    fn pushes_v2_radio_state_with_bearer_auth() {
        let (url, rx) = one_shot_server(201, r#"{"data":{"id":1}}"#);
        let client = WavelogClient::new(WavelogConfig {
            url,
            ..cfg("wl2_test")
        })
        .unwrap();
        client.update_radio(&split()).unwrap();
        let captured = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            captured.request_line,
            "POST /index.php/api/v2/radio HTTP/1.1"
        );
        assert!(
            captured.headers.contains("authorization: bearer wl2_test"),
            "{}",
            captured.headers
        );
        let body: Value = serde_json::from_str(&captured.body).unwrap();
        assert!(body.get("key").is_none());
        assert!(body.get("cat_url").is_none());
        assert_eq!(body["frequency"], 7_100_000);
        assert_eq!(body["frequency_rx"], 7_074_000);
        assert_eq!(body["mode_rx"], "USB-D");
    }

    #[test]
    fn reports_http_error_body() {
        let (url, rx) = one_shot_server(401, r#"{"status":"failed","reason":"missing api key"}"#);
        let client = WavelogClient::new(WavelogConfig {
            url,
            ..cfg("wl-test")
        })
        .unwrap();
        let error = client.update_radio(&simplex()).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Wavelog returned HTTP 401: missing api key"
        );
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
    }

    #[test]
    fn v2_connection_test_checks_radio_write_scope() {
        let (url, rx) = one_shot_server(
            200,
            r#"{"data":{"name":"desktop","owner":"me","scopes":["radio:read"]}}"#,
        );
        let client = WavelogClient::new(WavelogConfig {
            url,
            ..cfg("wl2_test")
        })
        .unwrap();
        let error = client.test_connection().unwrap_err();
        assert_eq!(error, WavelogError::MissingScope("radio:write".into()));
        let captured = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            captured.request_line,
            "GET /index.php/api/v2/token HTTP/1.1"
        );
        assert!(captured.headers.contains("authorization: bearer wl2_test"));

        let (url, rx) = one_shot_server(
            200,
            r#"{"data":{"name":"desktop","owner":"me","scopes":["radio:write"]}}"#,
        );
        let client = WavelogClient::new(WavelogConfig {
            url,
            ..cfg("wl2_test")
        })
        .unwrap();
        let message = client.test_connection().unwrap();
        assert!(message.contains("radio:write"), "{message}");
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
    }

    #[test]
    fn v1_connection_test_uses_version_endpoint() {
        let (url, rx) = one_shot_server(200, r#"{"status":"ok","version":"3.2.1"}"#);
        let client = WavelogClient::new(WavelogConfig {
            url,
            ..cfg("wl-test")
        })
        .unwrap();
        let message = client.test_connection().unwrap();
        assert_eq!(message, "Connected: Wavelog 3.2.1");
        let captured = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            captured.request_line,
            "POST /index.php/api/version HTTP/1.1"
        );
        let body: Value = serde_json::from_str(&captured.body).unwrap();
        assert_eq!(body["key"], "wl-test");
    }
}
