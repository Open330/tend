// "What you'll see next" in the Start box (C5-D): the provider dialogs a
// first start in a folder may show, each with its safe answer, from
// `tend new --dry-run --json` (`first_run`) or the dashboard's task preview.
// tend names each dialog with the same exact matchers that put it on Your
// turn, and never answers one itself. Shared by Tend for Mac and the iOS app.
import Foundation

enum TendFirstRun {
    /// `id` names the dialog; the words come from tend for an id this app
    /// does not know yet.
    struct Step: Decodable, Equatable, Sendable, Identifiable {
        let id: String
        let dialog: String
        let answer: String
    }

    /// One step in this app's words: the dialog and the safe answer.
    static func line(_ step: Step) -> String {
        switch step.id {
        case "claude_theme":
            String(localized: "Choose the text style (theme): any theme works; press Enter.")
        case "claude_security":
            String(localized: "Security notes: read them and press Enter to continue.")
        case "claude_trust":
            String(localized: "Do you trust the files in this folder? Yes, I trust this folder: it is the project you picked.")
        case "codex_trust":
            String(localized: "Do you trust this folder? Yes, continue (or Trust and continue): it is the project you picked.")
        case "codex_hooks":
            String(localized: "Hooks need review: choose Review hooks. When each one runs `tend hook`, Trust all and continue: Tend needs them to see the agent's questions and result.")
        default:
            "\(step.dialog): \(step.answer)"
        }
    }
}
