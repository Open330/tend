// Connect to your dashboard: the same device pairing as Tend for iPhone
// (docs/DASHBOARD.md § Paired devices), asking for `operate` so the chat can
// see your computers, reply to helpers and start tasks.
import SwiftUI

struct PairingView: View {
    @Environment(ChatStore.self) private var store
    @Environment(\.dismiss) private var dismiss
    @State private var address = ""
    @State private var code: String?
    @State private var problem: String?
    @State private var waiting: Task<Void, Never>?

    var body: some View {
        VStack(spacing: 18) {
            TendBlob(look: .tend, mood: code == nil ? .calm : .working, size: 84)
            Text(code == nil ? "Connect to your dashboard" : "Approve this device")
                .font(.rounded(.title2, weight: .bold))
            if let code {
                Text("On a dashboard you operate, open Settings → Pair a phone and enter this code, with hosts and new work allowed.")
                    .font(.callout).foregroundStyle(.secondary).multilineTextAlignment(.center)
                Text(code)
                    .font(.system(size: 34, weight: .bold, design: .monospaced))
                    .textSelection(.enabled)
                ProgressView()
            } else {
                TextField("https://tend.example.com", text: $address)
                    .textFieldStyle(.roundedBorder)
                    .autocorrectionDisabled()
                    #if os(iOS)
                    .textInputAutocapitalization(.never)
                    .keyboardType(.URL)
                    #endif
                    .onSubmit(begin)
                Button("Continue", action: begin)
                    .buttonStyle(.borderedProminent)
                    .disabled(address.isEmpty)
            }
            if let problem {
                Text(problem).font(.caption).foregroundStyle(.red).multilineTextAlignment(.center)
            }
            Button("Cancel") { waiting?.cancel(); dismiss() }
                .buttonStyle(.plain)
                .foregroundStyle(.secondary)
        }
        .padding(28)
        .frame(maxWidth: 420)
        .onDisappear { waiting?.cancel() }
    }

    private func begin() {
        problem = nil
        guard let origin = ChatClient.origin(from: address) else {
            problem = String(localized: "Use the dashboard's https:// address, without a path.")
            return
        }
        let client = ChatClient(origin: origin, token: nil)
        waiting = Task {
            do {
                let request = try await client.requestPairing(name: deviceName, platform: platform)
                code = request.userCode
                let deadline = Date().addingTimeInterval(TimeInterval(request.expiresIn))
                while Date() < deadline {
                    try await Task.sleep(for: .seconds(max(2, request.interval)))
                    if let issued = try await client.pollPairing(deviceCode: request.deviceCode) {
                        let pairing = Pairing(origin: origin, token: issued.token)
                        try pairing.save()
                        if !issued.operate {
                            problem = String(localized: "Paired to decide only; the chat needs hosts and new work. Pair again and allow them.")
                        }
                        store.connect(pairing)
                        dismiss()
                        return
                    }
                }
                code = nil
                problem = String(localized: "The code expired. Try again.")
            } catch is CancellationError {
            } catch {
                code = nil
                problem = error.localizedDescription
            }
        }
    }

    private var platform: String {
        #if os(iOS)
        "ios"
        #else
        "macos"
        #endif
    }

    private var deviceName: String {
        #if os(iOS)
        "Tend Chat · \(UIDevice.current.name)"
        #else
        "Tend Chat · \(Host.current().localizedName ?? "Mac")"
        #endif
    }
}
