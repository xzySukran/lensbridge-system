//! LensBridge signaling on Cloudflare: the Worker routes `/ws` to one Durable
//! Object per room code. The phone page is a separate deployment (iphone-web).
//!
//! ```text
//!  PC   ── wss://…/ws?role=host&v=1 ──► Worker ── new code ──► Room DO "K7M2QX"
//!  iPhone ─ wss://…/ws?code=K7M2QX&v=1 ► Worker ─────────────► Room DO "K7M2QX"
//! ```
//! The DO is created next to the PC (first request), uses the WebSocket
//! Hibernation API (no duration billing while idle) and relays opaque,
//! end-to-end encrypted messages. It never sees the PIN.
use lb_protocol::{
    codes,
    signal::{IceServer, ServerMsg, PING_JSON, PONG_JSON},
};
use serde::Deserialize;
use worker::*;

pub mod logic;
use logic::{Act, Attachment, Role, View};

const DEFAULT_STUN: &str = "stun:stun.cloudflare.com:3478";
const TURN_TTL_SECS: u32 = 86_400;

// ---------------------------------------------------------------------------
// Worker entry
// ---------------------------------------------------------------------------

#[event(fetch)]
async fn fetch(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    let url = req.url()?;
    match url.path() {
        "/ws" => route_ws(&req, &env, &url).await,
        "/healthz" => Response::ok("ok"),
        _ => Response::error("Not found", 404),
    }
}

async fn route_ws(req: &Request, env: &Env, url: &Url) -> Result<Response> {
    let is_ws = req.headers().get("Upgrade")?.is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    if !is_ws {
        return Response::error("Expected a WebSocket upgrade", 426);
    }
    if let Some(origin) = req.headers().get("Origin")? {
        let allowed = env.var("ALLOWED_ORIGINS").map(|v| v.to_string()).unwrap_or_default();
        if !logic::origin_allowed(&allowed, &origin) {
            return reject_ws("origin");
        }
    }
    let q = |k: &str| url.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
    if q("v").as_deref() != Some("1") {
        return reject_ws("version");
    }
    let (role, code) = if q("role").as_deref() == Some("host") {
        let code = codes::generate_code().map_err(|e| Error::RustError(e.to_string()))?;
        (Role::Host, code)
    } else {
        match q("code").as_deref().and_then(codes::normalize_code) {
            Some(c) => (Role::Guest, c),
            None => return reject_ws("not_found"),
        }
    };
    let stub = env.durable_object("ROOMS")?.get_by_name(&code)?;
    let headers = Headers::new();
    headers.set("Upgrade", "websocket")?;
    let mut init = RequestInit::new();
    init.with_method(Method::Get).with_headers(headers);
    let inner = Request::new_with_init(&format!("https://room.internal/connect?role={}&code={code}", role.tag()), &init)?;
    stub.fetch_with_request(inner).await
}

/// Accept the socket only to tell the client why it cannot enter, then close it.
fn reject_ws(reason: &str) -> Result<Response> {
    let pair = WebSocketPair::new()?;
    pair.server.accept()?;
    let msg = serde_json::to_string(&ServerMsg::Error { reason: reason.into() })?;
    pair.server.send_with_str(msg)?;
    pair.server.close(Some(1008), Some(reason))?;
    Response::from_websocket(pair.client)
}

// ---------------------------------------------------------------------------
// ICE servers (STUN + optional Cloudflare Realtime TURN)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(untagged)]
enum Urls {
    One(String),
    Many(Vec<String>),
}

#[derive(Deserialize)]
struct TurnServer {
    urls: Urls,
    username: Option<String>,
    credential: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TurnResponse {
    ice_servers: Vec<TurnServer>,
}

async fn turn_servers(key_id: &str, token: &str) -> Result<Vec<IceServer>> {
    let headers = Headers::new();
    headers.set("Authorization", &format!("Bearer {token}"))?;
    headers.set("Content-Type", "application/json")?;
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(wasm_bindgen::JsValue::from_str(&format!(r#"{{"ttl":{TURN_TTL_SECS}}}"#))));
    let url = format!("https://rtc.live.cloudflare.com/v1/turn/keys/{key_id}/credentials/generate-ice-servers");
    let mut resp = Fetch::Request(Request::new_with_init(&url, &init)?).send().await?;
    if resp.status_code() >= 300 {
        return Err(Error::RustError(format!("TURN API status {}", resp.status_code())));
    }
    let body: TurnResponse = resp.json().await?;
    Ok(body
        .ice_servers
        .into_iter()
        .filter(|s| s.username.is_some()) // STUN entries are added separately
        .map(|s| {
            let urls = match s.urls {
                Urls::One(u) => vec![u],
                Urls::Many(v) => v,
            };
            IceServer {
                urls: urls.into_iter().filter(|u| logic::usable_ice_url(u)).collect(),
                username: s.username,
                credential: s.credential,
            }
        })
        .filter(|s| !s.urls.is_empty())
        .collect())
}

async fn ice_servers(env: &Env) -> Vec<IceServer> {
    let stun = env.var("STUN_URLS").map(|v| v.to_string()).unwrap_or_else(|_| DEFAULT_STUN.into());
    let mut out = vec![IceServer {
        urls: stun.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect(),
        username: None,
        credential: None,
    }];
    if let (Ok(id), Ok(token)) = (env.secret("TURN_KEY_ID"), env.secret("TURN_KEY_API_TOKEN")) {
        match turn_servers(&id.to_string(), &token.to_string()).await {
            Ok(mut t) => out.append(&mut t),
            Err(e) => console_warn!("TURN credentials unavailable: {e}"),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Room Durable Object
// ---------------------------------------------------------------------------

#[durable_object]
pub struct Room {
    state: State,
    env: Env,
}

fn send(ws: &WebSocket, m: &ServerMsg) {
    if let Ok(s) = serde_json::to_string(m) {
        let _ = ws.send_with_str(s); // the peer may already be closing
    }
}

fn attachment(ws: &WebSocket) -> Option<Attachment> {
    ws.deserialize_attachment::<Attachment>().ok().flatten()
}

impl Room {
    fn hosts(&self) -> Vec<WebSocket> {
        self.state.get_websockets_with_tag(Role::Host.tag())
    }

    fn active_guests(&self) -> Vec<WebSocket> {
        self.state
            .get_websockets_with_tag(Role::Guest.tag())
            .into_iter()
            .filter(|g| attachment(g).is_some_and(|a| !a.kicked))
            .collect()
    }

    async fn view(&self) -> Result<View> {
        Ok(View {
            has_host: !self.hosts().is_empty(),
            active_guests: self.active_guests().len(),
            joins: self.state.storage().get::<u32>("joins").await?.unwrap_or(0),
        })
    }

    async fn apply(&self, me: &WebSocket, me_att: &Attachment, act: Act) -> Result<()> {
        match act {
            Act::ToSelf(m) => send(me, &m),
            Act::ToHost(m) => self.hosts().iter().for_each(|h| send(h, &m)),
            Act::ToGuests(m) => self.active_guests().iter().for_each(|g| send(g, &m)),
            Act::KickGuests(reason) => {
                for g in self.active_guests() {
                    if let Some(mut a) = attachment(&g) {
                        a.kicked = true;
                        let _ = g.serialize_attachment(&a);
                    }
                    send(&g, &ServerMsg::Error { reason: reason.clone() });
                    let _ = g.close(Some(1000), Some(&reason));
                }
            }
            Act::CloseSelf => {
                let _ = me.close(Some(1000), Some("closed"));
            }
            Act::SendHosted => {
                let ice = ice_servers(&self.env).await;
                send(me, &ServerMsg::Hosted { code: me_att.code.clone(), ice });
            }
        }
        Ok(())
    }

    async fn closed(&self, ws: WebSocket) -> Result<()> {
        if let Some(a) = attachment(&ws) {
            for act in logic::on_close(&a) {
                self.apply(&ws, &a, act).await?;
            }
            if a.role == Role::Host {
                // the code dies with its host
                self.state.storage().delete_all().await?;
            }
        }
        let _ = ws.close(Some(1000), Some("bye"));
        Ok(())
    }
}

impl DurableObject for Room {
    fn new(state: State, env: Env) -> Self {
        // keep-alives are answered by the runtime without waking the object
        if let Ok(pair) = worker_sys::WebSocketRequestResponsePair::new(PING_JSON, PONG_JSON) {
            state.set_websocket_auto_response(&pair);
        }
        Self { state, env }
    }

    async fn fetch(&self, req: Request) -> Result<Response> {
        let url = req.url()?;
        let q = |k: &str| url.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
        let (Some(role), Some(code)) = (q("role").as_deref().and_then(Role::parse), q("code")) else {
            return Response::error("bad request", 400);
        };
        if let Err(reason) = logic::admit(role, &self.view().await?) {
            return reject_ws(reason);
        }

        let pair = WebSocketPair::new()?;
        self.state.accept_websocket_with_tags(&pair.server, &[role.tag()]);
        let att = Attachment { role, code, kicked: false };
        pair.server.serialize_attachment(&att)?;

        if role == Role::Guest {
            let storage = self.state.storage();
            let joins = storage.get::<u32>("joins").await?.unwrap_or(0) + 1;
            storage.put("joins", joins).await?;
            send(&pair.server, &ServerMsg::Joined { ice: ice_servers(&self.env).await });
            self.hosts().iter().for_each(|h| send(h, &ServerMsg::PeerJoined));
        }
        Response::from_websocket(pair.client)
    }

    async fn websocket_message(&self, ws: WebSocket, message: WebSocketIncomingMessage) -> Result<()> {
        let WebSocketIncomingMessage::String(text) = message else {
            return Ok(());
        };
        let Some(att) = attachment(&ws) else {
            return Ok(());
        };
        if att.kicked {
            return Ok(());
        }
        for act in logic::on_message(att.role, &text) {
            self.apply(&ws, &att, act).await?;
        }
        Ok(())
    }

    async fn websocket_close(&self, ws: WebSocket, _code: usize, _reason: String, _clean: bool) -> Result<()> {
        self.closed(ws).await
    }

    async fn websocket_error(&self, ws: WebSocket, _error: Error) -> Result<()> {
        self.closed(ws).await
    }
}
