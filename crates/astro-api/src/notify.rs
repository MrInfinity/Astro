//! Alerts beyond the open web page: an ntfy topic (phone push via the ntfy app) and/or a
//! generic JSON webhook. Both need internet, so at a dark site they simply fail quietly and the
//! in-page alerts (sound, vibration) remain the primary channel.
//!
//! Settings live in `<data-dir>/notify.json` and are edited through `GET/PUT /settings/notify`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{ApiError, AppState};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct NtfyConfig {
    /// Server base URL, e.g. `https://ntfy.sh`.
    pub server: String,
    pub topic: String,
    /// Access token for protected topics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WebhookConfig {
    pub url: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct NotifyConfig {
    #[serde(default)]
    pub ntfy: Option<NtfyConfig>,
    #[serde(default)]
    pub webhook: Option<WebhookConfig>,
    /// Lowest level forwarded: `info`, `warning` or `critical`.
    #[serde(default = "default_level")]
    pub min_level: String,
}

fn default_level() -> String {
    "warning".into()
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self { ntfy: None, webhook: None, min_level: default_level() }
    }
}

fn rank(level: &str) -> u8 {
    match level {
        "critical" | "error" => 2,
        "warning" | "warn" => 1,
        _ => 0,
    }
}

impl NotifyConfig {
    fn validate(&self) -> Result<(), String> {
        let url_ok = |u: &str| u.starts_with("http://") || u.starts_with("https://");
        if let Some(n) = &self.ntfy {
            if !url_ok(&n.server) {
                return Err("ntfy server must start with http:// or https://".into());
            }
            if n.topic.is_empty() || !n.topic.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                return Err("ntfy topic must be letters, digits, - or _".into());
            }
        }
        if let Some(w) = &self.webhook
            && !url_ok(&w.url)
        {
            return Err("webhook URL must start with http:// or https://".into());
        }
        if !matches!(self.min_level.as_str(), "info" | "warning" | "critical") {
            return Err("min_level must be info, warning or critical".into());
        }
        Ok(())
    }
}

/// Notification settings plus the forwarding task.
pub struct Notifier {
    path: PathBuf,
    config: RwLock<NotifyConfig>,
}

impl Notifier {
    pub fn open(path: &Path) -> std::io::Result<Arc<Self>> {
        let config = match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => NotifyConfig::default(),
            Err(e) => return Err(e),
        };
        Ok(Arc::new(Self { path: path.to_owned(), config: RwLock::new(config) }))
    }

    pub fn config(&self) -> NotifyConfig {
        self.config.read().expect("notify lock").clone()
    }

    fn set(&self, c: NotifyConfig) -> std::io::Result<()> {
        if let Some(d) = self.path.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(&self.path, serde_json::to_vec_pretty(&c).expect("serialize"))?;
        *self.config.write().expect("notify lock") = c;
        Ok(())
    }

    /// Send one message to every configured channel; returns per-channel errors.
    pub fn send(&self, title: &str, message: &str, level: &str, data: &Value) -> Vec<String> {
        let c = self.config();
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(10)))
                .http_status_as_error(true)
                .build(),
        );
        let mut errors = Vec::new();
        if let Some(n) = &c.ntfy {
            let url = format!("{}/{}", n.server.trim_end_matches('/'), n.topic);
            let priority = match rank(level) {
                2 => "5",
                1 => "4",
                _ => "3",
            };
            let mut req =
                agent.post(&url).header("Title", title).header("Priority", priority).header("Tags", "telescope");
            if let Some(t) = &n.token {
                req = req.header("Authorization", &format!("Bearer {t}"));
            }
            if let Err(e) = req.send(message) {
                errors.push(format!("ntfy: {e}"));
            }
        }
        if let Some(w) = &c.webhook {
            let body =
                json!({ "source": "astro-app", "title": title, "message": message, "level": level, "data": data });
            if let Err(e) = agent.post(&w.url).header("Content-Type", "application/json").send(body.to_string()) {
                errors.push(format!("webhook: {e}"));
            }
        }
        errors
    }

    /// Forward `alert` events (and sequence finish/failure) from the event bus.
    pub fn spawn(self: &Arc<Self>, state: &Arc<AppState>) {
        let mut rx = state.events.subscribe();
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                let text = match rx.recv().await {
                    Ok(t) => t,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                };
                let Some((title, message, level, data)) = to_notification(&text) else { continue };
                let c = me.config();
                if (c.ntfy.is_none() && c.webhook.is_none()) || rank(&level) < rank(&c.min_level) {
                    continue;
                }
                let me = me.clone();
                tokio::task::spawn_blocking(move || {
                    for e in me.send(&title, &message, &level, &data) {
                        tracing::debug!("alert not delivered: {e}");
                    }
                });
            }
        });
    }
}

/// Map an event envelope to (title, message, level, data).
fn to_notification(text: &str) -> Option<(String, String, String, Value)> {
    let v: Value = serde_json::from_str(text).ok()?;
    let data = v.get("data").cloned().unwrap_or(Value::Null);
    match v.get("type")?.as_str()? {
        "alert" => {
            let level = data.get("level").and_then(Value::as_str).unwrap_or("warning").to_owned();
            let message = data.get("message").and_then(Value::as_str).unwrap_or("alert").to_owned();
            let kind = data.get("kind").and_then(Value::as_str).unwrap_or("alert").replace('_', " ");
            Some((format!("astro-app: {kind}"), message, level, data))
        }
        _ => None,
    }
}

async fn get_config(State(s): State<Arc<AppState>>) -> Result<Json<NotifyConfig>, ApiError> {
    Ok(Json(notifier(&s)?.config()))
}

async fn put_config(
    State(s): State<Arc<AppState>>,
    crate::auth::Peer(peer): crate::auth::Peer,
    headers: axum::http::HeaderMap,
    Json(c): Json<NotifyConfig>,
) -> Result<Json<NotifyConfig>, ApiError> {
    // Changing where alerts go is for the laptop's owner, not any paired phone.
    crate::auth::local_only(&s, peer, &headers)?;
    c.validate().map_err(|e| ApiError(StatusCode::BAD_REQUEST, e))?;
    let n = notifier(&s)?;
    n.set(c).map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("saving notify settings: {e}")))?;
    Ok(Json(n.config()))
}

async fn test(State(s): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let n = notifier(&s)?.clone();
    if n.config().ntfy.is_none() && n.config().webhook.is_none() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "no ntfy topic or webhook configured".into()));
    }
    let errors = tokio::task::spawn_blocking(move || {
        n.send("astro-app test", "Test alert from astro-app: notifications work.", "warning", &Value::Null)
    })
    .await
    .unwrap_or_else(|e| vec![e.to_string()]);
    Ok(Json(json!({ "ok": errors.is_empty(), "errors": errors })))
}

fn notifier(s: &AppState) -> Result<&Arc<Notifier>, ApiError> {
    s.notifier.get().ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "notifications are not enabled".into()))
}

pub(crate) fn routes() -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route("/settings/notify", get(get_config).put(put_config))
        .route("/settings/notify/test", post(test))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_alert_events() {
        let e = json!({ "type": "alert", "ts": "x", "data": { "level": "critical", "kind": "guide_star_lost", "message": "Star lost", "key": "k" } });
        let (title, msg, level, _) = to_notification(&e.to_string()).unwrap();
        assert_eq!(
            (title.as_str(), msg.as_str(), level.as_str()),
            ("astro-app: guide star lost", "Star lost", "critical")
        );
        assert!(to_notification(&json!({ "type": "log", "data": {} }).to_string()).is_none());
    }

    #[test]
    fn validates_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let n = Notifier::open(&dir.path().join("notify.json")).unwrap();
        assert_eq!(n.config(), NotifyConfig::default());
        let bad = NotifyConfig {
            ntfy: Some(NtfyConfig { server: "ntfy.sh".into(), topic: "x".into(), token: None }),
            ..Default::default()
        };
        assert!(bad.validate().is_err());
        let good = NotifyConfig {
            ntfy: Some(NtfyConfig { server: "https://ntfy.sh".into(), topic: "my-rig_42".into(), token: None }),
            ..Default::default()
        };
        good.validate().unwrap();
        n.set(good.clone()).unwrap();
        assert_eq!(Notifier::open(&dir.path().join("notify.json")).unwrap().config(), good);
    }

    #[test]
    fn webhook_receives_json() {
        // A one-shot local HTTP server standing in for the webhook.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut s, _) = listener.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut buf = vec![0u8; 8192];
            let mut got = Vec::new();
            while !String::from_utf8_lossy(&got).contains("\"source\"") {
                let n = s.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
            }
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            String::from_utf8_lossy(&got).into_owned()
        });
        let dir = tempfile::tempdir().unwrap();
        let n = Notifier::open(&dir.path().join("notify.json")).unwrap();
        n.set(NotifyConfig { webhook: Some(WebhookConfig { url }), ..Default::default() }).unwrap();
        let errors = n.send("t", "hello", "warning", &Value::Null);
        assert!(errors.is_empty(), "{errors:?}");
        let req = server.join().unwrap();
        assert!(req.starts_with("POST /hook"), "{req}");
        assert!(req.contains("\"message\":\"hello\""));
    }
}
