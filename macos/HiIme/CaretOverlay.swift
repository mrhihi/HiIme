// 組字中的垂直游標：一般 App 不一定畫出組字文字中的游標，由 HiIme 用一個無焦點的細長視窗畫在上面，
// 不動組字文字。

import Cocoa

final class CaretOverlay: NSPanel {
    private static let width: CGFloat = 2

    init() {
        super.init(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel],
                   backing: .buffered, defer: true)
        // 與候選窗相同層級。
        level = NSWindow.Level(rawValue: Int(CGShieldingWindowLevel()) + 1)
        hasShadow = false
        hidesOnDeactivate = false
        animationBehavior = .none
        backgroundColor = .controlAccentColor
        // 滑鼠點擊穿過去給 App。
        ignoresMouseEvents = true
    }

    // 不搶 App 的焦點。
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }

    /// 畫在 `rect`（游標後那個字的行高矩形，螢幕座標）的左緣。
    func show(at rect: NSRect) {
        setFrame(NSRect(x: rect.minX - Self.width / 2, y: rect.minY, width: Self.width, height: rect.height),
                 display: true)
        orderFront(nil)
    }

    func hide() {
        orderOut(nil)
    }
}
