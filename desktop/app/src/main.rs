//! LensBridge – use an iPhone/iPad camera (Safari only) as a Windows webcam.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod config;
mod h264;
mod jitter;
mod look;
mod net;
mod rtc;
mod session;
mod update;
mod ui;
mod video;
#[cfg(any(windows, feature = "check-windows"))]
mod win;

use session::{Command, Shared};
use std::time::Duration;
use video::{FrameSink, VideoPipeline};

struct Args {
    server: Option<String>,
    headless: bool,
}

fn parse_args() -> Args {
    let mut a = Args { server: None, headless: false };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--server" => a.server = it.next(),
            "--headless" => a.headless = true,
            "-h" | "--help" => {
                println!("lensbridge [--server wss://host/ws] [--headless]");
                std::process::exit(0);
            }
            _ => {}
        }
    }
    a
}

fn init_logging(headless: bool) {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,webrtc=warn,rtc=warn,rtc_ice=warn,rtc_dtls=warn,rtc_srtp=warn"));
    let log_file = (!headless)
        .then(config::dir)
        .flatten()
        .and_then(|d| {
            std::fs::create_dir_all(&d).ok()?;
            std::fs::File::create(d.join("lensbridge.log")).ok()
        });
    match log_file {
        Some(f) => tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false).with_writer(std::sync::Mutex::new(f)).init(),
        None => tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).init(),
    }
}

fn make_sink() -> Box<dyn FrameSink> {
    #[cfg(any(windows, feature = "check-windows"))]
    {
        Box::new(win::ShmSink::new())
    }
    #[cfg(not(any(windows, feature = "check-windows")))]
    {
        Box::new(video::NullSink::default())
    }
}

fn main() {
    let args = parse_args();
    init_logging(args.headless);
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let mut cfg = config::Config::load();
    if let Some(s) = args.server.as_deref().and_then(config::normalize_server_url) {
        cfg.server_url = s;
    }
    tracing::info!("LensBridge {} – server {}", env!("CARGO_PKG_VERSION"), cfg.server_url);

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(3).enable_all().build().expect("tokio runtime");
    let video = VideoPipeline::start(make_sink(), cfg.look.clone());
    let shared = Shared::new(&cfg.server_url, &cfg.effective_phone_url(), cfg.video.clone());
    {
        // background update check (download-web/latest.json)
        let (url, shared) = (cfg.update_url.clone(), shared.clone());
        std::thread::spawn(move || {
            if let Some(latest) = update::check(&url) {
                tracing::info!("update available: {}", latest.version);
                *shared.update.lock() = Some(latest);
                shared.update(|_| {});
            }
        });
    }
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let session = rt.spawn(session::run(cfg.server_url.clone(), video.clone(), shared.clone(), cmd_rx));

    #[cfg(any(windows, feature = "check-windows"))]
    let (_vcam, vcam_status) = match win::VirtualCamera::start() {
        Ok((cam, status)) => (Some(cam), Ok(status)),
        Err(e) => {
            tracing::error!("virtual camera: {e}");
            (None, Err(e))
        }
    };
    #[cfg(not(any(windows, feature = "check-windows")))]
    let vcam_status: Result<String, String> = Err("hanya tersedia di Windows 11".into());

    // Test hook for automated UI screenshots: write the pairing code + PIN to a file.
    if let Ok(path) = std::env::var("LB_TEST_PAIRING_FILE") {
        let shared = shared.clone();
        std::thread::spawn(move || loop {
            let u = shared.ui.lock().clone();
            if let (Some(c), Some(p)) = (&u.code, &u.pin) {
                let _ = std::fs::write(&path, format!("{c} {p}"));
            }
            std::thread::sleep(Duration::from_millis(300));
        });
    }
    if args.headless {
        run_headless(&rt, &shared, &video, &cmd_tx);
    } else if let Err(e) = ui::run(shared, video, cmd_tx.clone(), vcam_status, cfg) {
        tracing::error!("ui: {e}");
    }
    let _ = cmd_tx.send(Command::Shutdown);
    let _ = rt.block_on(async { tokio::time::timeout(Duration::from_secs(3), session).await });
}

/// Prints pairing info / status as JSON lines; used for servers without a desktop and for tests.
fn run_headless(
    rt: &tokio::runtime::Runtime,
    shared: &std::sync::Arc<Shared>,
    video: &VideoPipeline,
    cmd_tx: &tokio::sync::mpsc::UnboundedSender<Command>,
) {
    rt.block_on(async {
        let mut last = (None, None, session::PhoneState::Waiting, 0u64);
        let mut tick = tokio::time::interval(Duration::from_millis(200));
        let mut stats_every = 0u32;
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => break,
                _ = tick.tick() => {}
            }
            let u = shared.ui.lock().clone();
            let decoded = video.stats.lock().decoded;
            if (u.code.clone(), u.pin.clone()) != (last.0.clone(), last.1.clone()) {
                if let (Some(c), Some(p)) = (&u.code, &u.pin) {
                    println!("{}", serde_json::json!({"event": "pairing", "code": c, "pin": p, "url": u.phone_url}));
                }
            }
            if u.phone != last.2 {
                println!("{}", serde_json::json!({"event": "phone", "state": format!("{:?}", u.phone), "notice": u.notice}));
            }
            stats_every += 1;
            if decoded != last.3 && stats_every.is_multiple_of(5) {
                let s = video.stats.lock().clone();
                println!(
                    "{}",
                    serde_json::json!({"event": "video", "decoded": s.decoded, "width": s.width, "height": s.height,
                        "fps": s.fps, "pipeline_ms": s.pipeline_ms, "errors": s.decode_errors})
                );
                last.3 = decoded;
            }
            last = (u.code, u.pin, u.phone, last.3);
        }
    });
    let _ = cmd_tx.send(Command::Shutdown);
}
