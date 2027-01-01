import AppKit
import ApplicationServices
import XCTest

/// The measured Mac first run (C6-D), as a person does it in Tend.app:
///
///   Start task → type the task, pick the folder → "Answer it in the agent's
///   tab" → What you'll see next → separate worktree → Start → the agent's
///   tab opens attached and focused (C9-B handoff), showing the provider's
///   first-run dialogs (a stand-in Claude draws the captured real ones) →
///   type each answer → back on Home in the task's panel by itself → the
///   permission to write, answered on Home: Type Here → Enter → Stop
///   Typing → the result → Accept → Create PR… → Commit Them → Create PR
///   (stand-in gh) → Clean up. Then, off the clock, the board and its
///   Questions filter.
///
/// Every phase is timed from launch, and every click and key the person
/// makes is counted. scripts/mac-first-run/run.sh prepares the runner (clean
/// profile, stand-ins, scratch project) and reads the phases from this
/// test's output. It never runs on a person's Mac: it drives the real mouse
/// and keyboard.
@MainActor
final class FirstRunTimingTests: XCTestCase {
    private var app: XCUIApplication!
    private var start = Date()
    private var phases: [(String, Double)] = []
    private var clicks = 0
    private var keys = 0
    private var notes: [String] = []
    private var env: [String: String] { ProcessInfo.processInfo.environment }
    private var events = ""

    func testMeasuredFirstRun() throws {
        guard let appPath = env["MAC_FIRST_RUN_APP"], let project = env["MAC_FIRST_RUN_PROJECT"],
              let events = env["MAC_FIRST_RUN_EVENTS"]
        else {
            throw XCTSkip("run through scripts/mac-first-run/run.sh (CI only)")
        }
        self.events = events
        let draft = "Write a greeting in greeting.txt"
        continueAfterFailure = false
        app = XCUIApplication(url: URL(fileURLWithPath: appPath))
        app.launchArguments = [
            "-AppleLanguages", "(en)",
            "-NSQuitAlwaysKeepsWindows", "NO",
            "-tend.notifications.attention", "NO",
            "-tend.notifications.finished", "NO",
            "-tend.notifications.usage", "NO",
            "-tend.notifications.sound", "NO",
        ]
        start = Date()
        app.launch()
        phase("launched")
        defer { report() }

        // Home → Start task.
        let open = app.buttons["tend.startTask.open"]
        require(open.waitForExistence(timeout: 90), "Home never showed Start task")
        require(waitEnabled(open, 60), "Start task never became available")
        phase("home")
        narrowWindow()
        click(open)
        let draftField = app.textViews["tend.startTask.draft"].exists
            ? app.textViews["tend.startTask.draft"] : element("tend.startTask.draft")
        require(draftField.waitForExistence(timeout: 10), "the task composer did not open")
        click(draftField)
        type(draft)
        let folder = element("tend.startTask.folder")
        click(folder)
        app.typeKey("a", modifierFlags: .command); keys += 1
        type(project)
        app.typeKey(.tab, modifierFlags: []); keys += 1
        phase("typed")

        // Sign-in was done before (timed on its own: the real sign-in leg).
        // The folder trust: answered in the agent's tab, where the guide
        // says the dialog will come.
        let inTab = app.buttons["Answer it in the agent's tab"]
        if inTab.waitForExistence(timeout: 30) {
            phase("trust_blocker")
            click(inTab)
        } else {
            note("no trust blocker before Start (the folder already counted as trusted)")
        }
        let worktree = app.buttons["Use a separate worktree"]
        require(worktree.waitForExistence(timeout: 30), "no worktree choice")
        click(worktree)

        // What you'll see next: the three dialogs, with the safe answers.
        let guide = text("What you'll see next")
        require(guide.waitForExistence(timeout: 30), "the Start box shows no \"What you'll see next\"")
        click(guide)
        if !seesText("Choose the text style", 3) {
            // The words did not open it: the small triangle at their left.
            note("clicking \"What you'll see next\" did not open it; used its triangle")
            guide.coordinate(withNormalizedOffset: CGVector(dx: 0.02, dy: 0.5)).click()
            clicks += 1
        }
        for dialog in ["Choose the text style", "Security notes", "Do you trust the files in this folder?"] {
            require(seesText(dialog, 5), "the guide does not name \(dialog)")
        }
        phase("guide")
        shot("guide")

        let startButton = app.buttons["tend.startTask.start"]
        require(waitEnabled(startButton, 60), "Start never became available")
        click(startButton)
        phase("start")

        // C9-B (a): Start opens the agent's tab as a handoff, attached and
        // focused: the person types the answers at once (no Type Here)
        // and, once the dialogs are answered, Tend takes them back to the
        // task's panel on Home (no click on Home).
        require(waitEvent(events, "show claude-theme", 90), "the agent never drew its first-run dialog")
        phase("first_dialog_drawn")
        // The attached terminal draws the dialog; its text is not in the
        // accessibility tree (the read-only preview's was), so the
        // screenshot shows it.
        requireHandoff("Start")
        shot("first-dialog")
        answer([
            ("claude-theme", [XCUIKeyboardKey.return]),
            ("claude-security", [.return]),
            ("claude-trust", [.downArrow, .return]),
        ])
        require(waitEvent(events, "prompt", 60), "the task's prompt never reached the agent")
        phase("prompt_reached")
        // Accept on Home opens the task's panel; so does the handoff's return.
        // An agent that asked before the return is already in the waiting
        // list, and Home shows its question instead.
        let panel = app.buttons.matching(NSPredicate(format: "identifier == %@ AND label == %@", "xmark", "Close")).firstMatch
        let typeHere = app.buttons["tend.home.typeHere"].firstMatch
        require(waitGone(element("tend.dialogHandoff.bar"), 30), "answering the startup dialogs did not end the handoff")
        let back = Date().addingTimeInterval(10)
        while Date() < back, !panel.exists, !typeHere.exists { usleep(100_000) }
        require(panel.exists || typeHere.exists, "answering the startup dialogs did not return to the task on Home")
        if !panel.exists { note("the agent asked before Tend was back: Home showed the question at once") }
        phase("returned_after_startup")
        shot("returned")

        // A later dialog (the permission to write greeting.txt) comes to the
        // person on Home: it joins the waiting list and shows its question
        // with the agent's terminal, where Type Here answers it in place.
        requireQuestionFirst(typeHere, events)
        phase("permission_on_home")
        shot("permission-on-home")
        // Off for a moment after the return: the tab's terminal is let go.
        require(waitEnabled(typeHere, 15), "Type Here stayed off on Home")
        click(typeHere)
        // "Stop Typing" shows with "Typing goes to this agent", once the
        // terminal is attached.
        let stopTyping = app.buttons["Stop Typing"].firstMatch
        require(stopTyping.waitForExistence(timeout: 30), "Type Here did not attach the agent's terminal on Home")
        require(!element("tend.dialogHandoff.bar").exists, "Type Here left Home for the agent's tab")
        // The terminal takes the keyboard a moment after it is attached.
        usleep(800_000)
        phase("typing_on_home")
        answer([("claude-permission", [XCUIKeyboardKey.return])])
        require(waitEvent(events, "result", 60), "the agent never filed its result")
        phase("agent_done")
        // Home keeps the terminal the person types in until they stop.
        require(seesText("Answered. This agent is no longer waiting for you.", 30), "Home never said the permission was answered")
        click(stopTyping)
        require(waitGone(stopTyping, 10), "Stop Typing did not end the typing")
        phase("stopped_typing")

        // The result is next in the waiting list: nothing to look for.
        let accept = app.buttons["Accept result"].firstMatch
        require(accept.waitForExistence(timeout: 60), "the result never showed on Home")
        phase("result_on_home")
        shot("result")
        // Off while the card reads the changes, and it moves once they show.
        require(waitSettled(accept, 30), "Accept result stayed off, or kept moving, on Home")
        phase("accept_enabled")
        click(accept)
        let createPR = app.buttons["Create PR…"].firstMatch
        // Accept on Home opens the task's panel, where Create PR… is.
        require(panel.waitForExistence(timeout: 10), "Accept did not open the task's panel")
        require(createPR.waitForExistence(timeout: 60), "no Create PR… after Accept")
        phase("accepted")
        // The finish row names the patch Accept bound (C9-B lead nit).
        let bound = element("tend.taskFinish.boundPatch")
        if bound.waitForExistence(timeout: 10) {
            note("finish row: \(bound.value as? String ?? bound.label)")
        } else {
            note("the finish row names no bound patch")
        }
        // Create PR: the agent left greeting.txt uncommitted.
        click(createPR)
        let commit = app.buttons["Commit Them"].firstMatch
        // The stand-in leaves its change uncommitted, as real agents do:
        // Commit Them is a step of this flow, not optional.
        require(commit.waitForExistence(timeout: 30), "Create PR… offered no Commit Them")
        phase("commit_offered")
        shot("commit-offer")
        click(commit)
        phase("committed")
        var confirm = app.buttons.matching(NSPredicate(format: "label == %@", "Create PR")).firstMatch
        if !confirm.waitForExistence(timeout: 30) {
            // The commit closed the preview: open it again.
            note("Create PR had to be opened again after Commit Them")
            click(createPR)
            confirm = app.buttons.matching(NSPredicate(format: "label == %@", "Create PR")).firstMatch
        }
        require(confirm.waitForExistence(timeout: 30), "no Create PR to confirm")
        require(waitEnabled(confirm, 30), "Create PR stayed disabled")
        click(confirm)
        let opened = app.buttons["Open Pull Request"].firstMatch
        let link = element("https://github.com/tend-gate/greeting/pull/1")
        // Only a made pull request counts: a refusal mentions "pull request" too.
        require(waitAny([opened, link, shown("Opened a pull request"), shown("A pull request from this branch is already open")], 60), "Create PR showed no pull request")
        phase("pr_created")
        shot("pr")

        // Clean up.
        let cleanup = app.buttons["Clean up…"].firstMatch
        require(cleanup.waitForExistence(timeout: 30), "no Clean up…")
        click(cleanup)
        let cleanConfirm = app.buttons.matching(NSPredicate(format: "label == %@", "Clean up")).firstMatch
        // Right after Create PR the preview waits for the task's own agent to
        // settle (v0.10.71), so it must not refuse with a live agent: a person
        // would have to cancel and ask again. Record what tendd saw and fail.
        if !cleanConfirm.waitForExistence(timeout: 15), seesText("A live agent still holds this worktree", 1) {
            note("Clean up… said a live agent still holds the worktree; tend agents: \(tendAgents())")
            require(false, "Clean up… refused right after Create PR")
        }
        require(cleanConfirm.waitForExistence(timeout: 30), "no Clean up to confirm")
        require(waitEnabled(cleanConfirm, 30), "Clean up stayed disabled")
        click(cleanConfirm)
        require(waitGone(cleanConfirm, 60), "Clean up did not finish")
        phase("cleaned_up")
        shot("cleaned-up")

        checkBoard(closing: panel)
    }

    /// The board, one step from Home (not the person's work here: a check,
    /// off the click count). C8-C: in the narrow window the task panel
    /// floats over it, the case where the panel's controls were not
    /// hittable. The board under it is out of the accessibility tree; Close
    /// is not, and closing brings the board back. Your turn's Questions
    /// filter stands for the board: a lane control the panel never covers,
    /// so it only leaves the tree with the board.
    private func checkBoard(closing panel: XCUIElement) {
        let counted = clicks
        defer { clicks = counted }
        click(panel)
        // Its words name what only the board shows, when there is any.
        let showBoard = app.buttons.matching(NSPredicate(
            format: "label == %@ OR label ENDSWITH %@", "Show everything on the board", "set aside, notes and planned"
        )).firstMatch
        require(showBoard.waitForExistence(timeout: 10), "Home offers no way to the board")
        click(showBoard)
        let questions = app.radioButtons["Questions"].firstMatch
        require(waitHittable(questions, 10), "the board's Questions filter is not reachable")
        phase("board")
        shot("board")
        // Once Clean up has closed the task's window its card goes by the
        // task's words, and a panel opened before that closes with the
        // change: open the card that stays.
        let card = app.buttons.matching(NSPredicate(
            format: "label BEGINSWITH %@ AND label CONTAINS %@", "Write a greeting", "greeting.txt says hello"
        )).firstMatch
        require(card.waitForExistence(timeout: 30), "the finished task is not on the board")
        click(card)
        require(panel.waitForExistence(timeout: 10), "the board's card did not open the task's panel")
        require(waitGone(questions, 5), "the task panel does not float over the board (or the board under it is still in the accessibility tree)")
        shot("panel-over-board")
        click(panel)
        require(waitHittable(questions, 10), "the board's Questions filter did not come back to accessibility after closing the panel")
        click(questions)
        require(waitSelected(questions, 5), "the Questions filter did not take the click")
        phase("questions_filter")
        shot("questions")
    }

    /// The question's own screen has to be the first thing Home shows for
    /// it. The task's older panel (Answer in Agent) showing in between took
    /// a click meant for the question: not waited out, it fails the run.
    /// The watch runs before the question comes, so it is not late for it.
    private func requireQuestionFirst(_ typeHere: XCUIElement, _ events: String) {
        let older = app.buttons.matching(NSPredicate(
            format: "identifier IN %@", ["tend.task.answerDialog", "tend.home.answerDialog"]
        )).firstMatch
        if hasEvent(events, "show claude-permission") {
            note("the watch for the older panel began after the dialog was drawn")
        }
        let deadline = Date().addingTimeInterval(90)
        var drawn: Date?, olderAt: Date?, shown: Date?
        while Date() < deadline {
            if drawn == nil, hasEvent(events, "show claude-permission") { drawn = Date() }
            if drawn != nil, olderAt == nil, older.exists {
                olderAt = Date()
                shot("older-panel")
            }
            if typeHere.exists { shown = Date(); break }
            usleep(50_000)
        }
        // The older panel has to be gone, too, once the question shows.
        if olderAt == nil, older.exists { olderAt = Date() }
        require(drawn != nil || hasEvent(events, "show claude-permission"), "the agent never asked permission to write")
        guard let shown else { return require(false, "Home never showed the permission question with Type Here") }
        note(String(format: "the question's screen showed %.1f s after the dialog was drawn", max(0, shown.timeIntervalSince(drawn ?? shown))))
        if let olderAt {
            // Fails the run, which still goes on: the rest is worth knowing.
            let failure = String(format: "the task's older panel (Answer in Agent) showed after the dialog was drawn, until the question or with it, for %.1f s", max(0, shown.timeIntervalSince(olderAt)))
            print("MAC-FIRST-RUN fail \(failure)")
            continueAfterFailure = true
            XCTFail(failure)
            continueAfterFailure = false
        }
    }

    // MARK: - The handoff

    /// The agent's tab is in front, its Live Pane attached (typing, not the
    /// preview) and the handoff bar says Tend will come back.
    private func requireHandoff(_ how: String) {
        require(seesText("Fitted · Interactive", 30), "\(how) did not open the agent's terminal attached (Type Here was needed)")
        require(element("tend.dialogHandoff.bar").waitForExistence(timeout: 5), "\(how) opened the agent's tab without the handoff")
        if app.buttons["Type Here"].exists { note("\(how): Type Here still showed") }
        // The terminal takes the keyboard a moment after it is attached.
        usleep(800_000)
        phase("handoff_\(how == "Start" ? "start" : "action")")
    }

    /// Answers each dialog with its keys, in the focused terminal. A key
    /// that does not reach it fails the run: the handoff promised focus.
    private func answer(_ dialogs: [(String, [XCUIKeyboardKey])]) {
        for (dialog, presses) in dialogs {
            require(waitEvent(events, "show \(dialog)", 30), "\(dialog) was never drawn")
            for press in presses {
                app.typeKey(press, modifierFlags: []); keys += 1
                usleep(400_000)
            }
            if !waitEvent(events, "answered \(dialog)", 10) {
                shot("\(dialog)-unfocused")
                require(false, "\(dialog): the keys did not reach the agent's terminal (it was not focused)")
            }
            phase("answered_\(dialog)")
        }
    }

    // MARK: - The person's hands

    /// Every control the person clicks must be hittable where it is drawn:
    /// no coordinate fallback, so a control that accessibility (XCTest,
    /// Voice Control) cannot reach fails the run (C8-C). A panel that is
    /// still sliding or scrolling in gets a moment to settle.
    private func click(_ element: XCUIElement) {
        require(waitHittable(element, 5), "\(element.label) is not hittable at \(element.frame)")
        element.click()
        clicks += 1
        usleep(300_000)
    }

    /// Home floats the task panel over the board below 1040 pt of board
    /// (the window less its 47 pt sidebar). The hosted runner's screen
    /// gives a 1024 pt window, which floats it; a window wide enough to set
    /// the panel beside the board is narrowed to 1024 pt by its corner, so
    /// the floating panel is what this run measures.
    private func narrowWindow() {
        let window = app.windows.firstMatch
        let width = window.frame.width
        guard width >= 1080 else { return }
        note(String(format: "narrowed the %.0f pt window to 1024 pt so the task panel floats", width))
        let corner = window.coordinate(withNormalizedOffset: CGVector(dx: 1, dy: 1)).withOffset(CGVector(dx: -1, dy: -1))
        corner.press(forDuration: 0.3, thenDragTo: corner.withOffset(CGVector(dx: 1024 - width, dy: 0)))
        require(window.frame.width < 1080, "could not narrow the \(window.frame.width) pt window so the task panel floats")
    }

    /// What tendd says about the agents, one line (for a note).
    private func tendAgents() -> String {
        guard let appPath = env["MAC_FIRST_RUN_APP"] else { return "-" }
        let process = Process()
        process.executableURL = URL(fileURLWithPath: appPath + "/Contents/Helpers/tend")
        process.arguments = ["agents", "--json"]
        let pipe = Pipe()
        process.standardOutput = pipe
        process.standardError = pipe
        guard (try? process.run()) != nil else { return "could not run tend" }
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        let text = String(decoding: data, as: UTF8.self).split(whereSeparator: \.isNewline).joined(separator: " ")
        return String(text.prefix(1500))
    }

    private func type(_ text: String) {
        // Typing the task and the folder is the work itself, not a detour:
        // it is not counted as key presses.
        app.typeText(text)
    }

    // MARK: - Finding things

    private func element(_ identifier: String) -> XCUIElement {
        app.descendants(matching: .any).matching(identifier: identifier).firstMatch
    }

    /// Static text whose words contain `fragment`.
    private func shown(_ fragment: String) -> XCUIElement {
        app.staticTexts.matching(NSPredicate(format: "value CONTAINS %@", fragment)).firstMatch
    }

    private func text(_ fragment: String) -> XCUIElement {
        app.descendants(matching: .any)
            .matching(NSPredicate(format: "label CONTAINS %@ OR title CONTAINS %@", fragment, fragment))
            .firstMatch
    }

    /// Static text keeps its words in `value`, controls in `label`.
    private func seesText(_ fragment: String, _ seconds: Double) -> Bool {
        let value = app.staticTexts.matching(NSPredicate(format: "value CONTAINS %@", fragment)).firstMatch
        return waitAny([value, text(fragment)], seconds)
    }

    /// Enabled, and in the same place for half a second.
    private func waitSettled(_ element: XCUIElement, _ seconds: Double) -> Bool {
        let deadline = Date().addingTimeInterval(seconds)
        var place = CGRect.null
        var since = Date()
        while Date() < deadline {
            let now = element.exists && element.isEnabled ? element.frame : .null
            if now != place { (place, since) = (now, Date()) }
            if !now.isNull, Date().timeIntervalSince(since) >= 0.5 { return true }
            usleep(150_000)
        }
        return false
    }

    private func waitEnabled(_ element: XCUIElement, _ seconds: Double) -> Bool {
        let deadline = Date().addingTimeInterval(seconds)
        while Date() < deadline {
            if element.exists, element.isEnabled { return true }
            usleep(250_000)
        }
        return false
    }

    private func waitHittable(_ element: XCUIElement, _ seconds: Double) -> Bool {
        let deadline = Date().addingTimeInterval(seconds)
        repeat {
            if element.exists, element.isHittable { return true }
            usleep(200_000)
        } while Date() < deadline
        return false
    }

    private func waitSelected(_ element: XCUIElement, _ seconds: Double) -> Bool {
        let deadline = Date().addingTimeInterval(seconds)
        repeat {
            if element.isSelected || (element.value as? Int) == 1 { return true }
            usleep(200_000)
        } while Date() < deadline
        return false
    }

    private func waitGone(_ element: XCUIElement, _ seconds: Double) -> Bool {
        let deadline = Date().addingTimeInterval(seconds)
        while Date() < deadline {
            if !element.exists { return true }
            usleep(250_000)
        }
        return false
    }

    private func waitAny(_ elements: [XCUIElement], _ seconds: Double) -> Bool {
        let deadline = Date().addingTimeInterval(seconds)
        while Date() < deadline {
            if elements.contains(where: \.exists) { return true }
            usleep(250_000)
        }
        return false
    }

    /// The stand-in agent's own record of what it drew and what it got.
    private func waitEvent(_ path: String, _ event: String, _ seconds: Double) -> Bool {
        let deadline = Date().addingTimeInterval(seconds)
        while Date() < deadline {
            if hasEvent(path, event) { return true }
            usleep(250_000)
        }
        return false
    }

    private func hasEvent(_ path: String, _ event: String) -> Bool {
        guard let lines = try? String(contentsOfFile: path, encoding: .utf8) else { return false }
        return lines.split(separator: "\n").contains { $0.hasSuffix(" \(event)") }
    }

    // MARK: - Recording

    private func phase(_ name: String) {
        let at = Date().timeIntervalSince(start)
        phases.append((name, at))
        print(String(format: "MAC-FIRST-RUN phase %@ %.1f clicks=%d keys=%d", name, at, clicks, keys))
    }

    private func note(_ text: String) {
        notes.append(text)
        print("MAC-FIRST-RUN note \(text)")
    }

    private func require(_ condition: Bool, _ failure: String) {
        guard !condition else { return }
        shot("failed")
        print("MAC-FIRST-RUN fail \(failure)")
        if let tree = app?.debugDescription {
            print("MAC-FIRST-RUN tree-begin\n\(tree)\nMAC-FIRST-RUN tree-end")
        }
        XCTFail(failure)
    }

    private func shot(_ name: String) {
        let attachment = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        attachment.name = String(format: "%02d-%@", phases.count, name)
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    private func report() {
        print(String(format: "MAC-FIRST-RUN total clicks=%d keys=%d", clicks, keys))
    }
}
