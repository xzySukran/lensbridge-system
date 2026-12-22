//! Decoder thread: H.264 access units -> I420 -> (scaled NV12) -> frame sink.
//!
//! Latency rules:
//! * every access unit must be decoded (P-frames depend on each other), but if
//!   newer frames are already queued the scaling/output of the stale one is skipped;
//! * the queue is tiny; if it overflows we drop and ask for a keyframe instead of
//!   building up delay.
use lb_frame::scale::I420;
use openh264::{decoder::Decoder, formats::YUVSource};
use parking_lot::Mutex;
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError},
        Arc,
    },
    time::{Duration, Instant},
};

pub const PREVIEW_W: usize = 384;

/// Where decoded frames go (the virtual camera on Windows).
pub trait FrameSink: Send {
    fn submit(&mut self, img: &I420<'_>, timestamp_us: u64);
    /// Called ~10x/s even without frames (heartbeats, reconnecting the mapping).
    fn tick(&mut self) {}
    /// Human-readable status for the control panel.
    fn status(&self) -> String;
}

/// Sink used on non-Windows platforms and in headless tests.
#[cfg_attr(any(windows, feature = "check-windows"), allow(dead_code))]
#[derive(Default)]
pub struct NullSink {
    pub frames: u64,
}

impl FrameSink for NullSink {
    fn submit(&mut self, _img: &I420<'_>, _ts: u64) {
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
}

impl VideoPipeline {
    pub fn start(sink: Box<dyn FrameSink>) -> Self {
        let (tx, rx) = sync_channel(6);
        let p = Self {
            tx,
            queued: Arc::new(AtomicUsize::new(0)),
            stats: Arc::new(Mutex::new(VideoStats::default())),
            preview: Arc::new(Mutex::new(Preview::default())),
            need_keyframe: Arc::new(AtomicBool::new(false)),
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
                        sink.submit(&img, start.elapsed().as_micros() as u64);
                        preview_counter += 1;
                        if preview_counter.is_multiple_of(3) {
                            self.update_preview(&img);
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

    /// Small RGBA thumbnail for the control panel (nearest sampling, BT.601 limited range).
    fn update_preview(&self, img: &I420<'_>) {
        let pw = PREVIEW_W.min(img.width);
        let ph = ((img.height * pw) / img.width.max(1)).max(1);
        let mut out = vec![0u8; pw * ph * 4];
        for py in 0..ph {
            let sy = py * img.height / ph;
            for px in 0..pw {
                let sx = px * img.width / pw;
                let y = img.y[sy * img.stride_y + sx] as i32 - 16;
                let u = img.u[(sy / 2) * img.stride_uv + sx / 2] as i32 - 128;
                let v = img.v[(sy / 2) * img.stride_uv + sx / 2] as i32 - 128;
                let c = 298 * y;
                let r = (c + 409 * v + 128) >> 8;
                let g = (c - 100 * u - 208 * v + 128) >> 8;
                let b = (c + 516 * u + 128) >> 8;
                let o = (py * pw + px) * 4;
                out[o] = r.clamp(0, 255) as u8;
                out[o + 1] = g.clamp(0, 255) as u8;
                out[o + 2] = b.clamp(0, 255) as u8;
                out[o + 3] = 255;
            }
        }
        let mut p = self.preview.lock();
        p.width = pw;
        p.height = ph;
        p.rgba = out;
        p.generation += 1;
    }
}
