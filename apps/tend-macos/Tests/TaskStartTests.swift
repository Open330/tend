import Foundation
import Testing
@testable import Tend

private func preview(_ json: String) throws -> TendTaskStart.Preview {
    try JSONDecoder().decode(TendTaskStart.Preview.self, from: Data(json.utf8))
}

private let busyGit = #"""
{"selected":"/src/app","source":"/src/app","branch":"main","head_commit":"abc123","dirty":true,
 "busy_with":[{"workspace_id":"app","work_id":"TASK-FIX-1A2B3C4D","title":"Fix login"}],
 "recommend_worktree":true,
 "worktree":{"path":"/src/app-worktrees/task-x","branch":"task/task-x","base":"main"},
 "worktree_blocked":null,"blocked":null,"agent":"claude","workspace_id":"app","work_id":"TASK-FIX-1A2B3C4D"}
"""#

private let plainFolder = #"""
{"selected":"/tmp/notes","source":null,"branch":null,"head_commit":null,"dirty":false,
 "busy_with":[],"recommend_worktree":false,"worktree":null,"worktree_blocked":"not_git",
 "blocked":null,"agent":null,"workspace_id":"notes"}
"""#

@Test func taskStartArgumentsKeepThePromptLiteralAndOnlySendWhatWasChosen() {
    var request = TendTaskStart.Request(prompt: "--help me", folder: "/src/app", agent: .codex)
    #expect(request.arguments(dryRun: false) == ["new", "--json", "--cwd", "/src/app", "--agent", "codex", "--", "--help me"])
    request.checkout = .worktree
    request.sharedCheckout = true
    request.bypassPermissions = true
    request.expectHead = "abc123"
    // A shared-checkout yes means nothing for a worktree, so it is not sent.
    #expect(request.arguments(dryRun: false) == [
        "new", "--json", "--cwd", "/src/app", "--agent", "codex", "--worktree", "--yes",
        "--expect-head", "abc123", "--", "--help me",
    ])
    // The preview mints from the real draft (routes match the id the
    // start will use) and has no drift check.
    let dry = request.arguments(dryRun: true)
    #expect(dry.contains("--dry-run") && !dry.contains("--expect-head") && dry.last == "--help me")
    #expect(TendTaskStart.Request(prompt: " ", folder: "/x").arguments(dryRun: true).last == "task")
    // The previewed (or saved) id is the one the start uses.
    request.workID = "TASK-HELP-ME-1A2B3C4D"
    let start = request.arguments(dryRun: false)
    #expect(start.firstIndex(of: "--work-id").map { start[$0 + 1] } == "TASK-HELP-ME-1A2B3C4D")
}

@Test func aLaunchThatFailedAfterSavingIsResumedAndRefusalsLookAgain() {
    let saved = TendTaskStart.Failure.decode(Data(#"{"error":{"identity":{"workspace_id":"app","work_id":"TASK-X-1"},"message":"launch of saved task app/TASK-X-1 failed"}}"#.utf8))
    #expect(saved?.savedWorkID == "TASK-X-1" && saved?.wantsFreshPreview == false)
    let busy = TendTaskStart.Failure.decode(Data(#"{"error":{"message":"another task (Fix) is working in this checkout; use a separate worktree"}}"#.utf8))
    #expect(busy?.savedWorkID == nil && busy?.wantsFreshPreview == true)
    #expect(busy?.errorDescription == busy?.message)
}

@Test func taskPreviewAndResultDecodeTheContract() throws {
    let busy = try preview(busyGit)
    #expect(busy.isBusy && busy.recommendWorktree && busy.worktree?.base == "main")
    #expect(busy.workID == "TASK-FIX-1A2B3C4D")
    let plain = try preview(plainFolder)
    #expect(!plain.isGit && plain.worktreeBlocked == "not_git")

    let started = try JSONDecoder().decode(TendTaskStart.Result.self, from: Data(#"""
    {"identity":{"workspace_id":"app","work_id":"TASK-FIX-1A2B3C4D"},
     "checkout":{"mode":"worktree","selected":"/src/app","source":"/src/app","path":"/src/app-worktrees/task-fix","branch":"task/task-fix","base":"main","base_commit":"abc","start_snapshot":"abc"},
     "execution":{"host":"tmux","pane":"%7","agent":"claude","placement":"pane","name":null,"workspace":"app","work":"TASK-FIX-1A2B3C4D","created_workspace":false,"created_work":true,"session":"app","window":"@3","cwd":"/src/app-worktrees/task-fix","prompt_supplied":true,"launch_id":"l","launch_receipt":null},
     "pane":"%7","needs_you":false,"reused":false}
    """#.utf8))
    #expect(started.agentResult?.pane == "%7")
    // A start that stopped for the person still opens its pane.
    let waiting = try JSONDecoder().decode(TendTaskStart.Result.self, from: Data(#"""
    {"identity":{"workspace_id":"app","work_id":"TASK-X"},
     "checkout":{"mode":"checkout","selected":"/src/app","path":"/src/app"},
     "pane":"%9","needs_you":true,"reused":false}
    """#.utf8))
    #expect(waiting.needsYou && waiting.agentResult?.pane == "%9" && waiting.agentResult?.cwd == "/src/app")

    let failure = TendTaskStart.Failure.decode(Data(#"{"error":{"identity":{"workspace_id":"app","work_id":"TASK-X"},"message":"launch failed"}}"#.utf8))
    #expect(failure?.message == "launch failed" && failure?.identity?.workID == "TASK-X")
}

@Test func theCheckoutChoiceIsRememberedPerProjectAndNeverAnImpossibleWorktree() throws {
    let defaults = try #require(UserDefaults(suiteName: "TaskStartTests-\(UUID().uuidString)"))
    #expect(TendTaskStart.rememberedCheckout(root: "/src/app", in: defaults) == .here)
    TendTaskStart.remember(.worktree, root: "/src/app", in: defaults)
    #expect(TendTaskStart.rememberedCheckout(root: "/src/app", in: defaults) == .worktree)
    #expect(TendTaskStart.rememberedCheckout(root: "/src/other", in: defaults) == .here)
    // A folder outside Git has no root to remember for.
    TendTaskStart.remember(.worktree, root: nil, in: defaults)
    #expect(TendTaskStart.rememberedCheckout(root: nil, in: defaults) == .here)

    #expect(TendTaskStart.effectiveCheckout(remembered: .worktree, preview: try preview(plainFolder)) == .here)
    #expect(TendTaskStart.effectiveCheckout(remembered: .worktree, preview: try preview(busyGit)) == .worktree)
}

@Test func aBusyCheckoutAsksEveryTimeAndSaysWhereTheWorktreeStarts() throws {
    let busy = try preview(busyGit)
    #expect(TendTaskStart.needsSharedConfirmation(choice: .here, preview: busy))
    #expect(!TendTaskStart.needsSharedConfirmation(choice: .worktree, preview: busy))
    #expect(!TendTaskStart.needsSharedConfirmation(choice: .here, preview: try preview(plainFolder)))
    let here = TendTaskStart.note(choice: .here, preview: busy)
    #expect(here.contains("Fix login") && here.contains("main"))
    // Isolation leaves uncommitted edits behind: the box says so.
    #expect(TendTaskStart.note(choice: .worktree, preview: busy).contains("Uncommitted"))
    #expect(TendTaskStart.worktreeUnavailable(try preview(plainFolder)) != nil)
}

/// "What you'll see next": known dialogs in the app's words, a new one in
/// tend's, and an older tend's preview without the list.
@Test func theStartBoxGuideReadsTheProvidersFirstRunDialogs() throws {
    let json = #"""
    {"selected":"/src/app","source":"/src/app","branch":"main","head_commit":"abc123","dirty":false,
     "busy_with":[],"recommend_worktree":false,"worktree":null,"worktree_blocked":null,"blocked":null,
     "agent":"codex","workspace_id":"app","work_id":"TASK-1",
     "first_run":[{"id":"codex_trust","dialog":"Do you trust this folder?","answer":"Yes","blocker":"b"},
                  {"id":"later","dialog":"A new dialog","answer":"Pick the safe one.","blocker":"b"}]}
    """#
    let steps = try #require(try preview(json).firstRun)
    #expect(steps.map(\.id) == ["codex_trust", "later"])
    #expect(TendFirstRun.line(steps[0]).contains("Trust and continue"))
    #expect(TendFirstRun.line(steps[1]) == "A new dialog: Pick the safe one.")
    #expect(try preview(plainFolder).firstRun == nil)
}

/// Create PR's "Commit them as <title>" offer, and an older tend's preview
/// without it.
@Test func createPRReadsTheCommitOffer() throws {
    let offered = #"""
    {"enabled":false,"reason":"Commit them first","branch":"task/x","commits":0,"uncommitted":true,"token":"00ff",
     "commit":{"message":"Fix the login","files":[{"path":"a.txt","change":"modified"},{"path":"b.txt","change":"added"}],
               "left_out":[{"path":"mine.txt","reason":"It already had changes when the task started."}],"token":"c0ff"}}
    """#
    let preview = try TendTaskFinish.decode(TendTaskFinish.PRPreview.self, from: Data(offered.utf8))
    let offer = try #require(preview.commit)
    #expect(offer.canCommit && offer.message == "Fix the login")
    #expect(offer.files.map(TendTaskFinish.commitLine) == ["Changed a.txt", "Added b.txt"])
    #expect(TendTaskFinish.leftOutLine(offer.leftOut[0]).contains("mine.txt"))
    let older = #"{"enabled":true,"commits":1,"uncommitted":false,"token":"00ff"}"#
    #expect(try TendTaskFinish.decode(TendTaskFinish.PRPreview.self, from: Data(older.utf8)).commit == nil)
    let nothing = #"{"enabled":false,"commits":0,"uncommitted":true,"token":"00ff","commit":{"message":"t","files":[],"left_out":[],"token":""}}"#
    #expect(try TendTaskFinish.decode(TendTaskFinish.PRPreview.self, from: Data(nothing.utf8)).commit?.canCommit == false)
}
