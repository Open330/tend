import Foundation

/// Why a waiting item has not gone yet. A string so an unknown reason
/// from a newer tendd still decodes.
struct ScheduledStartWait: RawRepresentable, Hashable, Sendable {
    let rawValue: String
    static let agentBusy = ScheduledStartWait(rawValue: "agent_busy")
    static let agentNeedsYou = ScheduledStartWait(rawValue: "agent_needs_you")
    static let agentRateLimited = ScheduledStartWait(rawValue: "agent_rate_limited")
    static let agentError = ScheduledStartWait(rawValue: "agent_error")
    static let agentMissing = ScheduledStartWait(rawValue: "agent_missing")
    static let agentAmbiguous = ScheduledStartWait(rawValue: "agent_ambiguous")
    static let workAmbiguous = ScheduledStartWait(rawValue: "work_ambiguous")
    static let draining = ScheduledStartWait(rawValue: "draining")
    static let reserved = ScheduledStartWait(rawValue: "reserved")
    static let behind = ScheduledStartWait(rawValue: "behind")
    static let noSlot = ScheduledStartWait(rawValue: "no_slot")
    static let launching = ScheduledStartWait(rawValue: "launching")
    static let retryLater = ScheduledStartWait(rawValue: "retry_later")
    static let storeUnsaved = ScheduledStartWait(rawValue: "store_unsaved")
}

extension ScheduledStartWait {
    /// Why it has not gone yet, for people.
    var text: String {
        switch self {
        case .agentBusy: String(localized: "Waiting for the agent to finish its turn")
        case .agentNeedsYou: String(localized: "Waiting: the agent needs you first")
        case .agentRateLimited: String(localized: "Waiting: the agent is at its usage limit")
        case .agentError: String(localized: "Waiting: the agent shows an error")
        case .agentMissing: String(localized: "Waiting: the agent is not running")
        case .agentAmbiguous: String(localized: "Waiting: the agent shows in more than one pane")
        case .workAmbiguous: String(localized: "Waiting: the task has several agents; name one")
        case .draining: String(localized: "Waiting: the agent's input is paused")
        case .reserved: String(localized: "Waiting: an earlier queued prompt to this agent has not been picked up")
        case .behind: String(localized: "Waiting behind an earlier item for the same agent")
        case .noSlot: String(localized: "Waiting for a free slot: too many agents are busy")
        case .launching: String(localized: "Waiting: another scheduled task is starting")
        case .retryLater: String(localized: "Will try again shortly")
        case .storeUnsaved: String(localized: "Paused: tendd could not save the queue")
        default: String(localized: "Waiting")
        }
    }
}
