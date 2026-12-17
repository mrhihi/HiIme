// 產生輸入法選單圖示（16 pt，含 1x 與 2x 的 template 圖）。
// 樣式比照系統內建輸入法：實心圓角方塊，字從方塊中鏤空；Info.plist 以 TISIconIsTemplate 讓系統依選單列深淺著色。
// 用法：swift scripts/make-icon.swift <輸出.tiff> <字>

import AppKit

let args = CommandLine.arguments
guard args.count == 3 else {
    FileHandle.standardError.write("用法：make-icon.swift <輸出.tiff> <字>\n".data(using: .utf8)!)
    exit(2)
}

let side: CGFloat = 16
let image = NSImage(size: NSSize(width: side, height: side))
for scale in [1, 2] {
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(side) * scale, pixelsHigh: Int(side) * scale,
                               bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                               colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    rep.size = NSSize(width: side, height: side)
    NSGraphicsContext.saveGraphicsState()
    let context = NSGraphicsContext(bitmapImageRep: rep)!
    NSGraphicsContext.current = context

    // 實心圓角方塊。
    let box = NSRect(x: 1, y: 1, width: side - 2, height: side - 2)
    NSColor.black.setFill()
    NSBezierPath(roundedRect: box, xRadius: 3, yRadius: 3).fill()

    // 以 destinationOut 把字挖空成透明。
    context.compositingOperation = .destinationOut
    let text = NSAttributedString(string: args[2], attributes: [
        .font: NSFont.systemFont(ofSize: 11, weight: .semibold),
        .foregroundColor: NSColor.black,
    ])
    let size = text.size()
    text.draw(at: NSPoint(x: box.midX - size.width / 2, y: box.midY - size.height / 2))

    NSGraphicsContext.restoreGraphicsState()
    image.addRepresentation(rep)
}
try! image.tiffRepresentation!.write(to: URL(fileURLWithPath: args[1]))
