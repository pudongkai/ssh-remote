/// Keys that phone keyboards lack or that answer Claude's questions.
enum QuickKey: String, CaseIterable {
    case escape = "Esc"
    case shiftTab = "Shift+Tab"
    case ctrlC = "Ctrl+C"
    case up = "↑"
    case down = "↓"
    case enter = "回车"
    case one = "1"
    case two = "2"
    case three = "3"
    case tab = "Tab"
    case left = "←"
    case right = "→"

    var label: String { rawValue }

    /// What the key sends to the program.
    func code(applicationCursor: Bool) -> String {
        let arrow = applicationCursor ? "\u{1b}O" : "\u{1b}["
        switch self {
        case .escape: return "\u{1b}"
        case .shiftTab: return "\u{1b}[Z"
        case .ctrlC: return "\u{3}"
        case .up: return arrow + "A"
        case .down: return arrow + "B"
        case .right: return arrow + "C"
        case .left: return arrow + "D"
        case .enter: return "\r"
        case .tab: return "\t"
        case .one, .two, .three: return rawValue
        }
    }
}
