//! LensBridge signaling server.
//!
//! * Serves the phone web app (static files) over HTTP — put it behind a TLS
//!   reverse proxy (Caddy/nginx), Safari only allows camera access on HTTPS.
//! * `/ws`: pairs a PC ("host") with a phone ("guest") by a short room code and
//!   relays opaque messages between them. Everything after the PAKE is
//!   end-to-end encrypted; the server never sees the PIN, SDP or ICE candidates.
//! * Hands out STUN/TURN configuration (TURN REST API time-limited credentials).
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        ConnectInfo, State,
    },
    http::{header, HeaderMap, HeaderValue},
    response::IntoResponse,
    routing::get,
    Router,
};
use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use lb_protocol::{
    codes,
    signal::{ClientMsg, IceServer, ServerMsg},
    PROTOCOL_VERSION,
};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;
use tower_http::{services::ServeDir, set_header::SetResponseHeaderLayer};

mod ice;

/// Max join attempts per room code (each attempt = at most one online PIN guess).
const MAX_JOINS_PER_ROOM: u32 = 10;
/// Max join attempts per client IP per window.
const MAX_JOINS_PER_IP: u32 = 30;
const IP_WINDOW: Duration = Duration::from_secs(600);
/// Relay message budget per connection.
const RELAY_BURST: f64 = 200.0;
const RELAY_PER_SEC: f64 = 50.0;
const MAX_MSG: usize = 64 * 1024;
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const PING_EVERY: Duration = Duration::from_secs(20);

#[derive(Parser, Clone, Debug)]
#[command(version, about = "LensBridge signaling server")]
pub struct Config {
    /// Address to listen on.
    #[arg(long, env = "LB_LISTEN", default_value = "0.0.0.0:8080")]
    listen: SocketAddr,
    /// Directory with the phone web app.
    #[arg(long, env = "LB_WEB_DIR", default_value = "web")]
    web_dir: PathBuf,
    /// STUN URLs (comma separated).
    #[arg(long, env = "LB_STUN", value_delimiter = ',',
          default_value = "stun:stun.l.google.com:19302,stun:stun.cloudflare.com:3478")]
    stun: Vec<String>,
    /// TURN URLs (comma separated), e.g. turn:turn.example.com:3478?transport=udp,turns:turn.example.com:5349
    #[arg(long, env = "LB_TURN", value_delimiter = ',')]
    turn: Vec<String>,
    /// Shared secret configured in coturn (`static-auth-secret`).
    #[arg(long, env = "LB_TURN_SECRET")]
    turn_secret: Option<String>,
    /// Lifetime of TURN credentials in seconds.
    #[arg(long, env = "LB_TURN_TTL", default_value_t = 3600)]
    turn_ttl: u64,
    /// Trust X-Forwarded-For (only when running behind your own reverse proxy).
    #[arg(long, env = "LB_TRUST_PROXY", default_value_t = false)]
    trust_proxy: bool,
}

enum Out {
    Msg(ServerMsg),
    Close,
}
type Tx = mpsc::Sender<Out>;

struct Room {
    host_id: u64,
    host: Tx,
    guest: Option<(u64, Tx)>,
    joins: u32,
}

struct Bucket {
    start: Instant,
    count: u32,
}

pub struct AppState {
    cfg: Config,
    rooms: Mutex<HashMap<String, Room>>,
    ip_joins: Mutex<HashMap<IpAddr, Bucket>>,
    next_id: AtomicU64,
}

#[derive(Clone, PartialEq)]
enum Role {
    None,
    Host(String),
    Guest(String),
}

impl AppState {
    pub fn new(cfg: Config) -> Arc<Self> {
        Arc::new(Self {
            cfg,
            rooms: Mutex::new(HashMap::new()),
            ip_joins: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        })
    }

    fn ice_servers(&self) -> Vec<IceServer> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        ice::servers(&self.cfg.stun, &self.cfg.turn, self.cfg.turn_secret.as_deref(), self.cfg.turn_ttl, now)
    }

    fn allow_join(&self, ip: IpAddr) -> bool {
        let mut m = self.ip_joins.lock().unwrap();
        let now = Instant::now();
        if m.len() > 50_000 {
            m.retain(|_, b| now.duration_since(b.start) < IP_WINDOW);
        }
        let b = m.entry(ip).or_insert(Bucket { start: now, count: 0 });
        if now.duration_since(b.start) >= IP_WINDOW {
            *b = Bucket { start: now, count: 0 };
        }
        b.count += 1;
        b.count <= MAX_JOINS_PER_IP
    }

    /// Insert a new room with a fresh unique code.
    fn create_room(&self, host_id: u64, host: Tx) -> Option<String> {
        let mut rooms = self.rooms.lock().unwrap();
        for _ in 0..32 {
            let code = codes::generate_code().ok()?;
            if !rooms.contains_key(&code) {
                rooms.insert(code.clone(), Room { host_id, host, guest: None, joins: 0 });
                return Some(code);
            }
        }
        None
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let cfg = Config::parse();
    if !cfg.turn.is_empty() && cfg.turn_secret.is_none() {
        tracing::warn!("LB_TURN set without LB_TURN_SECRET: TURN servers will be ignored");
    }
    let listen = cfg.listen;
    let state = AppState::new(cfg);
    let app = router(state);
    let listener = tokio::net::TcpListener::bind(listen).await.expect("bind");
    tracing::info!("listening on http://{listen}");
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .unwrap();
}

pub fn router(state: Arc<AppState>) -> Router {
    let csp = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
               media-src 'self' blob: mediastream:; connect-src 'self' wss: ws:; \
               frame-ancestors 'none'; base-uri 'none'; form-action 'none'";
    let static_files = ServeDir::new(&state.cfg.web_dir).append_index_html_on_directories(true);
    Router::new()
        .route("/ws", get(ws_handler))
        .route("/healthz", get(|| async { "ok" }))
        .fallback_service(static_files)
        .layer(SetResponseHeaderLayer::overriding(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(csp)))
        .layer(SetResponseHeaderLayer::overriding(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")))
        .layer(SetResponseHeaderLayer::overriding(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer")))
        .layer(SetResponseHeaderLayer::overriding(header::CACHE_CONTROL, HeaderValue::from_static("no-cache")))
        .layer(SetResponseHeaderLayer::overriding(
            header::HeaderName::from_static("permissions-policy"),
            HeaderValue::from_static("camera=(self), microphone=(), geolocation=()"),
        ))
        .with_state(state)
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(app): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let mut ip = addr.ip();
    if app.cfg.trust_proxy {
        if let Some(fwd) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
            if let Some(first) = fwd.split(',').next().and_then(|s| s.trim().parse().ok()) {
                ip = first;
            }
        }
    }
    ws.max_message_size(MAX_MSG)
        .max_frame_size(MAX_MSG)
        .on_upgrade(move |sock| connection(app, sock, ip))
}

async fn connection(app: Arc<AppState>, sock: WebSocket, ip: IpAddr) {
    let id = app.next_id.fetch_add(1, Ordering::Relaxed);
    let (mut sink, mut stream) = sock.split();
    let (tx, mut rx) = mpsc::channel::<Out>(64);

    let writer = tokio::spawn(async move {
        let mut ping = tokio::time::interval(PING_EVERY);
        ping.tick().await;
        loop {
            tokio::select! {
                m = rx.recv() => match m {
                    Some(Out::Msg(m)) => {
                        let txt = serde_json::to_string(&m).expect("serialize");
                        if sink.send(Message::Text(txt.into())).await.is_err() { break; }
                    }
                    Some(Out::Close) | None => { let _ = sink.send(Message::Close(None)).await; break; }
                },
                _ = ping.tick() => {
                    if sink.send(Message::Ping(Default::default())).await.is_err() { break; }
                }
            }
        }
    });

    let mut role = Role::None;
    let mut budget = RELAY_BURST;
    let mut last_refill = Instant::now();

    loop {
        let msg = match tokio::time::timeout(IDLE_TIMEOUT, stream.next()).await {
            Ok(Some(Ok(m))) => m,
            _ => break,
        };
        let text = match msg {
            Message::Text(t) => t,
            Message::Close(_) => break,
            _ => continue, // ping/pong keep the idle timer alive
        };
        let parsed: ClientMsg = match serde_json::from_str(text.as_str()) {
            Ok(m) => m,
            Err(_) => {
                let _ = tx.send(Out::Msg(ServerMsg::Error { reason: "bad_message".into() })).await;
                continue;
            }
        };
        match parsed {
            ClientMsg::Host { v } => {
                if role != Role::None || v != PROTOCOL_VERSION {
                    let _ = tx.send(Out::Msg(err(if v != PROTOCOL_VERSION { "version" } else { "state" }))).await;
                    continue;
                }
                match app.create_room(id, tx.clone()) {
                    Some(code) => {
                        tracing::info!(%ip, %code, "room created");
                        role = Role::Host(code.clone());
                        let _ = tx.send(Out::Msg(ServerMsg::Hosted { code, ice: app.ice_servers() })).await;
                    }
                    None => {
                        let _ = tx.send(Out::Msg(err("server_busy"))).await;
                    }
                }
            }
            ClientMsg::Join { v, code } => {
                if role != Role::None {
                    let _ = tx.send(Out::Msg(err("state"))).await;
                    continue;
                }
                if v != PROTOCOL_VERSION {
                    let _ = tx.send(Out::Msg(err("version"))).await;
                    continue;
                }
                if !app.allow_join(ip) {
                    tracing::warn!(%ip, "join rate limited");
                    let _ = tx.send(Out::Msg(err("rate_limited"))).await;
                    continue;
                }
                let Some(code) = codes::normalize_code(&code) else {
                    let _ = tx.send(Out::Msg(err("not_found"))).await;
                    continue;
                };
                let host = {
                    let mut rooms = app.rooms.lock().unwrap();
                    match rooms.get_mut(&code) {
                        None => Err("not_found"),
                        Some(r) if r.guest.is_some() => Err("busy"),
                        Some(r) if r.joins >= MAX_JOINS_PER_ROOM => Err("locked"),
                        Some(r) => {
                            r.joins += 1;
                            r.guest = Some((id, tx.clone()));
                            Ok(r.host.clone())
                        }
                    }
                };
                match host {
                    Ok(host) => {
                        tracing::info!(%ip, %code, "guest joined");
                        role = Role::Guest(code);
                        let _ = tx.send(Out::Msg(ServerMsg::Joined { ice: app.ice_servers() })).await;
                        let _ = host.send(Out::Msg(ServerMsg::PeerJoined)).await;
                    }
                    Err(reason) => {
                        let _ = tx.send(Out::Msg(err(reason))).await;
                    }
                }
            }
            ClientMsg::Relay { d } => {
                let now = Instant::now();
                budget = (budget + now.duration_since(last_refill).as_secs_f64() * RELAY_PER_SEC).min(RELAY_BURST);
                last_refill = now;
                if budget < 1.0 {
                    let _ = tx.send(Out::Msg(err("rate_limited"))).await;
                    continue;
                }
                budget -= 1.0;
                let peer = {
                    let rooms = app.rooms.lock().unwrap();
                    match &role {
                        Role::Host(c) => rooms.get(c).and_then(|r| r.guest.as_ref().map(|g| g.1.clone())),
                        Role::Guest(c) => rooms
                            .get(c)
                            .filter(|r| r.guest.as_ref().map(|g| g.0) == Some(id))
                            .map(|r| r.host.clone()),
                        Role::None => None,
                    }
                };
                match peer {
                    Some(p) => {
                        let _ = p.send(Out::Msg(ServerMsg::Relay { d })).await;
                    }
                    None => {
                        let _ = tx.send(Out::Msg(err("no_peer"))).await;
                    }
                }
            }
            ClientMsg::Ping => {
                let _ = tx.send(Out::Msg(ServerMsg::Pong)).await;
            }
            ClientMsg::Kick { reason } => {
                if let Role::Host(c) = &role {
                    let guest = app.rooms.lock().unwrap().get_mut(c).and_then(|r| r.guest.take());
                    if let Some((_, g)) = guest {
                        let reason: String = reason.chars().take(64).collect();
                        let _ = g.send(Out::Msg(ServerMsg::Error { reason })).await;
                        let _ = g.send(Out::Close).await;
                    }
                }
            }
            ClientMsg::Rotate => {
                if let Role::Host(old) = role.clone() {
                    let guest = {
                        let mut rooms = app.rooms.lock().unwrap();
                        rooms.remove(&old).and_then(|r| r.guest)
                    };
                    if let Some((_, g)) = guest {
                        let _ = g.send(Out::Msg(err("rotated"))).await;
                        let _ = g.send(Out::Close).await;
                    }
                    match app.create_room(id, tx.clone()) {
                        Some(code) => {
                            tracing::info!(%ip, old = %old, new = %code, "room rotated");
                            role = Role::Host(code.clone());
                            let _ = tx.send(Out::Msg(ServerMsg::Hosted { code, ice: app.ice_servers() })).await;
                        }
                        None => {
                            role = Role::None;
                            let _ = tx.send(Out::Msg(err("server_busy"))).await;
                        }
                    }
                }
            }
        }
    }

    // cleanup
    match role {
        Role::Host(code) => {
            let room = {
                let mut rooms = app.rooms.lock().unwrap();
                match rooms.get(&code) {
                    Some(r) if r.host_id == id => rooms.remove(&code),
                    _ => None,
                }
            };
            if let Some((_, g)) = room.and_then(|r| r.guest) {
                let _ = g.send(Out::Msg(ServerMsg::PeerLeft { reason: Some("host_left".into()) })).await;
                let _ = g.send(Out::Close).await;
            }
            tracing::info!(%code, "room closed");
        }
        Role::Guest(code) => {
            let host = {
                let mut rooms = app.rooms.lock().unwrap();
                rooms.get_mut(&code).and_then(|r| {
                    if r.guest.as_ref().map(|g| g.0) == Some(id) {
                        r.guest = None;
                        Some(r.host.clone())
                    } else {
                        None
                    }
                })
            };
            if let Some(h) = host {
                let _ = h.send(Out::Msg(ServerMsg::PeerLeft { reason: None })).await;
            }
        }
        Role::None => {}
    }
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
}

fn err(reason: &str) -> ServerMsg {
    ServerMsg::Error { reason: reason.into() }
}
