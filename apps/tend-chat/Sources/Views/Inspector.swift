// The side panel: things too big for the conversation, opened from it.
// Every computer and the rooms on it; what everyone is doing, in full; a
// screen, a terminal or a picture at full width. On the Mac and iPad it
// sits beside the chat; on a phone it slides up as a sheet.
import SwiftUI

enum Inspect: Hashable {
    /// Every computer and its rooms.
    case computers
    /// What everyone is doing, every helper.
    case status
    /// What one helper's screens show now, looked at when opened.
    case screen(String)
    case attachment(Attachment)
}

extension EnvironmentValues {
    /// Opens something in the side panel.
    @Entry var inspect: (Inspect) -> Void = { _ in }
}

struct InspectorPanel: View {
    let item: Inspect
    let go: (String) -> Void
    let close: () -> Void

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text(title).font(.rounded(.headline, weight: .bold))
                Spacer()
                Button(action: close) {
                    Image(systemName: "xmark")
                        .font(.system(size: 12, weight: .bold))
                        .foregroundStyle(.secondary)
                        .frame(width: 28, height: 28)
                        .background(Theme.hairline, in: Circle())
                }
                .buttonStyle(.plain)
                .keyboardShortcut(.escape, modifiers: [])
                .accessibilityLabel("Close")
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 12)
            ScrollView {
                Group {
                    switch item {
                    case .computers: ComputersPanel(go: go)
                    case .status: StatusPanel(go: go)
                    case .screen(let helperID): ScreenPanel(helperID: helperID)
                    case .attachment(let attachment): AttachmentView(attachment: attachment, wide: true)
                    }
                }
                .padding(.horizontal, 14)
                .padding(.bottom, 20)
            }
        }
        .background(Theme.paper)
    }

    private var title: String {
        switch item {
        case .computers: String(localized: "Computers")
        case .status: String(localized: "What Everyone Is Doing")
        case .screen: String(localized: "Screen")
        case .attachment(let attachment):
            switch attachment.kind {
            case .terminal: String(localized: "Terminal")
            case .browser: String(localized: "Browser")
            case .image: String(localized: "Picture")
            default: String(localized: "Preview")
            }
        }
    }
}

/// A helper's screens, looked at when the panel opens and on request.
struct ScreenPanel: View {
    @Environment(ChatStore.self) private var store
    let helperID: String
    @State private var looking = false

    var body: some View {
        let helper = store.helper(helperID)
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                if let helper {
                    TendBlob(look: helper.look, mood: helper.state.mood, size: 22, live: false)
                    Text("@\(helper.handle)").font(.rounded(.caption, weight: .bold)).foregroundStyle(Theme.tint(helper.look))
                    Text(helper.host).font(.caption2).foregroundStyle(.secondary)
                }
                Spacer()
                Button { Task { await look() } } label: {
                    if looking { ProgressView().controlSize(.small) } else { Label("Look again", systemImage: "arrow.clockwise") }
                }
                .font(.caption)
                .buttonStyle(.plain)
                .foregroundStyle(helper.map { Theme.tint($0.look) } ?? Theme.accent)
                .disabled(looking)
            }
            let screens = store.screens[helperID] ?? []
            if screens.isEmpty, !looking {
                Text("Nothing to show yet.").font(.caption).foregroundStyle(.tertiary)
            }
            ForEach(screens) { AttachmentView(attachment: $0, wide: true) }
        }
        .task(id: helperID) { await look() }
    }

    private func look() async {
        looking = true
        await store.look(at: helperID)
        looking = false
    }
}

/// Each computer: whether it answers, and the rooms (tmux sessions) on it.
struct ComputersPanel: View {
    @Environment(ChatStore.self) private var store
    let go: (String) -> Void

    var body: some View {
        let crews = store.crews
        let order = store.rooms
        LazyVStack(alignment: .leading, spacing: 14) {
            ForEach(store.computers) { computer in
                let rooms = order.compactMap { crews[$0] }.filter { $0.host == computer.alias }
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 8) {
                        Circle().fill(computer.online ? Color.green : Color.secondary.opacity(0.5)).frame(width: 8, height: 8)
                        Text(computer.displayName).font(.rounded(.subheadline, weight: .bold))
                        Spacer()
                        Text(String(localized: "\(rooms.count) sessions · \(rooms.reduce(0) { $0 + $1.members.count }) helpers"))
                            .font(.caption2).foregroundStyle(.secondary)
                    }
                    if rooms.isEmpty {
                        Text(computer.online ? String(localized: "Nothing running") : String(localized: "Not answering"))
                            .font(.caption).foregroundStyle(.tertiary)
                            .padding(.leading, 16)
                    }
                    ForEach(rooms) { crew in
                        Button { go(crew.id) } label: { CrewRow(crew: crew) }
                            .buttonStyle(Squishy())
                    }
                }
                .padding(10)
                .background(Theme.note, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
            }
        }
    }
}

/// A room in one line: its character, name, helpers and how it is doing.
struct CrewRow: View {
    let crew: Crew

    var body: some View {
        HStack(spacing: 10) {
            CrewFace(crew: crew, size: 30)
            VStack(alignment: .leading, spacing: 1) {
                Text(crew.single.map { "@\($0.handle)" } ?? crew.name)
                    .font(.rounded(.subheadline, weight: .semibold))
                    .foregroundStyle(Theme.tint(crew.look))
                Text(crew.single.map(\.title) ?? crew.members.map { "@\($0.handle)" }.joined(separator: " "))
                    .font(.caption).foregroundStyle(.secondary).lineLimit(1)
            }
            Spacer(minLength: 6)
            Text(crew.state.label)
                .font(.rounded(.caption2, weight: .bold))
                .foregroundStyle(crew.state == .needsYou ? Color.orange : Color.secondary)
        }
        .padding(.horizontal, 6).padding(.vertical, 4)
        .contentShape(Rectangle())
    }
}

/// Every helper, by how it is doing, with tend's summary of each.
struct StatusPanel: View {
    @Environment(ChatStore.self) private var store
    let go: (String) -> Void

    private static let order: [HelperState] = [.needsYou, .working, .finished, .idle, .offline]

    var body: some View {
        let helpers = store.helpers
        let crews = store.crews
        LazyVStack(alignment: .leading, spacing: 16) {
            ForEach(Self.order, id: \.self) { state in
                let group = helpers.filter { $0.state == state }
                if !group.isEmpty {
                    VStack(alignment: .leading, spacing: 4) {
                        Text("\(state.label) · \(group.count)")
                            .font(.rounded(.caption, weight: .bold))
                            .foregroundStyle(state == .needsYou ? Color.orange : Color.secondary)
                        ForEach(group) { helper in
                            Button { go(helper.id) } label: { row(helper, room: crews[helper.roomID]) }
                                .buttonStyle(Squishy())
                        }
                    }
                }
            }
        }
    }

    private func row(_ helper: Helper, room: Crew?) -> some View {
        HStack(alignment: .top, spacing: 10) {
            TendBlob(look: helper.look, mood: helper.state.mood, size: 28, phase: helper.look.hue, live: false)
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 5) {
                    Text("@\(helper.handle)").font(.rounded(.caption, weight: .bold)).foregroundStyle(Theme.tint(helper.look))
                    Text([room.flatMap { $0.single == nil ? $0.name : nil }, helper.host].compactMap { $0 }.joined(separator: " · "))
                        .font(.caption2).foregroundStyle(.secondary)
                }
                Text(helper.title).font(.rounded(.subheadline, weight: .semibold)).foregroundStyle(.primary).lineLimit(1)
                Text(SummaryCard.summary(of: helper)).font(.footnote).foregroundStyle(.secondary).lineLimit(3)
            }
            Spacer(minLength: 0)
        }
        .multilineTextAlignment(.leading)
        .padding(8)
        .background(Theme.bubble, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .contentShape(Rectangle())
    }
}
