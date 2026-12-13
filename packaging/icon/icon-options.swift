// Renders four app-icon directions side by side (one contact sheet) to pick from.
// Usage: swift icon-options.swift out.png
import AppKit

let bloodOrange = NSColor(srgbRed: 0xA8 / 255.0, green: 0x32 / 255.0, blue: 0x1C / 255.0, alpha: 1)
let red = NSColor(srgbRed: 0xC8 / 255.0, green: 0x10 / 255.0, blue: 0x2E / 255.0, alpha: 1)
let orange = NSColor(srgbRed: 0xE8 / 255.0, green: 0x5D / 255.0, blue: 0x24 / 255.0, alpha: 1)
let charcoal = NSColor(srgbRed: 0.11, green: 0.11, blue: 0.12, alpha: 1)
let charcoal2 = NSColor(srgbRed: 0.20, green: 0.20, blue: 0.22, alpha: 1)

func rounded(_ r: CGRect, _ radius: CGFloat) -> NSBezierPath {
    NSBezierPath(roundedRect: r, xRadius: radius, yRadius: radius)
}

// macOS-style tile: 824/1024 of the canvas, continuous-ish corners, soft drop shadow.
func tile(_ canvas: CGRect, fill: (NSBezierPath, CGRect) -> Void) -> CGRect {
    let s = canvas.width * 824 / 1024
    let r = CGRect(x: canvas.midX - s / 2, y: canvas.midY - s / 2, width: s, height: s)
    let path = rounded(r, s * 0.225)
    NSGraphicsContext.saveGraphicsState()
    let sh = NSShadow()
    sh.shadowColor = NSColor.black.withAlphaComponent(0.35)
    sh.shadowBlurRadius = s * 0.03
    sh.shadowOffset = NSSize(width: 0, height: -s * 0.012)
    sh.set()
    NSColor.black.setFill()
    path.fill()
    NSGraphicsContext.restoreGraphicsState()
    NSGraphicsContext.saveGraphicsState()
    path.addClip()
    fill(path, r)
    // subtle top highlight
    NSGradient(starting: NSColor.white.withAlphaComponent(0.14), ending: NSColor.white.withAlphaComponent(0))!
        .draw(in: CGRect(x: r.minX, y: r.midY, width: r.width, height: r.height / 2), angle: -90)
    NSGraphicsContext.restoreGraphicsState()
    return r
}

func screenShape(_ r: CGRect, color: NSColor, radius: CGFloat, glass: Bool) {
    NSGraphicsContext.saveGraphicsState()
    let sh = NSShadow()
    sh.shadowColor = NSColor.black.withAlphaComponent(0.30)
    sh.shadowBlurRadius = r.width * 0.06
    sh.shadowOffset = NSSize(width: 0, height: -r.width * 0.02)
    sh.set()
    color.setFill()
    rounded(r, radius).fill()
    NSGraphicsContext.restoreGraphicsState()
    if glass {
        NSGraphicsContext.saveGraphicsState()
        rounded(r, radius).addClip()
        NSGradient(starting: NSColor.white.withAlphaComponent(0.22), ending: NSColor.white.withAlphaComponent(0))!
            .draw(in: r, angle: -60)
        NSGraphicsContext.restoreGraphicsState()
    }
}

// A: approved two squares, now WHITE on the orange→red tile (max contrast at small sizes).
func optionA(_ c: CGRect) {
    let t = tile(c) { _, r in NSGradient(starting: orange, ending: red)!.draw(in: r, angle: 225) }
    let big = t.width * 0.46, small = big * 0.55, gap = big * 0.07
    let total = big + gap + small
    let x0 = t.midX - total / 2
    screenShape(CGRect(x: x0, y: t.midY - big / 2, width: big, height: big), color: .white, radius: big * 0.14, glass: false)
    screenShape(CGRect(x: x0 + big + gap, y: t.midY - small / 2, width: small, height: small),
                color: NSColor.white.withAlphaComponent(0.85), radius: small * 0.14, glass: false)
}

// B: dark tile, the colored squares glowing (premium / pro-app look).
func optionB(_ c: CGRect) {
    let t = tile(c) { _, r in NSGradient(starting: charcoal2, ending: charcoal)!.draw(in: r, angle: 270) }
    let big = t.width * 0.46, small = big * 0.55, gap = big * 0.07
    let total = big + gap + small
    let x0 = t.midX - total / 2
    let bigR = CGRect(x: x0, y: t.midY - big / 2, width: big, height: big)
    let smallR = CGRect(x: x0 + big + gap, y: t.midY - small / 2, width: small, height: small)
    NSGraphicsContext.saveGraphicsState()
    rounded(bigR, big * 0.14).addClip()
    NSGradient(starting: orange, ending: bloodOrange)!.draw(in: bigR, angle: 225)
    NSGraphicsContext.restoreGraphicsState()
    NSGraphicsContext.saveGraphicsState()
    rounded(smallR, small * 0.14).addClip()
    NSGradient(starting: NSColor(srgbRed: 0.93, green: 0.2, blue: 0.3, alpha: 1), ending: red)!.draw(in: smallR, angle: 225)
    NSGraphicsContext.restoreGraphicsState()
}

// C: Mac + iPad: a landscape screen and a portrait tablet, white on the gradient tile.
func optionC(_ c: CGRect) {
    let t = tile(c) { _, r in NSGradient(starting: orange, ending: red)!.draw(in: r, angle: 225) }
    let macW = t.width * 0.50, macH = macW * 0.64
    let padH = macH * 1.05, padW = padH * 0.66
    let gap = t.width * 0.035
    let total = macW + gap + padW
    let x0 = t.midX - total / 2
    let base = t.midY - padH / 2
    // Mac screen with a thin stand line
    let mac = CGRect(x: x0, y: base + (padH - macH), width: macW, height: macH)
    screenShape(mac, color: .white, radius: macW * 0.06, glass: false)
    NSColor.white.withAlphaComponent(0.85).setFill()
    rounded(CGRect(x: mac.minX - macW * 0.06, y: mac.minY - macH * 0.12, width: macW * 1.12, height: macH * 0.07), macH * 0.035).fill()
    // iPad, portrait, slightly tinted
    let pad = CGRect(x: x0 + macW + gap, y: base, width: padW, height: padH)
    screenShape(pad, color: NSColor.white.withAlphaComponent(0.88), radius: padW * 0.13, glass: false)
    // the iPad "extends" the Mac: a red inner screen on both
    red.withAlphaComponent(0.85).setFill()
    rounded(mac.insetBy(dx: macW * 0.05, dy: macH * 0.07), macW * 0.03).fill()
    rounded(pad.insetBy(dx: padW * 0.09, dy: padH * 0.06), padW * 0.07).fill()
}

// D: C on a dark tile with colored screens (Mac blood-orange, iPad red).
func optionD(_ c: CGRect) {
    let t = tile(c) { _, r in NSGradient(starting: charcoal2, ending: charcoal)!.draw(in: r, angle: 270) }
    let macW = t.width * 0.50, macH = macW * 0.64
    let padH = macH * 1.05, padW = padH * 0.66
    let gap = t.width * 0.035
    let total = macW + gap + padW
    let x0 = t.midX - total / 2
    let base = t.midY - padH / 2
    let mac = CGRect(x: x0, y: base + (padH - macH), width: macW, height: macH)
    NSGraphicsContext.saveGraphicsState()
    rounded(mac, macW * 0.06).addClip()
    NSGradient(starting: orange, ending: bloodOrange)!.draw(in: mac, angle: 225)
    NSGraphicsContext.restoreGraphicsState()
    NSColor(white: 0.55, alpha: 1).setFill()
    rounded(CGRect(x: mac.minX - macW * 0.06, y: mac.minY - macH * 0.12, width: macW * 1.12, height: macH * 0.07), macH * 0.035).fill()
    let pad = CGRect(x: x0 + macW + gap, y: base, width: padW, height: padH)
    NSGraphicsContext.saveGraphicsState()
    rounded(pad, padW * 0.13).addClip()
    NSGradient(starting: NSColor(srgbRed: 0.93, green: 0.2, blue: 0.3, alpha: 1), ending: red)!.draw(in: pad, angle: 225)
    NSGraphicsContext.restoreGraphicsState()
}

let cell: CGFloat = 512, pad: CGFloat = 40, label: CGFloat = 60
let options: [(String, (CGRect) -> Void)] = [
    ("A · white squares", optionA), ("B · dark, glowing squares", optionB),
    ("C · Mac + iPad, white", optionC), ("D · Mac + iPad, dark", optionD),
]
let W = Int(pad + CGFloat(options.count) * (cell + pad))
let H = Int(pad + cell + label + 90 + pad)
let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: W, pixelsHigh: H, bitsPerSample: 8, samplesPerPixel: 4,
                           hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
NSColor(white: 0.93, alpha: 1).setFill()
CGRect(x: 0, y: 0, width: W, height: H).fill()
let attrs: [NSAttributedString.Key: Any] = [.font: NSFont.systemFont(ofSize: 26, weight: .semibold), .foregroundColor: NSColor.black]
for (i, (name, draw)) in options.enumerated() {
    let x = pad + CGFloat(i) * (cell + pad)
    draw(CGRect(x: x, y: pad + label + 90, width: cell, height: cell))
    // small sizes: 64 and 32 px, as in Finder lists and Spotlight
    draw(CGRect(x: x + 150, y: pad + label, width: 64, height: 64))
    draw(CGRect(x: x + 240, y: pad + label + 16, width: 32, height: 32))
    (name as NSString).draw(at: CGPoint(x: x + 20, y: pad), withAttributes: attrs)
}
NSGraphicsContext.restoreGraphicsState()
try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
print("ok")
