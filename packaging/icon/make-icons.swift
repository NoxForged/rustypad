// Draws RustyPad's icons with CoreGraphics (no external tools):
//   the MacBook Neo's screen (copper rust) and an iPad mini 6 screen in portrait (reddish brown),
//   to real scale, side by side, vertically centered (the menu-bar mark matches the app icon).
// Usage: swift make-icons.swift <out-dir>
import AppKit

let bloodOrange = NSColor(srgbRed: 0x93 / 255.0, green: 0x40 / 255.0, blue: 0x1A / 255.0, alpha: 1)
let red = NSColor(srgbRed: 0x6E / 255.0, green: 0x2A / 255.0, blue: 0x12 / 255.0, alpha: 1)
let orange = NSColor(srgbRed: 0xC9 / 255.0, green: 0x66 / 255.0, blue: 0x2B / 255.0, alpha: 1)

// Real screen sizes in mm: MacBook Neo 279.4 x 174.8 (measured on Neo), iPad mini 6 in portrait
// 115.9 x 176.6 (8.3", 1488 x 2266 px at 326 ppi). Both are drawn to scale, side by side, centered.
let macW: CGFloat = 279.4, macH: CGFloat = 174.8, ipadW: CGFloat = 115.9, ipadH: CGFloat = 176.6, gapMM: CGFloat = 12
// `squeeze` below 1 narrows the whole mark sideways (heights stay true); only the menu bar uses it.
func markRects(fitting r: CGRect, squeeze: CGFloat = 1) -> (CGRect, CGRect) {
    let totalW = (macW + gapMM + ipadW) * squeeze, totalH = max(macH, ipadH)
    let k = min(r.width / totalW, r.height / totalH)
    let x0 = r.midX - totalW * k / 2
    let mac = CGRect(x: x0, y: r.midY - macH * k / 2, width: macW * squeeze * k, height: macH * k)
    let pad = CGRect(x: x0 + (macW + gapMM) * squeeze * k, y: r.midY - ipadH * k / 2,
                     width: ipadW * squeeze * k, height: ipadH * k)
    return (mac, pad)
}

/// Draws the mark centered in `rect`: the Mac's screen and the iPad in portrait beside it, to scale.
func drawMark(in rect: CGRect, squeeze: CGFloat = 1) {
    let (bigRect, padRect) = markRects(fitting: rect, squeeze: squeeze)
    let stroke = max(1, bigRect.height * 0.045) // outline width, drawn inside each shape
    drawSquare(bigRect, fill: bloodOrange, stroke: stroke)
    drawSquare(padRect, fill: red, stroke: stroke)
}

/// A rounded square filled with `fill` whose edge fades softly into a slightly
/// darker shade of the same color (feathered border, no hard line).
func drawSquare(_ r: CGRect, fill: NSColor, stroke: CGFloat) {
    let radius = min(r.width, r.height) * 0.14
    let shape = NSBezierPath(roundedRect: r, xRadius: radius, yRadius: radius)
    fill.setFill()
    shape.fill()
    NSGraphicsContext.saveGraphicsState()
    shape.addClip()
    let dark = fill.blended(withFraction: 0.18, of: .black)!
    let band = stroke * 2.2 // width of the fade
    let steps = 12
    for i in 0..<steps {
        let t = CGFloat(i) / CGFloat(steps) // 0 at the edge, toward 1 inside
        let d = band * t
        let ring = NSBezierPath(roundedRect: r.insetBy(dx: d, dy: d),
                                xRadius: max(0, radius - d), yRadius: max(0, radius - d))
        ring.lineWidth = band / CGFloat(steps) * 2
        dark.withAlphaComponent(0.55 * (1 - t) * (1 - t)).setStroke()
        ring.stroke()
    }
    NSGraphicsContext.restoreGraphicsState()
}

func png(width: Int, height: Int, _ draw: (CGRect) -> Void) -> Data {
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: width, pixelsHigh: height,
                               bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                               colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    draw(CGRect(x: 0, y: 0, width: width, height: height))
    NSGraphicsContext.restoreGraphicsState()
    return rep.representation(using: .png, properties: [:])!
}

let out = URL(fileURLWithPath: CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : ".")
try FileManager.default.createDirectory(at: out, withIntermediateDirectories: true)

// Menu bar: 13pt tall, 22pt wide. The mark is about 21 x 11 pt: true heights, squeezed to 83% of
// its true width so it takes less room (option E), 1pt air above and below,
// so it sits level with the other menu-bar icons. @1x and @2x.
for scale in [1, 2] {
    let h = 13 * scale, w = 22 * scale
    let data = png(width: w, height: h) { r in drawMark(in: r.insetBy(dx: 0, dy: CGFloat(scale)), squeeze: 0.83) }
    try data.write(to: out.appendingPathComponent(scale == 1 ? "menubar.png" : "menubar@2x.png"))
}

// App icon: dark charcoal tile with the two screens in copper rust and reddish brown.
// macOS tile size (824/1024), soft shadow, top highlight.
// Refined 2026-12-13 (option F): the small square became a portrait iPad, a faint glow, a soft
// top highlight on each shape, a thin light rim on the tile, colors 8% calmer.
let charcoalTop = NSColor(srgbRed: 0.21, green: 0.21, blue: 0.23, alpha: 1)
let charcoalBottom = NSColor(srgbRed: 0.12, green: 0.12, blue: 0.13, alpha: 1)
func calmer(_ c: NSColor) -> NSColor { c.blended(withFraction: 0.08, of: NSColor(white: 0.5, alpha: 1))! }
let brightRed = NSColor(srgbRed: 0xA0 / 255.0, green: 0x44 / 255.0, blue: 0x24 / 255.0, alpha: 1)

func drawAppIcon(in canvas: CGRect) {
    let s = canvas.width * 824 / 1024
    let r = CGRect(x: canvas.midX - s / 2, y: canvas.midY - s / 2, width: s, height: s)
    let tile = NSBezierPath(roundedRect: r, xRadius: s * 0.225, yRadius: s * 0.225)
    NSGraphicsContext.saveGraphicsState()
    let sh = NSShadow()
    sh.shadowColor = NSColor.black.withAlphaComponent(0.35)
    sh.shadowBlurRadius = s * 0.03
    sh.shadowOffset = NSSize(width: 0, height: -s * 0.012)
    sh.set()
    charcoalBottom.setFill()
    tile.fill()
    NSGraphicsContext.restoreGraphicsState()
    NSGraphicsContext.saveGraphicsState()
    tile.addClip()
    NSGradient(starting: charcoalTop, ending: charcoalBottom)!.draw(in: r, angle: 270)
    NSGradient(starting: NSColor.white.withAlphaComponent(0.08), ending: NSColor.white.withAlphaComponent(0))!
        .draw(in: CGRect(x: r.minX, y: r.midY, width: r.width, height: r.height / 2), angle: -90)
    NSGraphicsContext.restoreGraphicsState()
    let rim = NSBezierPath(roundedRect: r.insetBy(dx: s * 0.004, dy: s * 0.004), xRadius: s * 0.222, yRadius: s * 0.222)
    rim.lineWidth = s * 0.006
    NSColor.white.withAlphaComponent(0.10).setStroke()
    rim.stroke()

    // The Mac's screen and the iPad standing in portrait beside it, to scale (2026-12-13, rust colors).
    let (macRect, padRect) = markRects(fitting: CGRect(x: r.midX - s * 0.39, y: r.midY - s * 0.3, width: s * 0.78, height: s * 0.6))
    let squares: [(CGRect, NSColor, NSColor)] = [
        (macRect, calmer(orange), calmer(bloodOrange)),
        (padRect, calmer(brightRed), calmer(red)),
    ]
    for (q, top, bottom) in squares {
        let rad = min(q.width, q.height) * 0.10
        let path = NSBezierPath(roundedRect: q, xRadius: rad, yRadius: rad)
        // a faint glow in the shape's own color
        NSGraphicsContext.saveGraphicsState()
        let glow = NSShadow()
        glow.shadowColor = top.withAlphaComponent(0.08)
        glow.shadowBlurRadius = q.width * 0.08
        glow.shadowOffset = .zero
        glow.set()
        bottom.setFill()
        path.fill()
        NSGraphicsContext.restoreGraphicsState()
        NSGraphicsContext.saveGraphicsState()
        path.addClip()
        NSGradient(starting: top, ending: bottom)!.draw(in: q, angle: 225)
        NSGradient(starting: NSColor.white.withAlphaComponent(0.16), ending: NSColor.white.withAlphaComponent(0))!
            .draw(in: CGRect(x: q.minX, y: q.midY, width: q.width, height: q.height / 2), angle: -90)
        NSGraphicsContext.restoreGraphicsState()
    }
}

let iconset = out.appendingPathComponent("RustyPad.iconset")
try FileManager.default.createDirectory(at: iconset, withIntermediateDirectories: true)
for base in [16, 32, 128, 256, 512] {
    for scale in [1, 2] {
        let px = base * scale
        let data = png(width: px, height: px) { r in drawAppIcon(in: r) }
        let name = scale == 1 ? "icon_\(base)x\(base).png" : "icon_\(base)x\(base)@2x.png"
        try data.write(to: iconset.appendingPathComponent(name))
    }
}
print("wrote icons to \(out.path)")
