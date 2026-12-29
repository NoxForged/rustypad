# RustyPad architecture

RustyPad turns an iPad into an extra screen for a Mac. The Mac app creates a virtual display, captures it,
encodes it with the hardware H.264 encoder and streams it over WebRTC to a web page on the iPad. Nothing is
installed on the iPad.

```
 Mac (RustyPad.app)                                           iPad (Safari / home-screen app)
 ┌────────────────────────────────────────────┐               ┌──────────────────────────────┐
 │ app.m        menu bar, settings, QR, login │               │ viewer.html                  │
 │   │ rp_ctl(cmd, value)                     │               │  GET /          the page     │
 │ serve.rs  ── HTTP :8765 (LAN) ─────────────┼── page ──────▶│  POST /offer    WebRTC SDP   │
 │   │ capture thread (sole owner of screen)  │               │  POST /stats    playback log │
 │   ├─ vdisplay.m   virtual display (SPI)    │── H.264/RTP ─▶│  <video>                     │
 │   ├─ ScreenCaptureKit → encoder.rs (VT)    │               │                              │
 │   ├─ dockguard.m  keep the Dock on the Mac │◀─ "input" ────│  touches, turn flag          │
 │   └─ input.m      touches → mouse events   │   data channel│                              │
 └────────────────────────────────────────────┘               └──────────────────────────────┘
```

## Source map

| File | Lines | What it does |
|---|---|---|
| `src/main.rs` | 150 | Entry point. No arguments → menu-bar app (logs to `~/Library/Logs/RustyPad/rustypad.log`). `serve` → CLI. Also `displays`, `spike-encode`. |
| `src/serve.rs` | ~1,190 | Settings, the capture thread (state machine), HTTP server, WebRTC per viewer, `rp_ctl`/`rp_pair_url` exported to the menu. |
| `src/encoder.rs` | 310 | VideoToolbox H.264 session (hardware, low-latency rate control, constrained baseline, no B-frames) → Annex-B frames. |
| `src/app.m` | ~375 | AppKit: `NSStatusItem`, the menu, QR window (`CIQRCodeGenerator`), `SMAppService` login item, `NSUserDefaults`. |
| `src/vdisplay.m` | 215 | `CGVirtualDisplay` (private CoreGraphics class): create, resize in place, destroy; forces the HiDPI mode. |
| `src/dockguard.m` | 420 | Pointer event tap (enabled while the iPad screen exists): stops the pointer from pushing the Dock onto the iPad screen, and Screen Edge (No Barrier moves the pointer across a side edge that has no screen beside it; Barrier at Bottom 20% blocks crossing there). Strong mode with Accessibility. Separate key tap for ⌘⇧3; screenshots. |
| `src/input.m` | 82 | Removed feature (Tap to Click): the code that would post mouse events is kept but never runs; it is forced off at launch. |
| `src/viewer.html` | ~300 | The iPad page (embedded in the binary). Connects, reconnects, sizes the screen, turns the picture when told, sends touches, reloads itself when the Mac's page is newer. |
| `packaging/` | | `Info.plist` (LSUIElement), `make-app.sh` (bundle + sign), icon generator (Swift + CoreGraphics). |

## Threads

- **Main thread** runs AppKit (`rp_app_run` → `[NSApp run]`), or a bare CFRunLoop in CLI mode. macOS only
  reports display changes through the main run loop, so all `CGVirtualDisplay` work hops to main with
  `dispatch_sync` (`on_main` in `vdisplay.m`).
- **Capture thread** (`capture_thread` in `serve.rs`) owns the screen and the capture stream. Nothing else
  creates, resizes or removes the display. It takes commands from a channel: `Wake`, `Keyframe`,
  `ResizePending` (latest size waits in a one-slot mutex, so a flood of resizes can't grow the queue), `Restart`.
- **Tokio runtime** (its own thread): the HTTP listener and one task per viewer.
- **Dock guard thread**: its own CFRunLoop for the event tap.

**Deadlock rule:** the menu (main thread) must never wait on the capture thread, because the capture thread
`dispatch_sync`s onto main. `rp_ctl` only stores atomics and queues commands.

## The capture thread state machine

| State | Listener | Screen | Capture | Enters when |
|---|---|---|---|---|
| Stopped | closed | none | off | Sharing turned off |
| Waiting | open | none | off | Sharing on, no iPad (screen removed after the iPad left) |
| Live | open | yes | on | At least one viewer connected |
| (grace) | open | kept | off | iPad left; screen stays 5 s ("remove right away", debounced because the page reconnects on every rotation) or 2 min ("keep") |
| Sleeping | open | none | off | 10 min with no iPad and idle action = Sleep. Quit exits the process; Never stop stays Waiting. |
| NeedsPermission | open | none | off | A viewer connected but macOS doesn't allow Screen Recording; stays until it does, even with no iPad |

The state is published to the menu (`rp_app_set_state`) only when it changes. In mirror mode no virtual
display is made; the Mac's main display is captured instead.

Screen Recording permission (`PermGate`): macOS shows its permission prompt every time ScreenCaptureKit is
asked while permission is missing, including when the permission was given to a differently signed copy of
RustyPad. So while permission is missing ScreenCaptureKit is asked at most once, plus once per user action
(sharing turned on, a quality or mirror change); a failed capture start counts as that ask. Otherwise the
capture thread polls the silent `CGPreflightScreenCaptureAccess` every 2 s and makes no screen until it says
yes. A capture error that says macOS declined it (TCC) means missing permission whatever preflight says; if
preflight says yes anyway, polling can't tell when that changes, so only a user action or reopening tries
again. If ScreenCaptureKit works while preflight says no, preflight isn't trusted again that run. Other
capture failures are retried after 1, 2, 4 … up to 30 s. Once missing permission is seen, the menu shows
it (with **Allow Screen Recording…** and **Reset Screen Recording Permission…**, which runs
`tccutil reset ScreenCapture <bundle id>` and reopens) until permission arrives, even with no iPad.

## Protocol

- `GET /` → the page. The pairing link is `http://<lan-ip>:8765/#k=<key>`: the key is in the fragment, which
  browsers never send. The page keeps it in `localStorage` and in its own address (`/#k=`), because a
  home-screen web app has its own storage and starts from its saved URL. Old `?k=` links still work.
- `GET /nonce` → 16 random bytes as hex: one use, 30 s, at most 4 per device and 64 in all. No key needed.
- `POST /offer` with `X-RustyPad-Nonce`, `X-RustyPad-Page` (random per page load), `X-RustyPad-Viewport: WxH` and
  `X-RustyPad-Auth` = HMAC-SHA256(key, "offer" | nonce | page "\n" viewport "\n" | body), body the SDP offer as JSON → SDP answer, with `X-RustyPad-Session` (a stats
  token) and `X-RustyPad-Auth` = HMAC(key, "answer" | nonce | token | body). The page checks that before
  using the answer, so only a Mac with the key can answer. The handshake never sends the key; but the
  page comes over plain HTTP, so whoever can answer at the Mac's address can serve a page that reads it
  (see the security model).
  Only a viewer that negotiated may resize the screen.
- `GET /build` → the page build stamp (set by `build.rs`). The page checks it before each connect and reloads
  itself if the Mac serves a newer page: a home-screen web app otherwise keeps an old page alive for days.
- `GET /apple-touch-icon.png` → the home-screen icon.
- `POST /stats` (with the session token from the answer, never the key) → one line of iPad playback stats into the log every 5 s (`ipad:` lines), including
  `page=` (build stamp), `app=` (1 = home-screen app), `dc=` (data channel state) and touch counters.
- Keyframe requests: a last-in-chain interceptor (`KeyframeRequests`) passes the iPad's PLI/FIR to the app,
  which asks the encoder for a keyframe, at most one per 500 ms (`viewer: keyframe on PLI`). NACKs are
  answered by the default NACK responder. Keyframes are sent only on request, never on a timer: when the
  iPad asks, or when a viewer joins or falls behind (asked again every second until one arrives). A still
  screen re-sends the last frame as an ordinary frame, every 100 ms for 5 s after the picture last changed,
  then once a second.
- RTP: own packetizing (`H264Payloader` + `TrackLocalStaticRTP`); the RTP timestamp comes from each frame's
  capture time. This is the fix that took the iPad's jitter buffer from 0.5–1.1 s to 10–30 ms.
- Data channel `input`: page → Mac `d|m|u|c <x> <y>` (`c` = the page lost the touch; while a finger rests the
  page repeats its position every 500 ms) (x and y normalized 0..1 over the shown screen). Tap to Click was
  removed, so the Mac reads these and ignores them; Mac → page `t 1|0`, whether to turn the picture a quarter
  (Orientation forced, not mirroring), `p 1|0` while the Mac waits for Screen Recording permission (the
  page shows what to do) and after, and `r` when another iPad has taken over.

## Security model (review before any public release)

- LAN only, plain HTTP on port 8765. The per-Mac key (32 hex chars, `/dev/urandom`) lives in
  `~/Library/Application Support/RustyPad/viewer-key` (file 0600, folder 0700); compared in constant time.
  It is never logged; the QR window wipes its buffer after drawing.
- WebRTC media is DTLS-SRTP encrypted; no STUN/TURN, host candidates on the LAN address only.
- Known gaps: without TLS, anyone who can answer at the Mac's IP (ARP spoofing, a rogue access point, the
  address reused by another device while the Mac is away) can serve a page that reads the key from the
  address, localStorage or the home-screen URL, and the unauthenticated `/build` check makes the page reload
  onto it. Trusted networks only, a DHCP reservation for the Mac; TLS with a pinned certificate is planned; the viewport header is not covered by the MAC; one key for all iPads (Reset Pairing Key replaces it
  for everyone; no per-device revoke yet). Limits: 64 HTTP connections, 4 per device, headers within 3 s,
  20 s per request, 4 WebRTC connections; `/`, `/build` and the icon are served to anyone on the LAN (no data).
- Tap to click (posting real mouse events for touches) is switched off for good: it has no menu item or CLI
  flag, the app forces it off at launch and forgets any old setting. The guarded code path (live viewer only,
  while sharing, clamped to the shown display) remains but never runs.
- Headers: `no-store`, `nosniff`, `no-referrer`, `X-Frame-Options: DENY`, `frame-ancestors 'none'`.
- Screenshots (⌘⇧3), default "Mac Screen Only": while the iPad screen exists, a second strong event tap
  (Accessibility, key-downs only, enabled only under Mac Screen Only) swallows ⌘⇧3 only (no Control/Option), and runs
  `/usr/sbin/screencapture -m` into the macOS screenshot folder with the macOS file name. Differences from
  macOS's own: no floating thumbnail and no Screenshot-app options (timer, pointer); the shutter sound plays.
  ⌘⇧4/⌘⇧5 are untouched. "Screenshot iPad Screen" runs `screencapture -D <n>` for the iPad screen only.
  Without Accessibility the key is not caught and macOS saves one file per screen.

## Private and fragile APIs

- `CGVirtualDisplay`, `CGVirtualDisplayDescriptor`, `CGVirtualDisplayMode`, `CGVirtualDisplaySettings`
  (CoreGraphics SPI, looked up with `NSClassFromString`; failure = 0 returned, no crash). The same serial
  number is used each time so macOS remembers the screen's arrangement.
- webrtc-rs and rtc are pinned to `=0.21.3` (young sans-I/O rewrite; API moves between versions).

## Build, sign, run

```sh
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"
cargo build --release && cargo test --release
bash packaging/make-app.sh          # target/RustyPad.app, signed with a local identity
open target/RustyPad.app             # menu-bar app; or: target/release/rustypad serve [--mirror]
```

`make-app.sh` signs with a self-signed "RustyPad Local Signing" identity so macOS keeps the Screen Recording
grant across rebuilds (the designated requirement is bundle id + certificate, not a per-build hash).
`make-release.sh` builds the public download instead: signed ad hoc (`RUSTYPAD_SIGN=adhoc`), with build paths
rewritten so no local folder names end up in the binary, then zipped with a SHA-256 file. A double-click
install without the Open Anyway step needs a Developer ID certificate and notarization.

Settings live in `NSUserDefaults` domain `dev.rustypad.app` (`defaults read dev.rustypad.app`).

## Where to start

- Read `serve.rs` top to bottom: settings → `rp_ctl` → capture thread → viewer task → HTTP.
- Logs explain almost everything: `capture:` (callbacks/images/encoded per second), `viewer:` (sent fps and
  Mbit/s), `ipad:` (decoded fps, drops, jitter buffer, RTT), `virtual display N:` lines for the lifecycle.
- Open work: per-iPad keys, two-finger scroll, wired
  USB-C Ethernet mode, a second iPad.
