import Foundation

enum BlockerHandoff {
    case permission
    case agentPrompt
    case choice
    case answer
    case account
    case inspectAgent
    case inspectRun

    init(state: String?, status: String? = nil, note: String = "", providerPrompt: Bool = false, permission: Bool = false) {
        if permission || note == "Provider permission requested" || note.hasPrefix("Claude approval required:")
            || note.hasPrefix("codex permission:") {
            self = .permission
        } else if providerPrompt || note.hasPrefix("Open the agent to answer") {
            self = .agentPrompt
        } else if status == "limited" {
            self = .account
        } else if state == "waiting_choice" {
            self = .choice
        } else if state == "waiting_input" || status == "asked" {
            self = .answer
        } else {
            self = .inspectAgent
        }
    }

    var instruction: String {
        switch self {
        case .permission: String(localized: "Review the permission request in the agent.")
        case .agentPrompt: String(localized: "Respond to the prompt in the agent.")
        case .choice: String(localized: "Choose an option in the agent.")
        case .answer: String(localized: "Answer the agent’s question.")
        case .account: String(localized: "Switch accounts or wait for the limit to reset.")
        case .inspectAgent: String(localized: "Inspect the agent to see what blocked it.")
        case .inspectRun: String(localized: "Inspect the blocked run.")
        }
    }

    static func target(_ parts: String?...) -> String? {
        let address = parts.compactMap { $0 }.filter { !$0.isEmpty }
        return address.count > 1 ? address.joined(separator: " · ") : nil
    }
}
