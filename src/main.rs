mod encoder;
mod serve;

use encoder::{CMTime, Encoder, EncodedFrame};
use screencapturekit::prelude::*;
use std::io::Write;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn list_displays() -> Result<Vec<SCDisplay>, Box<dyn std::error::Error>> {
    let content = SCShareableContent::get()?;
    Ok(content.displays())
}

/// Pick the display to share: an explicit id, else the first portrait display.
pub(crate) fn pick_display(want: Option<u32>) -> Result<SCDisplay, Box<dyn std::error::Error>> {
    let displays = list_displays()?;
    for d in &displays {
        eprintln!("display id={} {}x{} frame={:?}", d.display_id(), d.width(), d.height(), d.frame());
    }
    let found = match want {
        Some(id) => displays.into_iter().find(|d| d.display_id() == id),
        // Prefer a portrait display (the iPad's virtual screen); else the main display.
        None => displays.iter().find(|d| d.height() > d.width()).or(displays.first()).cloned(),
    };
    found.ok_or_else(|| "no matching display (pass --display <id>)".into())
}

fn spike_encode(secs: u64, out_path: &str, display_id: Option<u32>, scale: u32) -> Result<(), Box<dyn std::error::Error>> {
    let display = pick_display(display_id)?;
    let (w, h) = (display.width() * scale, display.height() * scale);
    eprintln!("capturing display {} at {}x{}", display.display_id(), w, h);

    let fps = 30;
    let (tx, rx) = mpsc::channel::<EncodedFrame>();
    let enc = Arc::new(Encoder::new(w as i32, h as i32, fps, 8_000_000, tx)?);

    let filter = SCContentFilter::create().with_display(&display).with_excluding_windows(&[]).build()?;
    let config = SCStreamConfiguration::new()
        .with_width(w)
        .with_height(h)
        .with_pixel_format(PixelFormat::YCbCr_420v)
        .with_fps(fps as u32)
        .with_queue_depth(5)
        .with_shows_cursor(true);
    let mut stream = SCStream::new(&filter, &config)?;
    let enc_cb = Arc::clone(&enc);
    stream.add_output_handler(
        move |sample: CMSampleBuffer, _t: SCStreamOutputType| {
            let img = sample.image_buffer_ptr_borrowed();
            if img.is_null() {
                return; // idle/blank frame status: nothing changed on screen
            }
            let p = sample.presentation_timestamp();
            let pts = CMTime { value: p.value, timescale: p.timescale, flags: p.flags, epoch: p.epoch };
            if let Err(e) = enc_cb.encode(img, pts) {
                eprintln!("{e}");
            }
        },
        SCStreamOutputType::Screen,
    )?;
    stream.start_capture()?;

    // A screen recording: only this user may read it, and never write through an existing
    // file or symlink someone else planted.
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(out_path)?
    };
    let start = Instant::now();
    let (mut frames, mut keys, mut bytes) = (0u64, 0u64, 0u64);
    while start.elapsed() < Duration::from_secs(secs) {
        if let Ok(f) = rx.recv_timeout(Duration::from_millis(200)) {
            frames += 1;
            keys += f.keyframe as u64;
            bytes += f.data.len() as u64;
            file.write_all(&f.data)?;
        }
    }
    stream.stop_capture()?;
    eprintln!("RESULT frames={frames} keyframes={keys} bytes={bytes} secs={secs}");
    Ok(())
}

/// Finder, Spotlight and login launches have no terminal: log to
/// ~/Library/Logs/RustyPad/rustypad.log (the previous run kept as rustypad.1.log).
fn log_to_file() {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let Ok(home) = std::env::var("HOME") else { return };
    let dir = std::path::PathBuf::from(home).join("Library/Logs/RustyPad");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join("rustypad.log");
    let old = dir.join("rustypad.1.log");
    let open = |path: &std::path::Path| {
        if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(path) {
            unsafe { dup2(f.as_raw_fd(), 2) };
        }
    };
    let _ = std::fs::rename(&path, &old);
    open(&path);
    // Keep the log bounded: past LOG_MAX bytes, start a new file (the previous one is kept).
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_secs(30));
        if std::fs::metadata(&path).map(|m| m.len() > LOG_MAX).unwrap_or(false) {
            let _ = std::fs::rename(&path, &old);
            open(&path);
        }
    });
}

/// Largest log file before it is rotated (two files are kept).
const LOG_MAX: u64 = 5 * 1024 * 1024;

unsafe extern "C" {
    fn dup2(from: i32, to: i32) -> i32;
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // No command (or only a legacy -psn_ argument from Finder): run the menu-bar app.
    if args.iter().skip(1).all(|a| a.starts_with("-psn_")) {
        log_to_file();
        let opts = serve::Options { port: 8765, display: None, scale: None, default_size: (744, 1133), mirror: false, keep_dock: true, app: true, tap_click: false };
        if let Err(e) = serve::run(opts) {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let display = flag("--display").and_then(|v| v.parse().ok());
    let scale_opt: Option<u32> = flag("--scale").and_then(|v| v.parse().ok());
    let scale = scale_opt.unwrap_or(2);
    let res = match args.get(1).map(String::as_str) {
        Some("displays") => list_displays().map(|ds| {
            for d in ds {
                println!("{} {}x{} {:?}", d.display_id(), d.width(), d.height(), d.frame());
            }
        }),
        Some("spike-encode") => {
            let secs = flag("--secs").and_then(|v| v.parse().ok()).unwrap_or(5);
            let out = flag("--out").unwrap_or_else(|| {
                std::env::temp_dir().join(format!("rustypad-spike-{}.h264", std::process::id())).to_string_lossy().into_owned()
            });
            spike_encode(secs, &out, display, scale)
        }
        Some("serve") => {
            let port = flag("--port").and_then(|v| v.parse().ok()).unwrap_or(8765);
            // Default: an extended portrait screen sized for iPad mini; --mirror shares an existing display.
            let size = flag("--size")
                .and_then(|v| v.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))))
                .filter(|&(w, h): &(u32, u32)| (320..=2048).contains(&w) && (320..=2048).contains(&h))
                .unwrap_or((744, 1133));
            let mirror = args.iter().any(|a| a == "--mirror");
            let keep_dock = !args.iter().any(|a| a == "--allow-dock-on-ipad");
            // Tap on the iPad to Click was removed: always off.
            serve::run(serve::Options { port, display, scale: scale_opt, default_size: size, mirror, keep_dock, app: false, tap_click: false })
        }
        _ => {
            eprintln!("usage: rustypad serve [--port N] [--size WxH | --mirror | --display ID] [--scale N] [--allow-dock-on-ipad] | (no command: menu-bar app) | displays | spike-encode [--secs N] [--out FILE] [--display ID] [--scale N]");
            std::process::exit(2);
        }
    };
    if let Err(e) = res {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
