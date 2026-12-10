// A helper's thread (the sub chat): everything between you and this one
// helper, what its screens show now, and a composer that only talks to it.
import SwiftUI

struct ThreadView: View {
    let helperID: String
    @Environment(ChatStore.self) private var store
    @State private var looking = false
    @State private var customizing = false

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 16) {
                profile
                ForEach(store.thread(helperID)) { message in
                    MessageRow(message: message, inThread: true)
                        .id(message.id)
                        .transition(.messageArrival(mine: message.author == .me))
                }
                if let helper = store.helper(helperID), helper.state == .working {
                    HStack(alignment: .bottom, spacing: 10) {
                        TendBlob(look: helper.look, mood: .working, size: 34, phase: helper.look.hue)
                        TypingBubble(look: helper.look)
                    }
                    .transition(.messageArrival(mine: false))
                }
                // What it shows now, last: the newest thing in the thread.
                screens
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 12)
            .animation(.spring(response: 0.42, dampingFraction: 0.78), value: store.thread(helperID).count)
            .animation(.spring(response: 0.42, dampingFraction: 0.78), value: store.helper(helperID)?.state)
        }
        .defaultScrollAnchor(.bottom)
        .scrollDismissesKeyboard(.interactively)
        .background { AuroraBackground() }
        .safeAreaInset(edge: .bottom, spacing: 0) { Composer(thread: helperID) }
        .navigationTitle(store.helper(helperID).map { "@\($0.handle)" } ?? "")
        #if os(iOS)
        .navigationBarTitleDisplayMode(.inline)
        #endif
        .toolbar {
            ToolbarItem(placement: .primaryAction) {
                Button { customizing = true } label: { Label("Customize", systemImage: "paintbrush") }
            }
        }
        .sheet(isPresented: $customizing) { HelperStyleSheet(helperID: helperID) }
        .task(id: helperID) { await look() }
    }

    @ViewBuilder
    private var profile: some View {
        if let helper = store.helper(helperID) {
            VStack(spacing: 8) {
                InteractiveBlob(look: helper.look, mood: helper.state.mood, size: 96, phase: helper.look.hue, draggable: true, hop: store.sendPulse)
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
            ForEach(store.screens[helperID] ?? []) {
                AttachmentView(attachment: $0).transition(.scale(scale: 0.92).combined(with: .opacity))
            }
        }
    }

    private func look() async {
        looking = true
        await store.look(at: helperID)
        withAnimation(.spring(response: 0.4, dampingFraction: 0.8)) { looking = false }
    }
}
