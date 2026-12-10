// A helper's thread (the sub chat): everything between you and this one
// helper, what its screens show now, and a composer that only talks to it.
import SwiftUI

struct ThreadView: View {
    let helperID: String
    @Environment(ChatStore.self) private var store
    @State private var looking = false

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 16) {
                profile
                ForEach(store.thread(helperID)) { message in
                    MessageRow(message: message, inThread: true).id(message.id)
                }
                // What it shows now, last: the newest thing in the thread.
                screens
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 12)
        }
        .defaultScrollAnchor(.bottom)
        .background(Theme.canvas)
        .safeAreaInset(edge: .bottom, spacing: 0) { Composer(thread: helperID) }
        .navigationTitle(store.helper(helperID).map { "@\($0.handle)" } ?? "")
        #if os(iOS)
        .navigationBarTitleDisplayMode(.inline)
        #endif
        .task(id: helperID) { await look() }
    }

    @ViewBuilder
    private var profile: some View {
        if let helper = store.helper(helperID) {
            VStack(spacing: 8) {
                TendBlob(look: helper.look, mood: helper.state.mood, size: 88)
                Text(helper.title).font(.rounded(.headline, weight: .bold)).multilineTextAlignment(.center)
                Text("\(helper.maker) on \(helper.host)\(helper.project.map { " · \($0)" } ?? "") · \(helper.state.label)")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 8)
        } else {
            Text("This helper has left.").font(.callout).foregroundStyle(.secondary).frame(maxWidth: .infinity)
        }
    }

    private var screens: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("Screens").font(.rounded(.caption, weight: .bold)).foregroundStyle(.secondary)
                Spacer()
                Button {
                    Task { await look() }
                } label: {
                    if looking { ProgressView().controlSize(.small) } else { Label("Look again", systemImage: "arrow.clockwise") }
                }
                .font(.caption)
                .buttonStyle(.plain)
                .foregroundStyle(Theme.accent)
                .disabled(looking)
            }
            ForEach(store.screens[helperID] ?? []) { AttachmentView(attachment: $0) }
        }
    }

    private func look() async {
        looking = true
        await store.look(at: helperID)
        looking = false
    }
}
