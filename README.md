<p align="center">
  <img src="docs/icon.png" width="128" alt="RustyPad icon: an orange square for the Mac beside a red tall rectangle for the iPad">
</p>

<h1 align="center"><img src="docs/wordmark.png" height="56" alt="RustyPad"></h1>

<h3 align="center">Your iPad as a second screen. No app, no account, no subscription.</h3>

<p align="center">by Nox Forged</p>

<p align="center"><a href="https://github.com/NoxForged/rustypad/actions/workflows/ci.yml"><img src="https://github.com/NoxForged/rustypad/actions/workflows/ci.yml/badge.svg" alt="CI status"></a></p>

![A MacBook Neo with an iPad mini standing at its right side, drawn to real size and labelled. A terminal window is dragged from the Mac's screen onto the iPad, where it fills the iPad's tall portrait screen, while a code editor and a browser window split the Mac's screen side by side.](docs/demo.gif)

Use an iPad as a second screen for your Mac, in portrait or landscape, over your own Wi-Fi. RustyPad adds a
real extra display to macOS and streams it to Safari on the iPad. There's nothing to install on the iPad, and no
account or subscription.

> [!WARNING]
> **Apple's Sidecar has no portrait mode.** It only shows the iPad in landscape (tested on an iPad mini), so a
> tall iPad standing beside your Mac goes to waste. RustyPad gives you that portrait screen.
>
> **Deskreen charges for it.** Rotating its stream to portrait is a Pro feature ($24.99 a year). RustyPad does
> portrait for free, and because it's written in Rust it stays lean: a 9 MB app using 39–40 MB of memory while
> streaming, against Deskreen CE's 386 MB app using 182–325 MB sitting idle.

RustyPad collects no data: no account, no tracking, no analytics, nothing leaves your network.

Deskreen CE is 43 times bigger (386 MB vs 9 MB) and uses 5–8 times more memory sitting idle (182–325 MB) than
RustyPad uses while streaming (39–40 MB). Measured with Deskreen CE 3.2.16 (installed with Homebrew) on a
MacBook on 2026-12-12; Deskreen's CPU use while streaming wasn't measured.

## Requirements

- **Mac:** macOS 14 or later. Best on an Apple silicon Mac (M1, 2020, or newer): the video is encoded by the
  Mac's built-in hardware encoder. Tested running on a MacBook Neo (A18 Pro) with macOS 26.4, and built and
  tested on macOS 27. Building it (Homebrew does this for you) needs Xcode 26 or its Command Line Tools. Intel
  Macs haven't been tried, and macOS 26 is the last macOS for Intel.
- **iPad:** works best with an iPad mini 6 (2021) or newer, the oldest mini still getting iPadOS updates
  (iPadOS 27 dropped the mini 5). Other iPads with Safari should work; please send a device report. It needs
  to be on the same Wi-Fi network as the Mac. Tested with an iPad mini.
- A network you trust, such as your home Wi-Fi (see Security below).

The iPad's screen is made with a macOS feature Apple has not published (`CGVirtualDisplay`). A macOS update can
break it until RustyPad is updated.

## Tested on

So far RustyPad has been tested on one setup: a MacBook (screen 1408 x 881 points) running macOS 26.4,
with an iPad mini in portrait beside it, both on the same home Wi-Fi.

**Help test other devices.** If you try it on another Mac or iPad, please
[open an issue](../../issues/new?template=device-report.md) and say which Mac, which iPad, the macOS and
iPadOS versions, and how it ran: whether it connected, how smooth it felt, and anything that looked wrong.
Reports that it worked fine are useful too.

## Install

**Homebrew** (recommended):

```
brew install noxforged/tap/rustypad
```

**From source.** You need Rust 1.89 or later, plus Xcode 26 or its Command Line Tools (the build needs the
macOS 26 SDK). Homebrew builds from source too, so it needs the same:

```
git clone https://github.com/noxforged/rustypad
cd rustypad
cargo build --release
bash packaging/make-app.sh
mkdir -p ~/Applications && cp -R target/RustyPad.app ~/Applications/
```

A source build is signed ad hoc, so macOS asks for Screen Recording (and Accessibility) again after every
rebuild.

**No downloadable app yet.** RustyPad is not signed with an Apple Developer ID or notarized, so macOS would
block a downloaded copy. Homebrew and source builds avoid that.

## First run

1. Open RustyPad. It lives in the menu bar and has no Dock icon.
2. **Screen Recording:** macOS asks the first time an iPad connects. Allow it in System Settings → Privacy &
   Security → Screen & System Audio Recording, then quit and reopen RustyPad.
3. **Accessibility** (optional): this is only needed for Keep Dock on Mac Screen and Mac-only
   screenshots. Allow it in System Settings → Privacy & Security → Accessibility.
4. Click the RustyPad menu-bar icon, then **Pair a New iPad…**. Point the iPad's **Camera** at the QR code
   and tap the link. Safari opens and shows the Mac screen.
5. **For real full screen:** on that Safari page, tap **Share → Add to Home Screen**, keep **Open as Web App**
   on, and tap **Add**. From now on, open RustyPad from the new icon. It fills the whole iPad screen, edge to
   edge, with no Safari bar, and it stays paired. Save the icon from a page that shows your Mac (its address ends in `#k=…`).

RustyPad shows one iPad at a time. If a second iPad opens it, that iPad waits and says so. It takes over
by itself within about half a minute after the first iPad closes RustyPad or goes to sleep (the first iPad
gets the screen back if it returns sooner). Two screens are coming soon.

## Settings

Everything is in the menu-bar menu:

- **Start / Stop Sharing.**
- **Pair a New iPad…** shows the QR code.
- **Reset Pairing Key…**: every iPad must pair again.
- **Orientation:** follow the iPad, or force portrait or landscape.
- **Screen Position…** opens macOS's Displays settings, where you place the iPad screen next to the Mac's.
- **Screen Edge:** the iPad screen is usually taller than the Mac's, so part of its side edge has no Mac
  screen beside it, and the pointer would stop there. **No Barrier** (the default): keep pushing toward the
  Mac for a moment and the pointer moves onto the Mac screen at the nearest point. **Barrier at Bottom 20%**:
  the same, except that the pointer never crosses between the screens in the bottom fifth of the iPad
  screen, so you can park it in that corner. Works without Accessibility; with it, the barrier holds firmer.
- **Quality:** 60 fps by default. Slide it right for fewer frames and a sharper picture.
- **Mirror My Mac's Screen:** show the Mac's own screen instead of an extra one.
- **Keep Dock on Mac Screen** stops the Dock from jumping to the iPad (on by default).
- **Screenshots (⌘⇧3):** Mac Screen Only (the default: one file, without the iPad screen) or Mac and iPad
  Screens. **Screenshot iPad Screen** saves just the iPad screen. To catch ⌘⇧3 under Mac Screen Only,
  RustyPad watches key presses while the iPad screen is up. It acts only on ⌘⇧3 and stores or sends no
  keys. Choose Mac and iPad Screens and key presses no longer pass through RustyPad at all. (Keep Dock on
  Mac Screen and Screen Edge watch only the pointer, and only while the iPad screen is up.)
- **Start at Login** (on by default).
- **After 10 Minutes with No iPad:** sleep, quit or never stop.
- **When the iPad Disconnects:** remove the screen right away or keep it for 2 minutes.
- **Hide Menu-Bar Icon…**: to bring the icon back, open RustyPad again from Spotlight or Finder.

## Privacy

RustyPad collects no data: no account, no tracking, no analytics, nothing leaves your network. It has no
servers and makes no connections outside your local network; the picture goes straight from your Mac to your
iPad.

## Security

RustyPad works only on your local network. The video is encrypted (WebRTC DTLS-SRTP).

What the pairing protects, and what it doesn't:

- The iPad proves it has the key without sending it, and the Mac proves the same back. So someone who only
  listens to your Wi-Fi can't learn the key or watch your screen.
- But the page itself comes over plain HTTP. Someone who can take over your Mac's network address on the same
  Wi-Fi can serve the iPad a fake page that reads the saved key. That could be a hostile device on the
  network, a fake access point, or another device that gets the Mac's address while the Mac is away.

So:

- Use RustyPad only on networks you trust, such as your home Wi-Fi.
- In your router, reserve the Mac's address for it (a "DHCP reservation"), so no other device gets it.
- If you think the key leaked, use **Reset Pairing Key…** and scan the new code.

Encrypting the page itself (HTTPS with a certificate the iPad trusts) is planned.

## Troubleshooting

- **macOS asks whether RustyPad may accept incoming network connections:** click Allow. The iPad connects to
  the Mac on port 8765.
- **The iPad doesn't connect:** check these:
  - Both are on the same Wi-Fi network. Guest networks often keep devices apart.
  - A VPN on the Mac isn't capturing local traffic.
  - The menu shows sharing on. If it says the port is used by another app, quit that app.
- **"Pairing key rejected":** scan the QR code again (menu → Pair a New iPad…), then save a new home-screen
  icon.
- **Black screen on the iPad:** RustyPad probably doesn't have Screen Recording permission. Allow it (see
  First run), then quit and reopen RustyPad. If the picture is still dark, tap the screen once, because Safari
  may wait for a tap before it plays.
- **It stopped working after an update or rebuild:** go to System Settings → Privacy & Security and turn
  RustyPad off and on again under Screen & System Audio Recording and under Accessibility. Or remove it there
  and allow it again when macOS asks.

## Uninstall

1. Menu → **Quit RustyPad**.
2. Delete RustyPad.app, or run `brew uninstall rustypad`.
3. In System Settings → General → Login Items, remove RustyPad if it is still listed.
4. In Finder, choose Go → Go to Folder… and delete these two folders: `~/Library/Application Support/RustyPad`
   and `~/Library/Logs/RustyPad`.
5. Remove its settings and permissions in Terminal:

```
defaults delete dev.rustypad.app
tccutil reset ScreenCapture dev.rustypad.app
tccutil reset Accessibility dev.rustypad.app
```

6. On the iPad, delete the RustyPad home-screen icon.

## How it compares

RustyPad's numbers were measured on a MacBook (Apple silicon) with an iPad mini over Wi-Fi, 2026-12-12. Every
other cell comes from the product's own pages or listings, researched 2026-12-12 (sources below). "Unknown"
means those pages did not say.

| App | Price | Extends | Portrait | Connection | iPad app | Open source |
|---|---|---|---|---|---|---|
| **RustyPad** | Free | Yes | Yes | Wi-Fi (local) | No | Yes (MIT) |
| Sidecar [1] | Free | Yes | No | USB, wireless | Built in | No |
| Duet [2] | $3.99/mo+ | Yes | Yes | USB, wireless | Yes | No |
| Luna [3] | $89.99 | Yes | No | Wi-Fi, USB | Yes | No |
| Deskreen CE [4] | Free | Unclear | Paid | Wi-Fi (local) | No | Yes (AGPL) |
| spacedesk [5] | Free | Yes | Unclear | USB, Wi-Fi, LAN | Yes | No |
| Weylus [6] | Free | Mirrors | Unclear | Wireless | No | Yes |
| BetterDisplay [7] | Pro $21.99 | Via Sidecar | Yes (Pro) | Via Sidecar | No | No |

Notes on the table:

- **Speed:** RustyPad measured 55-57 fps on the iPad with 0 dropped frames, and the app is 9 MB. Luna publishes
  7-25 ms over Wi-Fi and 1-4 ms wired (Astropad's figures). Duet says "lowest latency" and BetterDisplay says it
  "can introduce latency", both without figures. The others publish nothing.
- **Sidecar:** landscape only. Tested on an iPad mini, and BetterDisplay also says there is no native
  portrait [7]; Apple's page doesn't mention it.
  Wireless needs the devices within 10 m with Bluetooth, Wi-Fi and Handoff on.
- **Duet:** $3.99 a month up to $79.99 a year, from an App Store tracker (the direct price is unconfirmed);
  portrait per a help-center snippet.
- **Luna:** landscape only per Astropad's help; needs the Luna dongle.
- **Deskreen CE:** whether it extends the desktop on macOS isn't stated; it works in any browser. Turning the
  picture ("Rotate stream in the viewer") is a Deskreen Pro feature, $24.99 a year; the free Community Edition
  can't do it and allows one connected device (deskreen.com/download/compare, checked 2026-12-13).
- **spacedesk:** free for private use, commercial license price unknown; a browser viewer is in beta.
- **Weylus:** mirrors the screen; extending on macOS isn't stated.
- **BetterDisplay:** makes virtual screens on the Mac and needs Sidecar to reach the iPad; portrait is a
  rotated stream over Sidecar with Pro. The free version doesn't reach the iPad.

RustyPad's own numbers were measured with a moving test window on the Mac:

- With simple motion, 60 fps used about 10% of one CPU core.
- With every pixel changing (like video), it used about 18%, plus about 10% in macOS's video encoder service.
  The iPad showed 55-56 fps with no dropped frames.

End-to-end latency (from the Mac to the iPad's glass) has not been measured yet.

Sources:
1. Apple Sidecar: https://support.apple.com/en-us/102597
2. Duet Display: https://apppricinglab.com/app/apple/935754064 ; https://www.duetdisplay.com/ ; https://www.duetdisplay.com/help-center/how-do-i-set-the-orientation-to-portrait-or-landscape
3. Luna Display: https://astropad.com/product/lunadisplay/ ; https://astropad.com/luna-display-modes/ ; https://help.astropad.com/article/248-luna-rotate-vertical-ipad
4. Deskreen: https://github.com/pavlobu/deskreen ; https://deskreen.com ; https://deskreen.com/en/download
5. spacedesk: https://www.spacedesk.net/download/ ; https://www.spacedesk.net/ ; https://www.spacedesk.net/licensing/
6. Weylus: https://github.com/H-M-H/Weylus
7. BetterDisplay: https://betterdisplay.pro/guide/tutorials/rotated-sidecar/ ; https://betterdisplay.pro/guide/licensing/free-and-pro-features/ ; https://betterdisplay.pro/guide/technical-reference/streaming/

## How it works

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## License

MIT. See [LICENSE](LICENSE).
