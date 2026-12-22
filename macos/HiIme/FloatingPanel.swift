// 候選窗與提示共用的無焦點浮動面板，貼在游標下方：上面是一段文字（錯字修正、候選字或提示），
// 下面是關聯字詞的下拉清單，中間以分隔線隔開；只有其中一種時不留空白。

import Cocoa

final class FloatingPanel: NSPanel {
    private let background = NSVisualEffectView()
    private let label = NSTextField(labelWithString: "")
    private let separator = NSBox()
    private let list = SuggestionList()

    init() {
        super.init(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel],
                   backing: .buffered, defer: true)
        // 浮在一般視窗與選單之上（與其他輸入法的候選窗相同層級）。
        level = NSWindow.Level(rawValue: Int(CGShieldingWindowLevel()) + 1)
        hasShadow = true
        hidesOnDeactivate = false
        isOpaque = false
        backgroundColor = .clear
        background.material = .menu
        // HiIme 不在前景，不指定的話材質會畫成停用的樣子。
        background.state = .active
        background.maskImage = Self.roundedMask
        label.maximumNumberOfLines = 0
        separator.boxType = .separator
        background.addSubview(label)
        background.addSubview(separator)
        background.addSubview(list)
        contentView = background
    }

    // 不搶 App 的焦點。
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }

    /// 圓角遮罩：中間可延伸，四角固定；視窗陰影也跟著這個形狀。
    private static let roundedMask: NSImage = {
        let radius: CGFloat = 8
        let side = radius * 2 + 1
        let image = NSImage(size: NSSize(width: side, height: side), flipped: false) { rect in
            NSColor.black.setFill()
            NSBezierPath(roundedRect: rect, xRadius: radius, yRadius: radius).fill()
            return true
        }
        image.capInsets = NSEdgeInsets(top: radius, left: radius, bottom: radius, right: radius)
        image.resizingMode = .stretch
        return image
    }()

    /// 移到游標上方時，游標矩形至少當成這麼高：終端機等 App 回報的高度可能是 0 或太矮，
    /// 只用 `caret.maxY` 會讓浮窗蓋住組字中的文字。
    private static let minLineHeight: CGFloat = 22

    /// 顯示在游標矩形（螢幕座標）下方 `gap` 處；下方空間不夠時改放在游標上方。
    /// `text` 是空的就只顯示清單；點清單的一列時以它的索引呼叫 `onPick`。
    func show(_ text: NSAttributedString, suggestions: [ImeSuggestion] = [], caret: NSRect, gap: CGFloat = 4,
              onPick: @escaping (Int) -> Void = { _ in }) {
        list.onPick = onPick
        let frameSize = layoutContent(text, suggestions: suggestions)
        var origin = NSPoint(x: caret.minX, y: caret.minY - gap - frameSize.height)
        let screen = NSScreen.screens.first { $0.frame.contains(caret.origin) } ?? NSScreen.main
        if let visible = screen?.visibleFrame {
            if origin.y < visible.minY {
                origin.y = caret.minY + max(caret.height, Self.minLineHeight) + gap
            }
            origin.x = max(visible.minX, min(origin.x, visible.maxX - frameSize.width))
        }
        setFrame(NSRect(origin: origin, size: frameSize), display: true)
        list.refreshHover()
        orderFront(nil)
        invalidateShadow()
    }

    /// 換上內容並排好位置，回傳面板需要的大小。
    func layoutContent(_ text: NSAttributedString, suggestions: [ImeSuggestion]) -> NSSize {
        label.attributedStringValue = text
        list.items = suggestions
        label.isHidden = text.length == 0
        list.isHidden = suggestions.isEmpty
        separator.isHidden = label.isHidden || list.isHidden
        let labelSize = label.isHidden ? .zero : label.fittingSize
        let listSize = list.isHidden ? .zero : list.fittingSize
        let width = max(label.isHidden ? 0 : labelSize.width + 24, listSize.width)

        // 座標由下往上。
        list.frame = NSRect(x: 0, y: 0, width: width, height: listSize.height)
        var height = listSize.height
        if !separator.isHidden {
            separator.frame = NSRect(x: 8, y: height, width: width - 16, height: 1)
            height += 1
        }
        if !label.isHidden {
            label.frame = NSRect(x: 12, y: height + 5, width: labelSize.width, height: labelSize.height)
            height += labelSize.height + 10
        }
        return NSSize(width: width, height: height)
    }

    func hide() {
        orderOut(nil)
        list.clearHover()
    }
}

/// 關聯字詞的下拉清單，一列一個詞：左邊是已輸入的部分接上加粗的補上部分，右邊是灰色的「⌥N」，
/// AI 給的詞在它前面加「AI」。滑鼠所在的列反白，按下就選。
private final class SuggestionList: NSView {
    var items: [ImeSuggestion] = [] {
        didSet { needsDisplay = true }
    }
    var onPick: (Int) -> Void = { _ in }
    /// 滑鼠所在的列。
    private var hovered: Int? {
        didSet {
            if hovered != oldValue { needsDisplay = true }
        }
    }

    private static let rowHeight: CGFloat = 28
    private static let minWidth: CGFloat = 200
    /// 清單上下的留白。
    private static let padding: CGFloat = 5
    /// 反白的左右留白，以及反白邊緣到文字的距離。
    private static let inset: CGFloat = 5
    private static let textInset: CGFloat = 9

    override init(frame: NSRect) {
        super.init(frame: frame)
        // HiIme 不在前景也要收到滑鼠移動。
        addTrackingArea(NSTrackingArea(
            rect: .zero, options: [.activeAlways, .mouseMoved, .mouseEnteredAndExited, .inVisibleRect],
            owner: self, userInfo: nil))
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) 不使用") }

    override var isFlipped: Bool { true }

    override var fittingSize: NSSize {
        let widest = items.indices.map { word($0, selected: false).size().width + hint($0, selected: false).size().width }
            .max() ?? 0
        let width = widest + 24 + (Self.inset + Self.textInset) * 2
        return NSSize(width: max(Self.minWidth, ceil(width)),
                      height: CGFloat(items.count) * Self.rowHeight + Self.padding * 2)
    }

    private func word(_ i: Int, selected: Bool) -> NSAttributedString {
        let color = selected ? NSColor.selectedMenuItemTextColor : .labelColor
        let out = NSMutableAttributedString(string: items[i].typed, attributes: [
            .font: NSFont.systemFont(ofSize: 15), .foregroundColor: color,
        ])
        out.append(NSAttributedString(string: items[i].text, attributes: [
            .font: NSFont.boldSystemFont(ofSize: 15), .foregroundColor: color,
        ]))
        return out
    }

    private func hint(_ i: Int, selected: Bool) -> NSAttributedString {
        let color = selected ? NSColor.selectedMenuItemTextColor : .secondaryLabelColor
        let out = NSMutableAttributedString(string: items[i].local ? "" : "AI   ", attributes: [
            .font: NSFont.systemFont(ofSize: 11), .foregroundColor: color,
        ])
        out.append(NSAttributedString(string: "⌥\(i + 1)", attributes: [
            .font: NSFont.monospacedDigitSystemFont(ofSize: 13, weight: .regular), .foregroundColor: color,
        ]))
        return out
    }

    override func draw(_ dirtyRect: NSRect) {
        for i in items.indices {
            let row = NSRect(x: Self.inset, y: Self.padding + CGFloat(i) * Self.rowHeight,
                             width: bounds.width - Self.inset * 2, height: Self.rowHeight)
            let selected = i == hovered
            if selected {
                NSColor.selectedContentBackgroundColor.setFill()
                NSBezierPath(roundedRect: row, xRadius: 5, yRadius: 5).fill()
            }
            let word = word(i, selected: selected), hint = hint(i, selected: selected)
            let wordSize = word.size(), hintSize = hint.size()
            word.draw(at: NSPoint(x: row.minX + Self.textInset, y: row.midY - wordSize.height / 2))
            hint.draw(at: NSPoint(x: row.maxX - Self.textInset - hintSize.width, y: row.midY - hintSize.height / 2))
        }
    }

    // MARK: 滑鼠

    /// 視窗座標 `point` 所在的列；不在任何一列上時是 nil。
    private func row(at point: NSPoint) -> Int? {
        let p = convert(point, from: nil)
        guard bounds.contains(p) else { return nil }
        let i = Int(floor((p.y - Self.padding) / Self.rowHeight))
        return items.indices.contains(i) ? i : nil
    }

    /// 內容或位置變了：滑鼠原本在某一列上時，改標示它現在所在的列。其他情況由滑鼠事件標示。
    func refreshHover() {
        if hovered != nil, let window {
            hovered = row(at: window.mouseLocationOutsideOfEventStream)
        }
    }

    func clearHover() {
        hovered = nil
    }

    override func mouseEntered(with event: NSEvent) { hovered = row(at: event.locationInWindow) }
    override func mouseMoved(with event: NSEvent) { hovered = row(at: event.locationInWindow) }
    override func mouseExited(with event: NSEvent) { hovered = nil }

    /// HiIme 不在前景，第一下點擊就要生效。
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    /// 按下就選，不等放開：清單隨時可能更新，放開時同一列可能已經換成別的詞。
    override func mouseDown(with event: NSEvent) {
        if let i = row(at: event.locationInWindow) {
            onPick(i)
        }
    }
}
