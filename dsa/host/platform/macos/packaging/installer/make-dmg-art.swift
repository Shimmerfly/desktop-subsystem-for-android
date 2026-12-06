// Draws the disk image window's background: the installer package in the middle, the line that
// says to open it, and the DSA logo faint behind, in the colours of the installer's artwork
// (make-art.swift). build-app.sh runs it once per build and joins the two sizes into one TIFF.
//
//   swift make-dmg-art.swift <logo.png> <output folder>
//
// It writes dmg-background.png (600 by 400) and dmg-background@2x.png (1200 by 800). The window
// is 600 by 400 points and make-dmg-store.swift puts the package's icon centre 170 points from
// the top, so the line sits below the icon and its name.
import AppKit
import CoreGraphics
import CoreText

let args = CommandLine.arguments
guard args.count == 3, let logo = NSImage(contentsOfFile: args[1])?
    .cgImage(forProposedRect: nil, context: nil, hints: nil)
else {
    FileHandle.standardError.write("usage: make-dmg-art.swift <logo.png> <output folder>\n".data(using: .utf8)!)
    exit(2)
}
let out = URL(fileURLWithPath: args[2])
let space = CGColorSpace(name: CGColorSpace.sRGB)!
let accent = CGColor(srgbRed: 0x0F / 255.0, green: 0x7B / 255.0, blue: 0x4A / 255.0, alpha: 1)
let text = CGColor(srgbRed: 0.20, green: 0.22, blue: 0.21, alpha: 1)

// One centred line of `string` at `size` points, its baseline `baseline` points from the bottom.
func line(_ ctx: CGContext, _ string: String, size: CGFloat, weight: NSFont.Weight, color: CGColor, baseline: CGFloat) {
    let font = NSFont.systemFont(ofSize: size, weight: weight)
    let attributes: [NSAttributedString.Key: Any] = [
        NSAttributedString.Key(kCTFontAttributeName as String): font,
        NSAttributedString.Key(kCTForegroundColorAttributeName as String): color,
    ]
    let ctLine = CTLineCreateWithAttributedString(NSAttributedString(string: string, attributes: attributes))
    let width = CTLineGetTypographicBounds(ctLine, nil, nil, nil)
    ctx.textPosition = CGPoint(x: (600 - width) / 2, y: baseline)
    CTLineDraw(ctLine, ctx)
}

func background(_ name: String, scale: Int) {
    let ctx = CGContext(data: nil, width: 600 * scale, height: 400 * scale, bitsPerComponent: 8,
                        bytesPerRow: 0, space: space,
                        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    ctx.interpolationQuality = .high
    ctx.scaleBy(x: CGFloat(scale), y: CGFloat(scale))
    let gradient = CGGradient(colorsSpace: space, colors: [
        CGColor(srgbRed: 1, green: 1, blue: 1, alpha: 1),
        CGColor(srgbRed: 0.90, green: 0.95, blue: 0.92, alpha: 1),
    ] as CFArray, locations: [0, 1])!
    ctx.drawLinearGradient(gradient, start: CGPoint(x: 0, y: 400), end: CGPoint(x: 0, y: 0), options: [])
    ctx.setAlpha(0.06)
    ctx.draw(logo, in: CGRect(x: 220, y: 150, width: 160, height: 160))
    ctx.setAlpha(1)
    line(ctx, "Double-click Install DSA to install DSA and Android.", size: 15, weight: .semibold,
         color: accent, baseline: 92)
    line(ctx, "It puts DSA in Applications and Android in the computer's DSA folder.", size: 12,
         weight: .regular, color: text, baseline: 68)
    let rep = NSBitmapImageRep(cgImage: ctx.makeImage()!)
    guard let png = rep.representation(using: .png, properties: [:]) else {
        FileHandle.standardError.write("make-dmg-art: cannot encode \(name)\n".data(using: .utf8)!)
        exit(1)
    }
    do {
        try png.write(to: out.appendingPathComponent(name))
    } catch {
        FileHandle.standardError.write("make-dmg-art: cannot write \(name): \(error)\n".data(using: .utf8)!)
        exit(1)
    }
}

try? FileManager.default.createDirectory(at: out, withIntermediateDirectories: true)
background("dmg-background.png", scale: 1)
background("dmg-background@2x.png", scale: 2)
