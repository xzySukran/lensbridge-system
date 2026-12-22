//! End-to-end test client that behaves like the Safari page, but in Rust:
//! join -> PAKE -> encrypted signaling -> WebRTC offer -> H.264 video (openh264).
//!
//!   cargo run --release --example fake_phone -- ws://127.0.0.1:8080/ws CODE PIN [seconds]
//!
//! Exits 0 when the host accepted the PIN and the media connection reached
//! "connected"; exits 2 when the PIN was rejected.
use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use lb_protocol::{
    channel::SecureChannel,
    pake::PhonePake,
    signal::{ClientMsg, Relay, Secure, ServerMsg},
};
use openh264::{encoder::Encoder, formats::YUVBuffer};
use rtc::{
    media::Sample,
    media_stream::MediaStreamTrack,
    rtp_transceiver::rtp_sender::{RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio_tungstenite::tungstenite::Message;
use webrtc::{
    media_stream::track_local::{static_sample::TrackLocalStaticSample, TrackLocal},
    peer_connection::{
        register_default_interceptors, MediaEngine, PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler,
        RTCConfigurationBuilder, RTCIceCandidateInit, RTCPeerConnectionIceEvent, RTCPeerConnectionState,
        RTCSessionDescription, Registry,
    },
};

enum Ev {
    Cand(RTCIceCandidateInit),
    State(RTCPeerConnectionState),
}

struct H(UnboundedSender<Ev>);
#[async_trait::async_trait]
impl PeerConnectionEventHandler for H {
    async fn on_ice_candidate(&self, e: RTCPeerConnectionIceEvent) {
        if let Ok(c) = e.candidate.to_json() {
            let _ = self.0.send(Ev::Cand(c));
        }
    }
    async fn on_connection_state_change(&self, s: RTCPeerConnectionState) {
        let _ = self.0.send(Ev::State(s));
    }
}

// Size of the fake camera (override with FAKE_SIZE=720x1280 for a portrait phone).
static SIZE: std::sync::LazyLock<(usize, usize)> = std::sync::LazyLock::new(|| {
    std::env::var("FAKE_SIZE")
        .ok()
        .and_then(|s| s.split_once('x').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))))
        .unwrap_or((1280, 720))
});
// Optional still picture (raw I420 of SIZE) instead of the moving test pattern.
static IMAGE: std::sync::LazyLock<Option<Vec<u8>>> =
    std::sync::LazyLock::new(|| std::env::var("FAKE_IMAGE").ok().and_then(|p| std::fs::read(p).ok()));

#[allow(non_snake_case)]
fn synthetic_frame(n: usize) -> YUVBuffer {
    let (W, HGT) = *SIZE;
    if let Some(img) = IMAGE.as_ref().filter(|i| i.len() == W * HGT * 3 / 2) {
        return YUVBuffer::from_vec(img.clone(), W, HGT);
    }
    let mut buf = vec![0u8; W * HGT * 3 / 2];
    let (y, uv) = buf.split_at_mut(W * HGT);
    for row in 0..HGT {
        for col in 0..W {
            y[row * W + col] = ((col + n * 8) % 220 + 16) as u8;
        }
    }
    let (u, v) = uv.split_at_mut(W * HGT / 4);
    u.fill(128);
    v.iter_mut().enumerate().for_each(|(i, p)| *p = (100 + (i / (W / 2)) % 60) as u8);
    YUVBuffer::from_vec(buf, W, HGT)
}

#[tokio::main]
async fn main() -> Result<()> {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        bail!("usage: fake_phone <ws-url> <code> <pin> [seconds]");
    }
    let (url, code, pin) = (&args[1], &args[2], &args[3]);
    let seconds: u64 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(6);

    let (mut ws, _) = tokio_tungstenite::connect_async(url.as_str()).await.context("connect")?;
    let send = |m: &ClientMsg| Message::Text(serde_json::to_string(m).unwrap().into());
    ws.send(send(&ClientMsg::Join { v: 1, code: code.clone() })).await?;

    // ---- join + PAKE ----
    let mut ice = Vec::new();
    let mut pending = None;
    let mut chan: Option<SecureChannel> = None;
    while chan.is_none() {
        let Some(Ok(Message::Text(t))) = ws.next().await else { bail!("server closed during pairing") };
        match serde_json::from_str::<ServerMsg>(t.as_str())? {
            ServerMsg::Joined { ice: i } => ice = i,
            ServerMsg::Error { reason } => {
                println!("RESULT pairing_rejected reason={reason}");
                std::process::exit(2);
            }
            ServerMsg::Relay { d } => match serde_json::from_value::<Relay>(d)? {
                Relay::Pake1(m1) => {
                    let (p, m2) = PhonePake::respond(code, pin, &m1)?;
                    pending = Some(p);
                    let d = serde_json::to_value(Relay::Pake2(m2))?;
                    ws.send(send(&ClientMsg::Relay { d })).await?;
                }
                Relay::Pake3(m3) => {
                    let keys = pending.take().ok_or(anyhow!("pake3 before pake1"))?.finish(&m3)?;
                    chan = Some(SecureChannel::new(&keys));
                }
                _ => {}
            },
            _ => {}
        }
    }
    let mut chan = chan.unwrap();
    println!("paired: secure channel established");

    // ---- WebRTC sender ----
    let codec = RTCRtpCodec {
        mime_type: "video/H264".into(),
        clock_rate: 90000,
        channels: 0,
        sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f".into(),
        rtcp_feedback: vec![],
    };
    let mut me = MediaEngine::default();
    me.register_codec(RTCRtpCodecParameters { rtp_codec: codec.clone(), payload_type: 102 }, RtpCodecKind::Video)?;
    let registry = register_default_interceptors(Registry::new(), &mut me)?;
    let (ev_tx, mut ev_rx) = unbounded_channel();
    let ice_servers = ice
        .iter()
        .map(|s| webrtc::peer_connection::RTCIceServer { urls: s.urls.clone(), ..Default::default() })
        .collect();
    let pc = PeerConnectionBuilder::new()
        .with_configuration(RTCConfigurationBuilder::new().with_ice_servers(ice_servers).build())
        .with_media_engine(me)
        .with_interceptor_registry(registry)
        .with_handler(Arc::new(H(ev_tx)) as Arc<dyn PeerConnectionEventHandler>)
        .with_udp_addrs(vec!["0.0.0.0:0"])
        .build()
        .await?;
    let ssrc: u32 = 0x1234_5678;
    let track = Arc::new(TrackLocalStaticSample::new(
        Instant::now(),
        MediaStreamTrack::new(
            "phone".into(),
            "camera".into(),
            "camera".into(),
            RtpCodecKind::Video,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters { ssrc: Some(ssrc), ..Default::default() },
                codec,
                ..Default::default()
            }],
        ),
    )?);
    let sender = pc.add_track(Arc::clone(&track) as Arc<dyn TrackLocal>).await?;
    let offer = pc.create_offer(None).await?;
    pc.set_local_description(offer).await?;
    let sdp = pc.local_description().await.unwrap().sdp;
    if let Ok(path) = std::env::var("LB_SAVE_OFFER") {
        std::fs::write(path, &sdp)?; // used by tests/interop/e2e.test.mjs
    }
    let seal = |chan: &mut SecureChannel, m: &Secure| -> Result<Message> {
        let c = chan.seal(&serde_json::to_vec(m)?)?;
        Ok(send(&ClientMsg::Relay { d: serde_json::to_value(Relay::Sec { c })? }))
    };
    ws.send(seal(&mut chan, &Secure::Offer { sdp })?).await?;

    let mut connected_at: Option<Instant> = None;
    let mut encoder = Encoder::new()?;
    let mut frame_no = 0usize;
    let mut ticker = tokio::time::interval(Duration::from_millis(33));
    let mut pt = None;
    let deadline = Instant::now() + Duration::from_secs(seconds + 15);
    loop {
        if Instant::now() > deadline {
            bail!("timeout (connected={})", connected_at.is_some());
        }
        tokio::select! {
            m = ws.next() => {
                let Some(Ok(Message::Text(t))) = m else { bail!("server closed") };
                if let ServerMsg::Relay { d } = serde_json::from_str::<ServerMsg>(t.as_str())? {
                    if let Relay::Sec { c } = serde_json::from_value::<Relay>(d)? {
                        match serde_json::from_slice::<Secure>(&chan.open(&c)?)? {
                            Secure::Answer { sdp } => {
                                assert!(sdp.contains("a=fingerprint"), "answer must carry the DTLS fingerprint");
                                pc.set_remote_description(RTCSessionDescription::answer(sdp)?).await?;
                                println!("got encrypted answer");
                            }
                            Secure::Ice { candidate, sdp_mid, sdp_m_line_index } => {
                                let _ = pc.add_ice_candidate(RTCIceCandidateInit { candidate, sdp_mid, sdp_mline_index: sdp_m_line_index, ..Default::default() }).await;
                            }
                            other => println!("host says: {other:?}"),
                        }
                    }
                }
            }
            ev = ev_rx.recv() => match ev {
                Some(Ev::Cand(c)) => {
                    let m = Secure::Ice { candidate: c.candidate, sdp_mid: Some("0".into()), sdp_m_line_index: Some(0) };
                    ws.send(seal(&mut chan, &m)?).await?;
                }
                Some(Ev::State(s)) => {
                    println!("peer state: {s}");
                    if s == RTCPeerConnectionState::Connected && connected_at.is_none() {
                        connected_at = Some(Instant::now());
                        let (w, h) = *SIZE;
                        let orientation = std::env::var("FAKE_ORIENT").unwrap_or_else(|_| "portrait".into());
                        let status = Secure::Status { camera: Some("environment".into()), width: Some(w as u32), height: Some(h as u32),
                            fps: Some(30.0), device: Some("fake-phone".into()), route: Some("host".into()), rtt_ms: Some(1.0), orientation: Some(orientation) };
                        ws.send(seal(&mut chan, &status)?).await?;
                    }
                    if s == RTCPeerConnectionState::Failed { bail!("ICE failed"); }
                }
                None => {}
            },
            _ = ticker.tick(), if connected_at.is_some() => {
                if pt.is_none() {
                    pt = sender.get_parameters().await?.rtp_parameters.codecs.first().map(|c| c.payload_type);
                }
                let Some(pt) = pt else { continue };
                if frame_no.is_multiple_of(60) { encoder.force_intra_frame(); }
                let data = encoder.encode(&synthetic_frame(frame_no))?.to_vec();
                frame_no += 1;
                track.sample_writer(ssrc, pt).write_sample(&Sample {
                    data: data.into(), duration: Duration::from_millis(33), ..Sample::new(Instant::now())
                }).await?;
                if connected_at.unwrap().elapsed() > Duration::from_secs(seconds) {
                    ws.send(seal(&mut chan, &Secure::Bye)?).await?;
                    println!("RESULT ok frames_sent={frame_no}");
                    let _ = pc.close().await;
                    return Ok(());
                }
            }
        }
    }
}
