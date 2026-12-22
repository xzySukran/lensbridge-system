//! Decoder thread: H.264 access units -> I420 -> (scaled NV12) -> frame sink.
//!
//! Latency rules:
//! * every access unit must be decoded (P-frames depend on each other), but if
//!   newer frames are already queued the scaling/output of the stale one is skipped;
//! * the queue is tiny; if it overflows we drop and ask for a keyframe instead of
//!   building up delay.
use crate::look::{self, Look, PhoneOrientation, Scratch};
use lb_frame::scale::I420;
use openh264::{decoder::Decoder, formats::YUVSource};
use parking_lot::Mutex;
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
        mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError},
        Arc,
    },
    time::{Duration, Instant},
};

pub const PREVIEW_W: usize = 384;

/// Where processed frames go (the virtual camera on Windows).
pub trait FrameSink: Send {
    /// Output size wanted right now, or `None` when nobody is using the camera
    /// (then only the small preview is rendered, to save CPU).
    fn target(&mut self) -> Option<(u32, u32)>;
    /// One NV12 frame of the size returned by [`target`](Self::target).
    fn submit(&mut self, nv12: &[u8], width: u32, height: u32, timestamp_us: u64);
    /// Called ~10x/s even without frames (heartbeats, reconnecting the mapping).
    fn tick(&mut self) {}
    /// Human-readable status for the control panel.
    fn status(&self) -> String;
}

/// Sink used on non-Windows platforms and in headless tests (renders 1280x720).
#[cfg_attr(any(windows, feature = "check-windows"), allow(dead_code))]
#[derive(Default)]
pub struct NullSink {
    pub frames: u64,
}

impl FrameSink for NullSink {
    fn target(&mut self) -> Option<(u32, u32)> {
        Some((1280, 720))
    }
    fn submit(&mut self, _nv12: &[u8], _w: u32, _h: u32, _ts: u64) {
        self.frames += 1;
    }
    fn status(&self) -> String {
        format!("tanpa kamera virtual ({} frame)", self.frames)
    }
}

pub enum VideoMsg {
    Frame { data: Vec<u8>, received: Instant },
    Reset,
}

#[derive(Debug, Clone, Default)]
pub struct VideoStats {
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    pub decoded: u64,
    pub skipped_output: u64,
    pub decode_errors: u64,
    /// Average time from "last RTP packet of the frame received" to "frame in sink".
    pub pipeline_ms: f32,
    /// Average time spent on orientation + beauty effects.
    pub effects_ms: f32,
    pub last_frame: Option<Instant>,
    pub sink_status: String,
}

#[derive(Default)]
pub struct Preview {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
    pub generation: u64,
}

#[derive(Clone)]
pub struct VideoPipeline {
    tx: SyncSender<VideoMsg>,
    queued: Arc<AtomicUsize>,
    pub stats: Arc<Mutex<VideoStats>>,
    pub preview: Arc<Mutex<Preview>>,
    /// Set when the receiver needs an IDR (decoder error / overflow).
    pub need_keyframe: Arc<AtomicBool>,
    /// Orientation / beauty settings from the control panel.
    pub look: Arc<Mutex<Look>>,
    /// Phone orientation (motion sensor) and whether the front camera is used.
    pub phone: Arc<Mutex<(PhoneOrientation, bool)>>,
    /// Round-trip time reported by the phone (ms), used to size the loss-recovery wait.
    pub rtt_ms: Arc<AtomicU32>,
}

impl VideoPipeline {
    pub fn start(sink: Box<dyn FrameSink>, look: Look) -> Self {
        let (tx, rx) = sync_channel(6);
        let p = Self {
            tx,
            queued: Arc::new(AtomicUsize::new(0)),
            stats: Arc::new(Mutex::new(VideoStats::default())),
            preview: Arc::new(Mutex::new(Preview::default())),
            need_keyframe: Arc::new(AtomicBool::new(false)),
            look: Arc::new(Mutex::new(look)),
            phone: Arc::new(Mutex::new((PhoneOrientation::Unknown, false))),
            rtt_ms: Arc::new(AtomicU32::new(0)),
        };
        let worker = p.clone();
        std::thread::Builder::new()
            .name("decoder".into())
            .spawn(move || worker.run(rx, sink))
            .expect("spawn decoder thread");
        p
    }

    /// Non-blocking; returns false (and flags a keyframe request) if the queue is full.
    pub fn submit(&self, msg: VideoMsg) -> bool {
        self.queued.fetch_add(1, Ordering::AcqRel);
        match self.tx.try_send(msg) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.queued.fetch_sub(1, Ordering::AcqRel);
                self.need_keyframe.store(true, Ordering::Release);
                false
            }
        }
    }

    pub fn reset(&self) {
        let _ = self.tx.send(VideoMsg::Reset);
        self.queued.fetch_add(1, Ordering::AcqRel);
    }

    fn run(self, rx: Receiver<VideoMsg>, mut sink: Box<dyn FrameSink>) {
        let start = Instant::now();
        let mut decoder = Decoder::new().expect("openh264 decoder");
        let mut fps_window: (Instant, u64) = (Instant::now(), 0);
        let mut preview_counter = 0u32;
        let mut last_tick = Instant::now();
        let mut out = Vec::new();
        let mut small = Vec::new();
        let mut scratch = Scratch::default();
        loop {
            let msg = match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => {
                    sink.tick();
                    self.stats.lock().sink_status = sink.status();
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            };
            let backlog = self.queued.fetch_sub(1, Ordering::AcqRel) - 1;
            if last_tick.elapsed() > Duration::from_millis(100) {
                sink.tick();
                last_tick = Instant::now();
            }
            let (data, received) = match msg {
                VideoMsg::Reset => {
                    decoder = Decoder::new().expect("openh264 decoder");
                    let mut s = self.stats.lock();
                    *s = VideoStats { sink_status: sink.status(), ..Default::default() };
                    continue;
                }
                VideoMsg::Frame { data, received, .. } => (data, received),
            };
            match decoder.decode(&data) {
                Ok(Some(yuv)) => {
                    let (w, h) = yuv.dimensions();
                    let (sy, su, _sv) = yuv.strides();
                    let img = I420 { width: w, height: h, y: yuv.y(), u: yuv.u(), v: yuv.v(), stride_y: sy, stride_uv: su };
                    let mut s = self.stats.lock();
                    s.decoded += 1;
                    s.width = w as u32;
                    s.height = h as u32;
                    s.last_frame = Some(Instant::now());
                    drop(s);
                    if backlog == 0 {
                        let look_now = self.look.lock().clone();
                        let (phone, front) = *self.phone.lock();
                        preview_counter += 1;
                        let want_preview = preview_counter.is_multiple_of(3);
                        let t = Instant::now();
                        if let Some((ow, oh)) = sink.target() {
                            let (ow, oh) = (ow as usize, oh as usize);
                            out.resize(ow * oh * 3 / 2, 0);
                            look::render(&img, &look_now, phone, front, &mut out, ow, oh, &mut scratch);
                            let fx = t.elapsed().as_secs_f32() * 1000.0;
                            sink.submit(&out, ow as u32, oh as u32, start.elapsed().as_micros() as u64);
                            if want_preview {
                                self.set_preview(&out, ow, oh);
                            }
                            let mut s = self.stats.lock();
                            s.effects_ms = if s.effects_ms == 0.0 { fx } else { s.effects_ms * 0.9 + fx * 0.1 };
                        } else if want_preview {
                            let (pw, ph) = (PREVIEW_W, PREVIEW_W * 9 / 16);
                            small.resize(pw * ph * 3 / 2, 0);
                            look::render(&img, &look_now, phone, front, &mut small, pw, ph, &mut scratch);
                            self.set_preview(&small, pw, ph);
                        }
                        let ms = received.elapsed().as_secs_f32() * 1000.0;
                        let mut s = self.stats.lock();
                        s.pipeline_ms = if s.pipeline_ms == 0.0 { ms } else { s.pipeline_ms * 0.9 + ms * 0.1 };
                    } else {
                        self.stats.lock().skipped_output += 1;
                    }
                    fps_window.1 += 1;
                    let el = fps_window.0.elapsed();
                    if el >= Duration::from_secs(1) {
                        let mut s = self.stats.lock();
                        s.fps = fps_window.1 as f32 / el.as_secs_f32();
                        s.sink_status = sink.status();
                        fps_window = (Instant::now(), 0);
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::debug!("decode error: {e}");
                    self.stats.lock().decode_errors += 1;
                    self.need_keyframe.store(true, Ordering::Release);
                }
            }
        }
    }

    /// Small RGBA thumbnail of exactly what the camera apps receive.
    fn set_preview(&self, nv12: &[u8], w: usize, h: usize) {
        let (pw, ph, rgba) = look::nv12_to_rgba_thumb(nv12, w, h, PREVIEW_W);
        let mut p = self.preview.lock();
        p.width = pw;
        p.height = ph;
        p.rgba = rgba;
        p.generation += 1;
    }
}
