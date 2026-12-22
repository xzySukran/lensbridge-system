//! WebRTC receiver (answerer) built on webrtc-rs.
//!
//! The phone is the offerer (sendonly video). We only register H.264
//! Constrained Baseline so the answer forces the iPhone's hardware H.264
//! encoder and our decoder (openh264) can always handle the stream.
use crate::{
    h264::{Assembler, Push},
    jitter::{Pkt, ReorderBuffer},
    video::{VideoMsg, VideoPipeline},
};
use anyhow::{Context, Result};
use lb_protocol::signal::IceServer;
use rtc::{
    rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication,
    rtp_transceiver::{
        rtp_sender::{RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RtpCodecKind},
        RTCRtpTransceiverDirection, RTCRtpTransceiverInit,
    },
};
use std::{
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};
use tokio::sync::mpsc::UnboundedSender;
use webrtc::{
    media_stream::track_remote::{TrackRemote, TrackRemoteEvent},
    peer_connection::{
        register_default_interceptors, MediaEngine, PeerConnection, PeerConnectionBuilder,
        PeerConnectionEventHandler, RTCConfigurationBuilder, RTCIceCandidateInit, RTCIceServer,
        RTCPeerConnectionIceEvent, RTCPeerConnectionState, RTCSessionDescription, Registry,
    },
};

/// How long to wait for a missing RTP packet (NACK retransmission) before giving
/// up on the frame and requesting a keyframe. A retransmission needs about one
/// round trip, so the wait follows the RTT the phone reports: short on a LAN
/// (less freezing delay), longer over the internet (fewer keyframe stalls).
const REORDER_WAIT_DEFAULT: Duration = Duration::from_millis(60);
const REORDER_WAIT_MIN: Duration = Duration::from_millis(25);
const REORDER_WAIT_MAX: Duration = Duration::from_millis(120);

pub fn reorder_wait(rtt_ms: u32) -> Duration {
    if rtt_ms == 0 {
        return REORDER_WAIT_DEFAULT;
    }
    Duration::from_millis((rtt_ms as u64 * 3 / 2 + 15).clamp(REORDER_WAIT_MIN.as_millis() as u64, REORDER_WAIT_MAX.as_millis() as u64))
}

/// Add libwebrtc's start/min bitrate hints to every H.264 `a=fmtp` line of our answer.
/// The phone (Safari = libwebrtc) then starts encoding near the target bitrate
/// instead of ramping up from ~300 kbps, so the picture is sharp right away.
pub fn with_start_bitrate(sdp: &str, target_kbps: u32) -> String {
    let start = target_kbps.clamp(300, 12_000);
    let min = (start / 3).max(300);
    let h264_pts: Vec<String> = sdp
        .lines()
        .filter_map(|l| l.strip_prefix("a=rtpmap:"))
        .filter(|r| r.to_ascii_lowercase().contains(" h264/"))
        .filter_map(|r| r.split_whitespace().next().map(str::to_string))
        .collect();
    let mut out = String::with_capacity(sdp.len() + 128);
    for line in sdp.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let eol = &line[body.len()..];
        let is_h264_fmtp = body
            .strip_prefix("a=fmtp:")
            .and_then(|r| r.split_whitespace().next())
            .is_some_and(|pt| h264_pts.iter().any(|p| p == pt));
        if is_h264_fmtp && !body.contains("x-google-start-bitrate") {
            out.push_str(&format!("{body};x-google-start-bitrate={start};x-google-min-bitrate={min}{eol}"));
        } else {
            out.push_str(line);
        }
    }
    out
}
/// Minimum spacing of keyframe requests.
const PLI_INTERVAL: Duration = Duration::from_millis(300);

#[derive(Debug)]
pub enum PeerEvent {
    LocalCandidate(RTCIceCandidateInit),
    State(RTCPeerConnectionState),
    TrackStarted,
    TrackEnded,
}

struct Handler {
    events: UnboundedSender<PeerEvent>,
    video: VideoPipeline,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        match event.candidate.to_json() {
            Ok(init) => {
                let _ = self.events.send(PeerEvent::LocalCandidate(init));
            }
            Err(e) => tracing::debug!("skip local candidate: {e}"),
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        tracing::info!("peer connection state: {state}");
        let _ = self.events.send(PeerEvent::State(state));
    }

    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
        if track.kind().await != RtpCodecKind::Video {
            return;
        }
        let ssrc = track.ssrcs().await.first().copied().unwrap_or(0);
        let codec = track.codec(ssrc).await.map(|c| c.mime_type).unwrap_or_default();
        tracing::info!("video track started: ssrc={ssrc} codec={codec}");
        let _ = self.events.send(PeerEvent::TrackStarted);
        let video = self.video.clone();
        let events = self.events.clone();
        video.reset();
        tokio::spawn(async move {
            receive_loop(track, ssrc, video).await;
            let _ = events.send(PeerEvent::TrackEnded);
        });
    }
}

async fn receive_loop(track: Arc<dyn TrackRemote>, ssrc: u32, video: VideoPipeline) {
    let mut reorder = ReorderBuffer::new(reorder_wait(video.rtt_ms.load(Ordering::Relaxed)));
    let mut asm = Assembler::new();
    let mut ready = Vec::with_capacity(64);
    let mut last_pli: Option<Instant> = None;
    let mut got_keyframe = false;
    let started = Instant::now();

    let send_pli = |track: Arc<dyn TrackRemote>| async move {
        let _ = track
            .write_rtcp(vec![Box::new(PictureLossIndication { sender_ssrc: 0, media_ssrc: ssrc })])
            .await;
    };

    loop {
        let wait = if reorder.has_gap() { Duration::from_millis(5) } else { Duration::from_millis(500) };
        let ev = tokio::time::timeout(wait, track.poll()).await;
        let now = Instant::now();
        match ev {
            Ok(Some(TrackRemoteEvent::OnRtpPacket(p))) => {
                reorder.push(
                    Pkt { seq: p.header.sequence_number, ts: p.header.timestamp, marker: p.header.marker, payload: p.payload },
                    now,
                    &mut ready,
                );
            }
            Ok(Some(TrackRemoteEvent::OnEnded)) | Ok(None) => break,
            Ok(Some(_)) => {}
            Err(_) => {} // timeout: fall through to poll the reorder buffer
        }
        reorder.max_wait = reorder_wait(video.rtt_ms.load(Ordering::Relaxed));
        reorder.poll(now, &mut ready);

        let mut want_pli = video.need_keyframe.swap(false, Ordering::AcqRel);
        for p in ready.drain(..) {
            match asm.push(p.seq, p.ts, p.marker, &p.payload) {
                Push::Frame { data, keyframe, .. } => {
                    got_keyframe |= keyframe;
                    if !video.submit(VideoMsg::Frame { data, received: now }) {
                        want_pli = true;
                    }
                }
                Push::NeedKeyframe => want_pli = true,
                Push::Pending => {}
            }
        }
        // Safari normally starts with an IDR; if it got lost, ask again.
        if !got_keyframe && started.elapsed() > Duration::from_millis(800) {
            want_pli = true;
        }
        if want_pli && last_pli.is_none_or(|t| now.duration_since(t) >= PLI_INTERVAL) {
            tracing::debug!("requesting keyframe (PLI); stats={:?}", asm.stats);
            last_pli = Some(now);
            send_pli(track.clone()).await;
        }
    }
    tracing::info!("video track ended; stats={:?}", asm.stats);
}

pub struct Peer {
    pc: Box<dyn PeerConnection>,
    mid: parking_lot::Mutex<Option<String>>,
}

fn h264(fmtp: &str, pt: u8) -> RTCRtpCodecParameters {
    let fb = |typ: &str, parameter: &str| RTCPFeedback { typ: typ.into(), parameter: parameter.into() };
    RTCRtpCodecParameters {
        rtp_codec: RTCRtpCodec {
            mime_type: "video/H264".into(),
            clock_rate: 90000,
            channels: 0,
            sdp_fmtp_line: fmtp.into(),
            rtcp_feedback: vec![fb("goog-remb", ""), fb("ccm", "fir"), fb("nack", ""), fb("nack", "pli")],
        },
        payload_type: pt,
    }
}

impl Peer {
    pub async fn new(ice: &[IceServer], video: VideoPipeline, events: UnboundedSender<PeerEvent>) -> Result<Self> {
        let mut me = MediaEngine::default();
        // Constrained Baseline first, then Baseline; packetization-mode 1 (FU-A) and 0.
        let codecs = [
            ("level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f", 102),
            ("level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42001f", 127),
            ("level-asymmetry-allowed=1;packetization-mode=0;profile-level-id=42e01f", 125),
            ("level-asymmetry-allowed=1;packetization-mode=0;profile-level-id=42001f", 108),
        ];
        for (fmtp, pt) in codecs {
            me.register_codec(h264(fmtp, pt), RtpCodecKind::Video).context("register H264")?;
        }
        let registry = register_default_interceptors(Registry::new(), &mut me).context("interceptors")?;

        let ice_servers = ice
            .iter()
            .map(|s| RTCIceServer {
                urls: s.urls.clone(),
                username: s.username.clone().unwrap_or_default(),
                credential: s.credential.clone().unwrap_or_default(),
            })
            .collect();
        let config = RTCConfigurationBuilder::new().with_ice_servers(ice_servers).build();

        let handler = Arc::new(Handler { events, video });
        let pc = PeerConnectionBuilder::new()
            .with_configuration(config)
            .with_media_engine(me)
            .with_interceptor_registry(registry)
            .with_handler(handler as Arc<dyn PeerConnectionEventHandler>)
            .with_udp_addrs(vec!["0.0.0.0:0"])
            .build()
            .await
            .context("create peer connection")?;
        pc.add_transceiver_from_kind(
            RtpCodecKind::Video,
            Some(RTCRtpTransceiverInit { direction: RTCRtpTransceiverDirection::Recvonly, ..Default::default() }),
        )
        .await
        .context("add transceiver")?;
        Ok(Self { pc: Box::new(pc), mid: parking_lot::Mutex::new(None) })
    }

    /// Apply the phone's offer (initial or ICE restart) and return our answer SDP.
    pub async fn answer(&self, offer_sdp: String) -> Result<String> {
        if let Some(mid) = offer_sdp.lines().find_map(|l| l.trim().strip_prefix("a=mid:")) {
            *self.mid.lock() = Some(mid.to_string());
        }
        let offer = RTCSessionDescription::offer(offer_sdp).context("parse offer")?;
        self.pc.set_remote_description(offer).await.context("set remote description")?;
        let answer = self.pc.create_answer(None).await.context("create answer")?;
        self.pc.set_local_description(answer).await.context("set local description")?;
        let local = self.pc.local_description().await.context("no local description")?;
        Ok(local.sdp)
    }

    pub async fn add_remote_candidate(&self, candidate: String, sdp_mid: Option<String>, sdp_m_line_index: Option<u16>) {
        if candidate.trim().is_empty() {
            return; // end-of-candidates
        }
        let init = RTCIceCandidateInit { candidate, sdp_mid, sdp_mline_index: sdp_m_line_index, ..Default::default() };
        if let Err(e) = self.pc.add_ice_candidate(init).await {
            tracing::debug!("add_ice_candidate: {e}");
        }
    }

    /// The media section id to put on our trickled candidates.
    pub fn mid(&self) -> Option<String> {
        self.mid.lock().clone()
    }

    pub async fn close(&self) {
        let _ = self.pc.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_bitrate_only_on_h264() {
        let sdp = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 102 96\r\na=rtpmap:102 H264/90000\r\na=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\na=rtpmap:96 VP8/90000\r\na=fmtp:96 x=1\r\n";
        let out = with_start_bitrate(sdp, 3317);
        assert!(out.contains("a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f;x-google-start-bitrate=3317;x-google-min-bitrate=1105\r\n"));
        assert!(out.contains("a=fmtp:96 x=1\r\n"));
        assert_eq!(with_start_bitrate(&out, 3317), out, "idempotent");
    }

    #[test]
    fn reorder_wait_follows_rtt() {
        assert_eq!(reorder_wait(0), REORDER_WAIT_DEFAULT);
        assert_eq!(reorder_wait(4), REORDER_WAIT_MIN);
        assert_eq!(reorder_wait(40), Duration::from_millis(75));
        assert_eq!(reorder_wait(500), REORDER_WAIT_MAX);
    }
}
