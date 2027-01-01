// Draws the 1024x1024 app icon master: two glowing white nodes joined by a
// dashed cyan S-curve (two Macs linked over SSH) on a deep navy rounded square.
// Usage: swift make-icons.swift <output.png> [--full]
// With --full the background fills the whole square without transparency, as
// iOS wants it; iOS cuts the corners itself.
import AppKit
import CoreGraphics

let size: CGFloat = 1024
let args = CommandLine.arguments
let full = args.count == 3 && args[2] == "--full"
guard args.count == 2 || full else {
    FileHandle.standardError.write("usage: make-icons.swift <output.png> [--full]\n".data(using: .utf8)!)
    exit(2)
}

func rgb(_ hex: UInt32, _ alpha: CGFloat = 1) -> CGColor {
    CGColor(
        red: CGFloat((hex >> 16) & 0xFF) / 255,
        green: CGFloat((hex >> 8) & 0xFF) / 255,
        blue: CGFloat(hex & 0xFF) / 255,
        alpha: alpha)
}

let cyan = rgb(0x3FE6F5)

// Top-left origin so the shapes below read like screen coordinates.
func makeContext() -> CGContext {
    let ctx = CGContext(
        data: nil, width: Int(size), height: Int(size), bitsPerComponent: 8, bytesPerRow: 0,
        space: CGColorSpace(name: CGColorSpace.sRGB)!,
        bitmapInfo: (full ? CGImageAlphaInfo.noneSkipLast : .premultipliedLast).rawValue)!
    ctx.translateBy(x: 0, y: size)
    ctx.scaleBy(x: 1, y: -1)
    return ctx
}

func linearGradient(_ colors: [CGColor], _ locations: [CGFloat]) -> CGGradient {
    CGGradient(
        colorsSpace: CGColorSpace(name: CGColorSpace.sRGB), colors: colors as CFArray,
        locations: locations)!
}

// Rounded-square body with the inset and corner radius of the macOS icon grid.
let body = CGRect(x: 100, y: 100, width: 824, height: 824)
let bodyPath = CGPath(roundedRect: body, cornerWidth: 185, cornerHeight: 185, transform: nil)

func drawBackground(_ ctx: CGContext) {
    ctx.saveGState()
    ctx.setShadow(offset: CGSize(width: 0, height: 12), blur: 28, color: rgb(0x000000, 0.35))
    ctx.addPath(bodyPath)
    ctx.setFillColor(rgb(0x182A47))
    ctx.fillPath()
    ctx.restoreGState()

    ctx.saveGState()
    ctx.addPath(bodyPath)
    ctx.clip()
    ctx.drawLinearGradient(
        linearGradient([rgb(0x22405A), rgb(0x1C3350), rgb(0x152642)], [0, 0.5, 1]),
        start: CGPoint(x: 0, y: body.minY), end: CGPoint(x: 0, y: body.maxY), options: [])
    // Faint cyan glow behind the link so the centre of the icon lifts a little.
    ctx.drawRadialGradient(
        linearGradient([rgb(0x3FE6F5, 0.10), rgb(0x3FE6F5, 0)], [0, 1]),
        startCenter: CGPoint(x: 512, y: 512), startRadius: 0,
        endCenter: CGPoint(x: 512, y: 512), endRadius: 420, options: [])
    ctx.restoreGState()

    // Hairline rim, brighter at the top, like light catching the edge.
    ctx.saveGState()
    ctx.addPath(bodyPath)
    ctx.setLineWidth(4)
    ctx.replacePathWithStrokedPath()
    ctx.clip()
    ctx.drawLinearGradient(
        linearGradient([rgb(0xFFFFFF, 0.18), rgb(0xFFFFFF, 0.02)], [0, 1]),
        start: CGPoint(x: 0, y: body.minY), end: CGPoint(x: 0, y: body.maxY), options: [])
    ctx.restoreGState()
}

let left = CGPoint(x: 300, y: 690)
let right = CGPoint(x: 724, y: 366)
let nodeRadius: CGFloat = 80

// Dashed S-curve between the node centres; the nodes drawn on top hide its ends.
func drawLink(_ ctx: CGContext) {
    let path = CGMutablePath()
    path.move(to: left)
    path.addCurve(
        to: right,
        control1: CGPoint(x: left.x + 250, y: left.y - 10),
        control2: CGPoint(x: right.x - 250, y: right.y + 10))
    ctx.saveGState()
    ctx.setShadow(offset: .zero, blur: 22, color: rgb(0x3FE6F5, 0.85))
    ctx.addPath(path)
    ctx.setStrokeColor(cyan)
    ctx.setLineWidth(17)
    ctx.setLineCap(.round)
    ctx.setLineDash(phase: 8, lengths: [30, 28])
    ctx.strokePath()
    ctx.restoreGState()
}

func drawNode(_ ctx: CGContext, _ center: CGPoint) {
    let rect = CGRect(
        x: center.x - nodeRadius, y: center.y - nodeRadius, width: nodeRadius * 2,
        height: nodeRadius * 2)
    ctx.saveGState()
    ctx.setShadow(offset: .zero, blur: 36, color: rgb(0x3FE6F5, 0.9))
    ctx.setFillColor(rgb(0xFFFFFF))
    ctx.fillEllipse(in: rect)
    ctx.restoreGState()

    // Very soft top-to-bottom shading keeps the white disc from looking flat.
    ctx.saveGState()
    ctx.addEllipse(in: rect)
    ctx.clip()
    ctx.drawLinearGradient(
        linearGradient([rgb(0xFFFFFF), rgb(0xE6F7FB)], [0, 1]),
        start: CGPoint(x: 0, y: rect.minY), end: CGPoint(x: 0, y: rect.maxY), options: [])
    ctx.restoreGState()
}

func writePNG(_ ctx: CGContext, to path: String) throws {
    let rep = NSBitmapImageRep(cgImage: ctx.makeImage()!)
    guard let data = rep.representation(using: .png, properties: [:]) else {
        throw NSError(domain: "make-icons", code: 1)
    }
    try data.write(to: URL(fileURLWithPath: path))
}

let ctx = makeContext()
if full {
    // Only the body, enlarged until its rounded corners lie outside.
    let scale = size / (body.width - 120)
    ctx.translateBy(x: size / 2, y: size / 2)
    ctx.scaleBy(x: scale, y: scale)
    ctx.translateBy(x: -size / 2, y: -size / 2)
}
drawBackground(ctx)
drawLink(ctx)
drawNode(ctx, left)
drawNode(ctx, right)
try writePNG(ctx, to: args[1])
