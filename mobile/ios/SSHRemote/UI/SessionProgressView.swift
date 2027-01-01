import SwiftUI
import UIKit

/// What a Claude session that runs elsewhere is doing, without its terminal.
struct SessionProgressView: View {
    @ObservedObject var controller: HostController
    @ObservedObject var watched: WatchedSession
    @State private var confirming = false

    var body: some View {
        VStack(spacing: 0) {
            header
            if watched.entries.isEmpty {
                Text(hint).foregroundStyle(.secondary).padding().frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            } else {
                EntryList(entries: watched.entries)
            }
            takeOverBar
        }
        .navigationTitle(watched.info.session.title)
        .navigationBarTitleDisplayMode(.inline)
        .sheet(isPresented: Binding(get: { confirming && canContinue }, set: { confirming = $0 })) {
            TakeOverQuestion(watched: watched, onConfirm: controller.takeOver)
        }
        // A question that went away by itself must not come back later.
        .onChange(of: canContinue) { if !$0 { confirming = false } }
    }

    private var canContinue: Bool {
        controller.connected && !controller.creating && controller.continuing == nil && watched.canBeContinued
    }

    private var hint: String {
        switch watched.state {
        case nil: return "正在读取…"
        case .noRecord: return "还没有对话内容"
        default: return ""
        }
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 4) {
            Group {
                Text(externalDetail(watched.info, controller.home)).lineLimit(1)
                Text("只读进度，不是原终端画面；回复写完一段才会出现")
            }
            .foregroundStyle(.secondary)
            if let shared = watched.info.shared { Text(shared).foregroundStyle(.red) }
            StatusBanners(controller: controller)
            switch watched.state {
            case .ended: Banner("这个会话已结束，可以从历史会话里恢复。")
            case .unreadable: Banner("读不出这个会话的进度，可能是 Claude Code 换了记录格式。", isError: true)
            default: EmptyView()
            }
        }
        .font(.footnote)
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 16)
        .padding(.bottom, 8)
    }

    private var takeOverBar: some View {
        VStack(alignment: .leading, spacing: 6) {
            if watched.listed, let reason = watched.info.session.takeOverBlocked { Text(reason).font(.footnote) }
            HStack(spacing: 10) {
                let ending = controller.continuing == watched.info.session.claudeSessionId
                Button(ending ? "正在结束原来的 claude…" : "继续会话") { confirming = true }
                    .buttonStyle(.borderedProminent)
                    .disabled(!canContinue)
                if let here = watched.info.session.activeSession, controller.session(here) != nil {
                    Button("打开 sshr 里的会话") { controller.openSession(here) }.buttonStyle(.bordered)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
    }
}

/// Not an alert, whose text would not follow what the session is doing.
private struct TakeOverQuestion: View {
    @ObservedObject var watched: WatchedSession
    let onConfirm: () -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    Text(watched.info.takeOverPrompt).frame(maxWidth: .infinity, alignment: .leading)
                    Button("结束原来的并继续", role: .destructive) {
                        dismiss()
                        onConfirm()
                    }
                    .buttonStyle(.borderedProminent)
                }
                .padding()
            }
            .navigationTitle("继续会话？")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button("取消") { dismiss() } } }
        }
        .presentationDetents([.medium, .large])
    }
}

private struct EntryList: UIViewRepresentable {
    let entries: [ProgressEntry]

    func makeUIView(context: Context) -> EntryTable { EntryTable() }

    func updateUIView(_ table: EntryTable, context: Context) { table.show(entries) }
}

/// Follows new entries unless the user has scrolled up. Not a SwiftUI list,
/// which does not tell before iOS 18 whether the user scrolled.
final class EntryTable: UITableView, UITableViewDelegate {
    private var entries: [Int: ProgressEntry] = [:]
    private var ids: [Int] = []
    /// By id, for `measuredWidth`. With estimated heights the list would move
    /// under the reader whenever rows are added.
    private var heights: [Int: CGFloat] = [:]
    private var measuredWidth: CGFloat = 0
    private var source: UITableViewDiffableDataSource<Int, Int>!
    private var following = true
    /// Where the end was while the user scrolls. What is added meanwhile must not count as scrolled up.
    private var endReached = CGFloat.infinity

    init() {
        super.init(frame: .zero, style: .plain)
        separatorStyle = .none
        estimatedRowHeight = 0
        allowsSelection = false
        backgroundColor = .clear
        accessibilityIdentifier = "progress"
        delegate = self
        register(UITableViewCell.self, forCellReuseIdentifier: "entry")
        source = UITableViewDiffableDataSource(tableView: self) { [weak self] table, path, id in
            let cell = table.dequeueReusableCell(withIdentifier: "entry", for: path)
            cell.backgroundColor = .clear
            if let item = self?.entries[id]?.item {
                cell.contentConfiguration = Self.content(item)
            }
            return cell
        }
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("not used") }

    private static func content(_ item: ProgressItem) -> UIContentConfiguration {
        UIHostingConfiguration { EntryView(item: item) }.margins(.horizontal, 16).margins(.vertical, 5).minSize(width: 0, height: 0)
    }

    func tableView(_ tableView: UITableView, heightForRowAt path: IndexPath) -> CGFloat {
        let id = ids[path.row]
        if let known = heights[id] { return known }
        guard let item = entries[id]?.item, measuredWidth > 0 else { return 0 }
        let height = Self.content(item).makeContentView().systemLayoutSizeFitting(
            CGSize(width: measuredWidth, height: 0), withHorizontalFittingPriority: .required, verticalFittingPriority: .fittingSizeLevel
        ).height
        heights[id] = height
        return height
    }

    /// For a new width or font size.
    private func measureAgain() {
        let anchor = following ? nil : firstVisible()
        measuredWidth = bounds.width
        heights = [:]
        reloadData()
        if let anchor { restore(anchor) }
    }

    override func traitCollectionDidChange(_ previous: UITraitCollection?) {
        super.traitCollectionDidChange(previous)
        if previous?.preferredContentSizeCategory != traitCollection.preferredContentSizeCategory { measureAgain() }
    }

    func show(_ new: [ProgressEntry]) {
        let newIds = new.map(\.id)
        if newIds == ids { return }
        let anchor = following ? nil : firstVisible()
        let onlyAdded = newIds.starts(with: ids)
        ids = newIds
        entries = Dictionary(uniqueKeysWithValues: new.map { ($0.id, $0) })
        heights = heights.filter { entries[$0.key] != nil }
        var snapshot = NSDiffableDataSourceSnapshot<Int, Int>()
        snapshot.appendSections([0])
        snapshot.appendItems(newIds)
        if onlyAdded {
            // Keeps the cells, and with them a selection of text.
            source.apply(snapshot, animatingDifferences: false)
        } else {
            source.applySnapshotUsingReloadData(snapshot)
        }
        if let anchor { restore(anchor) }
        setNeedsLayout()
    }

    /// The entry at the top and how far it is scrolled out.
    func firstVisible() -> (id: Int, hidden: CGFloat)? {
        guard let path = indexPathsForVisibleRows?.first, let id = source.itemIdentifier(for: path) else { return nil }
        return (id, contentOffset.y - rectForRow(at: path).minY)
    }

    /// Removed entries must not move what the user reads.
    private func restore(_ anchor: (id: Int, hidden: CGFloat)) {
        guard let path = source.indexPath(for: anchor.id) else { return }
        contentOffset.y = rectForRow(at: path).minY + anchor.hidden
    }

    private var end: CGFloat { max(contentSize.height + adjustedContentInset.bottom - bounds.height, -adjustedContentInset.top) }

    private var moving: Bool { isTracking || isDragging || isDecelerating }

    override func layoutSubviews() {
        if bounds.width != measuredWidth { measureAgain() }
        super.layoutSubviews()
        if following && !moving && abs(contentOffset.y - end) > 0.5 { contentOffset.y = end }
    }

    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        if moving { userMoved() }
    }

    func userMoved() {
        endReached = min(endReached, end)
        following = contentOffset.y >= endReached - 2
    }

    func scrollViewWillBeginDragging(_ scrollView: UIScrollView) { endReached = .infinity }

    // Makes up for what was added meanwhile.
    func scrollViewDidEndDragging(_ scrollView: UIScrollView, willDecelerate: Bool) { setNeedsLayout() }
    func scrollViewDidEndDecelerating(_ scrollView: UIScrollView) { setNeedsLayout() }

    func scrollViewShouldScrollToTop(_ scrollView: UIScrollView) -> Bool {
        following = false
        return true
    }

    override func accessibilityScroll(_ direction: UIAccessibilityScrollDirection) -> Bool {
        following = false
        defer { following = contentOffset.y >= end - 2 }
        return super.accessibilityScroll(direction)
    }
}

private struct EntryView: View {
    let item: ProgressItem

    var body: some View {
        text.textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder private var text: some View {
        switch item.kind {
        case .user:
            Text(item.text)
                .font(.subheadline)
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Color.info, in: RoundedRectangle(cornerRadius: 10))
        case .assistant: Text(item.text).font(.subheadline)
        case .tool: Text(item.text).font(.footnote.monospaced()).foregroundStyle(.secondary)
        case .toolError: Text(item.text).font(.footnote.monospaced()).foregroundStyle(.red)
        case .notice: Text(item.text).font(.footnote).foregroundStyle(.tertiary)
        }
    }
}
