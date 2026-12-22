//! Reaching the signaling server on networks that are only "half working"
//! (boarding-house / office Wi-Fi, some ISPs) without asking the user to change
//! Windows settings:
//!
//! * **DNS** – the system resolver first; when it fails or stalls (port 53 blocked
//!   or hijacked) the name is looked up over DNS-over-HTTPS at Cloudflare
//!   (1.1.1.1) and Google (8.8.8.8), like Chrome's "secure DNS".
//! * **TCP** – Happy Eyeballs (RFC 8305): attempts start 250 ms apart with IPv6
//!   and IPv4 interleaved and the first to connect wins, so a broken IPv6 route
//!   no longer blocks the connection.
//! * **TLS** – Windows certificate store plus bundled roots (works behind
//!   antivirus HTTPS scanning), configured in Cargo.toml.
use std::{
    io,
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use anyhow::{anyhow, Context, Result};
use tokio::{net::TcpStream, task::JoinSet};
use tokio_tungstenite::tungstenite::http::Uri;

pub type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

const SYSTEM_DNS_TIMEOUT: Duration = Duration::from_secs(4);
const DOH_TIMEOUT: Duration = Duration::from_secs(5);
const STAGGER: Duration = Duration::from_millis(250);
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_ATTEMPTS: usize = 6;

/// DoH JSON endpoints addressed by IP, so they work even when DNS itself is broken.
const DOH_ENDPOINTS: [&str; 2] = ["https://1.1.1.1/dns-query", "https://8.8.8.8/resolve"];

/// Open the signaling WebSocket (`ws://` or `wss://`).
pub async fn connect_ws(url: &str) -> Result<Ws> {
    let uri: Uri = url.parse().context("alamat server tidak valid")?;
    let host = uri.host().ok_or_else(|| anyhow!("alamat server tanpa host"))?;
    let host = host.trim_start_matches('[').trim_end_matches(']').to_string();
    let port = uri.port_u16().unwrap_or(if uri.scheme_str() == Some("ws") { 80 } else { 443 });

    let addrs = resolve(&host, port).await?;
    let tcp = connect_tcp(addrs).await.with_context(|| format!("tidak bisa terhubung ke {host}"))?;
    let _ = tcp.set_nodelay(true);
    let (ws, _) = tokio_tungstenite::client_async_tls_with_config(url, tcp, None, None)
        .await
        .context("handshake WebSocket/TLS gagal")?;
    Ok(ws)
}

/// System resolver, then DNS-over-HTTPS.
pub async fn resolve(host: &str, port: u16) -> Result<Vec<SocketAddr>> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let why = match tokio::time::timeout(SYSTEM_DNS_TIMEOUT, tokio::net::lookup_host((host, port))).await {
        Ok(Ok(it)) => {
            let v: Vec<SocketAddr> = it.collect();
            if !v.is_empty() {
                return Ok(v);
            }
            "no addresses".to_string()
        }
        Ok(Err(e)) => e.to_string(),
        Err(_) => "timeout".to_string(),
    };
    tracing::warn!("system DNS failed for {host} ({why}); trying DNS-over-HTTPS");
    let h = host.to_string();
    let ips = tokio::task::spawn_blocking(move || doh_lookup(&h))
        .await
        .map_err(|e| anyhow!("DoH task: {e}"))?
        .with_context(|| format!("DNS gagal untuk {host} ({why}), juga lewat DNS-over-HTTPS"))?;
    tracing::info!("resolved {host} via DNS-over-HTTPS: {ips:?}");
    Ok(ips.into_iter().map(|ip| SocketAddr::new(ip, port)).collect())
}

fn doh_lookup(host: &str) -> Result<Vec<IpAddr>> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(DOH_TIMEOUT)).build().new_agent();
    let mut last = anyhow!("no DoH endpoint");
    for ep in DOH_ENDPOINTS {
        let mut ips = Vec::new();
        for qtype in ["A", "AAAA"] {
            let res = agent
                .get(ep)
                .query("name", host)
                .query("type", qtype)
                .header("accept", "application/dns-json")
                .call()
                .and_then(|mut r| r.body_mut().read_to_string());
            match res {
                Ok(body) => match parse_doh_json(&body) {
                    Ok(mut v) => ips.append(&mut v),
                    Err(e) => last = e,
                },
                Err(e) => last = anyhow!("{ep}: {e}"),
            }
        }
        if !ips.is_empty() {
            // IPv4 first: a network that breaks DNS often breaks IPv6 too
            ips.sort_by_key(|ip| ip.is_ipv6());
            return Ok(ips);
        }
    }
    Err(last)
}

/// Parse a `application/dns-json` answer (Cloudflare and Google use the same format).
pub fn parse_doh_json(body: &str) -> Result<Vec<IpAddr>> {
    #[derive(serde::Deserialize)]
    struct Ans {
        #[serde(rename = "type")]
        kind: u16,
        data: String,
    }
    #[derive(serde::Deserialize)]
    struct Resp {
        #[serde(rename = "Status")]
        status: u32,
        #[serde(rename = "Answer", default)]
        answer: Vec<Ans>,
    }
    let r: Resp = serde_json::from_str(body).context("bad DoH response")?;
    if r.status != 0 {
        return Err(anyhow!("DoH status {}", r.status));
    }
    Ok(r.answer
        .into_iter()
        .filter(|a| a.kind == 1 || a.kind == 28) // A, AAAA (skip CNAME chain)
        .filter_map(|a| a.data.parse().ok())
        .collect())
}

/// Alternate address families, keeping the resolver's preference for the first one.
pub fn interleave(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let first_v6 = addrs.first().is_some_and(SocketAddr::is_ipv6);
    let (mut a, mut b): (Vec<_>, Vec<_>) = addrs.into_iter().partition(|s| s.is_ipv6() == first_v6);
    a.dedup();
    b.dedup();
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut ia, mut ib) = (a.into_iter(), b.into_iter());
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => break,
            (x, y) => out.extend(x.into_iter().chain(y)),
        }
    }
    out
}

/// Happy Eyeballs: staggered parallel attempts, first success wins.
pub async fn connect_tcp(addrs: Vec<SocketAddr>) -> io::Result<TcpStream> {
    let mut set = JoinSet::new();
    for (i, addr) in interleave(addrs).into_iter().take(MAX_ATTEMPTS).enumerate() {
        set.spawn(async move {
            tokio::time::sleep(STAGGER * i as u32).await;
            match tokio::time::timeout(ATTEMPT_TIMEOUT, TcpStream::connect(addr)).await {
                Ok(r) => r.map_err(|e| io::Error::new(e.kind(), format!("{addr}: {e}"))),
                Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, format!("{addr}: timeout"))),
            }
        });
    }
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address");
    while let Some(r) = set.join_next().await {
        match r {
            Ok(Ok(s)) => {
                set.abort_all();
                return Ok(s);
            }
            Ok(Err(e)) => {
                tracing::debug!("connect attempt failed: {e}");
                last = e;
            }
            Err(_) => {}
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doh_json() {
        let body = r#"{"Status":0,"Answer":[{"name":"x.","type":5,"TTL":1,"data":"y."},
            {"name":"y.","type":1,"TTL":300,"data":"104.21.9.140"},
            {"name":"y.","type":28,"TTL":300,"data":"2606:4700:3035::ac43:a083"}]}"#;
        let v = parse_doh_json(body).unwrap();
        assert_eq!(v, vec!["104.21.9.140".parse::<IpAddr>().unwrap(), "2606:4700:3035::ac43:a083".parse().unwrap()]);
        assert!(parse_doh_json(r#"{"Status":3}"#).is_err());
        assert!(parse_doh_json(r#"{"Status":0}"#).unwrap().is_empty());
    }

    #[test]
    fn interleaves_families() {
        let s = |x: &str| x.parse::<SocketAddr>().unwrap();
        let v = interleave(vec![s("[::1]:1"), s("[::2]:1"), s("1.1.1.1:1"), s("2.2.2.2:1")]);
        assert_eq!(v, vec![s("[::1]:1"), s("1.1.1.1:1"), s("[::2]:1"), s("2.2.2.2:1")]);
    }

    /// A black-holed first address (like a broken IPv6 route) must not block the next one.
    #[tokio::test]
    async fn happy_eyeballs_skips_black_hole() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let good = l.local_addr().unwrap();
        let black_hole: SocketAddr = "10.255.255.1:9".parse().unwrap();
        let t = std::time::Instant::now();
        let s = connect_tcp(vec![black_hole, good]).await.unwrap();
        assert_eq!(s.peer_addr().unwrap(), good);
        assert!(t.elapsed() < Duration::from_secs(2), "took {:?}", t.elapsed());
    }

    #[tokio::test]
    async fn websocket_through_connect_ws() {
        use futures_util::{SinkExt, StreamExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (s, _) = l.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
            let m = ws.next().await.unwrap().unwrap();
            ws.send(m).await.unwrap();
        });
        // "localhost" goes through the resolver path
        let mut ws = connect_ws(&format!("ws://localhost:{port}/ws?role=host&v=1")).await.unwrap();
        ws.send("hi".into()).await.unwrap();
        assert_eq!(ws.next().await.unwrap().unwrap().into_text().unwrap(), "hi");
    }
}
