// Draws the 1024x1024 app icon masters: a white monitor on a rounded-square
// gradient. The host icon shows a terminal prompt, the client icon a cursor.
// Usage: swift make-icons.swift <host|client> <output.png>
import AppKit
import CoreGraphics

let size: CGFloat = 1024

struct Palette {
    let top: CGColor
    let bottom: CGColor
}

func rgb(_ hex: UInt32, _ alpha: CGFloat = 1) -> CGColor {
    CGColor(
        red: CGFloat((hex >> 16) & 0xFF) / 255,
        green: CGFloat((hex >> 8) & 0xFF) / 255,
        blue: CGFloat(hex & 0xFF) / 255,
        alpha: alpha)
}

// Top-left origin so the shapes below read like screen coordinates.
func makeContext() -> CGContext {
    let ctx = CGContext(
        data: nil, width: Int(size), height: Int(size), bitsPerComponent: 8, bytesPerRow: 0,
        space: CGColorSpace(name: CGColorSpace.sRGB)!,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    ctx.translateBy(x: 0, y: size)
    ctx.scaleBy(x: 1, y: -1)
    return ctx
}

// Rounded-square body with the inset and corner radius of the macOS icon grid.
func drawBackground(_ ctx: CGContext, _ palette: Palette) {
    let body = CGRect(x: 100, y: 100, width: 824, height: 824)
    let path = CGPath(roundedRect: body, cornerWidth: 185, cornerHeight: 185, transform: nil)
    ctx.saveGState()
    ctx.setShadow(offset: CGSize(width: 0, height: 12), blur: 28, color: rgb(0x000000, 0.35))
    ctx.addPath(path)
    ctx.setFillColor(palette.bottom)
    ctx.fillPath()
    ctx.restoreGState()

    ctx.saveGState()
    ctx.addPath(path)
    ctx.clip()
    let gradient = CGGradient(
        colorsSpace: CGColorSpace(name: CGColorSpace.sRGB),
        colors: [palette.top, palette.bottom] as CFArray, locations: [0, 1])!
    ctx.drawLinearGradient(
        gradient, start: CGPoint(x: 0, y: body.minY), end: CGPoint(x: 0, y: body.maxY), options: [])
    ctx.restoreGState()
}

let screen = CGRect(x: 252, y: 286, width: 520, height: 350)

func drawMonitor(_ ctx: CGContext) {
    let white = rgb(0xFFFFFF)
    let frame = CGPath(roundedRect: screen, cornerWidth: 40, cornerHeight: 40, transform: nil)
    ctx.addPath(frame)
    ctx.setFillColor(rgb(0xFFFFFF, 0.14))
    ctx.fillPath()
    ctx.addPath(frame)
    ctx.setStrokeColor(white)
    ctx.setLineWidth(34)
    ctx.strokePath()

    ctx.setFillColor(white)
    ctx.fill(CGRect(x: 482, y: screen.maxY + 17, width: 60, height: 70))
    let base = CGRect(x: 382, y: screen.maxY + 82, width: 260, height: 34)
    ctx.addPath(CGPath(roundedRect: base, cornerWidth: 17, cornerHeight: 17, transform: nil))
    ctx.fillPath()
}

// ">_" prompt: the host side is reached over ssh.
func drawPrompt(_ ctx: CGContext) {
    ctx.setStrokeColor(rgb(0xFFFFFF))
    ctx.setLineWidth(40)
    ctx.setLineCap(.round)
    ctx.setLineJoin(.round)
    ctx.move(to: CGPoint(x: 372, y: 395))
    ctx.addLine(to: CGPoint(x: 452, y: 461))
    ctx.addLine(to: CGPoint(x: 372, y: 527))
    ctx.strokePath()
    ctx.move(to: CGPoint(x: 502, y: 527))
    ctx.addLine(to: CGPoint(x: 632, y: 527))
    ctx.strokePath()
}

// Mouse pointer overlapping the screen's lower-right corner: the controlling side.
func drawCursor(_ ctx: CGContext) {
    let points: [CGPoint] = [
        CGPoint(x: 0, y: 0), CGPoint(x: 0, y: 300), CGPoint(x: 72, y: 232),
        CGPoint(x: 122, y: 344), CGPoint(x: 176, y: 320), CGPoint(x: 126, y: 210),
        CGPoint(x: 222, y: 210),
    ]
    let origin = CGPoint(x: 548, y: 380)
    let scale: CGFloat = 0.72
    let path = CGMutablePath()
    path.addLines(
        between: points.map { CGPoint(x: $0.x * scale + origin.x, y: $0.y * scale + origin.y) })
    path.closeSubpath()
    ctx.saveGState()
    ctx.setShadow(offset: CGSize(width: 0, height: 10), blur: 20, color: rgb(0x000000, 0.35))
    ctx.addPath(path)
    ctx.setFillColor(rgb(0xFFFFFF))
    ctx.fillPath()
    ctx.restoreGState()
    ctx.addPath(path)
    ctx.setStrokeColor(rgb(0x1E293B))
    ctx.setLineWidth(18)
    ctx.setLineJoin(.round)
    ctx.strokePath()
}

func writePNG(_ ctx: CGContext, to path: String) throws {
    let rep = NSBitmapImageRep(cgImage: ctx.makeImage()!)
    guard let data = rep.representation(using: .png, properties: [:]) else {
        throw NSError(domain: "make-icons", code: 1)
    }
    try data.write(to: URL(fileURLWithPath: path))
}

let args = CommandLine.arguments
guard args.count == 3, ["host", "client"].contains(args[1]) else {
    FileHandle.standardError.write("usage: make-icons.swift <host|client> <output.png>\n".data(using: .utf8)!)
    exit(2)
}
let isHost = args[1] == "host"
let ctx = makeContext()
drawBackground(
    ctx,
    isHost
        ? Palette(top: rgb(0x2DD4BF), bottom: rgb(0x0F5E6E))
        : Palette(top: rgb(0x60A5FA), bottom: rgb(0x1E3A8A)))
drawMonitor(ctx)
if isHost { drawPrompt(ctx) } else { drawCursor(ctx) }
try writePNG(ctx, to: args[2])
