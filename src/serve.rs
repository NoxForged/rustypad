//! LAN streaming server: an HTTP page for the iPad plus WebRTC (H.264, video only).
//!
//! Capture runs only while at least one viewer is connected. A viewer needs the
//! per-Mac key (kept in Application Support) to get a WebRTC answer.

use crate::encoder::{CMTime, EncodedFrame, Encoder};
use bytes::Bytes;
use rtc::interceptor::{Attribute, Interceptor, Packet, Registry, Slot, StreamInfo, TaggedPacket};
use rtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::sansio;
use std::collections::VecDeque;
use webrtc::media_stream::track_local::TrackLocalEvent;
use rtc::media_stream::MediaStreamTrack;
use rtc::peer_connection::configuration::RTCConfigurationBuilder;
use rtc::peer_connection::configuration::interceptor_registry::register_default_interceptors;
use rtc::peer_connection::configuration::media_engine::{MIME_TYPE_H264, MediaEngine};
use rtc::peer_connection::sdp::RTCSessionDescription;
use rtc::rtp_transceiver::rtp_sender::{
    RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
};
use screencapturekit::prelude::*;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP;
use rtc::rtp::codec::h264::H264Payloader;
use rtc::rtp::packetizer::Payloader;
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCIceGatheringState, RTCPeerConnectionState,
};
use webrtc::runtime::{Sender, channel, default_runtime};

const VIEWER_HTML: &str = include_str!("viewer.html");
/// Home-screen icon for the iPad (no key needed: it is the public app icon).
const TOUCH_ICON: &[u8] = include_bytes!("apple-touch-icon.png");

/// Quality slider, smoother → sharper: (frames per second, average bit rate).
/// Default: the smoothest step (60 fps, 10 Mbit/s). Measured on an Apple-silicon MacBook with motion on
/// screen: 60 fps ~10% CPU, 56.5 fps decoded on the iPad, 0 dropped; 30 fps ~7% CPU, 28.8 fps.
const QUALITY: [(i32, i32); 5] = [(60, 10_000_000), (45, 9_000_000), (30, 8_000_000), (24, 12_000_000), (15, 16_000_000)];
/// After the last viewer leaves, the screen stays this long before "remove right away"
/// removes it: the page reconnects on every rotation or full-screen change.
const REMOVE_DEBOUNCE: Duration = Duration::from_secs(5);
const KEEP_SCREEN: Duration = Duration::from_secs(120);
const IDLE_LIMIT: Duration = Duration::from_secs(600);
/// A failed capture start is tried again after 1 s, then 2, 4 … up to this.
const MAX_CAPTURE_BACKOFF: Duration = Duration::from_secs(30);

/// Screen Recording permission, without nagging. macOS shows its permission prompt each time
/// ScreenCaptureKit is asked while permission is missing (or was given to a differently signed
/// copy, as after every update of the ad hoc signed download), so asking every second made the
/// prompt come back after every click. While permission is missing, ScreenCaptureKit is asked at
/// most once, plus once per user action (sharing turned on, a quality or mirror change);
/// otherwise the silent CGPreflightScreenCaptureAccess is polled until it says yes.
#[derive(Default)]
struct PermGate {
    ok: bool,
    probed: bool,
    /// Preflight said no while capture worked: don't trust it again this run.
    preflight_lied: bool,
    /// Missing permission was seen (a refused probe or capture). The Mac shows it even with no iPad.
    missing: bool,
    /// ScreenCaptureKit refused although preflight said yes, so preflight can't show when that
    /// changes: only a user action (`rearm`) or reopening RustyPad tries again.
    wait_for_user: bool,
    checked_at: Option<Instant>,
}

impl PermGate {
    const POLL: Duration = Duration::from_secs(2);

    /// May capture be tried now? `preflight` never shows anything; `probe` asks
    /// ScreenCaptureKit and may show macOS's prompt.
    fn allowed(&mut self, now: Instant, preflight: impl Fn() -> bool, probe: impl FnOnce() -> bool) -> bool {
        if self.ok || self.preflight_lied {
            return true;
        }
        if self.wait_for_user || self.checked_at.is_some_and(|t| now.duration_since(t) < Self::POLL) {
            return false;
        }
        self.checked_at = Some(now);
        if preflight() {
            self.ok = true;
            self.missing = false;
            return true;
        }
        if !self.probed {
            self.probed = true;
            if probe() {
                self.ok = true;
                self.preflight_lied = true;
                self.missing = false;
                return true;
            }
        }
        self.missing = true;
        false
    }

    /// With no iPad connected: notice permission arriving, silently, so the Mac stops saying it's missing.
    fn idle_check(&mut self, now: Instant, preflight: impl Fn() -> bool) {
        if !self.missing || self.wait_for_user || self.checked_at.is_some_and(|t| now.duration_since(t) < Self::POLL) {
            return;
        }
        self.checked_at = Some(now);
        if preflight() {
            self.missing = false;
        }
    }

    /// Capture started.
    fn worked(&mut self, preflight: impl Fn() -> bool) {
        self.ok = true;
        self.missing = false;
        self.wait_for_user = false;
        if !preflight() {
            self.preflight_lied = true;
        }
    }

    /// Capture failed; `refused` = the error says macOS declined it (TCC). True when missing
    /// permission is why: then wait for it, don't retry. The failed start already asked
    /// ScreenCaptureKit, so it counts as the one probe.
    fn failed(&mut self, now: Instant, refused: bool, preflight: impl Fn() -> bool) -> bool {
        let pre = preflight();
        if !refused && (self.preflight_lied || pre) {
            return false;
        }
        self.ok = false;
        self.preflight_lied = false;
        self.probed = true;
        self.missing = true;
        self.wait_for_user = pre;
        self.checked_at = Some(now);
        true
    }

    /// The user did something (sharing on, a setting that restarts capture): allow one more ask.
    fn rearm(&mut self) {
        if !self.ok {
            self.probed = false;
            self.wait_for_user = false;
            self.checked_at = None;
        }
    }
}

/// ScreenCaptureKit's refusal reads "… The user declined TCCs for application, window, display capture".
fn refused_by_macos(e: &dyn std::fmt::Display) -> bool {
    let m = e.to_string();
    m.contains("TCC") || m.contains("declined")
}

fn screen_recording_allowed() -> bool {
    unsafe { CGPreflightScreenCaptureAccess() }
}

enum CaptureCmd {
    /// Something changed (viewer count, sharing, a setting): re-check the state.
    Wake,
    Keyframe,
    /// A new size is waiting in `Shared::pending_resize`. Applied by the capture thread
    /// only, so creating, removing, starting, stopping and resizing never race each other.
    ResizePending,
    /// Quality or mirror mode changed: restart capture with the new settings.
    Restart,
}

/// Settings the menu changes at run time (the menu keeps them in NSUserDefaults).
pub struct Settings {
    /// 0 follow the iPad, 1 portrait, 2 landscape.
    pub orientation: AtomicU8,
    /// Index into QUALITY.
    pub quality: AtomicU8,
    /// Show the Mac's own screen instead of an extra screen.
    pub mirror: AtomicBool,
    pub keep_dock: AtomicBool,
    /// After 10 min with no iPad: 0 sleep, 1 quit, 2 never stop.
    pub idle: AtomicU8,
    /// When the iPad leaves: 0 remove the screen (after REMOVE_DEBOUNCE), 1 keep it KEEP_SCREEN.
    pub disconnect: AtomicU8,
    /// Tap to Click (removed): forced off at launch, so touches never become clicks.
    pub tap_click: AtomicBool,
}

/// Published to the menu bar.
#[derive(Clone, Copy, PartialEq)]
#[repr(i32)]
enum AppState {
    Stopped = 0,
    Waiting = 1,
    Live = 2,
    Sleeping = 3,
    /// Sharing is on but the port is taken by another app.
    PortBusy = 4,
    /// An iPad is connected but macOS doesn't let RustyPad record the screen yet.
    NeedsPermission = 5,
}

struct Shared {
    /// The listener could not bind its port (another app has it).
    port_busy: AtomicBool,
    /// The pairing key (Reset Pairing Key replaces it).
    key: std::sync::RwLock<String>,
    port: u16,
    settings: Settings,
    /// Sharing on = the HTTP listener is up.
    sharing: tokio::sync::watch::Sender<bool>,
    /// True when the page should turn the picture (Orientation forced, not mirroring).
    turn: tokio::sync::watch::Sender<bool>,
    /// True while an iPad waits for Screen Recording permission: the page says what to do.
    needs_permission: tokio::sync::watch::Sender<bool>,
    /// Bumped to disconnect every viewer (Stop sharing).
    kick: tokio::sync::watch::Sender<u64>,
    /// One permit per WebRTC connection, from offer to goodbye.
    peers: Arc<tokio::sync::Semaphore>,
    frames: broadcast::Sender<Arc<(Instant, EncodedFrame)>>,
    capture: std::sync::Mutex<mpsc::Sender<CaptureCmd>>,
    viewers: AtomicUsize,
    /// Newest requested size (latest wins). The channel gets one notification per
    /// empty→full transition, so a flood of requests can't grow the queue.
    pending_resize: std::sync::Mutex<Option<(u32, u32)>>,
    /// The iPad's last reported viewport (w << 32 | h), before orientation is applied.
    last_viewport: AtomicU64,
    /// Current virtual display id (0 = none), for the Dock toggle.
    vdisplay_id: AtomicU32,
    /// The display being captured right now (0 = none): where taps land.
    shown_display: AtomicU32,
    /// Nonces handed out by GET /nonce and not used yet.
    nonces: std::sync::Mutex<Nonces>,
    /// One /stats token per WebRTC connection (at most MAX_PEERS), gone with the connection.
    stats_tokens: std::sync::Mutex<Vec<String>>,
    /// The live connection of each page (by the page's random id): a page that reconnects
    /// ends its old connection, so quick reconnects can't use up the connection slots.
    page_sessions: std::sync::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Notify>>>,
    /// The page whose watching connection just ended on its own (Wi-Fi blip, iPad asleep), and
    /// when: for RESERVE_FOR the screen stays that page's, so it gets it back first.
    screen_reserved: std::sync::Mutex<Option<(String, Instant)>>,
    /// Counts iPads that started watching, so the network watcher can tell whether one came
    /// back after the Mac changed networks.
    joins: AtomicU64,
}

impl Shared {
    fn send(&self, cmd: CaptureCmd) {
        let _ = self.capture.lock().unwrap().send(cmd);
    }

    fn request_resize(&self, w: u32, h: u32) {
        let mut p = self.pending_resize.lock().unwrap();
        let notify = p.is_none();
        *p = Some((w, h));
        drop(p);
        if notify {
            self.send(CaptureCmd::ResizePending);
        }
    }

    /// The iPad reported its visible size: apply the orientation setting and resize.
    fn viewport(&self, w: u32, h: u32) {
        self.last_viewport.store(((w as u64) << 32) | h as u64, Ordering::SeqCst);
        let (w, h) = match self.settings.orientation.load(Ordering::SeqCst) {
            1 if w > h => (h, w),
            2 if h > w => (h, w),
            _ => (w, h),
        };
        self.request_resize(w, h);
    }

    fn update_turn(&self) {
        let t = self.settings.orientation.load(Ordering::SeqCst) != 0 && !self.settings.mirror.load(Ordering::SeqCst);
        self.turn.send_if_modified(|cur| std::mem::replace(cur, t) != t);
    }

    fn set_sharing(&self, on: bool) {
        self.sharing.send_replace(on);
        if !on {
            self.kick.send_modify(|g| *g += 1);
            // No iPad keeps a claim on the screen once sharing is stopped.
            *self.screen_reserved.lock().unwrap() = None;
        }
        self.send(CaptureCmd::Wake);
    }
}

static CTL: std::sync::OnceLock<Arc<Shared>> = std::sync::OnceLock::new();

/// Menu → core. Never blocks: it only stores values and queues commands.
#[unsafe(no_mangle)]
pub extern "C" fn rp_ctl(cmd: i32, value: i32) {
    let Some(s) = CTL.get() else { return };
    let v = value.max(0) as u8;
    match cmd {
        1 => s.set_sharing(value != 0),
        2 => {
            s.settings.orientation.store(v.min(2), Ordering::SeqCst);
            s.update_turn();
            let p = s.last_viewport.load(Ordering::SeqCst);
            if p != 0 {
                s.viewport((p >> 32) as u32, p as u32);
            }
        }
        3 => {
            let q = v.min(QUALITY.len() as u8 - 1);
            if s.settings.quality.swap(q, Ordering::SeqCst) != q {
                s.send(CaptureCmd::Restart);
            }
        }
        4 => {
            let changed = s.settings.mirror.swap(value != 0, Ordering::SeqCst) != (value != 0);
            s.update_turn();
            if changed {
                s.send(CaptureCmd::Restart);
            }
        }
        5 => {
            // Applied by the capture thread, the only owner of the screen (no race with removal).
            s.settings.keep_dock.store(value != 0, Ordering::SeqCst);
            s.send(CaptureCmd::Wake);
        }
        6 => {
            s.settings.idle.store(v.min(2), Ordering::SeqCst);
            s.send(CaptureCmd::Wake);
        }
        7 => {
            s.settings.disconnect.store(v.min(1), Ordering::SeqCst);
            s.send(CaptureCmd::Wake);
        }
        8 => {
            s.settings.tap_click.store(value != 0, Ordering::SeqCst);
            if value == 0 {
                unsafe { rp_input_pointer(0, 3, 0.0, 0.0) };
            }
        }
        9 => {
            // Reset Pairing Key: every iPad must scan the new QR code; drop who is watching.
            match new_key() {
                Ok(k) => {
                    *s.key.write().unwrap() = k;
                    s.kick.send_modify(|g| *g += 1);
                    // An iPad on the old key can't come back, so it keeps no claim on the screen.
                    *s.screen_reserved.lock().unwrap() = None;
                    s.send(CaptureCmd::Wake);
                    eprintln!("pairing key reset: every iPad must pair again");
                }
                Err(e) => eprintln!("pairing key reset failed: {e}"),
            }
        }
        _ => {}
    }
}

/// The pairing link (with the key) for the QR window. Returns its length, or -1.
/// The link names the Mac by its Bonjour name (Name.local), so the iPad's saved home-screen
/// app keeps finding the Mac after it changes networks. `by_ip` != 0 (or no Bonjour name)
/// uses the Mac's current address instead, for networks that block Bonjour.
/// The caller wipes the buffer after use; the link is never logged.
#[unsafe(no_mangle)]
pub extern "C" fn rp_pair_url(by_ip: i32, buf: *mut u8, cap: i32) -> i32 {
    let Some(s) = CTL.get() else { return -1 };
    // No address means no network: the iPad can't reach the Mac by any name.
    let Ok(ip) = lan_ip() else { return -1 };
    let host = match (by_ip, bonjour_host()) {
        (0, Some(name)) => name,
        _ => ip.to_string(),
    };
    let url = pair_link(&host, s.port, &s.key.read().unwrap());
    if buf.is_null() || url.len() >= cap.max(0) as usize {
        return -1;
    }
    unsafe { std::ptr::copy_nonoverlapping(url.as_ptr(), buf, url.len()) };
    url.len() as i32
}

/// Largest virtual display size in points (the shim's backing store is 4096 pixels at 2x).
const MAX_POINTS: u32 = 2048;
/// rp_vdisplay_resize: the new size failed AND the old size could not be confirmed.
const RESIZE_UNRECOVERED: u32 = u32::MAX;

/// Parse "WxH" from the iPad page; only sane, even sizes are accepted.
fn parse_viewport(v: &str) -> Option<(u32, u32)> {
    let (w, h) = v.split_once('x')?;
    let (w, h): (u32, u32) = (w.trim().parse().ok()?, h.trim().parse().ok()?);
    let ok = |n: u32| (320..=MAX_POINTS).contains(&n);
    (ok(w) && ok(h)).then_some((w & !1, h & !1))
}

fn h264_codec() -> RTCRtpCodec {
    RTCRtpCodec {
        mime_type: MIME_TYPE_H264.to_owned(),
        clock_rate: 90000,
        channels: 0,
        sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e033".to_owned(),
        rtcp_feedback: vec![],
    }
}

/// Last in the interceptor chain: passes the iPad's keyframe requests (PLI, FIR) on to the
/// app, which asks the encoder for a fresh keyframe. Other inbound RTCP stops here as usual
/// (NACKs are already answered by the NACK responder from its packet buffer).
#[derive(Default)]
struct KeyframeRequests {
    read_queue: VecDeque<TaggedPacket>,
    write_queue: VecDeque<TaggedPacket>,
}

impl sansio::Protocol<TaggedPacket, TaggedPacket, ()> for KeyframeRequests {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
    type Error = rtc::shared::error::Error;
    type Time = Instant;

    fn handle_read(&mut self, mut msg: TaggedPacket) -> Result<(), Self::Error> {
        if let Packet::Rtcp(packets) = &msg.message.packet {
            let requests: Vec<Box<dyn rtc::rtcp::Packet>> = packets
                .iter()
                .filter(|p| p.as_any().is::<PictureLossIndication>() || p.as_any().is::<FullIntraRequest>())
                .cloned()
                .collect();
            if requests.is_empty() {
                return Ok(());
            }
            msg.message.packet = Packet::Rtcp(requests);
            msg.message.add(Attribute::DeliverToApplication);
        }
        self.read_queue.push_back(msg);
        Ok(())
    }
    fn poll_read(&mut self) -> Option<Self::Rout> {
        self.read_queue.pop_front()
    }
    fn handle_write(&mut self, msg: TaggedPacket) -> Result<(), Self::Error> {
        self.write_queue.push_back(msg);
        Ok(())
    }
    fn poll_write(&mut self) -> Option<Self::Wout> {
        self.write_queue.pop_front()
    }
}

impl Interceptor for KeyframeRequests {
    fn bind_local_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_local_stream(&mut self, _info: &StreamInfo) {}
    fn bind_remote_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_remote_stream(&mut self, _info: &StreamInfo) {}
}

/// One screen at a time (two screens are coming soon): at most one WebRTC connection,
/// connecting or watching. The same page connecting again takes its own slot over. A page id
/// is kept by the iPad across reloads and reopening the home-screen app (viewer.html).
const MAX_PEERS: usize = 1;
/// How long the same page's reconnect waits for its old connection to let go of the slot.
const SLOT_HANDOVER: Duration = Duration::from_secs(5);
/// After a watching iPad drops off on its own (Wi-Fi blip, iPad asleep), the screen stays its
/// own this long, so it gets the screen back when it reconnects before a waiting second iPad.
const RESERVE_FOR: Duration = Duration::from_secs(15);

/// True while the screen is held for another page that just dropped off. A page asking within
/// that time is busy; the page it is held for (or anyone once the time is up) clears the hold.
fn reserved_for_other(reserved: &std::sync::Mutex<Option<(String, Instant)>>, page: Option<&str>, now: Instant) -> bool {
    let mut r = reserved.lock().unwrap();
    let held_for_other = match r.as_ref() {
        Some((id, at)) if now.saturating_duration_since(*at) < RESERVE_FOR => page != Some(id.as_str()),
        _ => false,
    };
    if !held_for_other {
        *r = None;
    }
    held_for_other
}

/// Another page holds the one screen: the page is told so (423) and waits for it to leave.
#[derive(Debug)]
struct Busy;

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("another screen is showing")
    }
}

impl std::error::Error for Busy {}

/// Takes the one screen slot. A page that just replaced its own old connection waits for that
/// connection to end (it was told to). Any other page never waits or queues: it is busy at once,
/// so a page polling from a second iPad can't slip in while the first one reconnects.
async fn take_screen_slot(peers: &Arc<tokio::sync::Semaphore>, replacing_own: bool) -> Result<tokio::sync::OwnedSemaphorePermit, Busy> {
    if replacing_own {
        tokio::time::timeout(SLOT_HANDOVER, Arc::clone(peers).acquire_owned()).await.ok().and_then(|r| r.ok()).ok_or(Busy)
    } else {
        Arc::clone(peers).try_acquire_owned().map_err(|_| Busy)
    }
}

/// At most this many HTTP requests at once; more are refused.
const MAX_HTTP_CONNECTIONS: usize = 64;
/// One device may hold this many connections at once, so a single LAN host can't fill the pool.
const MAX_HTTP_PER_IP: usize = 4;
/// The request line and headers must all arrive within this time.
const HTTP_HEADER_DEADLINE: Duration = Duration::from_secs(3);
/// One HTTP request, from the first byte to the answer (an offer waits up to 3 s for ICE).
const HTTP_REQUEST_DEADLINE: Duration = Duration::from_secs(20);

/// Aborts a task when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// No new frame for this long means the screen is still (60 fps sends one every ~17 ms).
const STILL_SCREEN_AFTER: Duration = Duration::from_millis(100);

/// At most one requested keyframe per this long (a keyframe is several times a normal frame).
const KEYFRAME_REQUEST_GAP: Duration = Duration::from_millis(500);

/// A viewer still without its keyframe after this long asks for it again.
const KEYFRAME_RETRY: Duration = Duration::from_secs(1);

/// A still screen delivers no frames, so the last one is sent again as an ordinary frame.
/// Often at first: each repeat sharpens the picture, and it takes about a second of them
/// (measured: encoder::tests::still_screen_sizes; once a second alone did not sharpen a
/// keyframe). Then once a second, because an iPad that gets nothing for 3 s asks for a
/// keyframe, and a keyframe is a coarse picture.
const STILL_SHARPEN_FOR: Duration = Duration::from_secs(5);
const STILL_SHARPEN_GAP: Duration = Duration::from_millis(100);
const STILL_HEARTBEAT: Duration = Duration::from_secs(1);

// ── key ──────────────────────────────────────────────────────────────────────

fn key_path() -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    let home = std::env::var("HOME")?;
    let dir = std::path::PathBuf::from(home).join("Library/Application Support/RustyPad");
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(dir.join("viewer-key"))
}

/// The saved key. Only a missing file makes a new one: any other read error stops here, so a
/// passing glitch can't silently unpair every iPad.
fn load_or_create_key() -> Result<String, Box<dyn std::error::Error>> {
    match std::fs::read_to_string(key_path()?) {
        Ok(k) => {
            let k = k.trim().to_string();
            if k.len() == 32 && k.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Ok(k);
            }
            eprintln!("pairing key file is damaged: making a new key (every iPad must pair again)");
            new_key()
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => new_key(),
        Err(e) => Err(format!("could not read the pairing key file: {e}").into()),
    }
}

/// A fresh random key, saved (0600) in place of the old one. Written to a temporary file
/// and renamed over the old one, so a crash mid-write never leaves a half-written key.
fn new_key() -> Result<String, Box<dyn std::error::Error>> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = key_path()?;
    let mut raw = [0u8; 16];
    std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut raw)?;
    let k: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let tmp = path.with_extension("new");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    std::io::Write::write_all(&mut f, k.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, &path)?;
    Ok(k)
}

/// Constant-time string compare. The key itself is never sent any more; this now checks
/// the per-connection /stats token.
fn key_matches(expected: &str, got: &str) -> bool {
    let (a, b) = (expected.as_bytes(), got.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

// ── pairing handshake ────────────────────────────────────────────────────────
//
// The handshake never sends the key (the page itself still comes over plain HTTP: see the
// security model in docs/ARCHITECTURE.md). The page asks for a nonce (GET /nonce), then proves it
// knows the key:   X-RustyPad-Auth = hex HMAC-SHA256(key, "offer" | nonce | offer body).
// The Mac proves the same in its answer, before the page uses it:
//                  X-RustyPad-Auth = hex HMAC-SHA256(key, "answer" | nonce | token | answer body).
// The HMAC key is the 32 ASCII characters of the key as written in the pairing link; nonce
// and token are their 32 hex characters (fixed length, so the parts cannot be shifted); the
// bodies are the HTTP bodies byte for byte.

/// A nonce from GET /nonce is good for one offer within this time.
const NONCE_TTL: Duration = Duration::from_secs(30);
/// At most this many nonces wait to be used; the oldest is dropped first.
const MAX_NONCES: usize = 64;
/// One device may hold this many unused nonces; its own oldest goes first, so a flood from
/// one address can't push out the nonce another iPad is about to use.
const MAX_NONCES_PER_IP: usize = 4;
const OFFER_LABEL: &[u8] = b"offer";
const ANSWER_LABEL: &[u8] = b"answer";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if b.len() % 2 != 0 {
        return None;
    }
    b.chunks(2)
        .map(|p| {
            let hi = (p[0] as char).to_digit(16)?;
            let lo = (p[1] as char).to_digit(16)?;
            Some((hi * 16 + lo) as u8)
        })
        .collect()
}

/// 16 random bytes as 32 hex characters (nonces and stats tokens).
fn random_hex16() -> Result<String, ring::error::Unspecified> {
    use ring::rand::SecureRandom;
    let mut raw = [0u8; 16];
    ring::rand::SystemRandom::new().fill(&mut raw)?;
    Ok(hex(&raw))
}

/// hex HMAC-SHA256(key, parts joined end to end).
fn hmac_hex(key: &[u8], parts: &[&[u8]]) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key);
    hex(ring::hmac::sign(&key, &parts.concat()).as_ref())
}

/// Checks a hex HMAC-SHA256 in constant time (ring::hmac::verify).
fn hmac_ok(key: &[u8], parts: &[&[u8]], tag_hex: &str) -> bool {
    let Some(tag) = unhex(tag_hex) else { return false };
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key);
    ring::hmac::verify(&key, &parts.concat(), &tag).is_ok()
}

/// Nonces handed out and not used yet, oldest first.
#[derive(Default)]
struct Nonces {
    live: VecDeque<(String, std::net::IpAddr, Instant)>,
}

impl Nonces {
    fn issue(&mut self, nonce: String, from: std::net::IpAddr, now: Instant) {
        self.live.retain(|(_, _, at)| now.duration_since(*at) < NONCE_TTL);
        if self.live.iter().filter(|(_, ip, _)| *ip == from).count() >= MAX_NONCES_PER_IP {
            if let Some(i) = self.live.iter().position(|(_, ip, _)| *ip == from) {
                self.live.remove(i);
            }
        }
        while self.live.len() >= MAX_NONCES {
            self.live.pop_front();
        }
        self.live.push_back((nonce, from, now));
    }

    /// Handed out, not used, not expired. Does not use it up.
    fn is_live(&self, nonce: &str, now: Instant) -> bool {
        self.live.iter().any(|(n, _, at)| n == nonce && now.duration_since(*at) < NONCE_TTL)
    }

    /// Uses the nonce up. True only if it was handed out, not used before and not expired.
    fn take(&mut self, nonce: &str, now: Instant) -> bool {
        let Some(i) = self.live.iter().position(|(n, _, _)| n == nonce) else { return false };
        self.live.remove(i).is_some_and(|(_, _, at)| now.duration_since(at) < NONCE_TTL)
    }
}

/// The offer carries a correct MAC over a nonce that is still good; the nonce is used up.
/// The MAC is checked first, so only someone who has the key can use a nonce up; taking it
/// is one step under the lock, so the same offer sent twice at once passes only once.
#[derive(Debug, PartialEq)]
enum OfferAuth {
    Ok,
    /// Wrong MAC: not this Mac's key (403).
    BadMac,
    /// Right MAC, but the nonce is gone (used, expired or pushed out): the page gets a new one (409).
    StaleNonce,
}

fn offer_authorized(key: &str, nonces: &std::sync::Mutex<Nonces>, nonce: &str, auth: &str, body: &[u8], now: Instant) -> OfferAuth {
    if !hmac_ok(key.as_bytes(), &[OFFER_LABEL, nonce.as_bytes(), body], auth) {
        OfferAuth::BadMac
    } else if !nonces.lock().unwrap().take(nonce, now) {
        OfferAuth::StaleNonce
    } else {
        OfferAuth::Ok
    }
}

/// A /stats token, accepted while its viewer's connection lives; forgotten on drop.
struct StatsToken {
    shared: Arc<Shared>,
    token: String,
}

impl StatsToken {
    fn register(shared: &Arc<Shared>, token: String) -> StatsToken {
        shared.stats_tokens.lock().unwrap().push(token.clone());
        StatsToken { shared: Arc::clone(shared), token }
    }
}

impl Drop for StatsToken {
    fn drop(&mut self) {
        self.shared.stats_tokens.lock().unwrap().retain(|t| t != &self.token);
    }
}

/// The pairing link. The key goes in the fragment (#k=): browsers never send it in a request.
fn pair_link(host: &str, port: u16, key: &str) -> String {
    format!("http://{host}:{port}/#k={key}")
}

/// A Bonjour local host name is used in a link only if it is one plain DNS label.
fn bonjour_label(name: &str) -> Option<&str> {
    let ok = (1..=63).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-');
    ok.then_some(name)
}

/// The Mac's Bonjour name ("Name.local", System Settings → General → Sharing → Local
/// hostname). iPads on the same network find it with multicast DNS whatever address the Mac
/// has, so a link that uses it survives moving between Wi-Fi networks and hotspots.
fn bonjour_host() -> Option<String> {
    use std::ffi::{c_char, c_void};
    #[link(name = "SystemConfiguration", kind = "framework")]
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn SCDynamicStoreCopyLocalHostName(store: *const c_void) -> *const c_void;
        fn CFStringGetCString(s: *const c_void, buf: *mut c_char, size: isize, encoding: u32) -> u8;
        fn CFRelease(cf: *const c_void);
    }
    const UTF8: u32 = 0x0800_0100; // kCFStringEncodingUTF8
    let mut buf = [0 as c_char; 256];
    let ok = unsafe {
        let s = SCDynamicStoreCopyLocalHostName(std::ptr::null());
        if s.is_null() {
            return None;
        }
        let ok = CFStringGetCString(s, buf.as_mut_ptr(), buf.len() as isize, UTF8);
        CFRelease(s);
        ok != 0
    };
    if !ok {
        return None;
    }
    let name = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }.to_str().ok()?;
    bonjour_label(name).map(|n| format!("{n}.local"))
}

/// The address the video goes out on: the one the iPad's request arrived on, if that is a
/// private IPv4 address (the page may have found the Mac by name on any of its interfaces),
/// else the routed LAN address.
fn ice_ip(local: Option<std::net::IpAddr>) -> std::io::Result<std::net::IpAddr> {
    match local {
        Some(std::net::IpAddr::V4(v4)) if v4.is_private() => Ok(std::net::IpAddr::V4(v4)),
        _ => lan_ip(),
    }
}

/// How long an iPad that was watching gets to come back by itself after the Mac's address
/// changes, before the menu says so.
const NETWORK_RETURN: Duration = Duration::from_secs(60);
/// An iPad that watched this recently before the change counts as one that should come back.
const NETWORK_RECENT: Duration = Duration::from_secs(120);

/// After the Mac's address changed at `changed`: the iPad is overdue if none joined since.
fn network_hint_due(changed: Instant, joins_then: u64, joins_now: u64, now: Instant) -> bool {
    joins_now == joins_then && now.duration_since(changed) >= NETWORK_RETURN
}

/// Watches the Mac's address. A paired iPad finds the Mac again by its Bonjour name; if one
/// that was watching hasn't come back a minute after a network change (a network that blocks
/// Bonjour), the menu offers a fresh pairing code.
async fn watch_network(shared: Arc<Shared>) {
    let mut last = lan_ip().ok();
    // macOS renames the Mac (Name-2.local) when another device answers to its name: links
    // saved with the old name then reach nobody, so a name change counts like a new network.
    let mut last_name = bonjour_host();
    let mut seen: Option<Instant> = None; // last time an iPad was watching
    let mut pending: Option<(Instant, u64)> = None; // address changed with an iPad recently on
    let mut hinted = false;
    // The hint up is for a rename: a watching iPad doesn't clear it, an iPad that joins after
    // the rename does (it can only have come through a new link: the old name is dead).
    let mut renamed: Option<u64> = None;
    loop {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let now = Instant::now();
        let joins = shared.joins.load(Ordering::SeqCst);
        let watching = shared.viewers.load(Ordering::SeqCst) > 0;
        if watching {
            seen = Some(now);
        }
        let name = bonjour_host();
        let mut changed = false;
        if name.is_some() && name != last_name {
            eprintln!(
                "bonjour name changed to {}: iPads saved with the old name must pair again",
                name.as_deref().unwrap_or("")
            );
            // A saved link with the old name is dead whether or not an iPad is watching now:
            // say so at once, and keep saying it until an iPad joins again (a watching one doesn't
            // count). Rare miss: a page that still reaches the old name (iPad DNS cache) clears it.
            if last_name.is_some() {
                renamed = Some(joins);
                hinted = true;
                pending = None;
                unsafe { rp_app_network_hint(1) };
            }
            last_name = name.clone();
        }
        if let Ok(ip) = lan_ip() {
            if last.is_some_and(|old| old != ip) {
                eprintln!(
                    "network changed: this Mac is now {ip}; paired iPads reconnect through {}",
                    name.as_deref().unwrap_or("(no Bonjour name: pair again)")
                );
                changed = true;
            }
            last = Some(ip);
        }
        if changed && seen.is_some_and(|t| now.duration_since(t) < NETWORK_RECENT) {
            pending = Some((now, joins));
        }
        if let Some((changed, joins_then)) = pending {
            if joins != joins_then {
                pending = None; // an iPad came back by itself
            } else if network_hint_due(changed, joins_then, joins, now) {
                pending = None;
                // Still watching a minute later: the iPad never lost the Mac (a VPN came up).
                if !watching {
                    hinted = true;
                    eprintln!("network changed: the iPad has not come back; the menu offers a new pairing code");
                    unsafe { rp_app_network_hint(1) };
                }
            }
        }
        if renamed.is_some_and(|j| joins != j) {
            renamed = None;
        }
        if hinted && watching && renamed.is_none() {
            hinted = false;
            unsafe { rp_app_network_hint(0) };
        }
    }
}

/// The Mac's LAN address: the interface the OS would route outbound traffic through.
/// Connecting a UDP socket sends no packet.
fn lan_ip() -> std::io::Result<std::net::IpAddr> {
    let routed = (|| {
        let s = std::net::UdpSocket::bind("0.0.0.0:0")?;
        s.connect("192.0.2.1:9")?;
        Ok::<_, std::io::Error>(s.local_addr()?.ip())
    })();
    if let Ok(std::net::IpAddr::V4(v4)) = routed {
        if v4.is_private() {
            return routed;
        }
    }
    // No default route (Wi-Fi without internet), or it goes through a VPN: use the Mac's own
    // private address on the local network instead.
    private_ipv4_interface().map(std::net::IpAddr::V4).ok_or(()).or_else(|_| routed)
}

/// A private IPv4 address on an interface that is up (not loopback), Wi-Fi/Ethernet (en*) first.
fn private_ipv4_interface() -> Option<std::net::Ipv4Addr> {
    let mut found: Vec<(String, std::net::Ipv4Addr)> = Vec::new();
    unsafe {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 {
            return None;
        }
        let mut p = head;
        while !p.is_null() {
            let ifa = &*p;
            p = ifa.ifa_next;
            let flags = ifa.ifa_flags as i32;
            if ifa.ifa_addr.is_null() || (*ifa.ifa_addr).sa_family as i32 != libc::AF_INET {
                continue;
            }
            if flags & libc::IFF_UP == 0 || flags & libc::IFF_RUNNING == 0 || flags & libc::IFF_LOOPBACK != 0 {
                continue;
            }
            let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
            let ip = std::net::Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
            if ip.is_private() {
                let name = std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned();
                found.push((name, ip));
            }
        }
        libc::freeifaddrs(head);
    }
    found.sort_by_key(|(name, _)| (name != "en0", !name.starts_with("en")));
    found.first().map(|(_, ip)| *ip)
}

// ── capture thread ───────────────────────────────────────────────────────────

struct Active {
    stream: SCStream,
    enc: Arc<Encoder>,
    erx: mpsc::Receiver<EncodedFrame>,
    cb_total: Arc<AtomicUsize>,
    cb_images: Arc<AtomicUsize>,
}

fn start_capture(display_id: u32, scale: Option<u32>, (fps, bitrate): (i32, i32)) -> Result<Active, Box<dyn std::error::Error>> {
    let display = crate::pick_display(Some(display_id))?;
    // Capture at the display's real pixel size (2x on a Retina/HiDPI mode) unless --scale is given.
    let (mut wp, mut hp, mut wx, mut hx) = (0u32, 0u32, 0u32, 0u32);
    let have = unsafe { rp_display_mode(display.display_id(), &mut wp, &mut hp, &mut wx, &mut hx) } == 1;
    let (w, h) = match scale {
        Some(sc) => (display.width() * sc, display.height() * sc),
        None if have && wx > 0 && hx > 0 => (wx, hx),
        None => (display.width() * 2, display.height() * 2),
    };
    eprintln!("capture: start display {} at {}x{} (mode {wp}x{hp} pt), {fps} fps, {} Mbit/s", display.display_id(), w, h, bitrate / 1_000_000);
    let (etx, erx) = mpsc::channel::<EncodedFrame>();
    let enc = Arc::new(Encoder::new(w as i32, h as i32, fps, bitrate, etx)?);
    let filter = SCContentFilter::create().with_display(&display).with_excluding_windows(&[]).build()?;
    let config = SCStreamConfiguration::new()
        .with_width(w)
        .with_height(h)
        .with_pixel_format(PixelFormat::YCbCr_420v)
        .with_fps(fps as u32)
        .with_queue_depth(4) // one buffer stays held as the last frame
        .with_shows_cursor(true);
    let mut stream = SCStream::new(&filter, &config)?;
    let enc_cb = Arc::clone(&enc);
    let cb_total = Arc::new(AtomicUsize::new(0));
    let cb_images = Arc::new(AtomicUsize::new(0));
    let (cbt, cbi) = (Arc::clone(&cb_total), Arc::clone(&cb_images));
    stream.add_output_handler(
        move |sample: CMSampleBuffer, _t: SCStreamOutputType| {
            cbt.fetch_add(1, Ordering::Relaxed);
            let img = sample.image_buffer_ptr_borrowed();
            if img.is_null() {
                return;
            }
            cbi.fetch_add(1, Ordering::Relaxed);
            let p = sample.presentation_timestamp();
            let pts = CMTime { value: p.value, timescale: p.timescale, flags: p.flags, epoch: p.epoch };
            if let Err(e) = enc_cb.encode(img, pts) {
                eprintln!("encode: {e}");
            }
        },
        SCStreamOutputType::Screen,
    )?;
    stream.start_capture()?;
    Ok(Active { stream, enc, erx, cb_total, cb_images })
}

/// Stop capture. Touches have no screen to land on until capture starts again: forget the
/// shown display and let go of any held mouse button.
fn stop(active: &mut Option<Active>, shared: &Shared) {
    shared.shown_display.store(0, Ordering::SeqCst);
    unsafe { rp_input_pointer(0, 3, 0.0, 0.0) };
    if let Some(a) = active.take() {
        let _ = a.stream.stop_capture(); // synchronous: returns once capture has stopped
        eprintln!("capture: stopped");
    }
}

/// The virtual display while it exists: id and size in points.
struct VDisplay {
    id: u32,
    size: (u32, u32),
}

fn remove_display(vd: &mut Option<VDisplay>, shared: &Shared) {
    if let Some(d) = vd.take() {
        unsafe {
            rp_dockguard_set(0, 0);
            rp_vdisplay_destroy();
        }
        shared.vdisplay_id.store(0, Ordering::SeqCst);
        shared.shown_display.store(0, Ordering::SeqCst);
        eprintln!("virtual display {}: removed", d.id);
    }
}

/// The only owner of the capture stream and of the virtual display: it creates the
/// screen when an iPad connects, resizes it, and removes it when the iPad is gone.
///
/// States: Stopped (sharing off: no listener, no screen) · Waiting (listener only) ·
/// Live (iPad connected: screen + capture) · after the iPad leaves the screen stays
/// REMOVE_DEBOUNCE or KEEP_SCREEN, then goes · Sleeping (IDLE_LIMIT with no iPad and
/// idle = sleep: listener only, so the iPad reconnects at once).
fn capture_thread(rx: mpsc::Receiver<CaptureCmd>, shared: Arc<Shared>, fixed_display: Option<u32>, scale: Option<u32>, default_size: (u32, u32)) {
    const MIN_RESIZE_GAP: Duration = Duration::from_millis(500);
    let s = &shared.settings;
    let mut active: Option<Active> = None;
    let mut vd: Option<VDisplay> = None;
    let mut desired = default_size;
    // A size the display refused: not retried until the iPad asks again.
    let mut refused: Option<(u32, u32)> = None;
    let mut last_resize: Option<Instant> = None;
    let mut retry_at: Option<Instant> = None;
    let mut backoff = Duration::from_secs(1);
    let mut perm = PermGate::default();
    let mut no_viewer_since = Instant::now();
    let mut was_sharing = false;
    let mut sleeping = false;
    let mut idle_setting = s.idle.load(Ordering::SeqCst);
    // The Dock guard setting last applied to the current screen.
    let mut dock_applied: Option<bool> = None;
    // When the last frame was sent again as a keyframe (still screen).
    let mut last_repeat: Option<Instant> = None;
    let mut published: Option<AppState> = None;
    let (mut stat_at, mut encoded) = (Instant::now(), 0usize);
    loop {
        // Collect every pending command; the newest Resize wins (coalesced). With no
        // capture running, wake at least twice a second for the timers.
        let mut cmds = Vec::new();
        if active.is_none() {
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(c) => cmds.push(c),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
        loop {
            match rx.try_recv() {
                Ok(c) => cmds.push(c),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    stop(&mut active, &shared);
                    remove_display(&mut vd, &shared);
                    return;
                }
            }
        }
        let (mut keyframe, mut restart) = (false, false);
        for c in cmds {
            match c {
                CaptureCmd::Wake => {}
                CaptureCmd::Keyframe => keyframe = true,
                CaptureCmd::ResizePending => {
                    if let Some(sz) = shared.pending_resize.lock().unwrap().take() {
                        desired = sz;
                        refused = None;
                    }
                }
                CaptureCmd::Restart => restart = true,
            }
        }

        // macOS ended the screen by itself: forget it, so it is made again below.
        if vd.is_some() && unsafe { rp_vdisplay_take_terminated() } != 0 {
            eprintln!("virtual display: ended by macOS; making a new one");
            stop(&mut active, &shared);
            remove_display(&mut vd, &shared);
            // Make it again now, not after a capture backoff meant for the old screen.
            retry_at = None;
            backoff = Duration::from_secs(1);
        }

        let sharing = *shared.sharing.borrow();
        if sharing && !was_sharing {
            no_viewer_since = Instant::now();
            perm.rearm();
        }
        // A new "after 10 minutes" choice counts from now, and wakes a sleeping app.
        let idle_now = s.idle.load(Ordering::SeqCst);
        if idle_now != idle_setting {
            idle_setting = idle_now;
            no_viewer_since = Instant::now();
            sleeping = false;
        }
        was_sharing = sharing;
        let want = sharing && shared.viewers.load(Ordering::SeqCst) > 0;
        let mirror = fixed_display.is_some() || s.mirror.load(Ordering::SeqCst);
        if restart {
            stop(&mut active, &shared);
            retry_at = None;
            perm.rearm();
        }

        // Without Screen Recording permission there is nothing to show: no extra screen and no
        // capture attempts (each one would bring macOS's prompt back), just wait for permission.
        let allowed = want && perm.allowed(Instant::now(), screen_recording_allowed, || SCShareableContent::get().is_ok());
        if !want {
            perm.idle_check(Instant::now(), screen_recording_allowed);
        }
        let waiting_for_permission = want && !allowed;
        if shared.needs_permission.send_if_modified(|v| std::mem::replace(v, waiting_for_permission) != waiting_for_permission) {
            eprintln!("{}", if waiting_for_permission {
                "screen recording: not allowed yet; waiting for it without asking again \
                 (System Settings → Privacy & Security → Screen & System Audio Recording)"
            } else if allowed {
                "screen recording: allowed"
            } else {
                "screen recording: no iPad waiting any more"
            });
        }

        if waiting_for_permission {
            sleeping = false;
            no_viewer_since = Instant::now();
            stop(&mut active, &shared);
            remove_display(&mut vd, &shared);
            retry_at = None;
            backoff = Duration::from_secs(1);
        } else if want {
            sleeping = false;
            no_viewer_since = Instant::now();
            if mirror {
                // Mirror: capture the Mac's own screen; no extra screen.
                if vd.is_some() {
                    stop(&mut active, &shared);
                    remove_display(&mut vd, &shared);
                }
            } else if vd.is_none() {
                if retry_at.is_none_or(|t| Instant::now() >= t) {
                    stop(&mut active, &shared);
                    let (w, h) = desired;
                    let id = unsafe { rp_vdisplay_create(w, h) };
                    if id != 0 {
                        // Record the size macOS actually applied, not the one asked for.
                        let (mut wp, mut hp, mut wx, mut hx) = (0u32, 0u32, 0u32, 0u32);
                        let have = unsafe { rp_display_mode(id, &mut wp, &mut hp, &mut wx, &mut hx) } == 1;
                        let size = if have && wx == wp * 2 && hx == hp * 2 { (wp, hp) } else { (0, 0) };
                        eprintln!("virtual display {id}: asked {w}x{h}, got {wp}x{hp} points ({wx}x{hx} pixels)");
                        let keep = s.keep_dock.load(Ordering::SeqCst);
                        unsafe { rp_dockguard_set(id, keep as i32) };
                        dock_applied = Some(keep);
                        shared.vdisplay_id.store(id, Ordering::SeqCst);
                        vd = Some(VDisplay { id, size });
                        refused = None;
                        last_resize = Some(Instant::now());
                    } else {
                        eprintln!("could not create the virtual display (retrying in 1 s)");
                        retry_at = Some(Instant::now() + Duration::from_secs(1));
                    }
                }
            } else if let Some(d) = vd.as_mut().filter(|d| d.size != desired && refused != Some(desired)) {
                // Rate limit: at most one display change per MIN_RESIZE_GAP.
                if let Some(t) = last_resize {
                    let wait = MIN_RESIZE_GAP.saturating_sub(t.elapsed());
                    if !wait.is_zero() {
                        std::thread::sleep(wait);
                    }
                }
                stop(&mut active, &shared);
                let (w, h) = desired;
                let id = unsafe { rp_vdisplay_resize(w, h) };
                if id == RESIZE_UNRECOVERED {
                    // Neither the new nor the old size could be confirmed: forget the
                    // cached size; the next request from the iPad tries again.
                    d.size = (0, 0);
                    refused = Some(desired);
                    eprintln!("resize to {w}x{h} failed and the old size did not come back; will retry");
                } else if id != 0 {
                    d.size = (w, h);
                    eprintln!("virtual display {id}: resized to {w}x{h} points");
                } else {
                    // Keep the old size; don't retry the same size every loop.
                    eprintln!("resize to {w}x{h} failed; kept {}x{}", d.size.0, d.size.1);
                    refused = Some(desired);
                }
                last_resize = Some(Instant::now());
            }
            let target = if mirror { Some(fixed_display.unwrap_or_else(|| unsafe { CGMainDisplayID() })) } else { vd.as_ref().map(|d| d.id) };
            if let Some(target) = target {
                if active.is_none() && retry_at.is_none_or(|t| Instant::now() >= t) {
                    let q = QUALITY[(s.quality.load(Ordering::SeqCst) as usize).min(QUALITY.len() - 1)];
                    match start_capture(target, scale, q) {
                        Ok(a) => {
                            shared.shown_display.store(target, Ordering::SeqCst);
                            active = Some(a);
                            retry_at = None;
                            backoff = Duration::from_secs(1);
                            perm.worked(screen_recording_allowed);
                        }
                        Err(e) => {
                            if perm.failed(Instant::now(), refused_by_macos(&e), screen_recording_allowed) {
                                eprintln!("capture error: {e} (no Screen Recording permission)");
                            } else {
                                eprintln!("capture error: {e} (retrying in {} s)", backoff.as_secs());
                                retry_at = Some(Instant::now() + backoff);
                                backoff = (backoff * 2).min(MAX_CAPTURE_BACKOFF);
                            }
                        }
                    }
                }
            }
        } else {
            stop(&mut active, &shared);
            retry_at = None;
            backoff = Duration::from_secs(1);
            let gone = no_viewer_since.elapsed();
            if vd.is_some() {
                let keep = if !sharing {
                    Duration::ZERO
                } else if s.disconnect.load(Ordering::SeqCst) == 1 {
                    KEEP_SCREEN
                } else {
                    REMOVE_DEBOUNCE
                };
                if gone >= keep {
                    remove_display(&mut vd, &shared);
                }
            }
            if !sharing {
                sleeping = false;
            } else if !sleeping && gone >= IDLE_LIMIT {
                match s.idle.load(Ordering::SeqCst) {
                    0 => {
                        remove_display(&mut vd, &shared);
                        sleeping = true;
                        eprintln!("no iPad for 10 min: sleeping (the iPad can still reconnect)");
                    }
                    1 => {
                        remove_display(&mut vd, &shared);
                        eprintln!("no iPad for 10 min: quitting");
                        std::process::exit(0);
                    }
                    _ => {}
                }
            }
        }

        match vd.as_ref() {
            Some(d) => {
                let keep = s.keep_dock.load(Ordering::SeqCst);
                if dock_applied != Some(keep) {
                    unsafe { rp_dockguard_set(d.id, keep as i32) };
                    dock_applied = Some(keep);
                }
            }
            None => dock_applied = None,
        }

        let state = if !sharing {
            AppState::Stopped
        } else if shared.port_busy.load(Ordering::SeqCst) {
            AppState::PortBusy
        } else if waiting_for_permission || perm.missing {
            AppState::NeedsPermission
        } else if want {
            AppState::Live
        } else if sleeping {
            AppState::Sleeping
        } else {
            AppState::Waiting
        };
        if published != Some(state) {
            published = Some(state);
            unsafe { rp_app_set_state(state as i32) };
        }

        match &active {
            Some(a) => {
                if keyframe {
                    // A still screen delivers no frames: send the last one again, as a keyframe,
                    // instead of waiting for something to move (at most once per gap).
                    let still = a.enc.last_frame_age().is_some_and(|t| t >= STILL_SCREEN_AFTER);
                    if still && last_repeat.is_none_or(|t: Instant| t.elapsed() >= KEYFRAME_REQUEST_GAP) {
                        match a.enc.repeat(true) {
                            Ok(true) => {
                                last_repeat = Some(Instant::now());
                                eprintln!("capture: still screen: sent the last frame again as a keyframe");
                            }
                            Ok(false) => a.enc.request_keyframe(),
                            Err(e) => {
                                eprintln!("capture: {e}");
                                a.enc.request_keyframe();
                            }
                        }
                    } else {
                        a.enc.request_keyframe();
                    }
                }
                // Still screen: send the last frame again (see STILL_SHARPEN_FOR). A keyframe
                // that is still wanted goes out with the next repeat, so don't make it wait.
                let sharpening = a.enc.keyframe_wanted() || a.enc.fresh_age().is_some_and(|t| t < STILL_SHARPEN_FOR);
                let gap = if sharpening { STILL_SHARPEN_GAP } else { STILL_HEARTBEAT };
                if a.enc.last_frame_age().is_some_and(|t| t >= gap) {
                    if let Err(e) = a.enc.repeat(false) {
                        eprintln!("capture: {e}");
                    }
                }
                if let Ok(f) = a.erx.recv_timeout(Duration::from_millis(50)) {
                    encoded += 1;
                    let _ = shared.frames.send(Arc::new((Instant::now(), f)));
                }
                if stat_at.elapsed() >= Duration::from_secs(5) {
                    let secs = stat_at.elapsed().as_secs_f64();
                    eprintln!(
                        "capture: {:.1} callbacks/s, {:.1} images/s, {:.1} encoded/s",
                        a.cb_total.swap(0, Ordering::Relaxed) as f64 / secs,
                        a.cb_images.swap(0, Ordering::Relaxed) as f64 / secs,
                        encoded as f64 / secs
                    );
                    (stat_at, encoded) = (Instant::now(), 0);
                }
            }
            None => {
                if retry_at.is_some() {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
}

// ── WebRTC per viewer ────────────────────────────────────────────────────────

#[derive(Clone)]
struct Handler {
    gathered: Sender<()>,
    connected: Sender<()>,
    done: Sender<()>,
    shared: Arc<Shared>,
    /// True while this viewer is counted as watching; input is ignored otherwise.
    live: Arc<AtomicBool>,
    /// Becomes true when a newer connection with this page's id takes the screen.
    bye: tokio::sync::watch::Receiver<bool>,
}

/// One touch message from the page: "d|m|u|c x y", x and y normalized over the screen.
fn parse_touch(data: &[u8]) -> Option<(i32, f64, f64)> {
    if data.len() > 64 {
        return None;
    }
    let text = std::str::from_utf8(data).ok()?;
    let mut it = text.split(' ');
    let phase = match it.next()? {
        "d" => 0,
        "m" => 1,
        "u" => 2,
        "c" => 3, // the page lost the touch: let go of the button
        _ => return None,
    };
    let x: f64 = it.next()?.parse().ok()?;
    let y: f64 = it.next()?.parse().ok()?;
    (it.next().is_none() && x.is_finite() && y.is_finite()).then_some((phase, x, y))
}

/// The page's "input" data channel. Its touch messages are read and ignored (Tap to Click was
/// removed and is forced off). It also tells the
/// page "r" when a newer connection with the same page id took the screen (another window, or
/// another iPad given the same link), so that page says so instead of taking it straight back.
async fn read_input(dc: Arc<dyn DataChannel>, shared: Arc<Shared>, live: Arc<AtomicBool>, mut bye: tokio::sync::watch::Receiver<bool>) {
    if dc.label().await.ok().as_deref() != Some("input") {
        let _ = dc.close().await;
        return;
    }
    // The page turns the picture a quarter only when Orientation is forced (not when
    // following the iPad, and not in mirror mode): "t 1" / "t 0".
    let mut turn = shared.turn.subscribe();
    // "p 1" while the Mac waits for Screen Recording permission (the page says what to do), "p 0" after.
    let mut perm = shared.needs_permission.subscribe();
    let mut first_touch = true;
    let mut first_ignored = true;
    // While the button is held for the iPad, the page repeats the finger's position every
    // 500 ms; 1.5 s of silence means the page is gone, so let go.
    let mut held_until: Option<tokio::time::Instant> = None;
    loop {
        tokio::select! {
            _ = async { tokio::time::sleep_until(held_until.unwrap()).await }, if held_until.is_some() => {
                held_until = None;
                unsafe { rp_input_pointer(0, 3, 0.0, 0.0) };
                eprintln!("input: no word from the iPad for 1.5 s while the button was down: released it");
            }
            ev = dc.poll() => match ev {
                Some(DataChannelEvent::OnOpen) => {
                    eprintln!("input: channel open (tap to click is {})",
                        if shared.settings.tap_click.load(Ordering::SeqCst) { "on" } else { "off" });
                    let t = *turn.borrow_and_update();
                    let _ = dc.send_text(if t { "t 1" } else { "t 0" }).await;
                    if *perm.borrow_and_update() {
                        let _ = dc.send_text("p 1").await;
                    }
                }
                Some(DataChannelEvent::OnMessage(msg)) => {
                    let did = shared.shown_display.load(Ordering::SeqCst);
                    let allowed = live.load(Ordering::SeqCst) && *shared.sharing.borrow() && shared.settings.tap_click.load(Ordering::SeqCst);
                    if (!allowed || did == 0) && first_ignored {
                        first_ignored = false;
                        eprintln!("input: touch ignored (tap to click {}, live {}, sharing {}, display {did})",
                            if shared.settings.tap_click.load(Ordering::SeqCst) { "on" } else { "off" },
                            live.load(Ordering::SeqCst), *shared.sharing.borrow());
                    }
                    if let (true, Some((phase, x, y))) = (allowed && did != 0, parse_touch(&msg.data)) {
                        if first_touch {
                            first_touch = false;
                            eprintln!("input: first touch → clicking on display {did}");
                        }
                        unsafe { rp_input_pointer(did, phase, x, y) };
                        held_until = match phase {
                            0 | 1 if held_until.is_some() || phase == 0 => Some(tokio::time::Instant::now() + Duration::from_millis(1500)),
                            _ => None,
                        };
                    }
                }
                Some(DataChannelEvent::OnClose) | None => break,
                Some(_) => {}
            },
            r = turn.changed() => {
                if r.is_err() { break; }
                let t = *turn.borrow_and_update();
                let _ = dc.send_text(if t { "t 1" } else { "t 0" }).await;
            }
            r = perm.changed() => {
                if r.is_err() { break; }
                let p = *perm.borrow_and_update();
                let _ = dc.send_text(if p { "p 1" } else { "p 0" }).await;
            }
            // Ends with the connection: replaced (tell the page), or the viewer task is gone.
            r = bye.changed() => {
                if r.is_ok() && *bye.borrow_and_update() {
                    let _ = dc.send_text("r").await;
                }
                break;
            }
        }
    }
    unsafe { rp_input_pointer(0, 3, 0.0, 0.0) }; // never leave the button held down
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_data_channel(&self, dc: Arc<dyn DataChannel>) {
        tokio::spawn(read_input(dc, Arc::clone(&self.shared), Arc::clone(&self.live), self.bye.clone()));
    }
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            let _ = self.gathered.try_send(());
        }
    }
    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        eprintln!("viewer: {state}");
        match state {
            RTCPeerConnectionState::Connected => {
                let _ = self.connected.try_send(());
            }
            RTCPeerConnectionState::Failed | RTCPeerConnectionState::Disconnected | RTCPeerConnectionState::Closed => {
                let _ = self.done.try_send(());
            }
            _ => {}
        }
    }
}

/// `generation` is the kick count read before the key was checked: if a key reset or
/// Stop Sharing happened since, this offer was authorized under the old state and is refused.
/// Returns the answer and this connection's /stats token.
async fn answer_offer(shared: Arc<Shared>, offer: RTCSessionDescription, generation: u64, page: Option<String>, local: Option<std::net::IpAddr>) -> Result<(RTCSessionDescription, String), Box<dyn std::error::Error + Send + Sync>> {
    // Held for an iPad that just dropped off: everyone else waits, before touching anything.
    if reserved_for_other(&shared.screen_reserved, page.as_deref(), Instant::now()) {
        return Err(Busy.into());
    }
    // The same page connecting again: end its old connection and take over its slot.
    let replaced = Arc::new(tokio::sync::Notify::new());
    let mut replacing_own = false;
    if let Some(p) = &page {
        if let Some(old) = shared.page_sessions.lock().unwrap().insert(p.clone(), Arc::clone(&replaced)) {
            old.notify_one();
            replacing_own = true;
        }
    }
    let _page_session = PageSession { shared: Arc::clone(&shared), page: page.clone(), me: Arc::clone(&replaced) };
    let permit = match take_screen_slot(&shared.peers, replacing_own).await {
        Ok(p) => p,
        Err(busy) => {
            // A refused second iPad is not logged (it asks every few seconds); this is unusual.
            if replacing_own {
                eprintln!("offer: the page's old connection did not let go within {} s", SLOT_HANDOVER.as_secs());
            }
            return Err(busy.into());
        }
    };
    let reserve_page = page.clone();
    // Subscribed now, so a Stop Sharing during the handshake also ends this connection.
    let mut kick = shared.kick.subscribe();
    if *kick.borrow() != generation {
        return Err("pairing key reset or sharing stopped during the request".into());
    }
    let token = random_hex16().map_err(|_| "no random bytes")?;
    let mut media_engine = MediaEngine::default();
    let codec = RTCRtpCodecParameters { rtp_codec: h264_codec(), payload_type: 102, ..Default::default() };
    media_engine.register_codec(codec, RtpCodecKind::Video)?;
    // "nack pli" comes with the default interceptors; FIR too, for decoders that use it.
    media_engine.register_feedback(RTCPFeedback { typ: "ccm".to_owned(), parameter: "fir".to_owned() }, RtpCodecKind::Video);
    let registry = register_default_interceptors(Registry::new(), &mut media_engine)?
        .with(Slot::from(14_000), KeyframeRequests::default());
    let config = RTCConfigurationBuilder::new().build(); // LAN only: no STUN/TURN servers

    let (gathered_tx, mut gathered_rx) = channel::<()>(1);
    let (connected_tx, mut connected_rx) = channel::<()>(1);
    let (done_tx, mut done_rx) = channel::<()>(1);
    let live = Arc::new(AtomicBool::new(false));
    let (bye_tx, bye_rx) = tokio::sync::watch::channel(false);
    let handler = Arc::new(Handler {
        gathered: gathered_tx,
        connected: connected_tx,
        done: done_tx,
        shared: Arc::clone(&shared),
        live: Arc::clone(&live),
        bye: bye_rx,
    });
    let runtime = default_runtime().ok_or("no async runtime")?;

    let pc = PeerConnectionBuilder::new()
        .with_configuration(config)
        .with_media_engine(media_engine)
        .with_interceptor_registry(registry)
        .with_handler(handler)
        .with_runtime(runtime)
        .with_udp_addrs(vec![format!("{}:0", ice_ip(local)?)])
        .build()
        .await?;

    let ssrc = u32::from_be_bytes(rand_bytes4());
    let track = Arc::new(TrackLocalStaticRTP::new(
        MediaStreamTrack::new(
            "rustypad".to_owned(),
            "rustypad-screen".to_owned(),
            "screen".to_owned(),
            RtpCodecKind::Video,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters { ssrc: Some(ssrc), ..Default::default() },
                codec: h264_codec(),
                ..Default::default()
            }],
        ),
    ));
    // Every failure from here on closes the connection (its socket and tasks) before returning.
    let setup = async {
        let sender = pc.add_track(Arc::clone(&track) as Arc<dyn TrackLocal>).await?;
        pc.set_remote_description(offer).await?;
        let answer = pc.create_answer(None).await?;
        pc.set_local_description(answer).await?;
        let _ = tokio::time::timeout(Duration::from_secs(3), gathered_rx.recv()).await;
        let local = pc.local_description().await.ok_or("no local description")?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>((sender, local))
    }
    .await;
    let (sender, local) = match setup {
        Ok(v) => v,
        Err(e) => {
            let _ = pc.close().await;
            return Err(e);
        }
    };

    // The iPad lost a frame it could not repair: send a fresh keyframe now instead of waiting.
    // Stopped with the viewer (the guard moves into the viewer task below).
    let keyframe_requests = AbortOnDrop({
        let (track, shared) = (Arc::clone(&track), Arc::clone(&shared));
        tokio::spawn(async move {
            let mut last: Option<Instant> = None;
            let mut skipped = 0u32;
            while let Some(ev) = track.poll().await {
                let TrackLocalEvent::OnRtcpPacket(_) = ev else { continue };
                if last.is_some_and(|t| t.elapsed() < KEYFRAME_REQUEST_GAP) {
                    skipped += 1;
                    continue;
                }
                last = Some(Instant::now());
                shared.send(CaptureCmd::Keyframe);
                eprintln!("viewer: keyframe on PLI (skipped {skipped} within {} ms)", KEYFRAME_REQUEST_GAP.as_millis());
                skipped = 0;
            }
        })
    });

    // /stats accepts this token from now until the viewer task below ends (the guard moves into it).
    let stats_token = StatsToken::register(&shared, token.clone());

    tokio::spawn(async move {
        let _keyframe_requests = keyframe_requests;
        let _stats_token = stats_token;
        let _permit = permit;
        let _page_session = _page_session; // held for the life of this connection
        let connected = tokio::select! {
            r = connected_rx.recv() => r.is_some(),
            _ = done_rx.recv() => false,
            _ = kick.changed() => false,
            _ = replaced.notified() => false,
            _ = tokio::time::sleep(Duration::from_secs(20)) => false,
        };
        if !connected {
            eprintln!("viewer: never connected");
            let _ = pc.close().await;
            return;
        }
        let payload_type = match sender.get_parameters().await {
            Ok(p) => match p.rtp_parameters.codecs.first() {
                Some(c) => c.payload_type,
                None => {
                    let _ = pc.close().await;
                    return;
                }
            },
            Err(e) => {
                eprintln!("viewer: {e}");
                let _ = pc.close().await;
                return;
            }
        };
        let mut rx = shared.frames.subscribe();
        if !*shared.sharing.borrow() || *kick.borrow() != generation {
            let _ = pc.close().await;
            return;
        }
        shared.viewers.fetch_add(1, Ordering::SeqCst);
        live.store(true, Ordering::SeqCst);
        // Undoes the two lines above when this task ends, even by a panic in the send loop,
        // so capture and the screen never stay on for a viewer that is gone.
        let _viewer = ViewerGuard { shared: Arc::clone(&shared), live: Arc::clone(&live) };
        shared.joins.fetch_add(1, Ordering::SeqCst);
        unsafe { rp_app_viewer_joined() }; // closes the pairing window
        shared.send(CaptureCmd::Wake);
        shared.send(CaptureCmd::Keyframe);
        let mut waiting_for_key = true;
        // When this wait last asked for a keyframe, and whether asking again was logged.
        let (mut key_asked_at, mut key_asked_again) = (Instant::now(), false);
        // RTP timestamps come from each frame's real capture time, so the iPad's
        // jitter buffer sees frames arriving exactly on schedule and stays near zero.
        let mut payloader = H264Payloader::default();
        let mut seq: u16 = u16::from_be_bytes([rand_bytes4()[0], rand_bytes4()[1]]);
        let ts_base = u32::from_be_bytes(rand_bytes4());
        let mut t0: Option<Instant> = None;
        let (mut stat_at, mut stat_frames, mut stat_bytes) = (Instant::now(), 0u32, 0usize);
        // Cleared when Stop Sharing, a key reset or the same page reconnecting ends it.
        let mut left_on_its_own = true;
        loop {
            tokio::select! {
                _ = done_rx.recv() => break,
                _ = kick.changed() => {
                    left_on_its_own = false;
                    break;
                }
                _ = replaced.notified() => {
                    eprintln!("viewer: replaced by a newer connection with the same page id");
                    left_on_its_own = false;
                    // If that newer connection came from another window or iPad, this page
                    // still listens: tell it ("r"), and give the message a moment to arrive.
                    // shortcut: if its input channel was not open yet it hears nothing and may
                    // take the screen back once; a per-load instance id would fix it if it matters.
                    let _ = bye_tx.send(true);
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    break;
                }
                f = rx.recv() => match f {
                    Ok(item) => {
                        let (at, frame) = (&item.0, &item.1);
                        if waiting_for_key && !frame.keyframe {
                            // The keyframe asked for may have been lost in the encoder: ask again.
                            if key_asked_at.elapsed() >= KEYFRAME_RETRY {
                                key_asked_at = Instant::now();
                                shared.send(CaptureCmd::Keyframe);
                                if !key_asked_again {
                                    key_asked_again = true;
                                    eprintln!("viewer: no keyframe yet, asking again every {} s", KEYFRAME_RETRY.as_secs());
                                }
                            }
                            continue;
                        }
                        waiting_for_key = false;
                        let start = *t0.get_or_insert(*at);
                        // 90 kHz clock, wrapping at 2^32 like RTP (a float cast would stick at u32::MAX after 13 h).
                        let ts = ts_base.wrapping_add((at.duration_since(start).as_nanos() * 90_000 / 1_000_000_000) as u32);
                        stat_frames += 1;
                        stat_bytes += frame.data.len();
                        if stat_at.elapsed() >= Duration::from_secs(5) {
                            let secs = stat_at.elapsed().as_secs_f64();
                            eprintln!("viewer: {:.1} fps, {:.1} Mbit/s", stat_frames as f64 / secs, stat_bytes as f64 * 8.0 / secs / 1e6);
                            (stat_at, stat_frames, stat_bytes) = (Instant::now(), 0, 0);
                        }
                        let payloads = match payloader.payload(1200, &Bytes::from(frame.data.clone())) {
                            Ok(p) => p,
                            Err(e) => { eprintln!("packetize: {e}"); continue; }
                        };
                        let n = payloads.len();
                        let mut failed = false;
                        for (i, payload) in payloads.into_iter().enumerate() {
                            let pkt = rtc::rtp::Packet {
                                header: rtc::rtp::Header {
                                    version: 2,
                                    marker: i + 1 == n,
                                    payload_type,
                                    sequence_number: seq,
                                    timestamp: ts,
                                    ssrc,
                                    ..Default::default()
                                },
                                payload,
                            };
                            seq = seq.wrapping_add(1);
                            if let Err(e) = track.write_rtp(pkt).await {
                                eprintln!("viewer write: {e}");
                                failed = true;
                                break;
                            }
                        }
                        if failed { break; }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        waiting_for_key = true;
                        shared.send(CaptureCmd::Keyframe);
                        (key_asked_at, key_asked_again) = (Instant::now(), false);
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            }
        }
        // Set before this task gives the slot back, so no other page can take it in between.
        if left_on_its_own {
            if let Some(p) = reserve_page {
                *shared.screen_reserved.lock().unwrap() = Some((p, Instant::now()));
            }
        }
        drop(_viewer);
        let _ = pc.close().await;
        eprintln!("viewer: gone");
    });
    Ok((local, token))
}

/// One open connection counted against its device's MAX_HTTP_PER_IP; given back on drop.
struct IpSlot {
    map: Arc<std::sync::Mutex<std::collections::HashMap<std::net::IpAddr, usize>>>,
    ip: std::net::IpAddr,
}

impl IpSlot {
    fn take(map: &Arc<std::sync::Mutex<std::collections::HashMap<std::net::IpAddr, usize>>>, ip: std::net::IpAddr) -> Option<IpSlot> {
        let mut m = map.lock().unwrap();
        let n = m.entry(ip).or_insert(0);
        if *n >= MAX_HTTP_PER_IP {
            return None;
        }
        *n += 1;
        Some(IpSlot { map: Arc::clone(map), ip })
    }
}

impl Drop for IpSlot {
    fn drop(&mut self) {
        let mut m = self.map.lock().unwrap();
        if let Some(n) = m.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.ip);
            }
        }
    }
}

struct ViewerGuard {
    shared: Arc<Shared>,
    live: Arc<AtomicBool>,
}

/// Removes the page's entry when its connection ends, unless a newer one took it over.
struct PageSession {
    shared: Arc<Shared>,
    page: Option<String>,
    me: Arc<tokio::sync::Notify>,
}

impl Drop for PageSession {
    fn drop(&mut self) {
        if let Some(p) = &self.page {
            let mut m = self.shared.page_sessions.lock().unwrap();
            if m.get(p).is_some_and(|n| Arc::ptr_eq(n, &self.me)) {
                m.remove(p);
            }
        }
    }
}

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        self.live.store(false, Ordering::SeqCst);
        unsafe { rp_input_pointer(0, 3, 0.0, 0.0) };
        self.shared.viewers.fetch_sub(1, Ordering::SeqCst);
        self.shared.send(CaptureCmd::Wake);
    }
}

fn rand_bytes4() -> [u8; 4] {
    let mut b = [0u8; 4];
    // getentropy can't fail for 4 bytes on macOS; if it ever does, don't go on with zeros.
    let r = unsafe { libc::getentropy(b.as_mut_ptr().cast(), b.len()) };
    assert_eq!(r, 0, "getentropy failed");
    b
}

// ── minimal HTTP ─────────────────────────────────────────────────────────────

const MAX_REQUEST: usize = 64 * 1024;

async fn respond(stream: &mut TcpStream, status: &str, ctype: &str, body: &[u8]) {
    respond_with(stream, status, ctype, "", body).await
}

/// `extra` is whole header lines, each ending in "\r\n" (or nothing).
async fn respond_with(stream: &mut TcpStream, status: &str, ctype: &str, extra: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\nContent-Security-Policy: frame-ancestors 'none'\r\nConnection: close\r\n{extra}\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body).await;
}

async fn handle_http(mut stream: TcpStream, shared: Arc<Shared>) {
    let mut buf = Vec::with_capacity(8192);
    let mut tmp = [0u8; 8192];
    // Read headers, all within HTTP_HEADER_DEADLINE. The search resumes where the last one
    // stopped, so headers sent a byte at a time cost no more than headers sent at once.
    let headers = async {
        let mut from = 0;
        loop {
            if let Some(i) = buf[from..].windows(4).position(|w| w == b"\r\n\r\n") {
                return Some(from + i + 4);
            }
            from = buf.len().saturating_sub(3);
            if buf.len() > MAX_REQUEST {
                return None;
            }
            match stream.read(&mut tmp).await {
                Ok(n) if n > 0 => buf.extend_from_slice(&tmp[..n]),
                _ => return None,
            }
        }
    };
    let Ok(Some(header_end)) = tokio::time::timeout(HTTP_HEADER_DEADLINE, headers).await else { return };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let (method, target) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
    let path = target.split('?').next().unwrap_or("");
    let header = |name: &str| {
        head.split("\r\n").skip(1).find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string())
        })
    };

    match (method, path) {
        ("GET", "/") => {
            let page = VIEWER_HTML.replace("__RP_BUILD__", env!("RP_BUILD"));
            respond(&mut stream, "200 OK", "text/html; charset=utf-8", page.as_bytes()).await
        }
        ("GET", "/build") => respond(&mut stream, "200 OK", "text/plain", env!("RP_BUILD").as_bytes()).await,
        ("GET", "/apple-touch-icon.png") | ("GET", "/apple-touch-icon-precomposed.png") => {
            respond(&mut stream, "200 OK", "image/png", TOUCH_ICON).await
        }
        ("GET", "/nonce") => {
            // No key needed: a nonce is worth nothing without a MAC made with the key.
            // Good for one offer within NONCE_TTL; at most MAX_NONCES wait at once.
            match random_hex16() {
                Ok(nonce) => {
                    let from = stream.peer_addr().map(|a| a.ip()).unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
                    shared.nonces.lock().unwrap().issue(nonce.clone(), from, Instant::now());
                    respond(&mut stream, "200 OK", "text/plain", nonce.as_bytes()).await
                }
                Err(_) => respond(&mut stream, "500 Internal Server Error", "text/plain", b"random").await,
            }
        }
        ("POST", "/offer") => {
            // Read before the key check: a reset after this point voids the offer.
            let generation = *shared.kick.borrow();
            let nonce = header("x-rustypad-nonce").unwrap_or_default();
            let auth = header("x-rustypad-auth").unwrap_or_default();
            // Refused before the body is read: the request must name a nonce this Mac handed
            // out and has not used yet. The MAC is checked once the body is here.
            let known = shared.nonces.lock().unwrap().is_live(&nonce, Instant::now());
            if !known {
                // Unknown or expired nonce: say so, so the page gets a new one instead of
                // thinking its key was rejected. Only a MAC failure means a wrong key (403).
                return respond(&mut stream, "409 Conflict", "text/plain", b"nonce").await;
            }
            let len: usize = match header("content-length").and_then(|v| v.parse().ok()) {
                Some(n) if n <= MAX_REQUEST => n,
                _ => return respond(&mut stream, "400 Bad Request", "text/plain", b"length").await,
            };
            while buf.len() < header_end + len {
                match tokio::time::timeout(Duration::from_secs(10), stream.read(&mut tmp)).await {
                    Ok(Ok(n)) if n > 0 => buf.extend_from_slice(&tmp[..n]),
                    _ => return,
                }
            }
            let offer_body = &buf[header_end..header_end + len];
            // The key is never sent: the page proves it has it with a MAC over this nonce and
            // this body. The same copy of the key signs the answer below.
            let key = shared.key.read().unwrap().clone();
            // Signed: page id, viewport and body, each header ended by a newline (which a header
            // value can't contain), so none of them can be changed or shifted into another.
            let page_raw = header("x-rustypad-page").unwrap_or_default();
            let viewport_raw = header("x-rustypad-viewport").unwrap_or_default();
            let signed = [page_raw.as_bytes(), b"\n", viewport_raw.as_bytes(), b"\n", offer_body].concat();
            match offer_authorized(&key, &shared.nonces, &nonce, &auth, &signed, Instant::now()) {
                OfferAuth::Ok => {}
                OfferAuth::BadMac => return respond(&mut stream, "403 Forbidden", "text/plain", b"bad auth").await,
                OfferAuth::StaleNonce => return respond(&mut stream, "409 Conflict", "text/plain", b"nonce").await,
            }
            // The page's random id (32 hex), so its reconnects replace its old connection.
            let page = header("x-rustypad-page").filter(|p| p.len() == 32 && p.bytes().all(|b| b.is_ascii_hexdigit()));
            let offer: RTCSessionDescription = match serde_json::from_slice(offer_body) {
                Ok(o) => o,
                Err(_) => return respond(&mut stream, "400 Bad Request", "text/plain", b"sdp").await,
            };
            // Its own task: the request deadline must not cancel it halfway (it closes its
            // connection on every failure only if it runs to the end).
            // The address the iPad reached this Mac on: its Bonjour name may have resolved to any
            // of the Mac's interfaces, and the video must go over the same one.
            let local = stream.local_addr().ok().map(|a| a.ip().to_canonical());
            let negotiated = tokio::spawn(answer_offer(Arc::clone(&shared), offer, generation, page, local)).await;
            match negotiated.unwrap_or_else(|e| Err(e.to_string().into())) {
                Ok((answer, token)) => {
                    // Only a viewer that negotiated successfully may resize the screen.
                    if let Some((w, h)) = header("x-rustypad-viewport").as_deref().and_then(parse_viewport) {
                        shared.viewport(w, h);
                    }
                    let body = serde_json::to_vec(&answer).unwrap_or_default();
                    // The page checks this before it uses the answer: only a Mac with the key
                    // can make it. It also covers the /stats token.
                    let mac = hmac_hex(key.as_bytes(), &[ANSWER_LABEL, nonce.as_bytes(), token.as_bytes(), &body[..]]);
                    let extra = format!("X-RustyPad-Auth: {mac}\r\nX-RustyPad-Session: {token}\r\n");
                    respond_with(&mut stream, "200 OK", "application/json", &extra, &body).await
                }
                // Not logged: a second iPad asks again every few seconds while it waits.
                Err(e) if e.is::<Busy>() => respond(&mut stream, "423 Locked", "text/plain", b"busy").await,
                Err(e) => {
                    eprintln!("offer: {e}");
                    respond(&mut stream, "500 Internal Server Error", "text/plain", b"webrtc").await
                }
            }
        }
        ("POST", "/stats") => {
            // The token from this viewer's answer, never the key: this request is sent in the clear.
            let token = header("x-rustypad-session").unwrap_or_default();
            let known = shared.stats_tokens.lock().unwrap().iter().fold(false, |ok, t| ok | key_matches(t, &token));
            if !known {
                return respond(&mut stream, "403 Forbidden", "text/plain", b"bad token").await;
            }
            let len: usize = header("content-length").and_then(|v| v.parse().ok()).unwrap_or(0).min(2048);
            while buf.len() < header_end + len {
                match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut tmp)).await {
                    Ok(Ok(n)) if n > 0 => buf.extend_from_slice(&tmp[..n]),
                    _ => return,
                }
            }
            // Printable ASCII only: the page's stats line is plain ASCII, and this keeps control,
            // bidi and other format characters out of the log.
            let line: String = String::from_utf8_lossy(&buf[header_end..header_end + len])
                .chars()
                .filter(|c| c.is_ascii_graphic() || *c == ' ')
                .collect();
            eprintln!("ipad: {line}");
            respond(&mut stream, "204 No Content", "text/plain", b"").await
        }
        _ => respond(&mut stream, "404 Not Found", "text/plain", b"not found").await,
    }
}

unsafe extern "C" {
    fn rp_vdisplay_create(width: u32, height: u32) -> u32;
    fn rp_vdisplay_resize(width: u32, height: u32) -> u32;
    fn rp_vdisplay_destroy();
    fn rp_vdisplay_take_terminated() -> i32;
    fn rp_dockguard_set(display_id: u32, enabled: i32);
    fn rp_main_runloop();
    fn rp_app_run();
    fn rp_app_set_state(state: i32);
    fn rp_app_viewer_joined();
    fn rp_app_network_hint(on: i32);
    fn rp_display_mode(did: u32, w_pt: *mut u32, h_pt: *mut u32, w_px: *mut u32, h_px: *mut u32) -> i32;
    fn rp_input_pointer(did: u32, phase: i32, x: f64, y: f64);
    fn CGMainDisplayID() -> u32;
    /// True if this app may record the screen. Never shows a prompt.
    fn CGPreflightScreenCaptureAccess() -> bool;
}

pub struct Options {
    pub port: u16,
    /// Share this existing display instead of making a screen (--display).
    pub display: Option<u32>,
    pub scale: Option<u32>,
    /// Screen size before the iPad reports its own (points).
    pub default_size: (u32, u32),
    pub mirror: bool,
    pub keep_dock: bool,
    /// Menu-bar app: the menu turns sharing on and pushes the saved settings.
    pub app: bool,
    /// Tap to Click (removed): always false; the app forces it off at launch.
    pub tap_click: bool,
}

/// Accept connections while sharing is on; close the listener when it goes off.
async fn listen(shared: Arc<Shared>) {
    let mut sharing = shared.sharing.subscribe();
    loop {
        while !*sharing.borrow_and_update() {
            if sharing.changed().await.is_err() {
                return;
            }
        }
        let listener = match TcpListener::bind(("0.0.0.0", shared.port)).await {
            Ok(l) => {
                shared.port_busy.store(false, Ordering::SeqCst);
                shared.send(CaptureCmd::Wake);
                l
            }
            Err(e) => {
                if !shared.port_busy.swap(true, Ordering::SeqCst) {
                    shared.send(CaptureCmd::Wake);
                }
                eprintln!("could not listen on port {}: {e} (retrying in 3 s)", shared.port);
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
        };
        match lan_ip() {
            // The key is never logged: pair from the menu's QR code.
            Ok(ip) => {
                let host = bonjour_host().unwrap_or_else(|| ip.to_string());
                eprintln!(
                    "sharing on: listening on http://{ip}:{}/ — pair with the menu's QR code, or open http://{host}:{}/#k=<key> \
                     with the key from ~/Library/Application Support/RustyPad/viewer-key",
                    shared.port, shared.port
                )
            }
            Err(e) => eprintln!("sharing on: port {} (no LAN address yet: {e})", shared.port),
        }
        // Anyone on the LAN can connect before a key is checked: cap how many requests run at
        // once and how long one may take, and log nothing per connection.
        let slots = Arc::new(tokio::sync::Semaphore::new(MAX_HTTP_CONNECTIONS));
        let per_ip: Arc<std::sync::Mutex<std::collections::HashMap<std::net::IpAddr, usize>>> = Default::default();
        loop {
            tokio::select! {
                r = listener.accept() => match r {
                    Ok((stream, peer)) => {
                        let Some(ip_slot) = IpSlot::take(&per_ip, peer.ip()) else {
                            drop(stream); // this device already has its share open
                            continue;
                        };
                        let Ok(slot) = Arc::clone(&slots).try_acquire_owned() else {
                            drop(stream); // busy: refuse rather than queue
                            continue;
                        };
                        let shared = Arc::clone(&shared);
                        tokio::spawn(async move {
                            let _ = tokio::time::timeout(HTTP_REQUEST_DEADLINE, handle_http(stream, shared)).await;
                            drop(slot);
                            drop(ip_slot);
                        });
                    }
                    Err(e) => {
                        eprintln!("accept: {e}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                },
                r = sharing.changed() => {
                    if r.is_err() || !*sharing.borrow_and_update() {
                        break;
                    }
                }
            }
        }
        eprintln!("sharing off: listener closed");
    }
}

pub fn run(opts: Options) -> Result<(), Box<dyn std::error::Error>> {
    let key = load_or_create_key()?;
    let (frames, _) = broadcast::channel::<Arc<(Instant, EncodedFrame)>>(16);
    let (ctx, crx) = mpsc::channel::<CaptureCmd>();
    let shared = Arc::new(Shared {
        port_busy: AtomicBool::new(false),
        key: std::sync::RwLock::new(key),
        port: opts.port,
        settings: Settings {
            orientation: AtomicU8::new(0),
            quality: AtomicU8::new(0),
            mirror: AtomicBool::new(opts.mirror),
            keep_dock: AtomicBool::new(opts.keep_dock),
            idle: AtomicU8::new(0),
            disconnect: AtomicU8::new(0),
            tap_click: AtomicBool::new(opts.tap_click),
        },
        // The menu-bar app starts sharing once it has pushed the saved settings.
        sharing: tokio::sync::watch::Sender::new(!opts.app),
        turn: tokio::sync::watch::Sender::new(false),
        needs_permission: tokio::sync::watch::Sender::new(false),
        kick: tokio::sync::watch::Sender::new(0),
        peers: Arc::new(tokio::sync::Semaphore::new(MAX_PEERS)),
        frames,
        capture: std::sync::Mutex::new(ctx),
        viewers: AtomicUsize::new(0),
        pending_resize: std::sync::Mutex::new(None),
        last_viewport: AtomicU64::new(0),
        vdisplay_id: AtomicU32::new(0),
        shown_display: AtomicU32::new(0),
        nonces: std::sync::Mutex::new(Nonces::default()),
        stats_tokens: std::sync::Mutex::new(Vec::new()),
        page_sessions: Default::default(),
        screen_reserved: Default::default(),
        joins: AtomicU64::new(0),
    });
    let _ = CTL.set(Arc::clone(&shared));
    eprintln!("dock stays on Mac screen: {}", opts.keep_dock);
    {
        let shared = Arc::clone(&shared);
        let (fixed, scale, size) = (opts.display, opts.scale, opts.default_size);
        std::thread::spawn(move || capture_thread(crx, shared, fixed, scale, size));
    }

    // The server runs on its own threads. The main thread runs the run loop that
    // delivers display changes, and in app mode the menu-bar UI.
    std::thread::spawn(move || {
        match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
            Ok(rt) => rt.block_on(async {
                tokio::spawn(watch_network(Arc::clone(&shared)));
                listen(shared).await
            }),
            Err(e) => eprintln!("error: {e}"),
        }
        std::process::exit(1);
    });
    unsafe {
        if opts.app {
            rp_app_run();
        } else {
            rp_main_runloop();
        }
    }
    Ok(())
}

#[cfg(test)]
mod one_screen_tests {
    use super::{MAX_PEERS, RESERVE_FOR, reserved_for_other, take_screen_slot};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tokio::sync::Semaphore;

    fn slots() -> Arc<Semaphore> {
        Arc::new(Semaphore::new(MAX_PEERS))
    }

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn nothing_held_lets_anyone_in() {
        let r = Mutex::new(None);
        assert!(!reserved_for_other(&r, Some(B), Instant::now()));
    }

    #[test]
    fn a_dropped_ipad_keeps_the_screen_for_a_moment() {
        let t = Instant::now();
        let r = Mutex::new(Some((A.to_string(), t)));
        assert!(reserved_for_other(&r, Some(B), t + Duration::from_secs(1)), "a second iPad waits");
        assert!(reserved_for_other(&r, None, t + Duration::from_secs(1)), "so does a page without an id");
        assert!(!reserved_for_other(&r, Some(A), t + Duration::from_secs(2)), "the dropped iPad gets it back");
        assert!(r.lock().unwrap().is_none(), "and the hold is gone");
        assert!(!reserved_for_other(&r, Some(B), t + Duration::from_secs(3)));
    }

    #[test]
    fn the_hold_ends_on_its_own() {
        let t = Instant::now();
        let r = Mutex::new(Some((A.to_string(), t)));
        assert!(!reserved_for_other(&r, Some(B), t + RESERVE_FOR));
        assert!(r.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn a_second_page_is_busy_at_once() {
        let peers = slots();
        let _first = take_screen_slot(&peers, false).await.expect("the first page gets the screen");
        let t = Instant::now();
        assert!(take_screen_slot(&peers, false).await.is_err(), "one screen at a time");
        assert!(t.elapsed() < Duration::from_millis(100), "a busy page is told at once, not after a wait");
    }

    #[tokio::test]
    async fn the_same_page_takes_over_its_own_slot() {
        let peers = slots();
        let old = take_screen_slot(&peers, false).await.unwrap();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            drop(old); // the old connection ends after being told it was replaced
        });
        assert!(take_screen_slot(&peers, true).await.is_ok());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_waiting_second_ipad_cannot_slip_in_during_a_reconnect() {
        let peers = slots();
        let old = take_screen_slot(&peers, false).await.unwrap();
        let p = Arc::clone(&peers);
        let reconnect = tokio::spawn(async move { take_screen_slot(&p, true).await.is_ok() });
        tokio::time::sleep(Duration::from_millis(100)).await; // the reconnect is now queued
        drop(old);
        assert!(take_screen_slot(&peers, false).await.is_err(), "the freed slot goes to the reconnecting page");
        assert!(reconnect.await.unwrap());
    }

    #[tokio::test]
    async fn the_slot_is_free_again_when_the_viewer_leaves() {
        let peers = slots();
        drop(take_screen_slot(&peers, false).await.unwrap());
        assert!(take_screen_slot(&peers, false).await.is_ok());
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_NONCES, MAX_NONCES_PER_IP, Nonces, OfferAuth, OFFER_LABEL, PermGate, hmac_hex, hmac_ok, offer_authorized, parse_touch};
    use std::cell::Cell;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    #[test]
    fn perm_gate_asks_screencapturekit_once_then_waits_silently() {
        let probes = Cell::new(0);
        let probe = || {
            probes.set(probes.get() + 1);
            false
        };
        let mut g = PermGate::default();
        let t0 = Instant::now();
        assert!(!g.allowed(t0, || false, probe));
        // Within the poll gap: no check at all.
        assert!(!g.allowed(t0 + Duration::from_millis(500), || false, probe));
        // Later checks only use the silent preflight; ScreenCaptureKit is never asked again.
        for s in 1..30 {
            assert!(!g.allowed(t0 + Duration::from_secs(2 * s), || false, probe));
        }
        assert_eq!(probes.get(), 1);
        assert!(g.missing);
        // Permission arrives: allowed at the next poll, and no longer shown as missing.
        assert!(g.allowed(t0 + Duration::from_secs(62), || true, probe));
        assert!(!g.missing);
        assert_eq!(probes.get(), 1);
    }

    #[test]
    fn perm_gate_allowed_when_preflight_says_yes() {
        let mut g = PermGate::default();
        assert!(g.allowed(Instant::now(), || true, || panic!("must not ask ScreenCaptureKit")));
    }

    #[test]
    fn perm_gate_trusts_screencapturekit_over_a_wrong_preflight() {
        let mut g = PermGate::default();
        let t0 = Instant::now();
        // Preflight says no but ScreenCaptureKit works: go ahead, and don't trust preflight again.
        assert!(g.allowed(t0, || false, || true));
        assert!(!g.failed(t0, false, || false), "an ordinary failure is then retried, not taken for missing permission");
        assert!(g.allowed(t0, || false, || panic!("not asked again")));
        // But a refusal from macOS is believed, whatever preflight said before.
        assert!(g.failed(t0, true, || false));
        assert!(g.missing);
    }

    #[test]
    fn perm_gate_failure_without_permission_waits_and_with_permission_retries() {
        let t0 = Instant::now();
        let mut g = PermGate::default();
        assert!(g.allowed(t0, || true, || false));
        g.worked(|| true);
        // Permission taken away: wait (no retries) until preflight says yes again.
        assert!(g.failed(t0, false, || false));
        assert!(!g.allowed(t0 + Duration::from_secs(1), || true, || false));
        assert!(g.allowed(t0 + Duration::from_secs(2), || true, || false));
        // A failure with permission in place is an ordinary error: retry.
        assert!(!g.failed(t0, false, || true));
    }

    #[test]
    fn perm_gate_capture_working_with_preflight_no_stops_trusting_preflight() {
        let t0 = Instant::now();
        let mut g2 = PermGate { ok: true, ..PermGate::default() };
        g2.worked(|| false);
        assert!(!g2.failed(t0, false, || false));
        assert!(g2.allowed(t0, || false, || panic!("not asked")));
    }

    #[test]
    fn perm_gate_failed_start_counts_as_the_one_ask() {
        let t0 = Instant::now();
        let mut g = PermGate::default();
        assert!(g.allowed(t0, || true, || panic!("preflight said yes")));
        g.worked(|| true);
        // Permission lost: the failed start was the ask; polling never asks ScreenCaptureKit again.
        assert!(g.failed(t0, true, || false));
        for s in 1..20 {
            assert!(!g.allowed(t0 + Duration::from_secs(2 * s), || false, || panic!("asked ScreenCaptureKit again")));
        }
        assert!(g.missing);
    }

    #[test]
    fn perm_gate_refused_while_preflight_says_yes_waits_for_the_user() {
        let t0 = Instant::now();
        let mut g = PermGate::default();
        assert!(g.allowed(t0, || true, || panic!("preflight said yes")));
        // macOS refuses although preflight says yes (e.g. permission given to an older copy):
        // polling preflight can't tell when that changes, so nothing is tried until the user acts.
        assert!(g.failed(t0, true, || true));
        for s in 1..20 {
            assert!(!g.allowed(t0 + Duration::from_secs(2 * s), || true, || panic!("asked again")));
        }
        // The user turns sharing on again (or changes quality): one more try.
        g.rearm();
        assert!(g.allowed(t0 + Duration::from_secs(60), || true, || panic!("preflight says yes")));
    }

    #[test]
    fn perm_gate_rearm_allows_exactly_one_more_ask() {
        let probes = Cell::new(0);
        let probe = || {
            probes.set(probes.get() + 1);
            false
        };
        let t0 = Instant::now();
        let mut g = PermGate::default();
        assert!(!g.allowed(t0, || false, probe));
        g.rearm();
        assert!(!g.allowed(t0, || false, probe));
        assert!(!g.allowed(t0 + Duration::from_secs(10), || false, probe));
        assert_eq!(probes.get(), 2);
    }

    #[test]
    fn perm_gate_idle_check_clears_missing_when_permission_arrives() {
        let t0 = Instant::now();
        let mut g = PermGate::default();
        assert!(!g.allowed(t0, || false, || false));
        assert!(g.missing);
        g.idle_check(t0 + Duration::from_secs(1), || true); // within the poll gap: not checked
        assert!(g.missing);
        g.idle_check(t0 + Duration::from_secs(2), || true);
        assert!(!g.missing);
    }

    #[test]
    fn refusal_text_is_recognized() {
        assert!(super::refused_by_macos(&"No shareable content available: Content unavailable: The user declined TCCs for application, window, display capture"));
        assert!(!super::refused_by_macos(&"no matching display (pass --display <id>)"));
    }

    const KEY: &str = "00112233445566778899aabbccddeeff";
    const NONCE: &str = "0123456789abcdef0123456789abcdef";
    const BODY: &[u8] = br#"{"type":"offer","sdp":"v=0\r\n"}"#;

    fn issued(now: Instant) -> Mutex<Nonces> {
        let nonces = Mutex::new(Nonces::default());
        nonces.lock().unwrap().issue(NONCE.to_string(), test_ip(1), now);
        nonces
    }

    fn good_auth() -> String {
        hmac_hex(KEY.as_bytes(), &[OFFER_LABEL, NONCE.as_bytes(), BODY])
    }

    #[test]
    fn touch_messages() {
        assert_eq!(parse_touch(b"d 0.5 0.25"), Some((0, 0.5, 0.25)));
        assert_eq!(parse_touch(b"m 0 1"), Some((1, 0.0, 1.0)));
        assert_eq!(parse_touch(b"u 1.2 -3"), Some((2, 1.2, -3.0))); // clamped later, in input.m
        assert_eq!(parse_touch(b"c 0 0"), Some((3, 0.0, 0.0)));
        for bad in [&b"x 0 0"[..], b"d 0", b"d 0 0 0", b"d NaN 0", b"d inf 0", b"d 0.5 0.5 ", b"", &[b'd'; 80][..]] {
            assert_eq!(parse_touch(bad), None, "{:?}", String::from_utf8_lossy(bad));
        }
    }

    /// RFC 4231, test case 2. The message is given in two parts: parts are joined end to end.
    #[test]
    fn hmac_sha256_rfc4231_case_2() {
        let tag = "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843";
        let parts: [&[u8]; 2] = [&b"what do ya want "[..], &b"for nothing?"[..]];
        assert_eq!(hmac_hex(b"Jefe", &parts), tag);
        assert!(hmac_ok(b"Jefe", &parts, tag));
        assert!(hmac_ok(b"Jefe", &parts, &tag.to_uppercase()));
        assert!(!hmac_ok(b"Jefe", &parts, &tag.replace("5bdc", "5bdd")));
        assert!(!hmac_ok(b"jefe", &parts, tag));
    }

    #[test]
    fn nonce_single_use() {
        let now = Instant::now();
        let nonces = issued(now);
        let auth = good_auth();
        assert!(OfferAuth::Ok == offer_authorized(KEY, &nonces, NONCE, &auth, BODY, now));
        assert_eq!(offer_authorized(KEY, &nonces, NONCE, &auth, BODY, now), OfferAuth::StaleNonce, "a replayed offer must be refused");
        let wrong = hmac_hex(b"0123456789abcdef0123456789abcdef", &[OFFER_LABEL, NONCE.as_bytes(), BODY]);
        assert_eq!(offer_authorized(KEY, &issued(now), NONCE, &wrong, BODY, now), OfferAuth::BadMac);
    }

    #[test]
    fn changed_viewport_or_page_refused() {
        let now = Instant::now();
        let signed = |page: &str, vp: &str| [page.as_bytes(), b"\n", vp.as_bytes(), b"\n", BODY].concat();
        let auth = hmac_hex(KEY.as_bytes(), &[OFFER_LABEL, NONCE.as_bytes(), &signed(&"a".repeat(32), "744x1068")]);
        assert!(OfferAuth::Ok != offer_authorized(KEY, &issued(now), NONCE, &auth, &signed(&"a".repeat(32), "2000x2000"), now));
        assert!(OfferAuth::Ok != offer_authorized(KEY, &issued(now), NONCE, &auth, &signed(&"b".repeat(32), "744x1068"), now));
        assert!(OfferAuth::Ok == offer_authorized(KEY, &issued(now), NONCE, &auth, &signed(&"a".repeat(32), "744x1068"), now));
    }

    #[test]
    fn unknown_nonce_refused() {
        let now = Instant::now();
        let nonces = issued(now);
        // A nonce this Mac never handed out, with a correct MAC over it.
        let other = "ffffffffffffffffffffffffffffffff";
        let auth = hmac_hex(KEY.as_bytes(), &[OFFER_LABEL, other.as_bytes(), BODY]);
        assert!(OfferAuth::Ok != offer_authorized(KEY, &nonces, other, &auth, BODY, now));
    }

    #[test]
    fn expired_nonce_refused() {
        let now = Instant::now();
        let auth = good_auth();
        assert!(OfferAuth::Ok == offer_authorized(KEY, &issued(now), NONCE, &auth, BODY, now + Duration::from_secs(29)));
        let nonces = issued(now);
        assert!(!nonces.lock().unwrap().is_live(NONCE, now + Duration::from_secs(30)));
        assert!(OfferAuth::Ok != offer_authorized(KEY, &nonces, NONCE, &auth, BODY, now + Duration::from_secs(30)));
    }

    #[test]
    fn wrong_mac_refused() {
        let now = Instant::now();
        let nonces = issued(now);
        let auth = good_auth();
        // Another body, another key, the answer's label, a damaged or missing tag.
        assert!(OfferAuth::Ok != offer_authorized(KEY, &nonces, NONCE, &auth, b"{}", now));
        assert!(OfferAuth::Ok != offer_authorized("ffeeddccbbaa99887766554433221100", &nonces, NONCE, &auth, BODY, now));
        let as_answer = hmac_hex(KEY.as_bytes(), &[&b"answer"[..], NONCE.as_bytes(), BODY]);
        assert!(OfferAuth::Ok != offer_authorized(KEY, &nonces, NONCE, &as_answer, BODY, now));
        assert!(OfferAuth::Ok != offer_authorized(KEY, &nonces, NONCE, &auth[..62], BODY, now));
        assert!(OfferAuth::Ok != offer_authorized(KEY, &nonces, NONCE, "", BODY, now));
        assert!(OfferAuth::Ok != offer_authorized(KEY, &nonces, NONCE, "zz", BODY, now));
        assert!(OfferAuth::Ok != offer_authorized(KEY, &nonces, NONCE, KEY, BODY, now), "the key itself is not accepted");
        // A wrong MAC does not use the nonce up: the real page still gets through.
        assert!(OfferAuth::Ok == offer_authorized(KEY, &nonces, NONCE, &auth, BODY, now));
    }

    #[test]
    fn oldest_nonce_dropped() {
        let now = Instant::now();
        let mut nonces = Nonces::default();
        for i in 0..=MAX_NONCES {
            nonces.issue(format!("{i:032x}"), test_ip(i as u32), now);
        }
        assert_eq!(nonces.live.len(), MAX_NONCES);
        assert!(!nonces.is_live(&format!("{:032x}", 0), now));
        assert!(nonces.is_live(&format!("{:032x}", 1), now));
        assert!(nonces.is_live(&format!("{:032x}", MAX_NONCES), now));
    }

    fn test_ip(n: u32) -> std::net::IpAddr {
        std::net::IpAddr::V4(std::net::Ipv4Addr::from(0x0a00_0000 + n))
    }

    #[test]
    fn one_device_cannot_push_out_anothers_nonce() {
        let now = Instant::now();
        let mut nonces = Nonces::default();
        nonces.issue("ipad".repeat(8), test_ip(1), now);
        for i in 0..1000 {
            nonces.issue(format!("{i:032x}"), test_ip(2), now);
        }
        assert!(nonces.is_live(&"ipad".repeat(8), now));
        assert_eq!(nonces.live.len(), 1 + MAX_NONCES_PER_IP);
    }
}

// Network changes: the pairing link names the Mac, not its address.
#[cfg(test)]
mod network_tests {
    use super::*;

    #[test]
    fn the_pairing_link_uses_the_bonjour_name_and_keeps_the_key_in_the_fragment() {
        assert_eq!(pair_link("Some-Mac.local", 8765, "abc123"), "http://Some-Mac.local:8765/#k=abc123");
    }

    #[test]
    fn only_a_plain_dns_label_goes_into_a_link() {
        assert_eq!(bonjour_label("Some-Mac-2"), Some("Some-Mac-2"));
        for bad in ["", "-mac", "mac-", "my mac", "mac.local", "mac/x", "mac#k=1", "mäc", &"a".repeat(64)] {
            assert_eq!(bonjour_label(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn this_mac_has_a_bonjour_name_that_is_a_link_host() {
        // Every Mac has a local host name; the link must parse as http://<name>.local:port/.
        let host = bonjour_host().expect("macOS local host name");
        assert!(host.ends_with(".local"));
        assert!(bonjour_label(host.trim_end_matches(".local")).is_some());
    }

    #[test]
    fn the_video_goes_out_on_the_address_the_ipad_reached() {
        let via: std::net::IpAddr = "10.9.8.7".parse().unwrap();
        assert_eq!(ice_ip(Some(via)).unwrap(), via);
        // Not a private LAN address (or none known): fall back to the routed LAN address.
        for other in [None, Some("127.0.0.1".parse().unwrap()), Some("fe80::1".parse().unwrap())] {
            assert_eq!(ice_ip(other).ok(), lan_ip().ok(), "{other:?}");
        }
    }

    #[test]
    fn the_menu_waits_a_minute_for_the_ipad_to_come_back_by_itself() {
        let t = Instant::now();
        assert!(!network_hint_due(t, 4, 4, t + Duration::from_secs(59)));
        assert!(network_hint_due(t, 4, 4, t + NETWORK_RETURN));
        // An iPad that joined after the change means it found the Mac again: no hint.
        assert!(!network_hint_due(t, 4, 5, t + Duration::from_secs(300)));
    }
}

// Screen Edge (src/dockguard.m rp_edge_fix): where the pointer goes at the iPad screen's
// side edges. Geometry of a small MacBook (1408x881 points) with the iPad screen to its
// right, top-aligned, as macOS places it: the iPad's bottom 187 points have no Mac beside them.
#[cfg(test)]
mod screen_edge_tests {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Pt {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    }
    unsafe extern "C" {
        fn rp_edge_fix(mode: i32, p: Pt, last: Pt, dx: f64, push: *mut f64, pad: Rect, s: *const Rect, n: i32,
                       out: *mut Pt) -> i32;
    }

    const NO_BARRIER: i32 = 0;
    const BARRIER: i32 = 1;
    const MAC: Rect = Rect { x: 0.0, y: 0.0, w: 1408.0, h: 881.0 };
    const PAD: Rect = Rect { x: 1408.0, y: 0.0, w: 744.0, h: 1068.0 };

    /// One pointer event, with the caller's running push.
    fn step(mode: i32, p: (f64, f64), last: (f64, f64), dx: f64, push: &mut f64, pad: Rect, screens: &[Rect]) -> Option<(f64, f64)> {
        let mut out = Pt { x: f64::NAN, y: f64::NAN };
        let moved = unsafe {
            rp_edge_fix(mode, Pt { x: p.0, y: p.1 }, Pt { x: last.0, y: last.1 }, dx, push, pad,
                        screens.as_ptr(), screens.len() as i32, &mut out)
        };
        (moved == 1).then_some((out.x, out.y))
    }

    /// One pointer event with no push held so far.
    fn fix(mode: i32, p: (f64, f64), last: (f64, f64), dx: f64, pad: Rect, screens: &[Rect]) -> Option<(f64, f64)> {
        step(mode, p, last, dx, &mut 0.0, pad, screens)
    }

    /// The pointer held at p and pushed sideways by dx `times` times; what each event did.
    fn hold(mode: i32, p: (f64, f64), dx: f64, times: usize, pad: Rect, screens: &[Rect]) -> Vec<Option<(f64, f64)>> {
        let mut push = 0.0;
        (0..times).map(|_| step(mode, p, p, dx, &mut push, pad, screens)).collect()
    }

    #[test]
    fn no_barrier_moves_the_pointer_from_the_dead_corner_onto_the_mac_after_a_short_push() {
        // Pushed left against the iPad's edge below the Mac screen: after 8 points of push it
        // lands at the Mac's right edge, 4 points above its bottom (an auto-hidden Dock stays put).
        assert_eq!(hold(NO_BARRIER, (1408.0, 950.0), -4.0, 2, PAD, &[MAC, PAD]), vec![None, Some((1407.0, 877.0))]);
        let gentle = hold(NO_BARRIER, (1408.0, 1060.0), -1.0, 8, PAD, &[MAC, PAD]);
        assert!(gentle[..7].iter().all(Option::is_none));
        assert_eq!(gentle[7], Some((1407.0, 877.0)));
    }

    #[test]
    fn no_barrier_starts_the_push_over_when_the_pointer_turns_back() {
        let mut push = 0.0;
        let at = (1408.0, 950.0);
        assert_eq!(step(NO_BARRIER, at, at, -4.0, &mut push, PAD, &[MAC, PAD]), None);
        assert_eq!(step(NO_BARRIER, (1410.0, 950.0), at, 2.0, &mut push, PAD, &[MAC, PAD]), None);
        assert_eq!(step(NO_BARRIER, at, at, -4.0, &mut push, PAD, &[MAC, PAD]), None);
        assert_eq!(step(NO_BARRIER, at, at, -4.0, &mut push, PAD, &[MAC, PAD]), Some((1407.0, 877.0)));
    }

    #[test]
    fn no_barrier_leaves_the_shared_part_of_the_edge_to_macos() {
        assert_eq!(fix(NO_BARRIER, (1408.0, 500.0), (1409.0, 500.0), -4.0, PAD, &[MAC, PAD]), None);
    }

    #[test]
    fn no_barrier_needs_a_push_toward_the_mac() {
        assert_eq!(fix(NO_BARRIER, (1408.0, 950.0), (1408.0, 940.0), 0.0, PAD, &[MAC, PAD]), None);
        assert_eq!(fix(NO_BARRIER, (1408.0, 950.0), (1407.0, 950.0), 3.0, PAD, &[MAC, PAD]), None);
        assert_eq!(fix(NO_BARRIER, (1700.0, 950.0), (1701.0, 950.0), -4.0, PAD, &[MAC, PAD]), None);
    }

    #[test]
    fn no_barrier_works_with_the_ipad_on_the_left() {
        let pad = Rect { x: -744.0, y: 0.0, w: 744.0, h: 1068.0 };
        assert_eq!(hold(NO_BARRIER, (-1.0, 950.0), 4.0, 2, pad, &[MAC, pad]), vec![None, Some((0.0, 877.0))]);
    }

    #[test]
    fn no_barrier_leaves_every_edge_of_the_mac_as_macos_makes_it() {
        // The iPad placed lower in System Settings: the Mac's top-right edge has no iPad beside it.
        let lower = Rect { x: 1408.0, y: 200.0, w: 744.0, h: 1068.0 };
        assert!(hold(NO_BARRIER, (1407.0, 100.0), 4.0, 5, lower, &[MAC, lower]).iter().all(Option::is_none));
        // A landscape iPad, shorter than the Mac: the Mac's bottom-right corner stays reachable.
        let landscape = Rect { x: 1408.0, y: 0.0, w: 1068.0, h: 744.0 };
        assert!(hold(NO_BARRIER, (1407.0, 880.0), 4.0, 5, landscape, &[MAC, landscape]).iter().all(Option::is_none));
    }

    #[test]
    fn no_barrier_never_throws_the_pointer_from_another_monitor_onto_the_ipad() {
        // An external monitor above the Mac whose right edge lines up with the iPad's left edge.
        let above = Rect { x: -512.0, y: -1080.0, w: 1920.0, h: 1080.0 };
        assert!(hold(NO_BARRIER, (1407.0, -500.0), 4.0, 5, PAD, &[MAC, PAD, above]).iter().all(Option::is_none));
    }

    #[test]
    fn no_barrier_leaves_a_real_screen_below_the_mac_alone() {
        let below = Rect { x: 0.0, y: 881.0, w: 1408.0, h: 900.0 };
        assert!(hold(NO_BARRIER, (1408.0, 950.0), -4.0, 5, PAD, &[MAC, PAD, below]).iter().all(Option::is_none));
    }

    #[test]
    fn barrier_holds_the_pointer_leaving_the_ipad_in_the_bottom_fifth() {
        // 20% of 1068 points: the bottom 213.6, from y = 854.4.
        // Held one point inside the iPad's edge.
        assert_eq!(fix(BARRIER, (1406.0, 870.0), (1409.0, 870.0), -3.0, PAD, &[MAC, PAD]), Some((1409.0, 870.0)));
        assert_eq!(fix(BARRIER, (1406.0, 500.0), (1409.0, 500.0), -3.0, PAD, &[MAC, PAD]), None);
    }

    #[test]
    fn barrier_holds_the_pointer_entering_the_ipad_in_the_bottom_fifth() {
        assert_eq!(fix(BARRIER, (1409.0, 870.0), (1406.0, 870.0), 3.0, PAD, &[MAC, PAD]), Some((1407.0, 870.0)));
        assert_eq!(fix(BARRIER, (1409.0, 500.0), (1406.0, 500.0), 3.0, PAD, &[MAC, PAD]), None);
    }

    #[test]
    fn barrier_never_moves_the_pointer_across_the_dead_corner() {
        assert!(hold(BARRIER, (1408.0, 950.0), -4.0, 5, PAD, &[MAC, PAD]).iter().all(Option::is_none));
    }

    #[test]
    fn barrier_is_exactly_the_bottom_fifth_on_a_smaller_mac() {
        // 1280x800: the dead part of the iPad's edge (800..1068) is taller than the band
        // (854.4..1068). Above the band it behaves like No Barrier.
        let mac = Rect { x: 0.0, y: 0.0, w: 1280.0, h: 800.0 };
        let pad = Rect { x: 1280.0, y: 0.0, w: 744.0, h: 1068.0 };
        assert_eq!(hold(BARRIER, (1280.0, 830.0), -4.0, 2, pad, &[mac, pad]), vec![None, Some((1279.0, 796.0))]);
        assert!(hold(BARRIER, (1280.0, 900.0), -4.0, 5, pad, &[mac, pad]).iter().all(Option::is_none));
    }

    #[test]
    fn barrier_holds_against_a_fast_flick() {
        assert_eq!(fix(BARRIER, (1250.0, 870.0), (1500.0, 870.0), -250.0, PAD, &[MAC, PAD]), Some((1409.0, 870.0)));
        assert_eq!(fix(BARRIER, (1600.0, 870.0), (1350.0, 870.0), 250.0, PAD, &[MAC, PAD]), Some((1407.0, 870.0)));
    }

    #[test]
    fn barrier_holds_against_a_slanted_step_that_crosses_inside_the_band() {
        // From (1450,880) to (1300,850): it crosses x = 1408 at y = 871.6, inside the band, and
        // is held at the edge, at the top of the band.
        let held = fix(BARRIER, (1300.0, 850.0), (1450.0, 880.0), -150.0, PAD, &[MAC, PAD]).unwrap();
        assert_eq!(held.0, 1409.0);
        assert!((held.1 - 854.4).abs() < 0.01);
    }

    #[test]
    fn barrier_lets_the_pointer_leave_above_the_band_from_where_it_was_held() {
        let held = fix(BARRIER, (1300.0, 850.0), (1450.0, 880.0), -150.0, PAD, &[MAC, PAD]).unwrap();
        assert_eq!(fix(BARRIER, (1400.0, 852.0), held, -9.0, PAD, &[MAC, PAD]), None);
        // From inside the band, a step that still crosses inside it is held at the band's
        // top; the next step up and out from there passes.
        let top = fix(BARRIER, (1400.0, 840.0), (1409.0, 860.0), -9.0, PAD, &[MAC, PAD]).unwrap();
        assert_eq!(top.0, 1409.0);
        assert_eq!(fix(BARRIER, (1400.0, 845.0), top, -9.0, PAD, &[MAC, PAD]), None);
    }

    #[test]
    fn barrier_leaves_steps_through_the_ipads_bottom_edge_alone() {
        // A monitor below the iPad: a step out through the iPad's bottom is not a side crossing.
        let below = Rect { x: 1000.0, y: 1068.0, w: 1920.0, h: 1080.0 };
        assert_eq!(fix(BARRIER, (1300.0, 1200.0), (1500.0, 1060.0), -200.0, PAD, &[MAC, PAD, below]), None);
    }

    #[test]
    fn the_step_that_arrives_at_the_dead_edge_is_not_a_push() {
        let at = (1408.0, 950.0);
        let mut push = 0.0;
        assert_eq!(step(NO_BARRIER, at, (1420.0, 950.0), -12.0, &mut push, PAD, &[MAC, PAD]), None);
        assert_eq!(step(NO_BARRIER, at, at, -4.0, &mut push, PAD, &[MAC, PAD]), None);
        assert_eq!(step(NO_BARRIER, at, at, -4.0, &mut push, PAD, &[MAC, PAD]), Some((1407.0, 877.0)));
    }

    #[test]
    fn a_still_or_slanted_event_keeps_the_push_so_far() {
        let at = (1408.0, 950.0);
        let mut push = 0.0;
        assert_eq!(step(NO_BARRIER, at, at, -4.0, &mut push, PAD, &[MAC, PAD]), None);
        assert_eq!(step(NO_BARRIER, at, at, 0.0, &mut push, PAD, &[MAC, PAD]), None);
        assert_eq!(step(NO_BARRIER, (1408.0, 956.0), at, -3.0, &mut push, PAD, &[MAC, PAD]), None);
        assert_eq!(step(NO_BARRIER, (1408.0, 956.0), (1408.0, 956.0), -4.0, &mut push, PAD, &[MAC, PAD]), Some((1407.0, 877.0)));
    }

    #[test]
    fn a_slanted_slide_down_the_dead_edge_reaches_the_ipads_corner() {
        let mut push = 0.0;
        let mut last = (1408.0, 1040.0);
        for y in [1044.0, 1048.0, 1052.0, 1056.0, 1060.0, 1064.0, 1067.0] {
            assert_eq!(step(NO_BARRIER, (1408.0, y), last, -3.0, &mut push, PAD, &[MAC, PAD]), None);
            last = (1408.0, y);
        }
    }

    #[test]
    fn barrier_holds_at_the_corner_when_the_screen_beside_reaches_below_the_ipad() {
        let tall = Rect { x: -512.0, y: 0.0, w: 1920.0, h: 1080.0 };
        assert_eq!(fix(BARRIER, (1407.0, 1069.0), (1409.0, 1067.0), -2.0, PAD, &[tall, PAD]), Some((1409.0, 1064.0)));
        assert_eq!(fix(BARRIER, (1409.0, 1067.0), (1407.0, 1070.0), 2.0, PAD, &[tall, PAD]), Some((1407.0, 1067.0)));
    }

    #[test]
    fn a_down_left_push_in_the_corner_crosses_while_keep_dock_holds_the_pointer_up() {
        // Keep Dock puts the pointer back at y = 1064 after every event, so each push arrives
        // as a slanted step from there; in the bottom strip it still counts.
        let mut push = 0.0;
        let held = (1408.0, 1064.0);
        let got: Vec<_> = (0..4).map(|_| step(NO_BARRIER, (1408.0, 1066.0), held, -2.0, &mut push, PAD, &[MAC, PAD])).collect();
        assert_eq!(got, vec![None, None, None, Some((1407.0, 877.0))]);
    }

    #[test]
    fn barrier_ignores_a_jump_that_is_not_a_step_across_the_edge() {
        assert_eq!(fix(BARRIER, (1406.0, 870.0), (2100.0, 100.0), -3.0, PAD, &[MAC, PAD]), None);
        assert_eq!(fix(BARRIER, (1406.0, 870.0), (f64::NAN, f64::NAN), -3.0, PAD, &[MAC, PAD]), None);
    }
}
