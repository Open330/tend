// Everything Settings changes, kept in UserDefaults. The store reads it to
// decide what the chat shows (hidden computers, quiet helpers, how much
// news), where new tasks go and how often it looks; the views read it for
// suggestions, haptics, motion and appearance.
import Foundation
import Observation
import SwiftUI

/// The app's language, apart from the system's.
enum AppLanguage: String, CaseIterable, Sendable {
    case system
    case english = "en"
    case korean = "ko"

    var label: String {
        switch self {
        case .system: String(localized: "System")
        case .english: "English"
        case .korean: "한국어"
        }
    }

    /// What the app was set to (its own AppleLanguages), if anything.
    static var current: AppLanguage {
        let domain = Bundle.main.bundleIdentifier.flatMap { UserDefaults.standard.persistentDomain(forName: $0) }
        guard let first = (domain?["AppleLanguages"] as? [String])?.first else { return .system }
        return first.hasPrefix("ko") ? .korean : first.hasPrefix("en") ? .english : .system
    }

    /// Takes effect the next time the app opens.
    func apply() {
        if self == .system {
            UserDefaults.standard.removeObject(forKey: "AppleLanguages")
        } else {
            UserDefaults.standard.set([rawValue], forKey: "AppleLanguages")
        }
    }
}

/// What helpers look like unless one was given its own shape.
enum AvatarStyle: String, CaseIterable, Sendable {
    /// A geometric shape picked from the helper's id.
    case shapes
    /// The first letter of the helper's handle.
    case letters

    var label: String { self == .shapes ? String(localized: "Shapes") : String(localized: "Letters") }
}

/// How much helper news reaches the main chat.
enum NewsLevel: String, CaseIterable, Sendable {
    /// Questions, results, starts and lost connections.
    case everything
    /// Only questions and results; the rest stays in each thread.
    case important

    var label: String { self == .everything ? String(localized: "Everything") : String(localized: "Questions and results") }
}

enum MotionLevel: String, CaseIterable, Sendable {
    case lively
    case calm

    var label: String { self == .lively ? String(localized: "Lively") : String(localized: "Calm") }
}

enum Appearance: String, CaseIterable, Sendable {
    case system
    case light
    case dark

    var label: String {
        switch self {
        case .system: String(localized: "System")
        case .light: String(localized: "Light")
        case .dark: String(localized: "Dark")
        }
    }

    var scheme: ColorScheme? {
        switch self {
        case .system: nil
        case .light: .light
        case .dark: .dark
        }
    }
}

/// A message saved for the + menu: a name and what it puts in the field.
struct QuickAction: Codable, Hashable, Identifiable, Sendable {
    var id = UUID()
    var title: String
    var text: String

    static var defaults: [QuickAction] {
        [
            QuickAction(title: String(localized: "Sum up progress"), text: String(localized: "Sum up where you are in three lines.")),
            QuickAction(title: String(localized: "What's next?"), text: String(localized: "What do you plan to do next?")),
            QuickAction(title: String(localized: "Run the tests"), text: String(localized: "Run the tests and tell me what fails.")),
            QuickAction(title: String(localized: "Open a PR"), text: String(localized: "Commit what you have and open a pull request.")),
        ]
    }
}

/// What the person changed about one helper.
struct HelperStyle: Codable, Hashable, Sendable {
    /// Its handle in the chat instead of the one made from its title.
    var nickname: String?
    var hue: Double?
    var shape: BlobShape?
    /// Its news stays in its thread, out of the main chat.
    var muted = false

    var isEmpty: Bool { nickname == nil && hue == nil && shape == nil && !muted }
}

@MainActor
@Observable
final class Preferences {
    @ObservationIgnored private let defaults: UserDefaults

    var avatars: AvatarStyle { didSet { defaults.set(avatars.rawValue, forKey: Key.avatars) } }
    var finish: BlobFinish { didSet { defaults.set(finish.rawValue, forKey: Key.finish) } }
    /// The row of room faces under the header: always, or only when opened.
    var roomsAlwaysShown: Bool { didSet { defaults.set(roomsAlwaysShown, forKey: Key.roomsAlwaysShown) } }
    /// What the + menu offers to put in the field.
    var quickActions: [QuickAction] { didSet { if let data = try? JSONEncoder().encode(quickActions) { defaults.set(data, forKey: Key.quickActions) } } }
    var news: NewsLevel { didSet { defaults.set(news.rawValue, forKey: Key.news) } }
    var suggestions: Bool { didSet { defaults.set(suggestions, forKey: Key.suggestions) } }
    var haptics: Bool { didSet { defaults.set(haptics, forKey: Key.haptics) } }
    var motion: MotionLevel { didSet { defaults.set(motion.rawValue, forKey: Key.motion) } }
    var appearance: Appearance { didSet { defaults.set(appearance.rawValue, forKey: Key.appearance) } }
    /// Where new tasks start without asking; nil asks each time.
    var defaultComputer: String? { didSet { defaults.set(defaultComputer, forKey: Key.defaultComputer) } }
    var notifyNeedsYou: Bool { didSet { defaults.set(notifyNeedsYou, forKey: Key.notifyNeedsYou) } }
    var notifyFinished: Bool { didSet { defaults.set(notifyFinished, forKey: Key.notifyFinished) } }
    /// Seconds between looks at the dashboard.
    var pollSeconds: Double { didSet { defaults.set(pollSeconds, forKey: Key.pollSeconds) } }
    /// Computers whose helpers the chat leaves out.
    var hiddenComputers: Set<String> { didSet { defaults.set(Array(hiddenComputers).sorted(), forKey: Key.hiddenComputers) } }
    private(set) var styles: [String: HelperStyle] { didSet { saveStyles() } }

    static let pollChoices: [Double] = [2, 4, 10, 30]

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        avatars = defaults.string(forKey: Key.avatars).flatMap(AvatarStyle.init) ?? .shapes
        finish = defaults.string(forKey: Key.finish).flatMap(BlobFinish.init) ?? .clay
        news = defaults.string(forKey: Key.news).flatMap(NewsLevel.init) ?? .everything
        roomsAlwaysShown = defaults.bool(forKey: Key.roomsAlwaysShown)
        quickActions = defaults.data(forKey: Key.quickActions).flatMap { try? JSONDecoder().decode([QuickAction].self, from: $0) } ?? QuickAction.defaults
        suggestions = defaults.object(forKey: Key.suggestions) as? Bool ?? true
        haptics = defaults.object(forKey: Key.haptics) as? Bool ?? true
        motion = defaults.string(forKey: Key.motion).flatMap(MotionLevel.init) ?? .lively
        appearance = defaults.string(forKey: Key.appearance).flatMap(Appearance.init) ?? .system
        defaultComputer = defaults.string(forKey: Key.defaultComputer)
        notifyNeedsYou = defaults.bool(forKey: Key.notifyNeedsYou)
        notifyFinished = defaults.bool(forKey: Key.notifyFinished)
        let poll = defaults.double(forKey: Key.pollSeconds)
        pollSeconds = Self.pollChoices.contains(poll) ? poll : 4
        hiddenComputers = Set(defaults.stringArray(forKey: Key.hiddenComputers) ?? [])
        styles = (defaults.data(forKey: Key.styles)).flatMap { try? JSONDecoder().decode([String: HelperStyle].self, from: $0) } ?? [:]
    }

    /// Settings kept only in memory: tests and snapshots.
    static func ephemeral() -> Preferences {
        let name = "dev.tend.chat.ephemeral.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: name) ?? .standard
        defaults.removePersistentDomain(forName: name)
        return Preferences(defaults: defaults)
    }

    func style(_ helperID: String) -> HelperStyle { styles[helperID] ?? HelperStyle() }

    func setStyle(_ helperID: String, _ change: (inout HelperStyle) -> Void) {
        var style = self.style(helperID)
        change(&style)
        styles[helperID] = style.isEmpty ? nil : style
    }

    /// A handle a person typed, made safe to @mention: lowercase letters,
    /// digits and dashes, at most 24.
    static func cleanHandle(_ raw: String) -> String? {
        let mapped = raw.lowercased().map { character -> Character in
            (character.isLetter || character.isNumber) ? character : "-"
        }
        let collapsed = String(mapped).split(separator: "-", omittingEmptySubsequences: true).joined(separator: "-")
        let clipped = String(collapsed.prefix(24))
        return clipped.isEmpty || ["everyone", "all"].contains(clipped) ? nil : clipped
    }

    func resetAll() {
        avatars = .shapes
        finish = .clay
        news = .everything
        roomsAlwaysShown = false
        quickActions = QuickAction.defaults
        suggestions = true
        haptics = true
        motion = .lively
        appearance = .system
        defaultComputer = nil
        notifyNeedsYou = false
        notifyFinished = false
        pollSeconds = 4
        hiddenComputers = []
        styles = [:]
    }

    private func saveStyles() {
        if let data = try? JSONEncoder().encode(styles) { defaults.set(data, forKey: Key.styles) }
    }

    private enum Key {
        static let avatars = "avatars"
        static let finish = "finish"
        static let news = "news"
        static let roomsAlwaysShown = "roomsAlwaysShown"
        static let quickActions = "quickActions"
        static let suggestions = "suggestions"
        static let haptics = "haptics"
        static let motion = "motion"
        static let appearance = "appearance"
        static let defaultComputer = "defaultComputer"
        static let notifyNeedsYou = "notifyNeedsYou"
        static let notifyFinished = "notifyFinished"
        static let pollSeconds = "pollSeconds"
        static let hiddenComputers = "hiddenComputers"
        static let styles = "helperStyles"
    }
}

private struct HapticsKey: EnvironmentKey {
    static let defaultValue = true
}

extension EnvironmentValues {
    /// Settings → Haptics.
    var hapticsOn: Bool {
        get { self[HapticsKey.self] }
        set { self[HapticsKey.self] = newValue }
    }
}

extension View {
    /// A haptic that respects Settings → Haptics.
    func tendFeedback<T: Equatable>(_ feedback: SensoryFeedback, trigger: T) -> some View {
        modifier(TendFeedback(feedback: feedback, trigger: trigger))
    }
}

private struct TendFeedback<T: Equatable>: ViewModifier {
    let feedback: SensoryFeedback
    let trigger: T
    @Environment(\.hapticsOn) private var on

    func body(content: Content) -> some View {
        content.sensoryFeedback(feedback, trigger: trigger) { _, _ in on }
    }
}
