// Pairing: the phone asks the dashboard, an operator approves the code it
// shows. The key the dashboard then issues never leaves this phone.
import AVFoundation
import SwiftUI
import UIKit
import Vision
import VisionKit

struct PairingView: View {
    @Environment(AppModel.self) private var model
    @State private var address = ProcessInfo.processInfo.environment["TEND_SERVER"]
        ?? UserDefaults.standard.string(forKey: "lastServer") ?? ""
    @State private var name = ""
    @State private var scope: DeviceScope = .operate
    @State private var scanning = false
    @State private var scanProblem: String?

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    HStack(spacing: 12) {
                        TendMark(waiting: true, error: false, working: true, done: true)
                            .frame(width: 44, height: 44)
                        VStack(alignment: .leading, spacing: 2) {
                            Text("Tend").font(.largeTitle.bold())
                            Text("Decide what your agents ask you, from here.")
                                .font(.subheadline)
                                .foregroundStyle(TendInk.secondary)
                        }
                    }
                    switch model.phase {
                    case .waitingForApproval(let origin, let userCode, let expires):
                        waiting(origin: origin, userCode: userCode, expires: expires)
                    default:
                        form
                    }
                }
                .padding(20)
                .frame(maxWidth: 560, alignment: .leading)
                .frame(maxWidth: .infinity)
            }
            .background(TendSurface.panel)
            .navigationBarTitleDisplayMode(.inline)
            .sheet(isPresented: $scanning) {
                NavigationStack {
                    ConnectionScanner { value in
                        scanning = false
                        if let value, let origin = try? ServerOrigin(parsing: value),
                           origin.url.scheme == "https", value.lowercased().hasPrefix("https://") {
                            address = origin.display
                            scanProblem = nil
                        } else {
                            scanProblem = String(localized: "Could not read a dashboard address. Scan again or enter the address manually.")
                        }
                    }
                    .navigationTitle("Scan connection QR code")
                    .navigationBarTitleDisplayMode(.inline)
                    .toolbar { Button("Cancel") { scanning = false } }
                }
            }
        }
    }

    private var form: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Pair with your dashboard")
                .font(.title3.bold())
            Text("In the dashboard in your browser, open **Settings ▸ Pair a phone**. You can also enter the dashboard address manually.")
                .font(TendType.body)
                .foregroundStyle(TendInk.secondary)
                .fixedSize(horizontal: false, vertical: true)
            if DataScannerViewController.isSupported {
                Button("Scan connection QR code", systemImage: "qrcode.viewfinder") {
                    Task { await openScanner() }
                }
                .disabled(model.checkingPairing)
            }
            if let scanProblem {
                Text(scanProblem).font(.callout).foregroundStyle(TendPalette.red)
            }
            VStack(alignment: .leading, spacing: 6) {
                Text("Dashboard address").font(.footnote.weight(.semibold))
                TextField("https://tend.example.com", text: $address)
                    .textContentType(.URL)
                    .keyboardType(.URL)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .textFieldStyle(.roundedBorder)
                    .accessibilityIdentifier("address")
                    .submitLabel(.next)
            }
            VStack(alignment: .leading, spacing: 6) {
                Text("Name for this device").font(.footnote.weight(.semibold))
                TextField(UIDevice.current.name, text: $name)
                    .textFieldStyle(.roundedBorder)
                    .accessibilityIdentifier("deviceName")
                    .submitLabel(.go)
                    .onSubmit(start)
            }
            VStack(alignment: .leading, spacing: 8) {
                Text("What this device may do").font(.footnote.weight(.semibold))
                ScopeChoice(scope: $scope, value: .operate,
                            title: String(localized: "Decide and see hosts"),
                            detail: String(localized: "Answer what needs you and see hosts, agents, and recent output. Starting tasks requires dashboard permission and Face ID or the passcode."))
                ScopeChoice(scope: $scope, value: .decide,
                            title: String(localized: "Decide only"),
                            detail: String(localized: "Read and answer what needs you. An answer can still tell an agent to go ahead."))
                Text("The operator who approves this device on the dashboard chooses too, and may allow deciding only.")
                    .font(TendType.meta)
                    .foregroundStyle(TendInk.secondary)
            }
            if let problem = model.pairingProblem {
                Label(problem, systemImage: "exclamationmark.circle")
                    .font(.callout)
                    .foregroundStyle(TendPalette.red)
                    // A timeout keeps its own id, so a test tells it apart
                    // without reading the localized message.
                    .accessibilityIdentifier(model.pairingTimedOut ? "pairingProblemTimedOut" : "pairingProblem")
            }
            Button(action: start) {
                if model.checkingPairing {
                    ProgressView().accessibilityLabel("Checking dashboard connection")
                } else {
                    Text("Pair").frame(maxWidth: .infinity)
                }
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
            .disabled(model.checkingPairing || address.trimmingCharacters(in: .whitespaces).isEmpty)
            .accessibilityIdentifier("pairButton")
        }
    }

    private func waiting(origin: ServerOrigin, userCode: String, expires: Date) -> some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Approve this phone")
                .font(.title3.bold())
            Group {
                if model.pairingWorkStart == nil {
                    Text("On a computer where you are signed in to \(origin.display), open **access ▸ Devices** and enter this code:")
                } else {
                    Text("In your browser, sign in to \(origin.display), open **Settings ▸ Pair a phone**, and enter this code.")
                }
            }
            .font(TendType.body)
            .fixedSize(horizontal: false, vertical: true)
            Text(model.pairingRequestedScope == .operate ? String(localized: "Decide and see hosts") : String(localized: "Decide only"))
                .font(TendType.body.weight(.semibold))
            if model.pairingRequestedScope == .operate, let workStart = model.pairingWorkStart {
                Text(workStart ? String(localized: "Starting tasks is enabled on this dashboard.") :
                        String(localized: "Starting tasks is turned off on this dashboard."))
                    .font(TendType.meta)
                    .foregroundStyle(TendInk.secondary)
            }
            Text(verbatim: userCode)
                .font(.system(size: 40, weight: .bold, design: .monospaced))
                .kerning(2)
                .textSelection(.enabled)
                .frame(maxWidth: .infinity)
                .padding(.vertical, 16)
                .background(TendColor.waiting.opacity(0.14), in: RoundedRectangle(cornerRadius: 12))
                .accessibilityIdentifier("userCode")
            HStack(spacing: 8) {
                ProgressView()
                Text("Waiting for approval · the code expires \(expires, style: .relative)")
                    .font(.footnote)
                    .foregroundStyle(TendInk.secondary)
            }
            Text("Check that the dashboard shows this phone's name before you approve it.")
                .font(.footnote)
                .foregroundStyle(TendInk.secondary)
            Button("Cancel", role: .cancel) { model.cancelPairing() }
                .accessibilityIdentifier("cancelPairing")
        }
    }

    private func openScanner() async {
        if AVCaptureDevice.authorizationStatus(for: .video) == .notDetermined {
            _ = await AVCaptureDevice.requestAccess(for: .video)
        }
        guard !model.checkingPairing, model.phase == .unpaired else { return }
        if DataScannerViewController.isAvailable {
            scanProblem = nil
            scanning = true
        } else {
            scanProblem = String(localized: "Camera access is unavailable. Enter the dashboard address manually.")
        }
    }

    private func start() {
        guard !model.checkingPairing else { return }
        UserDefaults.standard.set(address, forKey: "lastServer")
        model.startPairing(address: address, name: name, scope: scope)
    }
}

/// One of the two scopes, as a selectable card.
private struct ScopeChoice: View {
    @Binding var scope: DeviceScope
    let value: DeviceScope
    let title: String
    let detail: String

    var body: some View {
        let selected = scope == value
        Button {
            scope = value
        } label: {
            HStack(alignment: .top, spacing: 10) {
                Image(systemName: selected ? "largecircle.fill.circle" : "circle")
                    .foregroundStyle(selected ? Color.accentColor : TendInk.secondary)
                    .font(.title3)
                VStack(alignment: .leading, spacing: 3) {
                    Text(title).font(TendType.body.weight(.semibold)).foregroundStyle(.primary)
                    Text(detail).font(TendType.meta).foregroundStyle(TendInk.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                Spacer(minLength: 0)
            }
            .tendCard(stroke: selected ? Color.accentColor.opacity(0.6) : TendSurface.border, lineWidth: selected ? 1.5 : 1)
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
        .accessibilityIdentifier("scope-\(value.rawValue)")
    }
}

/// Tap a highlighted QR code to fill the address. Pairing is a separate action.
private struct ConnectionScanner: UIViewControllerRepresentable {
    let onScan: (String?) -> Void

    func makeCoordinator() -> Coordinator { Coordinator(onScan: onScan) }

    func makeUIViewController(context: Context) -> DataScannerViewController {
        let scanner = DataScannerViewController(recognizedDataTypes: [.barcode(symbologies: [.qr])])
        scanner.delegate = context.coordinator
        do {
            try scanner.startScanning()
        } catch {
            Task { @MainActor in onScan(nil) }
        }
        return scanner
    }

    func updateUIViewController(_ controller: DataScannerViewController, context: Context) {}

    static func dismantleUIViewController(_ controller: DataScannerViewController, coordinator: Coordinator) {
        controller.stopScanning()
    }

    @MainActor
    final class Coordinator: NSObject, DataScannerViewControllerDelegate {
        let onScan: (String?) -> Void

        init(onScan: @escaping (String?) -> Void) { self.onScan = onScan }

        func dataScanner(_ dataScanner: DataScannerViewController, didTapOn item: RecognizedItem) {
            guard case .barcode(let code) = item else { return }
            dataScanner.stopScanning()
            onScan(code.payloadStringValue)
        }

        func dataScanner(_ dataScanner: DataScannerViewController, becameUnavailableWithError error: DataScannerViewController.ScanningUnavailable) {
            onScan(nil)
        }
    }
}
