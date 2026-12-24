// Draws the background of the .dmg window when there is no dmg-background.png:
//   dmg-background <app name> <text> <accent #rrggbb> <output.png>
//
// 660x400 points at twice the pixels. build.sh puts the app at 165,205 and the
// Applications folder at 495,205, counted from the top left.

import Cocoa

let arguments = CommandLine.arguments
guard arguments.count == 5 else { exit(64) }

func color(_ hex: String) -> NSColor {
    let value = UInt32(hex.drop { $0 == "#" }, radix: 16) ?? 0x3B82F6
    return NSColor(srgbRed: CGFloat(value >> 16 & 0xFF) / 255,
                   green: CGFloat(value >> 8 & 0xFF) / 255,
                   blue: CGFloat(value & 0xFF) / 255, alpha: 1)
}

let size = NSSize(width: 660, height: 400)
let accent = color(arguments[3])
guard let bitmap = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: 1320, pixelsHigh: 800, bitsPerSample: 8,
    samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
    bytesPerRow: 0, bitsPerPixel: 0) else { exit(1) }
bitmap.size = size
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)

// Light on purpose: the Finder writes the icon names in black over a picture.
let tint = accent.blended(withFraction: 0.86, of: .white) ?? .white
NSGradient(starting: .white, ending: tint)?.draw(in: NSRect(origin: .zero, size: size), angle: -90)

func draw(_ text: String, _ font: NSFont, _ color: NSColor, baseline y: CGFloat) {
    let style = NSMutableParagraphStyle()
    style.alignment = .center
    style.lineBreakMode = .byTruncatingTail
    (text as NSString).draw(in: NSRect(x: 40, y: y, width: size.width - 80, height: 40),
                            withAttributes: [.font: font, .foregroundColor: color,
                                             .paragraphStyle: style])
}
draw(arguments[1], .systemFont(ofSize: 28, weight: .bold), NSColor(white: 0.1, alpha: 1), baseline: 326)
draw(arguments[2], .systemFont(ofSize: 14), NSColor(white: 0.35, alpha: 1), baseline: 288)

let arrow = NSBezierPath()
arrow.lineWidth = 6
arrow.lineCapStyle = .round
arrow.lineJoinStyle = .round
arrow.move(to: NSPoint(x: 290, y: 195))
arrow.line(to: NSPoint(x: 370, y: 195))
arrow.move(to: NSPoint(x: 348, y: 217))
arrow.line(to: NSPoint(x: 370, y: 195))
arrow.line(to: NSPoint(x: 348, y: 173))
accent.setStroke()
arrow.stroke()

NSGraphicsContext.current?.flushGraphics()
guard let png = bitmap.representation(using: .png, properties: [:]) else { exit(1) }
try png.write(to: URL(fileURLWithPath: arguments[4]))
