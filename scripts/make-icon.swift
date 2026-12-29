// Renders the Freewill app icon (dark squircle, two crossing white ribbons) into an .iconset folder.
// Usage: swift scripts/make-icon.swift <output.iconset>
import AppKit

func render(size: Int) -> Data {
    let s = CGFloat(size)
    let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil, pixelsWide: size, pixelsHigh: size, bitsPerSample: 8,
        samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
        bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)

    let inset = s * 0.09765625
    let body = NSRect(x: inset, y: inset, width: s - inset * 2, height: s - inset * 2)
    let squircle = NSBezierPath(roundedRect: body, xRadius: body.width * 0.2237, yRadius: body.width * 0.2237)
    NSColor(calibratedRed: 0.043, green: 0.043, blue: 0.055, alpha: 1).setFill()
    squircle.fill()

    let layers: [(phase: Double, alpha: CGFloat)] = [(0, 1.0), (Double.pi, 0.5)]
    for layer in layers {
        let path = NSBezierPath()
        path.lineWidth = body.width * 0.062
        path.lineCapStyle = .round
        path.lineJoinStyle = .round
        let steps = 120
        for i in 0...steps {
            let u = Double(i) / Double(steps)
            let x = body.minX + body.width * (0.2 + 0.6 * CGFloat(u))
            let envelope = sin(Double.pi * u)
            let y = body.midY + CGFloat(sin(u * Double.pi * 2 + layer.phase) * envelope) * body.height * 0.2
            if i == 0 { path.move(to: NSPoint(x: x, y: y)) } else { path.line(to: NSPoint(x: x, y: y)) }
        }
        NSColor.white.withAlphaComponent(layer.alpha).setStroke()
        path.stroke()
    }
    NSGraphicsContext.restoreGraphicsState()
    return rep.representation(using: .png, properties: [:])!
}

let out = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "AppIcon.iconset"
try? FileManager.default.createDirectory(atPath: out, withIntermediateDirectories: true)
for base in [16, 32, 128, 256, 512] {
    try! render(size: base).write(to: URL(fileURLWithPath: "\(out)/icon_\(base)x\(base).png"))
    try! render(size: base * 2).write(to: URL(fileURLWithPath: "\(out)/icon_\(base)x\(base)@2x.png"))
}
