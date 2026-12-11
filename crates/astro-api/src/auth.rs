//! Device pairing and authentication.
//!
//! Requests from the laptop itself (loopback) are always trusted. Anything else needs a device
//! token, obtained by pairing: the laptop starts a pairing (`POST /pair/start`, loopback only),
//! shows a QR code with a one-time code, and the phone redeems it (`POST /pair`). The token is
//! returned in the body (for non-browser clients such as desktop sync) and set as an HttpOnly,
//! SameSite=Strict cookie so the browser sends it on every request, WebSocket and image.
//!
//! Only SHA-256 hashes of tokens are stored (`devices.json` in the data folder). There are no
//! accounts or passwords.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{ConnectInfo, FromRequestParts, Path as AxPath, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{ApiError, AppState};

/// Cookie that carries the device token.
pub const COOKIE: &str = "astro_device";
/// How long a pairing code stays valid.
const CODE_TTL: Duration = Duration::from_secs(10 * 60);
/// Wrong codes allowed before the pending pairing is cancelled.
const MAX_ATTEMPTS: u32 = 5;
/// Alphabet for pairing codes: no 0/O/1/I/L to avoid misreading.
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// A paired device (the token itself is never stored).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub token_sha256: String,
    pub created: String,
    #[serde(default)]
    pub last_seen: Option<String>,
}

/// The public view of a device.
#[derive(Clone, Debug, Serialize)]
pub struct DeviceView {
    pub id: String,
    pub name: String,
    pub created: String,
    pub last_seen: Option<String>,
}

impl From<&Device> for DeviceView {
    fn from(d: &Device) -> Self {
        Self { id: d.id.clone(), name: d.name.clone(), created: d.created.clone(), last_seen: d.last_seen.clone() }
    }
}

struct Pending {
    code: String,
    expires: Instant,
    failures: u32,
}

#[derive(Default)]
struct Inner {
    devices: Vec<Device>,
    pending: Option<Pending>,
    /// Last time each device's `last_seen` was persisted, to avoid a write per request.
    seen_written: std::collections::HashMap<String, Instant>,
}

/// Paired devices and the pending pairing code.
pub struct Auth {
    path: PathBuf,
    inner: Mutex<Inner>,
    /// Port and scheme the phone should use in the pairing URL.
    port: u16,
    tls: bool,
    /// SHA-256 fingerprint of the TLS certificate, shown next to the QR code.
    pub cert_fingerprint: Option<String>,
    /// SHA-256 fingerprint of the server certificate (pin this in desktop sync).
    pub server_fingerprint: Option<String>,
}

/// Who made a request.
#[derive(Clone, Debug)]
pub enum Caller {
    /// The laptop itself.
    Local,
    /// A paired device.
    Device(DeviceView),
}

impl Auth {
    /// Load (or start) the device list at `path`.
    pub fn open(path: &Path, port: u16, tls: bool) -> std::io::Result<Self> {
        let devices = match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{}: {e}", path.display()))
            })?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        Ok(Self {
            path: path.to_owned(),
            inner: Mutex::new(Inner { devices, ..Inner::default() }),
            port,
            tls,
            cert_fingerprint: None,
            server_fingerprint: None,
        })
    }

    fn save(&self, devices: &[Device]) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(devices).expect("devices serialize"))?;
        std::fs::rename(&tmp, &self.path)
    }

    /// Start a pairing; replaces any pending code.
    pub fn start(&self) -> (String, String) {
        let code = random_code(8);
        let expires_at = jiff::Timestamp::now()
            .checked_add(jiff::SignedDuration::try_from(CODE_TTL).expect("ttl"))
            .expect("timestamp")
            .to_string();
        let mut inner = self.inner.lock().expect("auth lock");
        inner.pending = Some(Pending { code: code.clone(), expires: Instant::now() + CODE_TTL, failures: 0 });
        (code, expires_at)
    }

    /// Cancel the pending pairing, if any.
    pub fn cancel(&self) {
        self.inner.lock().expect("auth lock").pending = None;
    }

    /// Redeem a pairing code: returns the new device and its token.
    pub fn redeem(&self, code: &str, name: &str) -> Result<(DeviceView, String), &'static str> {
        let code = normalize_code(code);
        let mut inner = self.inner.lock().expect("auth lock");
        let Some(p) = inner.pending.as_mut() else { return Err("no pairing in progress; start one on the laptop") };
        if Instant::now() > p.expires {
            inner.pending = None;
            return Err("pairing code expired; start a new one on the laptop");
        }
        if !constant_time_eq(code.as_bytes(), p.code.as_bytes()) {
            p.failures += 1;
            if p.failures >= MAX_ATTEMPTS {
                inner.pending = None;
                return Err("too many wrong codes; start a new pairing on the laptop");
            }
            return Err("wrong pairing code");
        }
        inner.pending = None;
        let token = random_hex(32);
        let name = name.trim();
        let device = Device {
            id: random_hex(6),
            name: if name.is_empty() { "Device".into() } else { name.chars().take(60).collect() },
            token_sha256: sha256_hex(token.as_bytes()),
            created: jiff::Timestamp::now().to_string(),
            last_seen: None,
        };
        inner.devices.push(device.clone());
        let devices = inner.devices.clone();
        drop(inner);
        if let Err(e) = self.save(&devices) {
            tracing::warn!("cannot save paired devices: {e}");
        }
        Ok((DeviceView::from(&device), token))
    }

    /// The device a token belongs to (and note it was seen).
    pub fn verify(&self, token: &str) -> Option<DeviceView> {
        let hash = sha256_hex(token.as_bytes());
        let mut inner = self.inner.lock().expect("auth lock");
        let idx = inner.devices.iter().position(|d| constant_time_eq(d.token_sha256.as_bytes(), hash.as_bytes()))?;
        let id = inner.devices[idx].id.clone();
        let stale = inner.seen_written.get(&id).is_none_or(|t| t.elapsed() > Duration::from_secs(60));
        if stale {
            inner.devices[idx].last_seen = Some(jiff::Timestamp::now().to_string());
            inner.seen_written.insert(id, Instant::now());
            let devices = inner.devices.clone();
            let view = DeviceView::from(&inner.devices[idx]);
            drop(inner);
            let _ = self.save(&devices);
            return Some(view);
        }
        Some(DeviceView::from(&inner.devices[idx]))
    }

    pub fn devices(&self) -> Vec<DeviceView> {
        self.inner.lock().expect("auth lock").devices.iter().map(DeviceView::from).collect()
    }

    /// Remove a device; true if it existed.
    pub fn revoke(&self, id: &str) -> bool {
        let mut inner = self.inner.lock().expect("auth lock");
        let before = inner.devices.len();
        inner.devices.retain(|d| d.id != id);
        let removed = inner.devices.len() != before;
        if removed {
            let devices = inner.devices.clone();
            drop(inner);
            let _ = self.save(&devices);
        }
        removed
    }

    fn scheme(&self) -> &'static str {
        if self.tls { "https" } else { "http" }
    }
}

/// LAN addresses a phone could reach this machine on (IPv4, not loopback), best guess first:
/// private ranges, with the Windows Mobile Hotspot address (192.168.137.1) ahead of others.
pub fn lan_addresses() -> Vec<IpAddr> {
    let found: Vec<(String, IpAddr)> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.is_loopback())
        .map(|i| (i.name.clone(), i.ip()))
        .collect();
    pick_lan_addresses(&found)
}

/// Host-only adapters of virtual machines and containers (Hyper-V / WSL, VirtualBox, VMware,
/// Docker, libvirt): a phone on the Wi-Fi can never reach these.
fn is_virtual_adapter(name: &str, ip: &IpAddr) -> bool {
    let n = name.to_ascii_lowercase();
    let by_name = ["vethernet", "virtualbox", "vmware", "docker", "wsl", "hyper-v"].iter().any(|p| n.contains(p))
        || ["vbox", "vmnet", "veth", "virbr", "br-"].iter().any(|p| n.starts_with(p));
    // VirtualBox's host-only network uses 192.168.56.0/24 by default (its adapter is just
    // "Ethernet 2" on Windows), Docker's bridge 172.17.0.0/16.
    let by_ip = matches!(ip, IpAddr::V4(v4) if v4.octets()[..3] == [192, 168, 56] || v4.octets()[..2] == [172, 17]);
    by_name || by_ip
}

/// IPv4 addresses a phone could use, best first: the Windows mobile hotspot (192.168.137.x),
/// then private LAN addresses. Virtual adapters are left out unless nothing else is left.
fn pick_lan_addresses(found: &[(String, IpAddr)]) -> Vec<IpAddr> {
    let usable: Vec<&(String, IpAddr)> = found
        .iter()
        .filter(|(_, ip)| matches!(ip, IpAddr::V4(v4) if !v4.is_link_local() && !v4.is_loopback()))
        .collect();
    let real: Vec<&(String, IpAddr)> = usable.iter().copied().filter(|(n, ip)| !is_virtual_adapter(n, ip)).collect();
    let mut ips: Vec<IpAddr> = if real.is_empty() { usable } else { real }.into_iter().map(|(_, ip)| *ip).collect();
    ips.sort_by_key(|ip| match ip {
        IpAddr::V4(v4) if v4.octets()[..3] == [192, 168, 137] => 0,
        IpAddr::V4(v4) if v4.is_private() => 1,
        _ => 2,
    });
    ips.dedup();
    ips
}

fn qr_svg(text: &str) -> Option<String> {
    let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M).ok()?;
    Some(
        code.render::<qrcode::render::svg::Color>()
            .min_dimensions(240, 240)
            .dark_color(qrcode::render::svg::Color("#000000"))
            .light_color(qrcode::render::svg::Color("#ffffff"))
            .build(),
    )
}

fn random_bytes(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("OS random source");
    b
}

fn random_hex(n: usize) -> String {
    random_bytes(n).iter().map(|b| format!("{b:02x}")).collect()
}

fn random_code(len: usize) -> String {
    // Rejection sampling keeps the distribution uniform.
    let limit = 256 - 256 % CODE_ALPHABET.len();
    let mut out = String::with_capacity(len);
    while out.len() < len {
        for b in random_bytes(len * 2) {
            if (b as usize) < limit && out.len() < len {
                out.push(CODE_ALPHABET[b as usize % CODE_ALPHABET.len()] as char);
            }
        }
    }
    out
}

fn normalize_code(code: &str) -> String {
    code.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_uppercase()).collect()
}

/// Show a code as `ABCD-EFGH`.
fn display_code(code: &str) -> String {
    let (a, b) = code.split_at(code.len() / 2);
    format!("{a}-{b}")
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn token_from(headers: &HeaderMap) -> Option<String> {
    if let Some(v) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok())
        && let Some(t) = v.strip_prefix("Bearer ")
    {
        return Some(t.trim().to_owned());
    }
    headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k == COOKIE).then(|| v.to_owned())
    })
}

/// Identify the caller of a request, or `None` when it is neither local nor paired.
pub(crate) fn identify(state: &AppState, peer: Option<SocketAddr>, headers: &HeaderMap) -> Option<Caller> {
    let Some(auth) = state.auth.get() else { return Some(Caller::Local) };
    if peer.is_some_and(|p| p.ip().is_loopback() || p.ip().to_canonical().is_loopback()) {
        return Some(Caller::Local);
    }
    token_from(headers).and_then(|t| auth.verify(&t)).map(Caller::Device)
}

/// API paths reachable without pairing.
fn is_public(path: &str) -> bool {
    matches!(path, "/api/v1/health" | "/api/v1/pair" | "/api/v1/pair/status" | "/api/v1/pair/ca.crt")
        || !path.starts_with("/api/")
}

/// Middleware: API requests must come from the laptop or a paired device. The web app itself
/// (HTML, JS, CSS) is public so a phone can load the pairing page.
pub(crate) async fn require(State(state): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    if state.auth.get().is_none() || is_public(req.uri().path()) {
        return next.run(req).await;
    }
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    match identify(&state, peer, req.headers()) {
        Some(_) => next.run(req).await,
        None => (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "this device is not paired; scan the pairing code on the laptop", "pairing_required": true })),
        )
            .into_response(),
    }
}

/// The remote address of a request, when the server recorded it.
pub(crate) struct Peer(pub Option<SocketAddr>);

impl<S: Send + Sync> FromRequestParts<S> for Peer {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(Peer(parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0)))
    }
}

fn caller(state: &AppState, peer: Option<SocketAddr>, headers: &HeaderMap) -> Option<Caller> {
    identify(state, peer, headers)
}

pub(crate) fn local_only(state: &AppState, peer: Option<SocketAddr>, headers: &HeaderMap) -> Result<(), ApiError> {
    match caller(state, peer, headers) {
        Some(Caller::Local) => Ok(()),
        _ => Err(ApiError(StatusCode::FORBIDDEN, "only the laptop running astrod can do this".into())),
    }
}

fn auth_of(state: &AppState) -> Result<&Auth, ApiError> {
    state.auth.get().ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "pairing is not enabled on this server".into()))
}

async fn status(State(s): State<Arc<AppState>>, Peer(peer): Peer, headers: HeaderMap) -> Json<Value> {
    let c = caller(&s, peer, &headers);
    Json(json!({
        "auth_enabled": s.auth.get().is_some(),
        "authorized": c.is_some(),
        "local": matches!(c, Some(Caller::Local)),
        "device": match c { Some(Caller::Device(d)) => serde_json::to_value(d).ok(), _ => None },
        "tls": s.auth.get().is_some_and(|a| a.tls),
        "cert_fingerprint": s.auth.get().and_then(|a| a.cert_fingerprint.clone()),
    }))
}

#[derive(Deserialize, Default)]
struct StartRequest {
    /// Address to put in the QR code (default: the best LAN address).
    #[serde(default)]
    host: Option<String>,
}

async fn start(
    State(s): State<Arc<AppState>>,
    Peer(peer): Peer,
    headers: HeaderMap,
    body: Option<Json<StartRequest>>,
) -> Result<Json<Value>, ApiError> {
    local_only(&s, peer, &headers)?;
    let auth = auth_of(&s)?;
    let (code, expires_at) = auth.start();
    let ips = lan_addresses();
    let mut hosts: Vec<String> = ips.iter().map(|ip| ip.to_string()).collect();
    if let Some(h) = body.and_then(|b| b.0.host).filter(|h| !h.trim().is_empty()) {
        hosts.retain(|x| x != &h);
        hosts.insert(0, h);
    }
    let urls: Vec<Value> = hosts
        .iter()
        .map(|h| {
            let url = format!("{}://{h}:{}/#/pair/{code}", auth.scheme(), auth.port);
            json!({ "host": h, "url": url, "qr_svg": qr_svg(&url) })
        })
        .collect();
    Ok(Json(json!({
        "code": display_code(&code),
        "expires_at": expires_at,
        "urls": urls,
        "tls": auth.tls,
        "cert_fingerprint": auth.cert_fingerprint,
        "server_fingerprint": auth.server_fingerprint,
        "lan_listening": s.lan,
    })))
}

async fn cancel(State(s): State<Arc<AppState>>, Peer(peer): Peer, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    local_only(&s, peer, &headers)?;
    auth_of(&s)?.cancel();
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct RedeemRequest {
    code: String,
    #[serde(default)]
    name: String,
}

async fn redeem(State(s): State<Arc<AppState>>, Json(r): Json<RedeemRequest>) -> Result<Response, ApiError> {
    let auth = auth_of(&s)?;
    let (device, token) = auth.redeem(&r.code, &r.name).map_err(|e| ApiError(StatusCode::FORBIDDEN, e.into()))?;
    s.publish("pair.completed", &device);
    // Ten years: the device stays paired until revoked on the laptop.
    let secure = if auth.tls { "; Secure" } else { "" };
    let cookie = format!("{COOKIE}={token}; Path=/; Max-Age=315360000; HttpOnly; SameSite=Strict{secure}");
    let mut resp = Json(json!({ "device": device, "token": token })).into_response();
    resp.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).expect("cookie header"));
    Ok(resp)
}

async fn list(
    State(s): State<Arc<AppState>>,
    Peer(peer): Peer,
    headers: HeaderMap,
) -> Result<Json<Vec<DeviceView>>, ApiError> {
    local_only(&s, peer, &headers)?;
    Ok(Json(auth_of(&s)?.devices()))
}

async fn revoke(
    State(s): State<Arc<AppState>>,
    Peer(peer): Peer,
    headers: HeaderMap,
    AxPath(id): AxPath<String>,
) -> Result<StatusCode, ApiError> {
    // The laptop can revoke any device; a device can unpair itself.
    match caller(&s, peer, &headers) {
        Some(Caller::Local) => {}
        Some(Caller::Device(d)) if d.id == id => {}
        _ => return Err(ApiError(StatusCode::FORBIDDEN, "only the laptop can remove other devices".into())),
    }
    if auth_of(&s)?.revoke(&id) {
        s.publish("pair.revoked", json!({ "id": id }));
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError(StatusCode::NOT_FOUND, format!("no paired device {id}")))
    }
}

async fn ca_cert(State(s): State<Arc<AppState>>) -> Result<Response, ApiError> {
    let pem = s.tls_ca_pem.get().ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "HTTPS is not enabled".into()))?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/x-x509-ca-cert"),
            (header::CONTENT_DISPOSITION, "attachment; filename=\"astro-app-ca.crt\""),
        ],
        pem.clone(),
    )
        .into_response())
}

pub(crate) fn routes() -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route("/pair", post(redeem))
        .route("/pair/status", get(status))
        .route("/pair/start", post(start))
        .route("/pair/cancel", post(cancel))
        .route("/pair/devices", get(list))
        .route("/pair/devices/{id}", delete(revoke))
        .route("/pair/ca.crt", get(ca_cert))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_addresses_skip_virtual_adapters() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let found = vec![
            ("Ethernet".to_string(), ip("192.168.1.156")),
            ("Ethernet 2".to_string(), ip("192.168.56.1")),
            ("vEthernet (Default Switch)".to_string(), ip("172.31.224.1")),
            ("docker0".to_string(), ip("172.17.0.1")),
            ("Local Area Connection* 10".to_string(), ip("192.168.137.1")),
            ("Wi-Fi".to_string(), ip("fe80::1")),
        ];
        assert_eq!(pick_lan_addresses(&found), vec![ip("192.168.137.1"), ip("192.168.1.156")]);
        // With only virtual adapters, keep them rather than offering nothing.
        assert_eq!(pick_lan_addresses(&found[1..2]), vec![ip("192.168.56.1")]);
    }

    #[test]
    fn codes_are_unambiguous_and_redeemable_once() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::open(&dir.path().join("devices.json"), 7600, false).unwrap();
        assert!(auth.redeem("ABCD-EFGH", "x").is_err(), "no pending pairing");
        let (code, _) = auth.start();
        assert_eq!(code.len(), 8);
        assert!(code.bytes().all(|b| CODE_ALPHABET.contains(&b)));
        let (dev, token) = auth.redeem(&display_code(&code).to_lowercase(), "Pixel").unwrap();
        assert_eq!(dev.name, "Pixel");
        assert!(auth.redeem(&code, "again").is_err(), "codes are single use");
        assert_eq!(auth.verify(&token).unwrap().id, dev.id);
        assert!(auth.verify("nope").is_none());
        // Persisted as a hash only.
        let saved = std::fs::read_to_string(dir.path().join("devices.json")).unwrap();
        assert!(!saved.contains(&token));
        let reopened = Auth::open(&dir.path().join("devices.json"), 7600, false).unwrap();
        assert!(reopened.verify(&token).is_some());
        assert!(reopened.revoke(&dev.id));
        assert!(reopened.verify(&token).is_none());
    }

    #[test]
    fn wrong_codes_cancel_the_pairing() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::open(&dir.path().join("devices.json"), 7600, false).unwrap();
        let (code, _) = auth.start();
        for _ in 0..MAX_ATTEMPTS {
            assert!(auth.redeem("ZZZZZZZZ", "x").is_err());
        }
        assert!(auth.redeem(&code, "x").is_err(), "pairing cancelled after too many failures");
    }

    #[test]
    fn token_from_bearer_or_cookie() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_static("a=b; astro_device=abc123"));
        assert_eq!(token_from(&h).as_deref(), Some("abc123"));
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer xyz"));
        assert_eq!(token_from(&h).as_deref(), Some("xyz"));
    }

    #[test]
    fn qr_is_svg() {
        assert!(qr_svg("http://192.168.137.1:7600/#/pair/ABCDEFGH").unwrap().contains("<svg"));
    }
}
