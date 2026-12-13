// Draws RustyPad's icons with CoreGraphics (no external tools):
//   a big square for the Mac (deep blood orange) and a portrait rectangle for the iPad (red),
//   side by side, vertically centered (the menu-bar mark matches app icon F).
// Usage: swift make-icons.swift <out-dir>
import AppKit

let bloodOrange = NSColor(srgbRed: 0xA8 / 255.0, green: 0x32 / 255.0, blue: 0x1C / 255.0, alpha: 1)
let red = NSColor(srgbRed: 0xC8 / 255.0, green: 0x10 / 255.0, blue: 0x2E / 255.0, alpha: 1)
let orange = NSColor(srgbRed: 0xE8 / 255.0, green: 0x5D / 255.0, blue: 0x24 / 255.0, alpha: 1)

/// Draws the mark centered in `rect`: the Mac (a square) and the iPad in portrait beside it,
/// in the same proportions as app icon F.
func drawMark(in rect: CGRect) {
    let big = rect.height * 0.9
    let padW = big * 0.50, padH = big * 0.72, gap = big * 0.07
    let x0 = rect.midX - (big + gap + padW) / 2
    let stroke = max(1, big * 0.045) // outline width, drawn inside each shape
    let bigRect = CGRect(x: x0, y: rect.midY - big / 2, width: big, height: big)
    let padRect = CGRect(x: x0 + big + gap, y: rect.midY - padH / 2, width: padW, height: padH)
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

// Menu bar: 18pt tall, wider than tall to fit both shapes. @1x and @2x.
for scale in [1, 2] {
    let h = 18 * scale, w = 26 * scale
    let data = png(width: w, height: h) { r in drawMark(in: r.insetBy(dx: 0, dy: CGFloat(scale))) }
    try data.write(to: out.appendingPathComponent(scale == 1 ? "menubar.png" : "menubar@2x.png"))
}

// App icon (option B): dark charcoal tile, the two squares
// glowing in blood orange and red. macOS tile size (824/1024), soft shadow, top highlight.
// Refined 2026-12-13 (option F): the small square became a portrait iPad, a faint glow, a soft
// top highlight on each shape, a thin light rim on the tile, colors 8% calmer.
let charcoalTop = NSColor(srgbRed: 0.21, green: 0.21, blue: 0.23, alpha: 1)
let charcoalBottom = NSColor(srgbRed: 0.12, green: 0.12, blue: 0.13, alpha: 1)
func calmer(_ c: NSColor) -> NSColor { c.blended(withFraction: 0.08, of: NSColor(white: 0.5, alpha: 1))! }
let brightRed = NSColor(srgbRed: 0.93, green: 0.20, blue: 0.30, alpha: 1)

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

    // The Mac (a square) and the iPad standing in portrait beside it.
    let big = s * 0.46, padW = big * 0.50, padH = big * 0.72, gap = big * 0.07
    let x0 = r.midX - (big + gap + padW) / 2
    let squares: [(CGRect, NSColor, NSColor)] = [
        (CGRect(x: x0, y: r.midY - big / 2, width: big, height: big), calmer(orange), calmer(bloodOrange)),
        (CGRect(x: x0 + big + gap, y: r.midY - padH / 2, width: padW, height: padH), calmer(brightRed), calmer(red)),
    ]
    for (q, top, bottom) in squares {
        let rad = min(q.width, q.height) * 0.14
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
