// 候選窗與建議浮窗共用的無焦點浮動面板：顯示一段文字，貼在游標下方。

import Cocoa

final class FloatingPanel: NSPanel {
    private let label = NSTextField(labelWithString: "")

    init() {
        super.init(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel],
                   backing: .buffered, defer: true)
        // 浮在一般視窗與選單之上（與其他輸入法的候選窗相同層級）。
        level = NSWindow.Level(rawValue: Int(CGShieldingWindowLevel()) + 1)
        hasShadow = true
        hidesOnDeactivate = false
        backgroundColor = .windowBackgroundColor
        label.maximumNumberOfLines = 0
        contentView?.addSubview(label)
    }

    // 不搶 App 的焦點。
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }

    /// 顯示在游標矩形（螢幕座標）下方 `gap` 處；下方空間不夠時改放在游標上方。
    func show(_ text: NSAttributedString, caret: NSRect, gap: CGFloat = 4) {
        label.attributedStringValue = text
        let size = label.fittingSize
        label.frame = NSRect(x: 8, y: 5, width: size.width, height: size.height)
        let frameSize = NSSize(width: size.width + 16, height: size.height + 10)
        var origin = NSPoint(x: caret.minX, y: caret.minY - gap - frameSize.height)
        let screen = NSScreen.screens.first { $0.frame.contains(caret.origin) } ?? NSScreen.main
        if let visible = screen?.visibleFrame {
            if origin.y < visible.minY {
                origin.y = caret.maxY + gap
            }
            origin.x = max(visible.minX, min(origin.x, visible.maxX - frameSize.width))
        }
        setFrame(NSRect(origin: origin, size: frameSize), display: true)
        orderFront(nil)
    }

    func hide() {
        orderOut(nil)
    }
}
