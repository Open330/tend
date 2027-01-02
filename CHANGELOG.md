# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- `tend peek` (`prefix + q`) shows how many Tend requests wait for each agent (`inbox 2`) in the pane's title, so a pane too short for the links panel shows it too. The `|` reader lists them.
- `tend peek` shows the prompts waiting in Codex as well, read from the list Codex draws above its input. Codex cuts a long message there after three rows.

### Fixed
- In `tend peek`, requests waiting for an agent come first in its links, also those sent while it was still starting. Until now three newer requests the agent had sent could hide them. The panel also says how many open requests it does not show.
- `tend msg hold` names the command that ends an interrupted request that holds no files, and `tend msg retire` and `tend review backlog` say when an unconfirmed wake is what keeps a request open and how it ends.
- `tend msg retire` can end a request whose delivery an earlier tendd began and never confirmed, once the recipient's session is no longer there. Such a request stayed open for good. It is refused while the recipient is alive, while this tendd may still be typing it, and when it holds files; the record says that the instructions may have arrived.

## [0.10.101] - 2027-01-02

### Fixed
- An agent no longer shows as idle while it works because the end of its previous turn was reported after the next prompt had started. That also holds when the prompt itself is reported late. A late report no longer ends a permission wait or an error of the new turn, or puts an older title or recap back. If a prompt is reported late and it is not clear whether the agent's question is for you or for another agent, it is shown to you, so a notification can now and then be about another agent's question.
- Idle worker cleanup (`tend workers prune`) works again for a Codex worker whose session was recorded only after it started, and the helper process that the ChatGPT app's Codex keeps running no longer counts as work in progress. A launch that cannot be matched to its process is still left alone.
- A dashboard that shows other hosts reads their queues less often: a complete list already read also answers a smaller request, and Home screens opened at the same time share one read of the history.
- The health checks in `docs/HEALTH.md` now find a queue that is read over and over without having changed, even when it was already like that before, and short bursts of repeated history reads. They also list interrupted requests that are held at any age.

## [0.10.100] - 2027-01-02

### Added
- `tend peek` (`prefix + q`) shows the prompts you typed while Claude Code was working and that it has not started on: a count in the pane's title (`⧗3`), the next two under the latest prompt, and all of them in the `|` reader and `--plain`. Claude's own background-task notices are left out, and so are Tend requests, which the links already show. Codex is not covered yet.
- On Windows, tendd now knows which process is asking, so actions only you may take (declining a question, resolving a permission, writing the work queue, keeping or closing another host's question) work from your desktop and rmux panes. A command under an agent is refused, as is one whose process chain cannot be followed or that came over SSH outside rmux. Collaboration provenance records the caller's pid. `docs/WINDOWS.md` says what this does not stop.

### Changed
- The web Home (and so the Windows tray app) opens on what waits for you, as the Mac's does: a list on the left, longest wait first, and on the right the one you are answering, with its question, its choices and, in a browser with operator access, the agent's screen to read. After an answer it shows the next one, and it stays put while you type. Working and finished agents fold under the list. The columns are still there as the other two layouts in the header. A terminal dialog or permission request is still answered in its pane, not from the web.
- Web Home: a result waiting for your decision is shown first on its task. Choosing an option on a result, or returning it for changes, now tells the agent that asked, through `POST /api/home/tell`, which types only to that session at its prompt with no choice or permission request on its screen. The card says before you press whether the agent can take it, and afterwards whether it did.
- Home in the Mac app opens on what waits for you: a list on the left, and on the right the question you are answering, its choices as buttons and the agent's own terminal, where you can type. After an answer it shows the next one, and it stays put while you type. Working and finished agents fold under the list. Filter, hosts, review and automatic answers are in the ••• menu. The columns are still there as the Board layout, in that menu and in Settings.
- Tend for Mac: a finished task whose result waits for your decision shows that decision first, with the agent's own options as the buttons and a line saying that Tend itself merges nothing. The menu bar and Command Center show the same number as Home, and `tend --help` names `tend go`.
- Tend for Mac: choosing an option on a result, or returning it for changes, now tells the agent that asked. The card says before you press whether the agent can take it, and afterwards whether it did. Explore shows a waiting agent's question and choices at the top, as Home does, with one button to type in its terminal.
- Tend for Mac shows less at first. Under a waiting agent's choices Explore no longer calls the terminal read-only, and Collaborate is an icon beside the tabs. Review has its range and view as two small menus, and its AI summary is one button until you press it. A task lists its agents, and what they ask, before its result and the message to all of them. A result that waits for you no longer says that the turn ended without a message. An empty Home says how to begin and has Start task. The place called both Explore and Watch is Explore.
- Tend for Mac: an agent that asks for permission in its own terminal ("Would you like to run the following command?", "Do you want to proceed?") now has its answers as buttons on Home and in Explore, as a question already had. Before, that place was empty and the answer had to be typed. The request itself is in the terminal under the buttons. Tend reads that screen again right before it presses Enter, and does not press it if another request is there by then.
- A follow-up without a `work` id that repeats, word for word, one this device sent to another agent in the same folder is refused while that one is open, for up to an hour, and for ten minutes after it completed. It was refused only in the first minute. After a failure it can be sent again. The same issue key with other text still counts for one minute.
- `tend watch` opens on who waits for you: the agents that wait, longest first as in `tend go`, what each one asks, and the live screen of the selected one. Enter goes there and Tab shows every session, window and pane as before. A `view`, `layout` or `screen` under `[watch]` in config.toml still opens the tree. The `?` help is no longer cut off on a short terminal, and there it lists only the keys of that screen.
- `tend status` says less when little waits: it names an agent by the window name you gave it, as `tend watch` does, drops the project line when at most five agents wait, all in one project and none urgent, and says how to answer. A window name that tmux made up from the program is not used, and a task goes by its words rather than its id, here and in `tend watch`.
- `tend new` says in one line that the task gets its own worktree, and no longer mentions your Claude settings, which it does not change.

### Fixed
- Tend for Mac: an agent that just asked is in Home's waiting list at once. For up to about five seconds Home left it out, and showed the task's older panel with Answer in Agent, or "Nothing here yet" when it was the only task, so a click could land on the wrong thing.
- Tend for Mac: after Claude Code's first-run dialogs (text style, security notes, folder trust) Tend takes you back to the task on Home. It stayed on the agent's tab, because the agent's own session replaced the stand-in row it was listed under while the dialogs were up.
- A Claude that Tend starts on a Mac with only the app installed reports to Tend. Its hooks are `tend` commands and no `tend` was on its PATH, so every one of them failed: Home did not learn that a permission had been answered, and showed the question as an unnamed wait.
- On Windows, Tend notices that its activity file was replaced. It could keep showing the old entries, since Windows may give the new file the old creation time.
- Tend for Windows: Home's newer buttons no longer fail. The window now forwards what a result changed (Review changes), Deny on a permission request, Keep, Seen, Close all, Older, Outside, triage, Dismiss seen and the check of a decision already sent. It does not offer what it still refuses: Create PR, Clean up and Allow once are done in a browser.
- A prompt sent to an idle Claude or Codex (`tend_send_prompt`, or a decision made on Home) is refused when its screen shows a choice or a permission request that its state does not tell of yet. Its Enter would have answered that request.
- An agent whose pane stays open after it exits (`remain-on-exit`, as `tend workers prune` leaves a pane started without a shell) no longer stays listed as idle in `tend workers`, `tend status` and Your turn. Tend now reads tmux's and rmux's `#{pane_dead}`: an hour after the agent's last activity its row stops like any pane whose agent exited, and the pane, with its output and resume hint, is kept. A pane that does not report it is treated as before.
- A task whose agent exited while its pane stayed open (`remain-on-exit`) is no longer listed as running in `tend work list`, `tend watch` and the Mac app. Once a complete scan finds that very pane dead, it shows as failed if the agent exited with an error or was killed. A scan that fails, a pane that is gone and a restarted tmux server prove nothing and leave the recorded status. `tend work up` no longer records such a pane as running again. A task last seen before the computer restarted, and whose pane is gone, shows as failed too.
- An agent of a task that quits without reporting done is no longer recorded as failed, as if it had crashed. It shows as blocked, with a line asking you to check its result, and a task dispatched to a worker stays open until then. A provider error, a non-zero exit status and a signal still show as failed, now with the status or signal, and what was already recorded as failed is left as it is. Tend never takes a normal exit for done.
- Tend sees the subagents of a current Claude Code again. Claude renamed the tool that starts one from `Task` to `Agent`, so `tend watch` and `tend status` showed none. Claude also reports that call done as soon as the subagent is launched; Tend now keeps it listed until the turn ends, and `tend workers prune` leaves a worker whose last turn, within a day, ended with subagents still running.
- `tend workers prune` reports a worker that quit while its checks ran as exited, and stops its row, instead of "uncertain: the process can no longer be observed".
- An agent that only its screen had named is listed as the agent its process is. A Codex resumed without its shared server (`codex --no-daemon resume <id>`) and not prompted since was listed as an unknown agent. `tend_status` also says when an agent's session is not known yet.
- `tend_status` gives an agent on another host the same facts as a local one: its usage limit, how its state is known, its last reply, and what it left running. An idle agent that does not report background work says "unknown" instead of nothing, and `tend_wait` says so when it stops at an idle agent.
- `tend_call_peer` to another host is delivered to the agent that is in that pane when you send it, and refused if another one took the pane before it arrived. It went to whoever was there.
- Windows: `scripts/migrate-from-muxa.py` now moves a Muxa install over (data directories, PowerShell profiles, rmux config, Claude and Codex homes including `aas` profiles, `muxad` and its logon tasks) without duplicating hooks `tend init` already added, and `install-tend.ps1` warns when it finds one.

### Security
- Windows: a read-only agy session could write `HEAD.`, `commondir.` or `name:stream` into its artifact directory, which Windows opens as the git file the check refuses. Those names are refused now.
- Desktop notifications on Linux use zbus 6.12. It fixes RUSTSEC-2026-0740: another program of the same user could cut Tend off from D-Bus or use up its memory with one message. It also has the fix for RUSTSEC-2026-0752, a deadlock in D-Bus services.

## [0.10.99] - 2026-12-30

### Added
- Paired devices and external apps can continue one task across agents. A follow-up may carry a `work` id with a revision and an owner number, and Tend refuses one that is out of date or that would hand the work to another agent before the last one ended. Home lists the work a device sent.
- When you give two agents in one folder the same prompt or the same issue key within ten minutes, the later one is told that another agent is already working on it. Your prompt is not blocked.
- `scripts/check-fleet-versions.py` compares the Tend installed and running on your hosts with the published release. It changes nothing.

### Changed
- `tend new` with Claude Code no longer asks to edit `~/.claude/settings.json` first. The task gets Tend's hooks for its own session only, and its question and result reach Your turn. With a `--settings` of your own in `[agent.claude]` it still offers the setup. `tend init` connects the ones you start yourself.
- A follow-up that names no `work` is refused when this device sent the same text, or one starting with the same issue key, to another agent in the same folder in the last minute and it is still open. A short text such as "continue" counts as the same only by its issue key.
- A follow-up that waits for files another agent holds asks again at most once an hour, where it was every ten minutes, and at once when a follow-up it was waiting behind ends.
- A follow-up that its host says it never received is asked about once a day, where it was every six hours, when it names no `work`, has expired and is more than a day old. Its alert stays.
- The agent-records search cache (`agent-records-v2.sqlite`) stores each event's text once instead of twice. An existing cache is rewritten in place the first time a search opens it, without indexing your transcripts again, and then compacted.
- The Mac app's Welcome Guide has three pages instead of seven: which agent waits for you, with a button that opens it ready to type; notifications; and what this Mac still needs. The rest is in the Mac Usage Guide.

### Fixed
- Idle Codex workers can be retired again. Codex 0.177+ keeps a `codex-code-mode-host` sidecar for each session, and Tend counted it as work the agent had started, so `tend workers prune` kept every idle Codex worker as `active_child_work`. It is now counted as a helper, like MCP servers.
- An agent that has ended no longer comes back as idle when tendd restarts and its tmux or rmux pane is still open.
- An answered question no longer stays on the agent's line in `tend watch`, the Mac app's Explore, the web and iPhone while it works on or is idle. A desktop notification that an agent finished does not repeat it either.
- `tend status`, Home and notifications show what a Claude Code with Tend's hooks asks, instead of "Claude approval required".
- A question from a Claude that Tend started is listed under Questions. It was an approval card whose Allow could not carry an answer.

## [0.10.98] - 2026-12-29

### Changed
- Tend for Windows uses wry 0.58, tao 0.38 and tray-icon 0.29. The lock file no longer has the old `rand` 0.7 and `glib` 0.18 that security notices name; `glib` was never part of a build. They bring fixes for an event loop that could freeze and for a tray icon that kept using the processor after the pointer had left it. Building the Windows app from source needs Rust 1.92.

### Fixed
- Tend for Windows speaks Korean on a Korean Windows: the tray menu and tooltip, the notifications and the message that Home did not open were always English. Home's status bar shows `tendd` again in Korean, where it was blank.
- A Claude Code started without hooks shows in Your turn, with its question, also when the question and its choices take more than 40 lines. It has to fit in the pane.
- `tend_wait` with the id and the host of a request that this assistant sent to another computer waits for its reply. It refused and asked for a `pane_key`, although the id alone worked.

## [0.10.97] - 2026-12-29

### Added

- Home warns about an approval for an external participant that is about to expire. The time left stands at the top of Your turn from 24 hours before the end, and more clearly from 3 hours and 30 minutes.
- `tend external status` says where one send to an external participant stands: its state, its approval and its delivery. The external participants settings show the same for the last 10 requests. Under an open engagement they also show how far its last three requests are and whether the requester read the reply.
- `tend external result` and Home show an external participant's full reply. Home showed only its first line.
- `tend external approve-send` previews one send that waits for approval, and approves it once you confirm. You run it in your own terminal on that computer; an agent is refused.
- A text request that expired before it was sent can be renewed, in the external participants settings or with `tend external renew`. It asks you again before anything is sent.
- `tend fleet status --coverage` says which hosts' decisions were read in full, and `--expect-host` names hosts that must be there. A long list on Home can be read further on demand.

### Fixed

- An assistant's `start_work` no longer makes a second session for the same request. The new session takes a moment to show, so the request sent again with a new key, or by another app, started another one. For 10 minutes after a start in a folder it now answers with `recent_start` and starts nothing. Sessions in the project's worktrees are offered too. `new_session: true` still starts a separate one.
- `scripts/install.sh` tries a cut-off download again, up to three times, instead of stopping at the first dropped connection.
- When the daemon is not running, the error names the command that starts it: `tend daemon start`.

## [0.10.96] - 2026-12-28

### Fixed
- `tend upgrade` finds a new version on a Homebrew install. Homebrew looks for new versions only once a day by itself, so a release from the last hours was missed, and `tend upgrade` still said `Upgraded to` with the version you already had. It now runs `brew update` first, names the version that is really installed, and says so when it was already there.
- `tend doctor` recognises the service of `brew services start tend`. It called it missing and told you to set up a second one with `tend init`.
- On an overloaded machine, `tend fleet send` no longer says that a running pane is `stale or no longer exists`. tmux took more than a second to list its panes, and Tend read the missing answer as a missing pane. For a pane on the same host it now looks once more, for longer, before it types anything, and it types nothing once the sender is about to give up, so a message is not sent twice. If tmux still does not answer, or the pane is on another host, it says that it could not check the pane and that nothing was sent. `tend_inbox` and `tend msg` say the same instead of `not a hook-correlated tracked pane agent`.
- `tend fleet send`, `capture` and `attach`, and the MCP tools for a pane on a host, read the host's panes again before they say that a pane was not found. A pane opened a moment ago, or one whose tmux was too slow for the last refresh, was missing until the next refresh.
- `tend_status` for a pane on another host reads its screen only if you let it: `include_capture=false` returns the agent's state without the screen, and `max_capture_lines` applies. Both were ignored. `history_limit=0` means no prompt history; with `full=true` it returned the whole history.
- A prompt to a pane on another host that was typed but not confirmed in time is no longer reported as refused. It says that it may have been typed, so that you look before sending it again.
- Closing questions whose asker is gone (`tend review cleanup --questions --apply`, or Close all) no longer puts a new item in your queue for each one, saying that the reply arrived but its sender session is gone. Such items from an earlier version are withdrawn after the update.
- `tend external` and the dashboard's external participants settings call a send `sent` only once it is in the mailbox, and show the approval it waits for. One that was still on its way was shown as sent without asking. They also say that the first send of an engagement asks you, and that new text asks again once the daily limit is used.

## [0.10.95] - 2026-12-28

### Fixed
- On Windows, Tend sees your panes when rmux is installed after it. The daemon looked for rmux only when it started, and only on the `Path` it started with. In the order the installer suggests (Tend, then `winget install Helvesec.RMUX`) `tend status` said nothing needed you until you signed in again; `tend daemon restart` did not help.
- The Windows installer sets up the dashboard that Tend for Windows reads when rmux is not there yet. That step stopped at `neither tmux nor zellij found on PATH`, which now names rmux on Windows.
- On Windows, questions of an rmux server that has ended leave Your turn within about a minute. Every restarted rmux server gets a new name there, so the ones from before a restart stayed for good.
- Tend for Windows says why Home did not open. When the dashboard was off, clicking the tray icon or the Start menu entry did nothing; the reason was only in the app's log and the tray icon's tooltip. A message now says it, with the command that fixes it. Home also fits a small screen, where its lower end was behind the taskbar.
- On Linux, `tend init --component tendd-systemd` sets up a service that starts. Its unit file ran `~/.cargo/bin/tendd`, where neither the install script nor Homebrew puts it, so tendd did not come back after a logout or a reboot. The unit now has this install's `tendd` and your shell's `PATH`, takes over from a tendd that is already running, and leaves tmux sessions alone when tendd stops. If you set it up with an earlier version, updating with the install script sets it up again, if it is on and you have not edited the file. Otherwise `tend status` in a terminal tells you to run the command once more.

## [0.10.94] - 2026-12-28

### Fixed
- The approval card of a send to an external participant goes away when its engagement expires or is revoked before you answer. It stayed on Home, though approving it could no longer send anything.
- `tend external engagements` says `expired` for an engagement past its end. It said `live`.
- An agent without Tend's hooks that waits on a question, or works, no longer turns idle for about two seconds every 30 seconds. Looking for new agents announced it again each time and reset its state, so it left Your turn and could be notified about again.
- A question of several lines to an external participant is sent after you approve it. It was refused at that point, because its line breaks did not fit the task record. The participant reads the text as written. A question that could not be sent for another reason, such as the same criterion twice or Windows line endings between its lines, is refused before you are asked.
- A reply, or a request not yet delivered, no longer goes to an unrelated agent after the terminal server restarts. New windows get the old window ids and the same names (`codex`), and Tend took them for the old ones. It now follows a name only in a window it can confirm, on a server running since before the request. What it does not hand over says why in `tend msg` and `tend_inbox`, and a sender waiting on such a request is told after two minutes. In zellij, cmux and herdr, which do not say when they started, a new session no longer takes over what the one before it was waiting for.
- `tend external outbound` and the dashboard's external participants settings say why a request to an external participant was refused, or closed without an answer. They showed only that it was.
- When a prompt you sent from a phone or a connected app expires because other work held the same files, the notice in Your turn says `files held` and points to `tend msg hold`. It only said `expired unsent`.

## [0.10.93] - 2026-12-27

### Changed
- `tend status` lists what is waiting under its project when there are five or fewer: the window, how long it has waited and the question. It only said `shop · local (1)`, so you had to open the window to learn what it asked. A longer list stays folded, and `--verbose` still shows it.
- A Claude Code without Tend's hooks shows the question from its dialog in `tend status`, Home and notifications instead of `claude is waiting`. A permission or a plan gets a fixed sentence, without the command or the file. Automation rules still see `claude is waiting` for it.

### Fixed
- A Codex that asks you a question with choices reaches Your turn, with the question. With Tend's hooks it was shown as working, and without them as idle, so `tend status` said nothing needed you while Codex waited. The same goes for the notice about a newer model before a session starts. Checked on Codex 0.180.0.
- An external participant (Muse, Dots) is told that text limits count bytes, and a text that is too long is refused with its size, the limit and what to do. A Korean answer over about 1,365 characters was within the length the tool gave and was refused without either. The limits are the same.
- An external participant whose events have all aged out is told once to read its state again, not on every `ext_events` call.
- Desktop notifications on Linux use zbus 6.9, which fixes RUSTSEC-2026-0724: a D-Bus message with an unknown header field could cut a program off from the bus.

## [0.10.92] - 2026-12-27

### Changed
- `scripts/install.sh` installs the latest release instead of building from source, so it needs no Rust and takes seconds. It checks the published SHA-256, puts `tend` and `tendd` in `~/.local/bin` (or where a copy under your home folder already is), and says what to add if that is not on your `PATH`. It no longer opens `tend init` on its own: give it `init` flags, or run `tend init` yourself. `TEND_FROM_SOURCE=1` builds with cargo as before, and so does setting `TEND_REPO_URL` or `TEND_REPO_REF`.

### Fixed
- A Claude Code you started yourself, without Tend's hooks, reaches Your turn when it asks a question with choices, wants a permission or has a plan to approve. Claude Code changed the wording of these dialogs, so `tend status` said nothing needed you and `tend go` had nowhere to go while the agent waited. Checked on Claude Code 2.1.335 and 2.1.358.
- The x86_64 Linux release no longer prints `GLIBC_2.39 not found` before every command on Debian 12, Ubuntu 22.04 and other systems with an older glibc.

## [0.10.91] - 2026-12-27

### Added
- Let text-only questions to an external participant (Muse, Dots) go out without asking you each time, if you turn it on. It is a setting per participant, off by default, for up to 30 days and up to 25 questions in any 24 hours, across all its engagements. Only you can turn it on or change it, signed in to the dashboard in a browser: the dashboard token, a paired device and an agent cannot. The first send of every engagement still asks, and so do replies and anything with a file, repository or commit. Before the setting lets a new question go, Tend looks in everything the participant would read for passwords and keys, addresses, numbers, paths, links, code and the names of your account and computers. If it finds any, or cannot check, it asks you and says what kind it found. A text-only request identical to one you approved goes directly, without this check, whether the setting is on or off. The check knows only set patterns, so private matters in plain words can still leave before you see them. `tend external end-standing-text NAME` or the dashboard token turns it off, and what has not gone out by then waits as an approval card. A question counts for 24 hours from when it went out, and one still waiting to go counts too. One that has waited a day asks you instead. If you go back to an older version, turn it off first: an older version does not know the setting, and could send a question that was already let through but not delivered yet. `tend external outbound` marks what went out without asking.
- An external participant (Muse, Dots) whose result is only text can say so: `ext_submit` accepts evidence of kind `text`, which points at the submission's own summary or an inline entry. A completed result needed a commit, test run, artifact or agent event, so a text-only advisor had to make one up. Only `ext_submit` accepts it, it is stored as an artifact that older versions can read, and it does not count as verified. The tool now shows a complete example and what a locator looks like for each kind.
- The reply to an `@name` call to an external participant has a `wait_id`. Pass it to `tend_wait`: it waits through your approval and then for the answer, and says so if the send was declined or expired. Before, the calling agent had nothing to wait on until you approved. Needs this version of both `tendd` and the CLI.

### Changed
- `ext_events` works for a participant with several open engagements and no `engagement` named: it returns the events of all of them, each naming its engagement, and a `cursor` to pass back as `after`. It was refused before. With one engagement, or one named, the answer keeps its form. A bare number is still refused while several are open, unless `engagement` is given, because it is a place in only one of them.
- A refused `ext_*` call tells the participant what to change, and its `mcp_tool` audit line has a `reason`, a fixed code such as `report_shape` or `not_claimed`. The line had only a status, so a refused submission could not be explained afterwards. The message itself is not recorded: it may quote what was sent.

### Fixed
- An `@name` that cannot be called from where the agent is says what is needed. An external participant can be called only from a Work on the host whose dashboard it is connected to; the error said only that no peer matched. It does not say whether such a participant exists.
- An external participant's answer given both as the summary and as inline evidence reaches the calling agent once. Only exactly the same text is left out, and a summary that opens with blanks counts as different, because those are not shown.
- A message to an external participant no longer starts with the `@name` that only said who to send it to, and one `:` or `,` attached to it. Any other mention stays, and so does the rest of the text as written.
- `tend_call_peer` to an external participant needs no `body` when `task_contract` says what to do.

### Security
- A request to an external participant with a file, a repository or a commit now asks you every time. An identical one you had approved before went out again without asking. One an older version had put on record and not delivered yet asks too. A text-only request identical to one you approved still goes directly.
- The audit line of a paired device's own tool call no longer keeps whatever was put in an id, host, project or pipeline field, or the idempotency key, so a token put there by mistake is not kept. A name is written as sent when the call succeeded. On a refused call it is only when it equals one Tend already knows, whatever its form; otherwise, and always for the key, only a short fingerprint is. The same holds for a refused screen read, start and follow-up, and for marking a result as reviewed. Every stored follow-up state line, also one written later such as an alert, has a `key_fingerprint` in place of `idempotency_key`, and names the session only if it was found when the follow-up was sent.
- The audit line of an `ext_*` call no longer holds free text the participant sent. An id, an idempotency key or a tool name was copied as the participant sent it, so a token or text put there by mistake was kept in `dashboard-decisions.jsonl`. An id is now kept only if it matches the format of Tend's ids (one in that format is kept even if Tend did not issue it), the key only as a short fingerprint, and an unknown tool name as `<unknown>`. A paired device's call to an unknown tool, or to an `ext_*` tool it is not linked for, is recorded the same way, without its arguments.

## [0.10.90] - 2026-12-27

### Added
- Close old reports nobody is waiting for: `tend msg close-orphans`. A question or review that an agent took and never answered stayed open for good once its sender's session was gone, and answering it late only opened an item for you. The command lists those with nothing on them for 7 days (`--older-than`), and closes exactly that list, with your reason kept on each, when you repeat it with `--execute --reason ... --revision ...`. Nobody is woken or asked. Anything with a decision of yours, assigned work, and a sender Tend cannot show to be gone are kept and counted. From the command line only.

### Changed
- A request sent to a session you work in yourself is easier to notice for it. With `hook_transport = "primary"`, a request from the console or another host reaches a busy session when its turn ends or at its next prompt. One it must accept first is announced only by its ID, at the end of the turn or after 30 seconds of idle with an empty input, and only when the sender asked for a notification (`notify=true`). The request still waits until the session takes it, and a draft you are typing is left alone.

### Fixed
- On a Mac, the status pass of tendd no longer stands still when one `ps` does. Now and then a `ps` that normally takes a tenth of a second did not answer for minutes, and until it did closed panes stayed listed and stuck agents were not noticed. That pass now gives up after 10 seconds, goes on with everything else and tries again on its next pass. While it cannot read the processes, agents keep the process details they had; a `ps` that failed used to clear them.
- A read-only request whose recipient stopped before it was shown any of it, and about which nobody was asked, no longer stays open for good. It expires after `[collaboration] expire_queued_after` (7 days by default), like any other request nobody took, and its sender sees it as expired. A request that may edit, one a person was asked about, one its recipient may have seen, and one whose recipient hit a limit or an error are left as they were.
- When Tend tells ChatGPT or another remote app to continue a session with `send_followup`, it now also says what to do if the app does not have that tool: the app holds an old tool list, and refreshing Tend's tools in its settings brings it. Before, the app could only report that it was stuck.

## [0.10.89] - 2026-12-26

### Added
- Take back a message you sent to an agent on another host, while it is unread: `tend msg cancel ID --host HOST`, or `tend_update_request` with `action=cancel`. Only the session that sent it can, and one its recipient was already shown is refused. A message typed into `tend fleet watch` does not record its host and cannot be taken back this way. Both hosts need this version; with an older one nothing is sent and you are told which to upgrade.
- Cancel a request that repeats another of yours and that its recipient never started: `--duplicate-of ID` (`duplicate_of`). A request Tend had typed into a session could be ended only by that session's reply, so a duplicate stayed open and kept its folder reserved. It is cancelled only when the recipient's session has reported no activity since, its prompt is empty and tendd has not restarted meanwhile; when that cannot be shown, it is refused as before. Claude Code and Codex recipients, from the command line and MCP; the apps have no button for it yet.

### Changed
- What waits for your approval before it goes to an external participant (Muse, Dots) is now the first thing in Your turn on the web dashboard, with its Approve and Decline buttons, instead of a card among the projects and a line in a folded "External" group at the very end. Questions and results from external participants follow it.
- The web dashboard's folds show a chevron, and the actions of Your turn look like buttons. The arrow of a project group was drawn as a black square.
- Settings on the web no longer offers "Sign in as an operator" as the main action when this browser can already act.

### Fixed
- Home on a phone opens at its top. The page was as tall as all its cards and showed its end, with the header and the lane tabs out of reach.
- Explore on a phone gives the list the whole page until you choose a pane.
- A task whose agent stopped and is gone says how long ago it stopped. The card had no time.
- The form that opens an engagement leaves the participant unpicked after the one you picked is gone, also when the list is read again.

## [0.10.88] - 2026-12-25

### Added
- An agent's details show its last input: about how many tokens it last sent the model, how long ago, and whether the provider's cache time has passed ("~150k tokens · 1h ago · cache may have expired"), so you can see before resuming a rested agent that its context is likely to be sent again without the cache. The size is that of the last request, not a forecast of the next. Claude Code only for now, in `tend watch`, the dashboard's Explore, Tend for Mac and the iOS app. It appears after the agent's next finished turn, and is absent while it works and after its session starts again: a resume, a compaction or an account swap. Restarting tendd keeps it. Capability `last_input_v1`.
- Tell an idle agent that waits on its own background work from one with nothing left to do, across every host at once. An agent whose turn ended with a background shell, subagent, monitor or scheduled prompt still going reads "background · 1 shell" in place of "idle" in `tend status`, `tend watch` and `tend fleet watch`, and "In background" in the dashboard's Explore, Tend for Mac and the iOS app; it goes on by itself when that finishes. `tend status` lists such agents in their own "Background" section for a day, after which they fold into "Earlier" like any idle agent. Details say "None left" when the agent reported nothing running, and say nothing when it did not report. Claude Code only for now, from the agent's next finished turn; only counts are kept, never commands or descriptions. On the Home board their cards stay in Finished, where their answer is read, and say "In background". Capability `background_work_v1`.
- Give an external participant (Muse, Dots) something to do from the web dashboard. Settings ▸ Manage access ▸ External participants opens an engagement, sends a request, shows where each request stands, and closes the engagement. A connected participant could do nothing until an engagement was opened, and only `tend external engage` could open one. What goes out still waits for your approval in Home, as before. The dialog's sections are set apart, and what an action did stays in view.

### Fixed
- A Fleet host no longer stays "online" while every command to it fails with "fleet host command queue is full". When the relay's connection dropped, tendd waited for the end of an output that a shared OpenSSH connection (`ControlMaster`) could hold open for hours, and neither reconnected nor said so. It now reconnects within seconds, over a connection of its own when the shared one does not answer, and on macOS and Linux no longer leaves an `ssh -W` behind for each attempt through a `ProxyJump` that it gives up. A command whose caller was already told it timed out is dropped instead of being sent when the host comes back.
- An account swap no longer drops a Claude agent's background shells without a word, or leaves a second copy of the agent on the old account. It used to answer the exit dialog with "Move to background and exit", which forks the conversation into a session that carries the same task on. Now an agent with background work is kept and the work named, and with `--force` the work is stopped and the resumed agent is told what was. See "Background work" in `docs/ACCOUNT_SWAP.md`.
- `tend_send_prompt` reaches a Claude that stopped on an API error, such as `ENOTFOUND` after the network dropped, without `force`. Such a pane was refused as `target_not_idle` although it only waited for a message. The prompt goes through only when Claude's own hook reported the failed turn and the screen shows that error above an empty prompt; a retry, a running turn, unsent text, a dialog and a usage limit are still refused, now with the reason.
- The web dashboard's Explore names an agent stopped by a usage cap "Limited" instead of "Error" or "Idle", and an idle agent that asked you something "Asked you" instead of "Idle", as Home and Tend for Mac already do.
- A user-authorized request (`tend_call_peer` with `user_authorized`) reaches a session that stopped on an API error, such as "Connection lost mid-response". It used to stay queued until someone typed there, because only an idle session got the pointer to claim it. The session gets that one pointer after 30 quiet seconds, only when Claude's own hook reported the failed turn and the screen shows the error above an empty prompt; a draft, a retry, a dialog and a usage limit still hold it.
- A session that stopped on an API error is told that the reply it was waiting for has arrived. Only an idle sender got that wake, so a finished answer, or a question from an external participant, sat unannounced until someone typed there. The same proof as above applies, and until it holds the reply stays owed.
- A reply that arrives while you are typing in the session that waits for it no longer submits your unfinished text. The announcement was typed behind the draft and Enter sent both. It now waits until the prompt is empty; a suggested prompt, drawn dim, does not hold it. This is best effort, for a human's session whose terminal reports text styling (tmux does, herdr does not); elsewhere the announcement is typed as before.
- A request from another host reaches a session that stopped on an API error. `tend_call_peer` with `host` left it in the mailbox until someone typed there, and `user_authorized` is not accepted across hosts. The session now gets the one pointer to claim it, on the same proof as a user-authorized request; the body is never typed. The host that runs the session needs this version.
- `tend_call_peer` sends a one-way notice to another host (`host` with `intent=notice`, and `notify=true` to wake the recipient), and accepts `exact=true` there, which every request to another host already is. Both were refused before anything was sent. Only the sending side needs this version.
- A request from another host, or a message from the dashboard, that arrives while you are typing in that session no longer submits your unfinished text. It waits until the prompt is empty, with the same limits as for a reply above. A turn that starts while Tend reads that screen holds it back too, and a one-way notice whose delivery was cut short is shown whole when it resumes.
- A follow-up from your phone or a connected assistant no longer waits up to six hours, and then expires, behind an earlier one that its session finished long ago. The earlier request stayed open because the agent answered in its pane without filing a reply, and so kept the whole folder reserved. It no longer holds back your next follow-up while that session is at rest: idle for a minute, with nothing running or handed on. Requests between agents, and ones that name files, are compared as before. This applies to follow-ups the session's host verified as yours (it trusts the dashboard's host), and that host needs this version.
- A follow-up that a busy host did not confirm is no longer lost. Tend gave up on the host's own daemon after 3 seconds and then never sent the follow-up again. It now waits 15 seconds, and when the host says it never got the follow-up, offers it again under the same id, which that host stores at most once.
- A connected assistant that reads several agents at once gets all of them, one after another, instead of `429` for all but the first.
- An external participant with no open engagement is told that, instead of an authentication error that suggests connecting again.
- `tend init` run from Tend for Mac's own copy no longer stops with "`cargo` not found" on a Mac without Rust. It looked for an installed `tendd` only on `PATH`; it now also finds the one beside itself, and the login item it writes starts that one.
- "Open System Settings" beside a denied notification permission opens Tend's own page instead of the list of every app.
- Settings › Notifications and the welcome guide show your answer as soon as you give it in the macOS banner. They kept saying "macOS will ask" until you left Tend and came back.
- "5 min. ago" on a card in Tend for Mac and the iOS app keeps counting while the card stays on screen. A card that did not change kept the time it was first drawn with, such as "in 0 sec.".

## [0.10.87] - 2026-12-24

### Changed
- Fleet snapshots poll as deltas. A controller tendd polls each host's whole snapshot every `refresh_secs` (15 s), and on a busy host that is about 400 KB (mostly every agent's last prompt and response), nearly all unchanged: each `tend relay --stdio` connection wrote about 1.2–1.6 MB a minute. A relay with the new `fleet_snapshot_delta_v1` capability now tags each snapshot with a token, and a controller that names the newest snapshot it holds gets only the list items that changed since then (a `snapshot_delta` frame), about 10x less on a live host. Mixed versions keep working: an older controller still gets whole snapshots, and an older relay is still asked for them. The controller (for example the Mac's Tend.app/tendd) and the relay host both need this version.

## [0.10.86] - 2026-12-22

### Added
- `tend health` gives read-only traffic health verdicts from the collaboration audit, with per-read counters for conditional queue reads and coverage reporting for older records, and flags rising queue read rates. See `docs/HEALTH.md`. (#883)
- While tendd holds back the claim-by-id pointer to a primary, the sender's `tend_wait`, `tend_inbox` and `tend msg` output says why and for how long, and `delivery_diagnostics.pointer_hold` carries `reason`, `since` and `held_secs`. (#884)

### Fixed
- Watch, sidebar and Fleet subscriptions reconnect after an interruption and keep the last good view during transient errors. Overlapping background Fleet scans are coalesced, stale scans retry with bounded backoff, and fragmented Fleet frames are preserved. (#883)
- A wake and its retry are recorded in one write, and on Linux worker capacity is released when process exit is proven. (#883)
- The claim-by-id pointer is now typed to an idle Codex 0.178 primary: its empty composer paints colours ahead of the dim placeholder and was read as not empty. A draft in the prompt still holds the pointer. (#884)
- Mailbox requests are dispatched with a small stack frame, so debug builds no longer risk a stack overflow. (#884)

## [0.10.85] - 2026-12-21

### Changed
- A lead can send execute tasks to several workers that share the main checkout but each work in their own `git worktree`, without turning off the overlap check: name the worker's worktree in `paths` (preferably as an absolute path, for example `paths=["/src/repo-wt-x"]`). The worktree does not have to exist yet, and such a task reserves only that directory. The overlap refusal text (daemon and Fleet), the MCP `paths` description, `docs/COLLABORATION.md` and its Korean version, and the collaboration skill now recommend this instead of `allow_path_overlap=true`. (#882)

### Fixed
- On macOS and Windows, the overlap check now ignores letter case when one claim nests in another, as those default volumes do. This can only add conflicts, never remove one. Unicode folding and normalization are not applied, so spell a worktree name the same way in every request. (#882)

## [0.10.84] - 2026-12-21

### Added
- Every client shows the verified owner behind a command or approval. Collaboration rows carry `verified_owner` and decision history carries `verified_by`, both derived only from the stamp the host recorded (never an email). The web dashboard approves a remote host's approval card in place from a paired device with operate, the iOS app gains Approve… and Decline… on approval cards (local, and remote where allowed), the macOS app shows the verified sender in decision history, and Tend Chat shows per-follow-up provenance (verified, unverified with the reason, or verifying). (#874)
- `tend fleet trust-hub add|list|remove` works on a host without a dashboard: it goes through new local tendd requests and is authorized by a one-time enrolment code tendd keeps in `$XDG_DATA_HOME/tend/trust-hub-code` (0600), which no Tend surface returns. A caller under an agent is refused even with the right code, a code is spent once even across two daemons, and replacing a hub key needs `--replace`. `--dashboard` keeps the token route. (#875)
- Device follow-ups (owner commands from a paired device through the hub) are tracked to an evidenced outcome instead of counting as done once delivered: the hub keeps reading the follow-up back and records delivery, reply (awaiting, overdue, replied, host lost or no reply), evidence counts, who acts next and repeats. The owner gets one alert for an expiry, a failure after acceptance, a reply other than completed, a lost request, no reply within 24 h or an unconfirmed hand-off. While the hub's collaboration mailbox is disabled (the default), alerts are recorded but not raised (`owner_alerts: off`). (#877)
- `tend_start_agent` takes an `account` (for example `work@claude` or `auto`) for one launch of claude or codex. (#878)
- `[collaboration] expire_queued_after` (default `7d`, minimum `1h`, or `"off"`) expires requests still queued and never claimed past that age in tendd's hourly sweep. Human decisions, interrupted originals, execute reservations, held protected-review parents, console-addressed, external and tend's own items, and user-authorized requests are never expired; the sender sees `expired` with the reason. (#880)

### Changed
- macOS: when the `dev.open330.tendd` (or `homebrew.mxcl.tend`) LaunchAgent is loaded and Tend.app uses the default socket, launchd is the only tendd owner. The app no longer spawns tendd beside it (which made the losing copy respawn every throttle interval); it kickstarts the LaunchAgent instead, Reload waits for a new process, and an incompatible LaunchAgent tendd is reported with upgrade guidance. Without a LaunchAgent or on a custom `TEND_SOCKET` the bundled tendd is used as before. (#879)
- Recovery guidance for an interrupted request is derived from the original request and the verified state of its recovery action, so operators no longer answer recovery questions that were already cancelled or completed; the CLI tells inspection, an open question, a possible execute hold and retirement previews apart, and the audit log separates relay-reported queue reads. (#881)

### Fixed
- A user-authorized request to an idle protected primary (or a freshly launched Codex primary not yet registered) no longer waits forever: tendd types one claim-by-id pointer, at most once, only when the pane is positively idle at an empty prompt with nothing waiting on a person. The body is never typed. Capability `collaboration_user_authorized_v3`. (#878)
- Automation failures that were recorded as a bare `action_failed` now carry codes (`worker_input_blocked`, `send_failed`, `text_missing`), and the daemon log line carries the failure detail without typed text. (#880)
- tendd's log masks email addresses from the web decision audit line (email fields, email-shaped OIDC subjects, `web:` labels and addresses in free text) and the paired device name; the owner-only audit file keeps the full record. (#880)

### Tests
- A hermetic Fleet owner-journey test runs a hub dashboard against a dashboardless host's real IPC server: hub enrolment with a one-time code, a lost answer and retry, an unenrolled host, and an overlap-held follow-up delivered exactly once. (#876)

## [0.10.83] - 2026-12-21

### Fixed
- An agent working in the home directory, or a directory above it, outside any checkout no longer reserves all of home with an execute request that names no paths, so owner follow-ups to it are no longer refused because another agent holds a checkout under home, and its open requests no longer block every agent under home. Such a request reserves nothing, a reservation stored that way before releases home too, and named paths, a working directory inside a checkout (through a symlink too) and linked worktrees keep the existing overlap rule.
- Keep and Close all on another host, and Seen, no longer refuse a person with "could not tell whether an agent runs this" when a process above the caller has a word ending in non-ASCII text (a Korean argument) on its command line: reading the program name no longer splits inside a character.
- External participants' cards no longer wake a snoozed project, on the operator's board or a paired device's, and a snooze made on a device is no longer woken by the operator's next read because of an external card the device never saw. Snooze baselines leave external cards out for everyone. The operator's board takes its snooze sample from that same board only: its ordinary cards, redacted as a device reads them. An ordinary card that external cards push off the operator's first 100 is not in that sample, so a device, whose page has room for it, returns the snooze for it. A snooze saved before this wakes only on additions until the operator's next read takes the external cards out of its baseline. The operator-visible effect: a project whose only activity is external cards stays snoozed; any ordinary card still wakes it. The operator's `project_revision` is unchanged.
- Paired devices no longer get external participants' cards through push notifications (alerts, badge counts, bodies and sender labels are built from the device queue, without them), submission receipts (`POST /api/decisions/submissions` answers an external card as gone, here and on Fleet hosts, never with its answer), or Older (`/api/decisions/older` previews and confirms only cards on the device's own board).
- A paired device's Dismiss seen (`POST /api/home/dismiss-seen`) previews and dismisses from the board the device is shown, without external cards, and its Undo restores and names only cards on that board: an external card the operator dismissed in the same batch keeps its mark, and its stored title never reaches the device. A device naming a card that is not on its board gets the answer for a card that does not exist, whatever mark the operator keeps.
- A paired device's answer (`POST /api/decisions/requests/{id}`, on this host or a Fleet host), Seen, Keep and Close all on an external participant's card (sent by one, or an assignment sent to one) now get exactly the response an unknown id gets (same status and body), instead of a 403 that told the card exists (a progress notice about an external participant's update reads the same way); Seen, Keep and Close all were not refused at all before. A Fleet controller relays a device's decision with an explicit device flag (`device: true`) and reads the card without acknowledging a reply (`CollaborationGet` with `peek`); the holding daemon applies the same rule to flagged decisions (`device_decisions_v2`), and a host's own "request not found" reaches the device as the same 404. The surface label no longer decides it, so the owner's own Close all with `by_label: "ios"` gets the real outcome. `fleet_device_decisions_v2` gates exactly a device's answer, Seen, Keep, Close all, the peek read behind them and submission receipt checks: they go only to a Fleet host whose relay advertises it (only over a daemon that says `device_decisions_v2`), and the Fleet manager checks the relay it holds again at dispatch (an older host's unkeyed answer carries the device flag too), so a stale host snapshot sends nothing; that refusal reaches the device as the unknown-id answer (`{"state":"unknown"}` for a receipt check). The owner's answers and receipt checks read as before, not as a device's, so they are never refused this way. Such a host answers every id alike for those calls; its ordinary cards can still be closed through Older or decided through review disposition when it advertises those.
- Submission receipt checks (`POST /api/decisions/submissions`) from a paired device also read an assignment sent *to* an external participant as gone, here and on a Fleet host, and never mark its reply read.
- tend's wake prompts about an external participant's work (their question, update or reply) are kept as typed inside tend (Codex pane matching, prompt attribution and delivery confirmation use them), and an agent's `last_prompt` is left out entirely, with no marker, when it is one of them in responses for anyone but the operator: the reads that carry agent records in `public_read` or auth-off mode (`/api/agents`, `/api/fleet`'s host snapshots, `/api/works`' run panes), `/api/events`, a device's `/api/device/fleet` and the device Home's agent lines. A progress notice's wake says it is about an external participant's assignment on its first line in every transport (mailbox, full, interrupted). Current and older prompt formats are recognized, including prompts restored from prompt history after an upgrade and agent rows from Fleet hosts. The operator's responses are unchanged. Text the owner reads that is derived from the last prompt (the waiting agent's queue message, desktop notifications, webhook snippets, Dismiss-seen titles, Home card titles and the review's asked text) is as before, such a wake prompt included. What a paired device reads never comes from one: its queue message and push preview read "Open the agent to answer", its Dismiss-seen titles and Looks Good summaries saved from one read generic, and its Home board is built from agent rows without such a prompt; a device's Looks Good records its review from that board, so the summary it saves and reads back never comes from one.
- Intentional owner-visible changes that keep external work apart (the owner's reads are otherwise as before): a gone sender's reply-wake items are grouped by visibility, so an external reply and an ordinary reply for the same gone sender and room now open two cards instead of sharing one; the dashboard's progress notice about an external participant's update is sent from the console `external/notices` instead of `web/dashboard`, so the owner sees that room as its sender; a reply wake for an assignment sent to an external participant names the recipient "an external participant" instead of the participant's label; a batched external-question wake starts with `[tend]`, and a progress notice's wake says "about an external participant's assignment" on its first line. Each lets tend recognize external work by its row or text alone (the room, the marker) so it can be kept from devices and other readers.
- A paired device's Dismiss seen never drops the operator's marks: its board is redacted, so an unchanged card can carry another revision there, and only the operator's own dismissal prunes marks whose rows moved. The operator's snooze still wakes on a new ordinary decision on a Fleet host whose relay cannot filter external cards for devices (`needs_update`): that host's part of the snooze sample comes from the operator's own ordinary cards (external ones left out by the device board's own predicate, the store's `external` flag included; redacted as a device board's cards are, so the host's later upgrade alone wakes nothing; only event hashes, never sent to a device). A device's waiting message and Dismiss seen titles are classified on the whole source text before a first line is taken or cut, so a stored full-format progress wake (its external marker below the first line) reads generic on a device, a title stored by the operator from one included (the mark records whether its title came from external text, and a device reads a mark saved before that as possibly external: the session id, never the stored title). Bulk Older classifies a question's whole text for a device before cutting its title. Every free-text field of a decision or collaboration entry (a question's body and title, `decision.needed`, `decision.recommendation`, options, answers, updates, any string in the response) that is one of tend's external wake prompts (any wording, a legacy full-format wake with its marker below the first line or past an update's cut included) reads `[external]` in a device's queue and history (and so on Home and in pushes, built from them), in the answer excerpt of a device's submission receipt and in the public collaboration projection, classified on the whole stored text by one helper over every string. An approved external assignment is marked `Sent` with the id it is about to get (and a "dispatching" note) before the mailbox write, as the two live in separate stores and cannot share a transaction; a definitive refusal (the engagement closed or expired, an invalid request) refuses the row, while a mailbox outage or storage error leaves it pending; a stop between the two is finished by the next approval sweep: confirmed if the mailbox holds the row under either id shape (refused instead if the mailbox committed it already cancelled at the engagement's deadline, as the uninterrupted send would be), dispatched once under the same dispatch id only if the mailbox affirmatively has no row and the engagement is still live, and left pending on a lookup, storage or mailbox error. The approval bookkeeping (fixing a first send's inputs, remembering the approved payload) and the clearing of the pending mark commit in one transaction on the outbound store. A row on its way (stored as `sent` with the pending mark, so no build sends it twice) is read by this build as its own state, `sending`, never as sent: it takes a slot of the engagement's concurrency budget whether or not the mailbox has it yet (recovery rechecks the budget before sending it again and refuses it as the uninterrupted send would), it is no prior send for the first-send rules (only confirmed sends count), and its receipt, the outbound list and the audit say `sending` ("approved and queued for the relay; not delivered yet"), not "sent to the external participant". Public `/api/events` frames (the snapshot and every transition) pass the same non-operator redaction as JSON responses: besides `last_prompt`, any field that is an external wake prompt (`last_response`, `recap`...) reads `[external]` and external ids are redacted. A failed outbound-store or mailbox read while counting an engagement's open assignments is an error, never a full budget: recovery and the approved send leave the row as it is for the next sweep (only a fresh proposal fails with the error), and any local store error while carrying out approved work leaves it pending rather than refused. A retry of a proposal by its dispatch id returns the existing row's receipt (one on its way included) before the budget is checked, so only new proposals meet the budget. A device's Home board classifies every text its lines come from whole before taking a first line: an agent field that is an external wake prompt (`recap`, `last_response`, `last_notification`...) is left out so its line falls back as for an agent without it, any other string in its inputs (panes, runs, queue sections, saved and scheduled tasks) reads `[external]`, and a scheduled item's title from a wake prompt is generic. Every non-operator JSON response also passes the wake rule in the redaction middleware (any string that is a wake prompt reads `[external]`, whatever route returns it), and a device's review decision returns the review with every wake-prompt string generic and external ids redacted (its decision's needed, options and recommendation included), not only its summary. Known limitation: rolled back to the released build with such a row left, that build reads it as sent and never sends it twice, but one stopped before the mailbox write is then never sent (a loss instead of a duplicate), and that build can add a second approval card under `dispatch-<uuid>` for one this build created as `xdispatch-<uuid>-x` (a duplicate card, not a duplicate send). A Fleet relay sends a device's write (an answer, a reply, Keep, Seen, Close all) only over a daemon connection whose own `hello` lists `device_decisions_v2`, as it does device reads, so a daemon rolled back under a relay that announced it never takes a device's write as the owner's. The operator's read as before.
- An owner-approved `@name` assignment opens its engagement once per proposal: the engagement id is derived from the proposal's id and looked up before anything is opened, so a stop between opening the engagement and binding the row reuses it on the next sweep instead of opening a second one. A storage error while opening or binding the engagement (or re-reading the row) leaves the approved row pending for the next sweep and never refuses it; only a participant who is no longer live, or a row that is no longer waiting to be bound, refuses it. Text derived from an external wake prompt (a first line, a capped copy, a question cut from a response) keeps the classification of the whole text it came from: Home's Looks Good stores it with the review (`summary_external`), so a device's history and replay read "Reviewed in Home" instead of the wake's header line, and the flag itself never reaches a device; a device's fleet view classifies every agent field before the 16 KiB cap, and a waiting question cut from a wake response is left out of a device's fleet view and Home board and reads generic in its waiting message. The owner's board marks such units with `external_text`.
- tendd classifies every review summary it stores itself (`review_record`, `review_create` and every other filing path, over IPC or HTTP), whatever the client sends. A summary that is an external wake prompt, or that was derived from one an agent row holds (a first line, a sentence or a cut prefix of a wake prompt, response, recap, title or notice, or a line built around such a wake's first line), is stored with `summary_external`, so a Tend for Mac Looks Good or Send Back recorded with a first-line summary reads "Reviewed in Home" on a device. Tend for Mac needs no change. A retried owner answer that already committed in the mailbox before a stop is that same answer, even after the participant finished the request or the engagement closed: the durable answer key is checked before the terminal and liveness checks, so the relay records it as sent and the participant's assignment view shows it, instead of refusing it. Push badges are built by the same function as a device's Home board (`device_board_with`), so a badge never counts a Your Turn item that device Home leaves out (such as a question cut from an external wake response).
- A review summary is also classified against the agent rows of remote Fleet hosts that tendd's Fleet store holds, so a Tend for Mac Looks Good on a card from a remote agent's external wake is stored as external. A decided record (Looks Good, Send Back, from any client) whose summary tendd cannot trace to any agent text it sees is stored with `summary_external: "unknown"`, and a device reads it as "Reviewed in Home" too; the owner reads every summary as stored. `summary_external` is now `"external"` or `"unknown"` (absent for an ordinary summary). An approved answer that is already relayed, or committed in the mailbox (its durable answer key, with the same body) before a stop, is recorded as sent before any engagement liveness check, so an engagement that closed or expired before the restart no longer turns it into a refusal. An answer that never committed is still refused for a closed or expired engagement.
- A device reads a review summary as stored only when tendd classified it `"ordinary"` when it was stored: an agent's own result summary that names no wake, or a decided record's summary that is exactly an agent text or the first line Home derives from one. A substring, a piece of a text or a short unrelated text never counts, so such a summary is `"unknown"` and reads generic. A summary stored by an earlier build (no `summary_external`), including one an idempotent retry returns, also reads "Reviewed in Home" or "Result for review" on a device and in public reads, so device history and open legacy results from before the upgrade lose their summaries there (accepted over-redaction); the owner sees every summary unchanged. After an upgrade, an approved assignment a released build had already written to the mailbox (as `dispatch-<uuid>`) before marking the row sent is found under either id shape before any liveness, budget or terminal check and finished as sent, also when its engagement expired meanwhile. Only a dispatch committed already cancelled at its deadline is refused.
- A request found under an assignment's dispatch id (either shape) is taken for that assignment's send only when it is that dispatch: the same sender, recipient, contract, body and other fields a retried dispatch is checked against. A different request under the id refuses the row with the reason ("the mailbox holds a different request under this assignment's dispatch id") and sends nothing. Each approval sweep first finishes every awaiting assignment whose matching dispatch the mailbox already holds (a released build's interrupted send), before any budget is counted, so a new approval never goes past the engagement's concurrency budget beside it. Known limitation, an open tradeoff for the owner: if a released build stopped after opening the engagement for an approved `@name` assignment but before binding the row to it, the upgraded daemon opens a second engagement for that proposal. The released build stored no link from the engagement to the proposal (a random id, no creation time, no reference), and matching on participant and Work could merge unrelated engagements, so tendd does not guess. The result is one extra engagement on the same participant and Work; nothing leaks and nothing is sent twice.
- The lookup of an assignment's dispatch id is made as the relay console, which reads every request, so a request there that the proposing pane is no party to is refused with the reason instead of reading as a lookup failure that left the row pending forever. Lookup errors are classified: not found means absent, a definitive answer means a request that is not this send (refused), and only an unavailable or failing mailbox or store leaves the row pending. An engagement's concurrency budget counts every sent assignment whose request is still open however old it is (engagements can outlive the 30-day follow-up window), and every approved row still awaiting whose matching dispatch the mailbox already holds open, so a failed reconciliation never lets a new send past the budget (a failed read of it leaves new sends pending). Home's External group and the follow-up notices for open work also look past the window: what still waits for the owner, an inbound message, and a sent assignment whose request is open stay listed or notified however old; a closed assignment's result only within 30 days.
- An engagement's concurrency budget is counted from the mailbox, which is what decides whether an assignment is open: every open task request bound to the engagement under either dispatch id shape, plus each assignment row on its way that the mailbox holds under neither shape yet (read by id alone), in one read under the mailbox lock. What an outbound row says no longer matters for the cap: a row a released build marked refused after its dispatch committed (its write of `sent` failed), a row whose payload no longer decodes, or a row older than any window still holds its slot while its request is open. Any read failure (or an unreadable row id) sends nothing new for the engagement: approved work stays pending and a fresh proposal fails with the error. Each sweep also finishes as sent every refused assignment whose matching dispatch the mailbox holds, so the owner's view shows it sent. A dispatch whose sender followed its slot to a successor (the reply waker rebinds an owed reply's sender) is matched against the sender it was dispatched by, the first session it followed away from, so recovery records a delivered assignment as sent instead of refusing it for the new sender.
- An owner answer a released build committed to the mailbox, then marked refused when recording it as relayed failed, is restored by each sweep from the mailbox's durable answer key (this exact body): the relay record is written and the row marked sent, so the participant sees the answer. Relay records now carry the mailbox answer identity (`request_id`, `answers_seq`), added to the existing table without a schema reset (a released build keeps reading and writing it by named columns, and its rows are kept; records it wrote take their row's `answers_seq` on open). One record per identity: an identical answer proposed twice (answer proposals carry no dedupe key) is relayed and shown once, also when its mailbox update has aged out, and a duplicate recorded before is recognised by its row's payload, both in the store and in the participant's projection. Within one approval sweep, an engagement whose budget read, reconciliation or store access was left pending sends nothing new for the rest of the sweep (all engagements, when the rows themselves could not be read), so a transient failure for one row never lets a later row of the same engagement go out.
- An approved answer counts as already delivered only when the relay record for its question holds the same body (compared trimmed, as the mailbox normalizes it). A different answer to a question that already has one is refused with the reason ("a different answer to this question was already sent") and never marked sent, by the approval or by a later sweep's reconciliation. Every fallible step of recovery and of the approval sweep (creating and linking an approval card, reading a card, recording a refusal, a decline, a closed card or a direct send, and reading the rows) now leaves its row for the next sweep and holds the engagement's new sends for the rest of the sweep through one helper, instead of dropping the error. An `@name` row bound during the send (to a fresh engagement or one an interrupted pass opened) is checked against the held engagements again right before it is sent.
- The approval sweep's reads of outbound rows report a row whose payload does not decode (its id and engagement, read from their own columns) instead of silently leaving it out: its engagement sends nothing new in that sweep (every engagement, for an unbound row). A stored field that cannot be read (the proposer record, a row id) leaves approved work pending and holds its engagement; only a definitive semantic answer refuses it. Each sweep also finishes the approval bookkeeping of confirmed sends where a released build stopped after writing `sent`: every sent assignment's payload hash is remembered as approved and, when the engagement has no fixed input set yet, the earliest confirmed send's inputs are fixed, idempotently and in one transaction. When recovery restores the relay record of an owner answer the mailbox already held, it first appends a new `updated` event to the participant's feed, so a participant that consumed the original event while the answer could not be read finds it by polling.
- A restored owner answer's relay record is written before its `updated` event, with the announcement marked owed in the same record; the mark is cleared once the event is published, and each sweep publishes any still owed after a failure or a crash, so the event never points at an answer that cannot be read yet and is never lost. A relay record without its body is a storage error, not an empty answer: the answer stays pending and its engagement waits, rather than being refused as a conflict. An engagement's fixed input set now keeps an explicit "set" mark (an empty set included), so it is never widened; a set a released build never fixed is repaired to the inputs every confirmed send shares (an answer shares none), since which send was first is not reliably known, and an engagement with a sent row that does not decode is not repaired in that sweep. A paired device's peek and answer over IPC hide external wake text as well as external ids, in the returned request. Stored engagement permissions and input levels are read strictly: one this build cannot read (written by a newer build) is no denial; approved work stays pending and its engagement waits, and an owner's new proposal answers 503.
- A review decision's recorded note (`chose: <option>` and then the person's words) is classified per part on a paired device's and a public reader's paths: a wake in the option or in the words reads generic in device history and submission receipts, notes already stored included. A provider approval card whose tool input is JSON (as Claude and Codex send it) is checked string by string, keys included: a wake inside a JSON value makes it a card a device never gets, and a device's decision on it answers 409, as for a card naming an external id; the owner's view is unchanged. A paired device's Home and Your Turn read saves an ordinary snooze return again, as the operator's read does (external cards still neither wake nor seed a snooze): a snoozed card an ordinary decision woke stays returned when that decision is answered before the operator next reads Home. Without external participants a device read is the operator's read, as before external cards existed.
- `GET /api/collaboration` no longer gives anyone but the operator the rows an external participant is part of (work sent to one, their messages, outbound approval cards): a `public_read` visitor, a viewer, a device token and auth-off mode get neither the rows nor a total that counts them, so no participant or engagement id shows. The dashboard's progress notice to the agent that sent an external assignment counts as such a row, including one stored before this change from the dashboard's own console (known by its body, `[tend:<assignment>] @<name> (external participant) posted ...`). An ordinary row linked to an external one (a human escalation under an external assignment) comes without its `parent_request_id` and `thread_id`, and a `parent` or `thread` filter on an external row reads as on an unknown id. Any other field holding an external row's id (`withdrew_reply_wakes`, `system_ask.covers`, `superseded_by`, ...) loses it, and `q` no longer matches by `thread_id` or `parent_request_id`. For such a reader a searched field that may hold a word of the external shape (it contains `xreq_`, `xdispatch-`, `_x` or `-x`, case ignored) is matched as `[external]` alone, and a query any of whose values may hold such a word (every filter and the search text: thread, parent, request, work, workspace, session, socket, room, window, and any filter added later) matches nothing, in the stored and in-memory mailbox alike, so neither a match nor a total confirms what the response masks (a field caught by this broader test that the response does not mask is only harder to find by its own visible text). A gone sender's reply-wake item about an assignment sent to an external participant is an external row too (items written before are marked on load): devices and other readers neither see nor decide it. Such items are grouped by visibility: an external reply opens its own item instead of joining (or turning external) an ordinary one for the same session, and the settle pass never collapses one into the other. A device's answer, an explicit approval decision included, is re-checked against the row's external classification under the reply's write lock, so a row that became external after the route's check still reads as an unknown id and stays open; a device's answer to a card the route already hides has its body checked first, as the store checks it for an unknown id, so an empty or oversized body reads alike; the device flag travels on every Fleet reply variant (`CollaborationReply`, `CollaborationReplyContract`, `DecisionAnswer`). A device's review receipt check over Fleet goes only to a host that filters external cards at the source (otherwise `unknown`), and its list fallback reads the filtered queue and history; the owner's is unchanged. The exact Fleet review receipt check carries the device flag, and the Fleet manager refuses it at dispatch to a relay that does not advertise the source filter now (a stale snapshot cannot let it through). For anyone but the operator, agent records (`/api/agents`, `/api/fleet`, `/api/works`, `/api/events`, the device Fleet and Home agent lines) leave out any string field naming an id of the external shape (below), such as a `pending_command` of `tend msg wait <id>`; another Fleet host's agents come as that host classifies them: a relay advertising `fleet_agent_public_view_v1` (over a daemon with `agent_public_view_v1`) sends every agent record (its snapshot's and each transition's) with its own `public_omit`: the fields of that exact record a reader other than the operator never gets, computed by that host's tendd from that record as it writes it, and the controller leaves them out. No list is kept apart from its record, so a queued transition or a newer record never takes another record's list; a record without its own list, and every agent of a host without the capability, reaches such a reader with structural fields only (no prompt, response, title, command or question). Ids are matched by shape anywhere in the text (`[tend:xreq_…]`, `request:xreq_…`, `result-xreq_…` and `XREQ_…` match). A device's review decision returns this host's review with that summary rule applied, and a Fleet host's review not at all (receipt only). Titles and summaries stored before the upgrade from a raw external wake prompt, or naming an external row (Dismiss seen Undo titles, Looks Good review summaries in history and on replay, Bulk Older preview and confirm titles), read on a device as generic ones; the owner's are as stored. Bulk Older classifies them on the host that holds the item (the `ios` surface it already receives), and a Fleet host that does not filter external cards at the source gives a device only generic titles. In a device's queue and its pushes, a waiting agent's message that is an external wake prompt or names an external row reads as "Open the agent to answer", and a provider approval card whose tool or input names one (`tend msg wait <id>`) is left out; a device cannot decide such a card by id either. The owner's queue is unchanged. Rows an external participant is part of now get request ids of their own shape: `xreq_<nanos>_<n>_x` (or `xdispatch-<uuid>-x` for a dispatched one) instead of `req_…`/`dispatch-…`; that covers rows from or to an external participant, outbound relay rows, a gone sender's reply-wake item about one, and the dashboard's external progress notice. The owner reads every response as before, only with those ids in the new shape. One redactor now backs every per-field rule, and it reads the shape alone, never which rows exist: every JSON response to anyone but the operator (devices and remote MCP devices, viewers, `public_read`, auth-off; not an external participant's own scoped tools) has every `xreq_` or `xdispatch-` it finds, in any string or key, at any position (also inside a larger word, `result-xreq_…`, `foo_xdispatch-…`) and in any letter case, replaced from there to the end of the word by `[external]` (provider approval cards and other text classified for a device are matched the same way), and a line's first word that is the cut-off end of one (at least 6 characters ending `_x`/`-x`, with a digit or only lowercase hex, `_` and `-` before it) too. A value the caller sent and gets back (a JSON-RPC `id`, a requested protocol version, an id in an error message) therefore reads the same whether or not such a row exists, so no echo answers "is this id external"; errors are no longer rewritten. Only the operator's responses and authorized `ext_*` tool results are exempt; the redactor reads request bodies up to the routes' 64 KiB limit (sized or chunked alike; a larger one gets 413, as the routes would refuse it) and holds at most 8 JSON responses of up to 16 MiB at once (every non-operator JSON read takes one; with none free, an empty 503 at once, never a queue; an authenticated request that may write is admitted once its route has checked the credential and its body is in (read within 10 s), before its handler runs, at most 64 at once, one slot per logical write (a remote MCP tool's own route call takes none), and otherwise turned away before it changes anything, so the 503 never follows a write; a request without a credential never takes a slot), never touching event streams. Waiting messages are classified on their whole line before shortening. Agent records and event frames, a device's waiting messages and provider approval cards, and stored titles and summaries are classified the same way, by the text alone: a real external row's id and a made-up one of the same shape give the same output. In a row a reader other than the operator gets, any link or field value of the external shape reads `[external]` in place, real or made up alike; a filter holding the external shape matches nothing whether or not such a row exists (below), any other filter runs as usual, and an ordinary row may not start a thread of the external shape. A recovery item or supersession notice about an external participant's work is minted with an external id (an ordinary interruption of the same session opens its own item), external ids take their own counter (ordinary `req_` ids show no gap for them), a retried external dispatch finds its row under either id shape and a dangling approval card is cancelled under either, the owner's history cursor reads back after a `dispatch-`/`xdispatch-` row, and Home's typed-handoff hint reads every id shape (`req_`, `xreq_`, `dispatch-`, `xdispatch-`). Known residual: rows created before this change keep their `req_` ids; their cards and rows stay hidden from devices and other readers as above, but such an id is treated as any ordinary id everywhere else: written into free text (a prompt, a reply, an agent record field), held in an ordinary row's link or field (an escalation's `parent_request_id`, a `run_id`), or used as a filter, it is neither rewritten nor left out, and a filter on it finds the ordinary rows linked to it. Also bounded by design: a line-start word like `deadbeef-x` is redacted though it names nothing, a terminal id wrapped across three lines leaves its middle line, and every non-operator JSON read takes one of the 8 slots, so a 503 can answer marker-free JSON under load. A Fleet relay answers each device read (queue, history, Bulk Older, capture, review and question receipts) only over a daemon connection whose own `hello` lists `device_redaction_v3`, as a device-flagged request that daemon answers already redacted from its own store (its external row ids never leave it). A device's question receipt for an external row reads, at the source daemon, exactly as one for an unknown id, and the dashboard reads either as `gone`; a device's capture is taken by that daemon from the exact pane and carries the text only, never the raw bytes. No IPC request takes text from a caller and answers it redacted. The capability names are `device_redaction_v3` / `fleet_device_redaction_v3` and `device_decisions_v2` / `fleet_device_decisions_v2`; unreleased intermediate builds of this change advertised `device_redaction_v1`/`_v2` and `device_decisions_v1` (and their `fleet_` names) before the behaviour was complete, and a daemon or relay listing only those is treated as without the capabilities, for device reads and writes alike. A device's Fleet queue, history and Bulk Older titles are redacted the same way by the host's own daemon (`device_redaction_v3`, relayed as `fleet_device_redaction_v3`), and pushes before they are sent; the Fleet manager refuses a device read at dispatch to a relay whose live hello lacks it (such a host shows a device only `needs_update`). External row ids removed by mailbox retention are kept as durable tombstones (`collaboration_external_tombstones`), so a device's exact read of one still reads as an unknown id. A batched reply wake's "N more will follow" counts only ordinary replies, so an external participant's reply past the batch never shows through an unmarked prompt.
- A snooze saved before external cards left snooze baselines now settles only on a read that has every host its baseline names in full (a host read in full with none of the project's cards now counts), and drops only the events known to be external participants' cards (current, or as a baseline saved before cards carried keys holds them): any other old hash it cannot map to a card it shows (a card answered since, an external card no longer shown) stays and wakes the snooze as a removal, as main's baseline does. It settles host by host: a host read in full settles and compares whole at once, whatever another host's read. A paired device's read settles it too, from the canonical list of external events the server puts on the device's board from the operator's board of the same reads (hashes only, taken out before any answer), never from what the device sees.
- A card's revision and snooze event no longer differ between the operator's board and a paired device's when the device is shown different text for it (an ordinary review stored before summaries were classified reads "Result for review" on a device). Each host now attaches to every question and review in its queue `card_keys`: HMAC-SHA256 digests of the card as stored, taken before any device or public view rewrites its text, under a per-install key kept in the review store (`install_keys`), and bound to the card's kind and id so two cards with the same text never share one. Later, Dismiss seen and snooze marks compare only these when a card carries them, so a snooze or Later set on either side holds on the other. The key keeps a device from confirming a guess about hidden text. Cards from an older Fleet host carry no keys and compare as before. Marks saved before this keep holding on any read, a device's first one included: the host also lists the revision Home gave the stored card before keys (`legacy_revision`), the same on every view, and a mark or snooze baseline holding it moves to the keyed one on that read. A snooze is then compared as usual, so an event that cannot be moved reads as a change and wakes it rather than missing activity. `legacy_revision` is an unkeyed digest of the stored text: the dashboard removes it from every answer to anyone but the operator. A paired device's `later_revision` values change once with the upgrade.
- Work and agent units on Home now carry the same keyed revision on the operator's board and a device's, like queue cards. Each unit's `card_keys` is an HMAC-SHA256 under the install key of what a unit's revision always covered (its state and when it entered it, its last turn, its headline, which is the question or notification it shows, its provider approvals and its stages), bound to its kind, id and host. It is taken from the hosts' agents as they are, before any device, public or Fleet-structural projection: from the operator's board, of which a device's board is a worded copy (below). So the keyed revision changes exactly when the old one did (a replaced question in the same waiting state wakes a snooze), and an older Fleet host's agent, whose notification a device does not get, no longer wakes an owner snooze or splits Later between the two boards. Later, Dismiss seen and snooze marks and their migration compare only this value, so a released snooze holding a question, a review, a waiting work unit and an agent unit moves whole and a later review removal wakes it. Marks saved before keep holding: the unit's `legacy_revision` is the revision Home gave it before keys, from the same card in the same pass as its keyed revision, so a mark never moves to a changed unit (operator only, removed from every other answer). A device's `later_revision` for a unit changes once with the upgrade.
- A paired device's Home is now the operator's board worded for the device, never a board of its own. One draft, built from the queue as the operator reads it (provider approvals a device never gets included) and from every agent as it is (an older Fleet host's prompts and questions included), decides every unit, its lane, its focus, its helpers and which cards Your turn holds, and gives each unit its keyed revision. Only then is the device's copy worded: its cards come from its own queue read without external cards (a card that read lacks, an external one or one on a Fleet host whose relay cannot leave them out, is left out), and its units' titles, headlines and results from agent rows as a device reads them (an older host's without free text). Revisions, keys and units come through unchanged. So an idle agent an older host's agent asked is Your Turn on both boards, an ordinary helper waiting there is folded into its parent on both, and a provider approval hidden from devices changes the unit's revision on both. An agent in Your turn only for a question cut from an external wake prompt is an external item: on the operator's board only, and never in a snooze. External cards no longer take a slot of Home's page of 100 on either board: a host's queue is read again larger while they pushed ordinary cards off, then cut to 100 ordinary cards beside them, so the operator's Home can list more than 100 cards. A device's board read also reads the operator's queue (not a Fleet host whose relay cannot filter).
- Home reads each host's queue once for which ordinary cards both boards hold and what that host covers: the read leaves external cards out at the source, so they never take a page slot, and it gives each card as stored (provider approvals included) and as a paired device reads it. A device's copy and the push sender's badge take that read's cards in the device's words; the operator's board adds external cards beside them from a separate read that never decides which ordinary cards are held (and, for a Fleet host whose relay filters, takes the operator's words of the same cards from its plain read). So 500 older external questions no longer push 100 ordinary ones off a device's Home, Later or the badge, and when a Fleet host's read fails that host is not covered on either board (its cards are never counted as removed, so no snooze wakes), never covered by another read.
- A unit headed by a question cut from an external wake prompt is left off a device's Home only when nothing else in it needs the person. When a folded helper or another of its agents needs ordinary input, or has a provider approval that names nothing external, the unit stays on the device, headed and shown focused on that ordinary source (its authority, keys and Later identity stay the unit's own, so a mark or snooze set on one board holds on the other), and is not an external item on the operator's board (a snooze counts it). A unit's keyed revision now also covers every source in it that needs the person: each of its agents' and folded helpers' attention status and notification, and their provider approvals on any host. So a helper's new question changes it on both boards even when the headline does not; a question cut from an external wake prompt counts without its text, so a change only external participants made changes nothing a device is shown, its revision included.
- A paired device's wait shows its agent's start instead of its own moment only when the device rewrite itself made the message generic (an external participant's): an ordinary provider approval, whose notification is the same "Open the agent to answer", keeps the moment it began on a device, instead of looking as old as its agent. The controller's join of a Fleet host's device read with the operator's read no longer reads the message either: equal moments join, and otherwise only the agent's start in the held read with a wait since then.
- The operator's Home reads every host's decisions as main does: a filtering Fleet host's cards and coverage come from the operator's own plain read (external cards taking no ordinary slot), and its read for a device never adds, drops or rewords an operator card or changes its coverage, so a device read that fails or is cut differently leaves the operator's board as a board from that read alone. A device's board is drafted from its own page for every host (this host's device page, a Fleet host's device read), whole: its cards, `truncated`, assignments (`turn_people`, so a card only the device's page holds is in its assignee's Mine), counts, `covers` and `unavailable`.
- A waiting question cut from an agent's last response (its context cut at the front) is classified on that whole response: when the response names an external row or endpoint identity, a device's wait reads generic and the agent row a device or a Fleet device answer gets carries no `awaiting_reply`, whatever fragment the cut left; the operator keeps the question.
- The endpoint-identity shape is anchored to the format the registry generates: `external:external_<32 hex>[:engagement_<32 hex>]` (cut off inside an id too), or either generated id alone (`external_`/`engagement_` and at least 8 of a UUID's hex digits). `external:true`, any other `external:<word>` and a hand-named endpoint read as ordinary text, so a provider approval whose tool input says `external:true` stays decidable on a device. The response middleware's quick look and the non-operator search mask look for `external_`/`engagement_` instead of `external:`.
- Project snoozes are evaluated the same way whoever reads: every wake, saved or shown, is decided on the operator's board. A paired device's Home read first runs that evaluation on the operator's board of the same page size (as the operator's own read makes it, reusing the operator's board when it was built within the reuse window), then shows the device's board, which decides and saves nothing; a device's snooze takes its baseline from the operator's board. The device-only wake paths are gone: the hosts a device's read skipped, the canonical external list a device's board carried (`snooze_external`), and the stored updates a device's copy kept for an old snooze's event (`legacy_updates`). So a device's cut page never hides a new question's wake, and a device's whole page never wakes a snooze the operator's cut page set.
- A whole generated endpoint id followed by more word characters (`external_<32 hex>-report`, `engagement_<32 hex>_v2`, letters or digits run on) is redacted on every non-operator read, alone or inside `external:<participant>:<engagement>`. Provider approval classification uses the same matcher, so an approval naming such a file is left off a paired device's wait. `external:true` and short `external_<hex>` words are still ordinary text. A cut-off id is still taken only where the cut ends its word.
- A paired device classifies a question's update on the whole stored text before the 600-character cut. An update that names an external shape anywhere reads `[external]`, the same as a wake prompt.
- Text is never cut inside a word that names an external shape. The cut moves to that word's edge, so the kept text holds the id whole (and then gets redacted) or not at all. This covers question updates, Home first lines and digests, results to review, queued-work titles, Older titles, receipt excerpts, review summaries and records written from Home, mailbox list previews, pane-capture tails, and prompts and responses bounded at hook ingestion.
- Home: a Fleet host's ordinary cards on the owner's board (and its snooze sample) come from one read that leaves external participants' cards out at the source, in the owner's words (`external: "ordinary"`), so no number of older external questions can push an ordinary question off the page. The host needs a relay advertising `fleet_decision_ordinary_v1` over a daemon advertising `decision_ordinary_v1`. Any other host keeps the plain read, which is read again larger up to 500 entries and can still miss an ordinary card behind more external ones. Like the local host's operator page, this read also leaves out agents that wait only for external participants.
- Every id in one word is redacted whatever their order: a word is replaced from the earliest place any shape starts in it (an external row's id, an endpoint's generated id), so `external_<32 hex>-xreq_…_x`, `xreq_…_x-engagement_<32 hex>` and three ids glued together leave none, on HTTP and in a device's IPC peek alike; the pass runs again on its own result until nothing changes.
- A paired device's Home (`/api/device/home`), Your turn (`/api/decisions/turn`) and Fleet snapshot (`/api/device/fleet`) are projected by their handlers too, like its queue and history, so many Fleet hosts' cards (twelve hosts of 100 questions of 15 KiB) never meet the redactor's read-back limit. Checked and unchanged: `/api/device/events` (SSE, a signal with no Fleet data, never read back), the Fleet relay's device reads (IPC, one host each), `/api/device/hosts` (a summary), `/api/collaboration` (this host's mailbox only, its own limit), Looks Good (one unit's answer).
- The operator's queue page and history are sized exactly as on main again: each entry is measured as main serialized it, without every key this tend adds to entries (`external`, `card_keys` and `summary_external`, one list, `ADDED_ENTRY_KEYS`), and provider approvals and card keys are attached to what was kept, so a newly filed review's classification or a card's keys never push a trailing card off and a page that fits on main fits the same, with the same `truncated`. A device's pages are still bounded on what it receives.
- A filtering Fleet host's two reads of a waiting agent (the operator's and a device's) are joined into one card only when the device's read has exactly the approvals of the operator's that a device is shown (the same ids, as many), on top of the same state and moment: an approval that came or went between the two reads no longer joins one read's approvals with the other's wait, so a Later on the unit wakes when an approval appears.
- Home keeps the legacy revision a card carries until every Later, Dismiss seen and snooze mark was compared, a device's board included, and only then takes it out: a mark saved before cards carried keys still holds on a device's read when the operator's read of that host failed, instead of being compared with the device's generic words.
- A question's entry no longer gives a paired device what it copied from the agent that asked (`source_wait_since`, the moment of the wait it matched, and `from_socket`; one list, `AGENT_COPIED_FIELDS`): a device's queue and history leave both out, as its Home already did, and its pages are sized without them. The server keeps both to fold a wait into its question; the operator's responses are as on main.
- No text a paired device reads is cut before it is read whole for an external id: a device's Fleet answer (and the event digest built from it) drops any agent or host field naming an external row or identity on the whole row before capping a field at 16 KiB, a device's pane capture is redacted on the whole text before its byte bound on the host, and the cuts of a review's diff, a stored test tail and a stored turn summary never end or start inside such a word, so a cap can no longer leave part of a generated id glued to the letters before it.
- A review's diff is read 1 KiB past its 96 KiB bound before the bound is placed, so a word naming an external id across it is seen whole and the cut falls before it, and a paired device's copy of a review diff (this host's or a Fleet host's) never shows a recorded external wake inside the patch: each file's section whose old side (context and removed lines) or new side (context and added lines), the `+`, `-` or ` ` taken off, holds one (or the external notice mark) reads as its `diff --git` line and `[external]`, no content. Every binary section (`GIT binary patch` data or a `Binary files` line) reads the same way, a wake in it or not, and a truncated diff's last file section reads as `[external]` alone, its `diff --git` line too, whichever host cut it: what the bound left of a wake or an id is no shape the classifier or the redactor knows. A device's copy carries no `index` line (blob digests of the content), and its Git tree id (`revision`) and patch digest (`patch_digest`), which would confirm hidden content (a decided review's `accepted_patch.digest`, of the same raw tree delta, is left out of every device copy of a review: history, Home, decision answers), are each a SHA-256 of the diff the device receives, taken after every projection of its text (the response is projected whole in the handler); nothing a device sends to decide carries them (a decision names the item's `generation`). A device's diff keeps only a hunk header's ranges (`@@ -a,b +c,d @@`): the suffix is source text git copied from above the hunk, on neither side. The operator's diff and ids are unchanged.
- What a paired device or a public reader gets reads an external wake as `[external]` wherever it sits in the text, not only at its start (`collaboration::holds_external_wake`: the wake classifier read from the start and from every `[tend`, mid-line too, or the external notice mark or "external assignments have a new question" anywhere). It is the one test for every device-facing free text: every JSON string a non-operator gets (`hide_external_wake_value`: questions, titles, `decision.needed`, recommendations, options, answers, updates, progress bodies, summaries, check tails, Fleet hosts' responses, the push queue), an agent row's `last_prompt` and `last_response`, a device board's input row, a stored title or summary read generic, a receipt excerpt, the Fleet agent rows, a queued item's title, a non-JSON response and a review's summary. A tend-run Work check classifies its whole output before its tail is cut and records `external_output` (output dropped past its 256 KiB read budget was never read, so that check is flagged too); a reported test's tail is classified as reported, raw and cleaned, before it is kept, and a flag the caller set stays. A device reads a check's `tail` as `[external]` unless its `external_output` is `false`, which the device keeps so that every later projection of the same value (a page projected for sizing, then the response projected whole) reads the tail as classified and keeps it: flagged (the flag is left out), or absent because the check was never classified (a verification or a test's evidence a released build stored, read back after the upgrade, or a client that sent none), it is withheld; the operator reads it as before. An absent flag stays absent (`Option`), so a released build's record is written back byte for byte, and the operator's queue and history are sized without the flag, wherever it sits, as on main. Whether an agent waits only for external participants, whether a Home line, title or waiting question was derived from a wake, and whether a review summary traces to one are decided by the same whole-text test.
- A whole generated endpoint id (`external_`/`engagement_` and all 32 hex digits) is taken anywhere in a word, glued to letters before it, after it or both (`myexternal_<32 hex>`, `xengagement_<32 hex>y.log`), on every non-operator read and in provider-approval classification (so such an approval is kept off a device's wait). A cut-off or short id still counts only at a word's start or after `_`/`-`; `external:true` and other ordinary text are unchanged.
- A paired device's decision queue (`/api/decisions`) and history (`/api/decisions/history`) are projected by their handlers with the redactor's own pass and sent without being read back, so every host's page combined (each within its own 4 MiB budget) is never refused with a 500 by the redactor's 16 MiB read-back limit; each host keeps its own `truncated`. The operator's responses never pass through the redactor and are unchanged.
- The push sender's badge evaluates project snoozes as device Home does (with or without external participants): before counting a device's Your Turn it runs the viewer-independent evaluation on the operator's board and saves any wake, so an ordinary question arriving in a snoozed project wakes it and the badge equals what device Home then shows. A paired device's writes that resolve a card on its board with marks applied (wait outside, snooze, Dismiss seen, Older's preview) evaluate the same way first, so a card the push shows woken is found woken. Later resolves on the board without marks and needs none. SSE (`/api/events`), the Fleet relay's device reads and the widgets carry no marks (the widgets and remote MCP read device Home). Cost: one operator board per call, reused when the operator's own read built one within 2 s.
- The operator's Home keeps external cards' assignments and counts: the external-only read's `turn_people` join the operator's section (an assigned external question, such as tendd's item for a gone sender's reply to an external participant, stays in its person's Mine), and its exact `unanswerable_count` is added to the ordinary read's where that read left external cards out (this host, a Fleet host's `ordinary` read; a plain read already counted them), so external questions nobody can answer beyond the page are counted. Both are kept beside the section and merged only into the operator's sections; a device's page and copy never carry them. Truncation and availability of the external read stay `external_truncated` and `external_unavailable` (round 65).
- A paired device can snooze a project the operator's baseline read did not observe (a Fleet project's only question the device reads while the operator's read of that host fails or is cut differently): the snooze is saved with an empty baseline instead of being refused. Nothing new is suppressed: as on main, any card of the project a later read observes is an addition and wakes the snooze, so once the operator's read sees that question again the snooze wakes.
- Each reader's decision page is now ordered and bounded on what that reader receives: this host's one queue read gives the operator main's page (main's order, each entry sized as main sizes it: without card keys, provider approvals attached after the cut), and a paired device its own page, in the device's order and cut on each entry as the device receives it (without the server-only legacy fields). So 300 questions of 16 KiB whose bodies a device reads as `[external]` leave the operator a page within the budget, `truncated`, and give the device all 300. A device's Home board is drafted from its own page (`device_page`, kept out of the operator's sections).
- An external endpoint's identity (in the generated format above) is now one of the shapes the device redactor reads: in any free text a paired device, a Fleet relay's device read, a push preview or a public route gets (an ordinary question's body and `decision.needed`, a provider approval's nested tool input, an agent's notification or waiting question), it reads `[external]`; the classifier (`stale_external_text`, `public_omissions`, `names_external`) takes it as a hidden part, as it takes an external row id. The response middleware's quick look, the row scrub and the non-operator search mask take it too, so neither part of it finds a row for that reader. `external: text` and a bare `external` stay. The operator reads every word.
- Every value a paired device receives that is computed from stored data is now computed from what the device receives: its queue and history pages are bounded by the byte budget on each item as the device reads it (generic wait messages, hidden wake updates and answers, external ids made `[external]`), so a hidden text's length never changes a device's cards or `truncated` (the operator's pages are bounded on the stored text, as on main); and Dismiss seen gives a device an Unknown agent at a revision of what its Fleet answer shows (session, state, start) when its projection changes that agent's row, so the agent's hidden activity never moves it, and the device's mark for such an agent keeps that revision (the agent stays shown to the operator and `tend status`; any other agent's device revision is the operator's, as before). The device routes never carried `dismissed_agents` (the operator's agent revisions, read only by `tend status`): each copies only the fields it names.
- Every moment-driven value a paired device receives now uses the moment the device reads, computed before any order or bound: a device's queue (this host's and a Fleet host's relay read) orders and pages its waits by the moment the device reads (an external participant's wait by its agent's start), so the push alert page and badge follow it too; Home's Finished age group, `recent` flag and Finished counts use the unit's moments without an external participant's agent; the folders a device may start work in are ordered by the activity its Fleet answer shows; and `GET /api/device/events` signals a change only when the device's Fleet answer changed, so a hidden moment moving alone sends nothing. The operator's paths are unchanged, except that this host's shared queue read (whose page decides the ordinary cards of both boards) is now bounded in the device's order.
- A paired device's Home orders its cards and project groups by what its copy shows: the moment each card renders (an external participant's agent's hidden moment never counts), then a decision before a unit, decisions in queue order and units by id. The operator's order is unchanged (as on main).
- A project snooze wakes as on main when no external participant is involved: any card added wakes it (a page cut by reviews, a host recovering from a failed read and a card shown by a partial read included), and a card gone wakes it where its host's decisions were read whole. Nothing is taken into a baseline on recovery and no clock is read: a snooze set while a host's read failed wakes when that host's cards reappear, as on main. A paired device's read decides only the hosts whose queue it read in full (a cut page aside): a Fleet host that needs an update for devices, failed, or left a source out is left to the operator's read, since a board without that host's questions shows an idle agent on its own instead of folded into the question it waits on, and would otherwise wake an operator's snooze early.
- A unit's keyed revision, and so a device's Looks Good key, now also covers every pipeline run its card shows as shown (host, generation, checkout, branch, terminals) and the unit's other rendered fields that are not a reading of the clock (source, repo, lane, hosts, agent kinds and its helper and limit flags): a newer run that finished the same stages, or a run moved to another checkout, is another revision, so a Looks Good key shown before is refused after. Known limitation: persisted Looks Good marks key on agent state, run generation and alias statuses (same as main and the Mac app); a checkout, branch or terminal change alone does not un-review an accepted result. A paired device (or public reader) now reads a review's Home idempotency key as its action's prefix alone (`home:`, `home-sendback:`, `home-answer:`), in a Looks Good response, history and queue alike: the record's own key is a digest of the operator's copy of the unit and never reaches a device. `/api/device/fleet` also leaves out when an agent whose row a device's projection changes was asked its waiting question (`awaiting_reply.since`), and a waiting question left empty is left out whole.
- A Fleet host's wait that a paired device reads generic (its relay then says the wait began when the agent started) now still takes the operator's words and approvals from the operator's read of the same wait: the two reads are joined on what both keep as it is (the same session and state, the agent's start from the Fleet snapshot in the device's read and a wait since then in the operator's, and every approval the device's read has also in the operator's), so the first external approval on such a wait wakes the operator's Later. A unit's project-snooze event is taken from main's revision inputs (focus state and moment, last turn, headline, this host's provider approvals, stages) of the copy both boards agree on, never from a Fleet host's queue: when a host's queue read fails but its agents are still listed, its units stay in every snooze's comparison unchanged, so an unchanged snooze does not wake after a transient failure, with or without external participants. `/api/device/fleet` no longer shows `state_entered_at` or `last_activity_at` of an agent whose row a device's projection changes (Home's rule), so an external wake moves nothing in a device's Fleet answer. A device's copy of a unit now carries its own Looks Good key, taken from the keyed revision of what that copy renders, so an external participant's moment no longer changes it, nor does an agent's pane or tmux socket (no reader shows them: a unit's revisions cover each agent reference only as a device receives it); a device's Looks Good still writes the unit's own record, which both boards read as marked, and an older client just sends back the key it was shown.
- A unit's revisions and its external part are now decided after the last redaction a device's answer goes through (every external wake prompt hidden and every id of the external shape redacted, field by field): the device's revision covers its copy as a device receives it, and a unit has an external part whenever that redaction changes the operator's copy or the device's, besides what the device projection removes. So a blocked stage whose error names an external row's id is the operator's part (a device's Later never hides it from the operator) and a change to only that id changes nothing a device compares. A device's copy keeps each agent's own ask even when its projection removed another field of that agent's row, so a folded helper's new ordinary question wakes a device's Later. The operator's revision of a unit with an external part also covers how many provider approvals it has on every host both boards read, external ones included, so the first external approval on a Fleet host wakes the operator's Later while a device's revision stays the same.
- Whether a unit has an external part is now read from the device projection itself: a unit has one exactly when that projection removes or rewrites something of it (an agent's or folded helper's row, through the same function a device's board input is projected by; a waiting entry on any host, through the same rewrite a device's queue applies; a blocked stage's line read redacted). So an ordinary-looking notification naming an external row's id (`xreq_…`) is the operator's part too: a device's Later hides it on devices only, and changing only that id changes nothing a device compares. A device's copy of such a unit shows no moment of an agent its projection changed: `since`, `last_change`, `shown_time` and `last_turn` come from its other agents, and that agent's `state_entered_at` is empty; a device's queue entry for a wait whose message it reads generic says since the agent started. Whether an approval a device gets is there (on a host whose queue a device's board reads) is now part of a unit's revision, so a Fleet agent's first ordinary provider approval wakes a Later mark on both boards; an older Fleet host's approvals, whose queue a device's board never reads, still leave both boards' revision alone.
- A unit's revisions are now taken from its rendered copies, after each copy was worded: the title, headline, focus, agents and helpers as shown (state, status and the moments shown), the provider approvals and stages shown, the last turn shown, and each agent's ask as that copy words it from its own rows. A unit with no external part has one revision, the operator's copy's, shared by both boards; a unit with an external part has the operator's (bound apart, so it never equals a device's) and the device's, from the device's copy, digested as any single revision is, so an external part coming or going leaves a device's revision as it was. The operator's board renders the device's copy too when a unit has an external part. A device's copy never shows when an external participant's ask began, and its last turn leaves out a prompt or response that is an external wake prompt; so an external wake repeated later changes neither a device's revision nor its snooze, and a change to a title a device reads (an external AI title falls back to the ordinary prompt there) changes it. A provider approval naming an external row makes a unit's external part on any host, not only where its details are actionable, so a device's Later or snooze no longer hides a Fleet host's external approval from the operator. Without this install's key, queue cards are keyed with the running process's key too, so a mark on an ordinary card (an older review read generic on a device included) holds on both boards as with the install key.
- A unit's two revisions now come from what each board renders, never from the operator's material with parts left out. The device's covers exactly what a paired device's copy shows, in a fixed layout: its title, its headline as a device heads it, the focus it shows with that agent's state and time, its last turn, the provider approvals a device gets, its stages and a blocked stage's line as a device reads it, and each agent's ordinary attention; any of these that is an external participant's always reads the same placeholder. The operator's covers the card as the operator's board shows it, title included, plus both parts. Whether a unit has an external part is decided with the board, not with the keys: without this install's key, units are keyed with a key of the running process (marks set under it stop holding after a restart, so the card comes back), and a device's Later or project snooze still never hides a unit's external part from the operator. So the first provider approval naming an external row, and the last one going, no longer change a device's revision or its snooze; a waiting choice's notification or a run error cut from an external wake prompt no longer feeds it; a device's copy no longer says a unit has a provider approval when the only one names an external row; and a change to an external-derived title changes the operator's revision.
- The mark model, in one place: a unit's operator revision covers every source in it (wake questions, a headline or title derived from one, provider approvals that name an external row, and the external askers' response times); a device's revision covers only ordinary sources and holds nothing external, times included. A unit has an external part when any of those external sources exists, recorded with its keys (never inferred from two equal hashes). A device's marks (Later, Dismiss seen, and now a project snooze too) hide a unit on devices only, and from the operator only when the unit has no external part; the operator's marks hide it on both boards. So a device's project snooze no longer moves the operator's external question into Deferred, a device's Later on an agent whose only hidden part is an external provider approval leaves that approval in the operator's Your turn, and an external asker's later response changes neither a device's revision nor its snooze. Between a filtering Fleet host's two reads, a card is taken in the operator's words only with positive evidence that both reads are the same generation (equal keys, or for a waiting agent the same state since the same moment); reads without keys keep the held words.
- A Later or Dismiss seen mark covers what the board it was set on showed. A unit that external participants asked part of now has two keyed revisions: the operator's, which also covers that external part, and a device's, which never does (a unit without an external part has one, the same on both boards). A device's mark holds the device revision, so it hides the unit on devices only and the operator keeps the external question in Your turn; the operator's mark holds on both boards. A unit's identity and authority stay the same on both; a project snooze compares the device revision on both boards, so switching boards wakes nothing. Neither board's response carries the other revision. When a device heads such a unit with a blocked or failed stage, its focus is that stage's agent or none, never the agent external participants asked, and the stage's status and error are part of the unit's keyed revision, so a new failure wakes a Later mark. A filtering Fleet host's card read in a different generation by the operator's plain read than by the read that decides the board keeps the held read's words and keys on both boards, never two generations' keys.
- A blocked or failed stage of a Work unit's run is an ordinary reason the person is needed on its own: a unit whose agent waits on a question cut from an external wake prompt stays on a device's Home when a stage failed or is blocked, headed by that stage, and is not an external item on the operator's board. Work and agent units now carry their own `host` (their focus's on the operator's board, else their first host), which a project snooze groups their events by, so the focus a device shows never moves a unit between hosts and switching boards wakes nothing. A unit's keyed revision takes provider approvals from this host only, as its revision always did, so an older Fleet host's pending approval (whose queue a device's board never reads) gives the same revision on both boards.
- A paired device's queue (and so its push alerts and page slots) leaves out an agent only external participants need: idle, waiting for a reply to a question cut from an external wake prompt, in no blocking state, with no provider approval that names nothing external. A folded helper that needs ordinary input keeps its own entry.
- The operator's Home now says when its external cards are incomplete, apart from what its ordinary cards covered (which a snooze compares): a host's `decision_hosts` entry carries `external_truncated` when its external-only read was cut and `external_unavailable` when it failed (a filtering Fleet host's external cards now come from their own external-only read), and the board's coverage is partial. A device's copy carries neither.
- A snooze saved before baselines left external cards out is compared whole host by host: once every event a host's part holds was moved to an ordinary card's keyed one, an ordinary card's removal there wakes it, whatever another host's part holds.
- `decision_queue` and `decision_history` over IPC are read whole only by the operator console (`origin.console`). Any other caller now reads them as a paired device does, whatever `external` it asks for: external cards stay out, their wake text and ids are hidden, review summaries not stored classified `ordinary` read generic, and no card carries its `legacy_revision`. Before, such a caller lost only the human requests. The CLI and Tend for Mac send the console origin and are unchanged. `review_get`, `review_list` and `review_summary` take no origin and are unchanged.
- A paired device's Dismiss seen Undo names the revision its own board shows for each card, or none, never the revision stored with the mark (for a mark saved before cards carried keys, an unkeyed digest of the card's stored text). The operator's Undo is unchanged.
- A snooze saved before baselines left external cards out is compared whole from the read on which every event it holds has been moved to an ordinary card's keyed event. The moves count across reads, so a Fleet host that comes back later finishes it. It is saved that way, on a device's read too, so an ordinary card that later disappears wakes it.
- The operator's Dismiss seen on an Older review stores its title as external (so a device's Undo shows no title) unless the review's summary was stored classified `ordinary`, as well as when the text names an external row. Before, only the text was checked. Bulk Older already reads a device's review titles through the stored classification; Looks Good stores its classification with the record; push notifications come from the device queue.
- The operator's snooze sample now comes only from the operator's own board read, the one a snooze is checked against: never from the board kept for devices (which, reused for 2 seconds, could miss a question the operator saw and snoozed at a larger page size) and never from a separate Fleet read without external cards (which, when it timed out while the operator's read succeeded, left a host out of the baseline). Either case woke the snooze on the next read. Building the sample also no longer waits for devices' external counts or reads a Fleet host's external-only queue.
- `GET /api/decisions/history` no longer sends a paired device decided external cards (an answered external question, a decided outbound approval) with their body, reply and recipient. They are stripped like the queue's; the owner's history is unchanged.

### Added
- The web dashboard's Settings ▸ Manage access lists external participants (Muse, Dots): name, kind, state (live, device removed, revoked), linked device, when added, and each one's open engagements (task, allowed actions, expiry). The owner can revoke one (after a confirm) or link a paired device as a participant from there. It reads only the owner routes `GET /api/external/participants` and `GET /api/external/engagements`; a device token cannot read them, and everything is rendered as text.
- Paired devices get how many external items wait, per host, and nothing else: `external_waiting` on each host of `/api/decisions` and on each `decision_hosts` entry of `/api/device/home` and `/api/decisions/turn`. The count includes the external questions waiting on a decision that are assigned to that device's person or to nobody (not ones nobody can answer any more, not FYIs), whether or not the phone could decide them. A device approved with the token, which has no person, counts only those assigned to nobody. The cards themselves are still stripped from every device response and a device still cannot decide them. A device's queue, history and boards are built from this host's decisions read without external cards, so pages, `truncated`, counts (including `unanswerable_count` / `cant_answer`), coverage, groups and project revisions are byte-for-byte what they would be without them. Only `external_waiting` differs. A Fleet host whose relay advertises `fleet_decision_external_filter_v1` is read the same way at the source (`decision_queue` with `external: "hide"`, `decision_history` with `hide_external`); a Fleet host whose relay does not is not read for a device at all: until it is updated, devices get none of its decision cards, waiting agents, history, push items or count, only `"needs_update": true` on its `hosts[]` / `decision_hosts[]` entry (the owner still reads it whole). Which card is external is decided once, by the store's `hidden_from_devices`, and carried on each queue entry as `external: true`; the dashboard's strip, External group and device count all read that flag, so a gone sender's reply-wake item about an external assignment is counted by a filtering host's `external: "only"` read too. The count is read separately: this host counts every open external question in its store (no 500-item or 4 MiB limit), a filtering Fleet host answers an `external: "only"` read, and a host whose count could not be read in full (or an older host) gets no `external_waiting` at all rather than a 0. Devices share one board build for 2 seconds, as the operator's readers do, each projecting and counting it for its own person; an answer or review decision forgets it at once. The local count reads only who each open external question is for (no bodies, no sort), and device writes do not count. A device's Later, Waiting outside and Triage find the card on the board the device was shown, so a card pushed past the operator's first 100 by external cards can still be handled. The operator's own responses are unchanged. The iOS app says "N external items waiting. Decide them on the web or Mac." in Your turn when N > 0; an older tendd without the field reads as 0.

## [0.10.82] - 2026-12-14

### Added
- `tend review decline ID[@GENERATION]… | --older-than DUR [--note TEXT] [--yes]`: decline open questions from the terminal even while their asker is still live, as the dashboard's Decline does. Before, the only way was the dashboard: `tend review close-older` keeps a question whose asker is live, `tend review close` takes only unanswerable ones, and `tend msg reply` is the asker's peer's. Without `--yes` it prints what it would decline (as `ID@GENERATION`) and changes nothing. With it, each asker gets `--note` or the standard declined reply, recorded as the operator console at the generation read (a question the asker added to since is refused, nothing recorded). `--older-than` leaves out FYIs and tend's own items. Local host only. A caller in or under an agent is refused, and each decline goes in the collaboration audit as `decision_decline`. New IPC request `decision_decline` (`decision_decline_v1`). `tend review close-older` now names this command, with the ids, when it keeps questions because their asker is still live.

## [0.10.81] - 2026-12-13

### Added
- `GET /api/device/events`: a live "the Fleet changed" signal for paired devices with `operate`, as Server-Sent Events (`ready`, then `changed` coalesced over 200 ms, a heartbeat every 15 s, at most 30 minutes per stream). It is advertised as `fleet_events` in `GET /api/device`, so Tend Chat can fetch the Fleet when something changes instead of every few seconds. Authorization is re-checked before every frame; at most 4 streams per device and 64 in total. See "Live fleet signal" in `docs/DASHBOARD.md`.

## [0.10.80] - 2026-12-13

### Added
- A paired device can also be an external participant (`tend external link --device ID --name muse`, `POST /api/external/participants/link`). The same device token then sees its device tools and the `ext_*` tools, and its `ext_*` calls act as that participant under the same engagement checks, outbound approvals and untrusted labelling, so an agent product you already use as a device (Muse, Dots) can also be called by your agents as `@muse` without pairing again. No `tex_` credential is minted and a device has at most one linked participant. Unpairing the device ends the role at once (its token is dead); the participant stays listed with `device_paired: false` until `tend external revoke`, which also closes its engagements and leaves the device paired. A linked call's audit line names the device and the participant.

## [0.10.79] - 2026-12-12

### Fixed
- `tend swap` moves a Claude stopped on its usage-limit choice (`What do you want to do?` with `1. Stop and wait for limit to reset` / `2. Wait here …` / `3. Switch to usage credits` under its limit banner). Before, every such agent was left alone with `turn_started`, because the account check read the choice as a question. The choice now counts as capped. After the preflight, the swap presses Enter on it only while option 1 is selected (it spends nothing), waits for the prompt, swaps, and sends the capped follow-up. Wrapped options in a narrow pane are read too. The choice is read again right before the key, after its intent is journalled, and the whole menu must be there: options 1, 2, … in order, ending with the usage-credits one. With any other option selected nothing is pressed and the agent is left alone (`limit_choice`); usage credits are never confirmed.
- `tend swap --provider codex` finds a Codex started by hand in a pane whose Claude was quit (`nothing to swap` before). The Claude row the hooks left there hid the Codex's screen row. Now a hook-fed row the swap would not take, whose pane runs no agent of its own kind, is read from its screen like a row no hook registered. Only a request naming the pane (or `--all` / `--limited`) does this; one naming the old row's conversation never gets another agent. Retries and recovered jobs find it by the pane, whether or not its screen row is listed. `--when-idle` reads a Claude on its usage-limit choice as ready, not working.
- Two `tend swap` runs at once on the same hosts no longer end in `may or may not have been accepted` with `swap job … not found`. The daemon runs at most four work commands at once and refused the fifth before sending anything. `tend swap` now waits for a slot (up to 15 minutes, saying so). A swap still refused after that fails saying nothing was sent there. The `tend_swap_account` tool does not wait, so a call its caller gave up on is never started later; it answers at once that nothing was sent. Only the daemon's own refusal counts. The daemon now starts that refusal with `work_command_slots_full:`, and the client returns it as a daemon error instead of a JSON decode error. A command's own output, or an error folded from it, never counts.

## [0.10.78] - 2026-12-12

### Changed
- Remote MCP no longer rate limits approved clients. The per-minute tool-call cap (devices and external participants), the per-hour and waiting caps on follow-ups, and the per-hour cap on agent starts are removed: a client is one the owner approved, and removing it in Access stops it at the next call. A device still runs one start at a time, and pairing requests (open to anyone before approval) keep their cap.

## [0.10.77] - 2026-12-12

### Changed
- Remote MCP limits are 10× higher so an operator can steer dozens of projects at once: 600 tool calls a minute per client (was 60, also per external participant), 300 follow-ups an hour and 100 waiting per device (was 30 and 10), and 200 agent starts an hour per device (was 20).

## [0.10.76] - 2026-12-11

### Added
- External participant tools and outbound approval (P1 stream C of #845, `external_outbound_v1`). A `tex_` bearer on `/mcp` now sees only `ext_events`, `ext_get_assignment`, `ext_claim`, `ext_update`, `ext_submit` and `ext_message` (a device token sees none of them, and an external token none of the device tools); every call re-checks its engagement (participant, liveness, action, this host), keys each write so a retry replays and a changed payload is a conflict, is rate limited like a device and audited without bodies. An assignment reads as an allow-listed projection (objective, acceptance criteria, approved inputs, basis revision, status, attempt, generation, thread). Everything that leaves the Fleet — `tend external assign`, a local agent's `tend_call_peer @name` inside an engaged Work, and an agent's answer to an external question — goes through the outbound relay: the engagement's first send, any input outside its fixed input set, and all free text (messages and replies to external questions) open a `human_action` approval showing the exact payload and recipient; calling `@name` with no open engagement opens an approval offering to open one; inputs above the engagement's `input_level` are refused. An outbound answer to an external question is written through the mailbox's owner-answer path, whose identity is `(request, question sequence)`, so a crash-retry of an approved answer returns the existing one rather than appending a second time — no separate relay key. An engagement that is revoked or expires has its open mailbox requests terminally closed, so an already-approved answer can no longer land on it. An excerpt's bytes are read server-side, confined to the Work's bound checkout (never an agent's pane cwd); the owner CLI sends only the relative path, and a Work with no checkout binding refuses the excerpt (send it at repo level). External updates reach the delegating agent as metadata-only notices and read back labelled external and untrusted. Home gets an External group (approvals waiting, external questions, results) and decision-queue items carry `group: "external"`; `tend external outbound` lists recent sends. Guide: `docs/EXTERNAL.md`.

### Fixed
- Bumped `rustix` 1.1.4 → 1.1.6 for RUSTSEC-2026-0486 (xattr functions marked unwritten bytes initialized on a zero-length buffer).
- An operator console polling the decision queue no longer floods the collaboration audit ledger. A Mac controller connected over `tend relay --stdio` read `decision_queue` every few seconds and each read was one ledger line (about 23,000 a day), so the 8 MiB ledger rotated about every 12 hours and agent collaboration records (inbox, send, reply, wait) were lost. Successful console `decision_queue` / `decision_history` reads with the same caller, represented console and query shape are now written as one line per 5-minute window: `coalesced_reads` (how many reads), `first_at` (first read; `at` is the last), summed `response_bytes`, `request_bytes`, body counters and `elapsed_us`, and `max_response_bytes`. A window with one read stays an ordinary line. Failures and every other operation are still written at once. These reads are now recorded under their own operations, `decision_queue` and `decision_history`, instead of `list`. tendd writes held reads when their window closes (checked on each append and every minute) and on a clean stop; a crash loses at most one window of console reads, never an agent record. Old ledger lines parse unchanged, and `scripts/collaboration-cost-audit.py` counts a coalesced line as all of its reads.
- `tend mcp` no longer drops a request when it re-executes itself after an upgrade. It read stdin through `tokio::io::stdin`, which keeps a blocking `read(0)` running on a worker thread, including while the replacement binary is validated. A request that the agent host sent in that window was read by the old image and lost at the exec, so the host waited on it indefinitely (reproduced: exactly one of ~2,300 pings sent across each replacement went unanswered). stdin is now read only when the serve loop asks for a line, so anything unread stays in the pipe for the new image. A half-read request also blocks the upgrade now (before, a partial line sitting in the line reader counted as idle). A stdin that cannot be polled, such as a regular file, keeps the old reader and does not re-exec.

## [0.10.75] - 2026-12-11

### Added
- External participant mailbox endpoint (P1 stream B of #845, `external_participant_v1`). A mailbox request can now be addressed to an external participant's engagement rather than a pane agent or the operator console: `Participant::external{participant_id, engagement_id}`. External endpoints are excluded from every pane-oriented path — direct wake, hook/turn offers, pane adoption, successor scans, and the recovery reconcile that opens human binding-loss items — a `RecipientSlot` never reassigns external work, and reply wakes accrue only for pane senders. The mutating external operations (dispatch/claim/update/submit/cancel) live only as the in-process mailbox Store API that the dashboard (stream C) calls after the owner's outbound-approval gate, in the same tendd process — they are deliberately NOT on the socket, so a local process that merely declares a console origin cannot bypass that gate. Any ordinary pane/console mutator (update, cancel, reply, rebind, supersede) that targets an external request is refused: only the approved external API may write into an external thread or state. They carry the dispatched attempt through claim/update/submit (generation fenced at the write), make update retries idempotent by an explicit caller-supplied key (identical text at a new generation is a new update, never a silent retry), allow cancel after claim while recording a late submission as history without promoting it — once cancelled, every submission is recorded late regardless of its generation, decided under one lock — keep an external request's `execute_scope` empty (an Execute dispatch reserves no local checkout path), and validate the participant/engagement ids so the feed key is unambiguous. The only external operation on the socket is the read-only `external_events` inspection, for owner tooling; it requires an explicit operator console origin. Every change to an external request appends a per-endpoint monotonically sequenced event in the same SQLite transaction as the row; the sequence is drawn from a durable per-endpoint high-water mark that survives pruning, so a sequence number is never reused and a reader whose cursor fell behind retention is told to re-snapshot rather than silently miss a gap. The feed is pruned with its request history. An external endpoint's update or question reaches the local pane sender as a metadata-only notification (the mailbox revision moves so a poller learns to read the thread) and never as a wake; a body an external endpoint wrote is flagged untrusted when a CLI/MCP reader renders the thread. `external_dispatch` can name a local pane sender on whose behalf the console dispatches, so that pane keeps its reply wake. Existing pane/console rows decode unchanged.
- External participants (P1): an owner can approve a remote MCP authorization as an *external participant* (an agent or person from outside the Fleet) rather than a device. External credentials use their own namespace (`tex_` access, `ter_` refresh) and their own validator — never the device validator, in either direction — with no `operate` default, and authority comes only from an engagement (one participant × one Work × one host × expiry × allowed actions × input level, with budgets) that is re-checked on every call and refuses the next call once revoked or expired. Owner CLI `tend external list|approve|revoke|engage|engagements|disengage` and a new owner-only dashboard admin API (`/api/external/participants`, `/api/external/engagements`) behind the operator write gate manage them. The participant and its credential are minted only when the client exchanges its one-time code (an unexchanged approval leaves nothing behind), the browser pairing dialog makes the device-vs-external choice explicit for an eligible request, and the owner CLI talks to the dashboard over loopback only, never through a proxy.

### Fixed
- A remote device follow-up (`send_followup` from an `operate` device) is now sent as an ordinary execute request that expects a reply, so it takes the existing path-overlap reservation: it is checked against other agents' open execute reservations and refused if it overlaps one, while still allowing work on the session that already owns those files. Approval to send a follow-up to one session never overrides another agent's hold. The follow-up succeeds once it is delivered (the dashboard does not wait for the reply, which only keeps the reservation alive while the session works); a host's reservation refusal (an overlap, or a session with no known working directory) ends it `failed` with the host's reason (an SSH relay now passes the host's whole error, not only its outer context). Known limitation: like any execute request, a follow-up whose session exits before reading it keeps its reservation until it is cleared (`tend msg cancel <id>`).

## [0.10.74] - 2026-12-10

### Fixed
- `tend swap` no longer skips a Codex agent stopped by its usage limit as "mid-turn". Codex fires no hook when a turn ends on the limit, so its row stayed `working` while the pane showed `■ You've hit your usage limit …` over an empty `›`. A swap now reads the pane of each agent it could take: the provider's own limit banner directly above the agent's last, empty prompt (Codex history quotes earlier prompts with `›` too), with no interrupt hint, spinner or dialog, counts as capped, so the agent moves without `--force`, is in `--limited`, and gets the follow-up; a Codex `Goal stalled (/goal resume)` there counts as idle. Right before the stop the screen is read again: if it no longer shows what the swap planned on, the agent is left alone (`screen_changed`). `--when-idle` reads the screen the same way while it waits.
- Codex agents resumed by hand or by a restore are swapped again. Codex fires no hook on resume until its next prompt, so such a pane was only a screen-detected row and the swap found "nothing to swap". A row no hook registered, whose pane runs exactly one Claude or Codex resuming a conversation by its command line and rests at its empty prompt, is now taken as that agent. Two agents in one pane, of either provider, are never guessed between.
- A conversation that comes back from the swap on its limit banner (a cap no hook reported) is sent the capped follow-up.
- A swap checks the target account right before it stops each agent: `aas e <account> [frontend] -- --version`, built from the relaunch's own words (`aas` options before `--` included), run by the pane's own `aas` binary in a probe context (the agent's original launch environment where it can be read, the relaunch's directory), and shared by targets moving onto the same account. An account `aas` cannot start (an expired token it cannot renew) fails the target with `preflight_failed: account …: aas cannot start it in the agent's start context (<what aas said>); refused conservatively …; nothing was done to the agent`. The check is best effort (the relaunch's own context can differ), so a start is recorded as `unknown`, never as proof, instead of stopping the agent and leaving its pane at the shell. An agent whose screen shows a turn or a question (or cannot be read) once the check passes is left alone (`turn_started`), unless `--force`.
- A respawned pane whose relaunch exits before its conversation is ready is kept open with what it printed, instead of closing with the agent.

## [0.10.73] - 2026-12-10

### Changed
- Automatic workspace snapshots are taken every 5 minutes (was 15) and the newest 100 of each server are kept (was 10 in all): about eight hours of history. A host that froze and rebooted lost up to 15 minutes of workspace changes; one snapshot of 97 windows and 70 agents measured 0.07–0.09 s and 87 KB, so 100 cost about 9 MB.
- When tend's agents span several multiplexer servers, each server now gets its own automatic snapshot instead of none (one host went two days without a snapshot, 114 skips logged only as warnings). The server with the most panes is written last, so a plain `tend restore` picks it; a server that cannot be read is logged as a warning and does not stop the others.

### Fixed
- An automatic snapshot on a loaded host no longer fails on the 3 s IPC timeout while reading tendd's agent list: it waits up to 15 s and retries once. If the list still cannot be read the snapshot fails instead of being written without its agents' conversations, which would have become the newest snapshot a restore picks.
- `tend restore` and account swaps get Claude Code 2.1.341+ past its folder-trust prompt again. Claude now prints the footer in lowercase (`enter to confirm · esc to cancel`) and a 66-column pane wraps the safety question; both kept the prompt from being recognized, so restored panes whose profile had lost its trust records sat on "No, exit" until answered by hand.

## [0.10.72] - 2026-12-10

### Fixed
- Clean up… refuses at once again when another agent holds the task's worktree; it only waits (briefly) when the sole holder is the task's own agent that Clean up is about to close.
- Attaching to a remote agent with fit now lets an up-to-date host fit its own tmux window (`attach_fit_v1`) instead of the controller driving it over several SSH round trips; older hosts keep the previous path.
- Mac: the Review sheet's J/K and arrow shortcuts no longer act on Review while a Changes sheet is open on top of it.

## [0.10.71] - 2026-12-10

### Fixed
- Clean up… right after Create PR no longer refuses with "A live agent still holds this worktree" while the task's own agent settles: the preview checks again for a few seconds before refusing.

## [0.10.70] - 2026-12-09

### Fixed
- Collaboration requests that open a new tendd connection (`tend watch`, `tend msg`, peers, a fresh MCP call) no longer take about a second on macOS hosts with many Workers. Every participant discovery re-verifies each live Worker's launch fence, and each check read the whole process table with `ps` up to three times plus a `ps -p` for the start time, so a dozen Workers cost ~40 process spawns per request. The checks now share one process-table read and one start-time read: verifying 10 Worker fences went from ~1.05 s to ~63 ms with the same results.
- `tend watch` (the `prefix + s` popup) shows the agent list as soon as the pane scan returns instead of after the mailbox loads. Startup read the mailbox context and the open human requests before it started the topology refresh, and those two daemon calls cost about a second each on a host with a dozen workers, so the list appeared after ~2.1 s on every open. The topology refresh now starts first; a hidden mailbox's `hello`, room and human requests are read in the background, in the same order, and their badges fill in when they arrive. Measured on one Mac against the same daemon: the first populated frame went from ~2.0 s to ~0.1 s.
- Antigravity (`agy`) sessions Tend starts no longer stop on agy's folder-trust or permission menus. Every agy launch trusts its own working folder for that session only (`--settings '{"trustedWorkspaces":[…]}'`, never saved to agy's settings; a caller's inline `--settings` object is merged, a settings file is left alone), and runs with `--dangerously-skip-permissions` — Workers included, since agy has no permission card Tend can answer — unless its options start it read-only with `--mode plan`, which stays without bypass and keeps the PreToolUse hook's read-only verdicts.

### Changed
- A Fleet host's decision queue is read far less often. Every Home, `/api/decisions`, the push sender and the Mac app read it on their own clocks, and each read went to the host (one host measured ~22 reads a minute at 46–67 KB). The controller's relay connection now answers a page read within the last 10 seconds from that read and lets concurrent reads of a page share the one in flight; a mailbox revision, an agent transition, a changed snapshot or a write command to that host ends the reuse at once. In the observed caller mix the host is read 47 times instead of 151 in five quiet minutes. Review items have no change signal over Fleet, so a new one can appear up to 10 seconds later.

## [0.10.69] - 2026-12-09

### Fixed
- Read-only Antigravity (`agy --mode plan`) sessions no longer stall on agy's permission prompts. `tend hook agy --event pre_tool_use` finds the agy process above it, and when that process was started with `--mode plan` it answers every tool call itself (`auto_approve` — agy's documented `allow` still prompts in plan mode — or `deny`): shell commands are allowed only from an allowlist — a strict lexer refuses expansions, globs, escapes, subshells and redirections other than to `/dev/null` outside plain quotes, then each command (`git status/diff/show/log/…`, listing-only `git branch`/`tag`, `rg`, `grep`, `cat`, `ls`, `find`, `jq`, `sed -n 'N,Mp'`, …) must use only options on its own exact-match option list — and file reads, searches and Tend's reporting MCP tools (`tend_reply`, `tend_file_result`, `tend_wait`, …) are allowed; anything else (writes outside the session's artifact directory, `git commit`/`push`, `printf`, inline `python3 -c`/`node -e` scripts, Tend tools that start or message agents, unknown tools) is denied with a reason the model reads as a tool error, so the turn continues. Sessions not started in plan mode are unchanged. agy's folder-trust gate is named on Your turn and in the first-run guide (Tend does not answer it).

## [0.10.68] - 2026-12-08

### Fixed
- A peer request to a Worker that is still starting is no longer lost or delivered to the wrong process. The request is saved in the mailbox before the Worker is spawned, addressed by a verified launch grant until the intended session claims it, and bound to that Worker once its process is observable (also after a daemon restart). Terminal wakes recheck the launch, room, endpoint and readiness under the input guard; a replacement process receives no input. Held Workers are re-observed after Idle events and at reconciliation (the probe writes no keys); providers without a startup probe keep their Idle gate. Accepted or uncertain dispatches return the exact request id, repeated unkeyed calls reuse the active request for the same launch, and requests expire after a definite launch failure or a path conflict. A receipt reports held, unknown or the recorded delivery state; storage alone is not reported as terminal input.

## [0.10.67] - 2026-12-08

### Fixed
- Home's Finished cards on iPhone and the web show when the work last turned, not when a hook last refreshed its state: an agent idle for hours no longer reads "15m ago". tendd's board labels, orders and ages Finished by the last turn (else the last change, else since), and Tend for Mac orders Finished the same way, so a lane's order matches the times it shows. Review on the Mac lists, scopes and labels results by the same time, as the web's Review does.
- Automatic input waits for a worker's recorded startup to be ready: a selection dialog on screen takes precedence over earlier working text, automatic terminal wakes use the recorded startup readiness alongside the Idle gate (older inventories keep the Idle behaviour), `tend agent prepare --observe-only` can observe an exact tmux or rmux launch without discarding evidence on a busy probe, and a Codex restore follow-up is held when its prompt was never observed.

## [0.10.66] - 2026-12-08

### Changed
- `tools/list` is about a third smaller (30,053 → 20,184 bytes, −33%). Codex sends the whole list with every model request, so tool and parameter descriptions are cut to the calling contract, and the advertised `task_contract`/`report` schemas drop length and pattern limits the daemon checks itself. `tend_request_attention` no longer advertises the derived `thread_id`/`workspace_id`/`work_id`/`run_id` (still accepted), which a skipped branch had left listed. A test holds the list under 21,000 bytes.
- A repeat `tend_guide` in the same conversation returns only the live room state when the guardrails are unchanged (`static_guide.unchanged`); `refresh=true` returns the full guide. One Codex session had read the ~6.5 KB guide 92 times.
- Fleet decision-queue reads carry the last queue's token; a relay whose queue hasn't changed answers `decision_queue_unchanged` instead of resending it (Home rebuilds, `/api/decisions` and the push sender re-fetched an unchanged ~46 KB queue thousands of times an hour). Old relays still send the full queue. Concurrent reads of the same page each answer from the queue they asked about, so a queue changing mid-flight no longer errors.
- `tend mcp` stops resending a reply body the same conversation already received (`reply.body_omitted`, re-read with `include_body=true`), keyed only by the host's conversation id, and trims envelope fields (caller's own `from`, room/socket copies, closed-request diagnostics). A reply from a call that ran past 3 seconds (the host may have abandoned it) isn't counted as seen.
- The Stop hook no longer re-reminds a claimant that reported progress in the last 30 minutes; reminder text names ids and sender inline. A claimant that reports progress and then goes quiet is still escalated as `reply_overdue` after the quiet window.

### Fixed
- macOS Home's Finished cards show when the work last turned, not when a hook last refreshed its state, matching the age group they're filed under.

## [0.10.65] - 2026-12-08

### Security
- serde_json 1.0.157 (RUSTSEC-2026-0649, RUSTSEC-2026-0650). A crafted `RawValue` payload bypassed serde_json's nesting limit and could overflow the stack; the public remote MCP endpoint and the dashboard parse untrusted JSON.

## [0.10.64] - 2026-12-08

### Added
- `tend init --component agent-mcp,agent-instructions,agent-skills` now covers the Antigravity CLI (`agy`): the `tend mcp` server in `~/.gemini/config/mcp_config.json` (an empty file counts as no servers), the collaboration entry point in `~/.gemini/GEMINI.md`, and the skill in `~/.gemini/config/skills/tend-collaboration`, with the same ownership, backup, uninstall, and `tend doctor` checks as Codex and Claude Code.

## [0.10.63] - 2026-12-07

### Fixed
- Remote MCP follow-ups reach the session. The host's mailbox refused them ("an execute request needs a reply"), so every live `send_followup` ended `unknown` and nothing was delivered. A follow-up now takes no execute path reservation, because it continues the session that already owns the folder. A test sends the follow-up request through a real in-memory mailbox, which the mocked Fleet tests never did.

## [0.10.62] - 2026-12-07

## [0.10.61] - 2026-12-07

### Added
- Access ▸ Devices suggests connecting ChatGPT or Claude. With `remote_mcp` on it shows the exact `/mcp` URL with a copy button, the three pairing steps and the guide; when this dashboard could serve it (token auth and an https public URL) it suggests adding `remote_mcp = true` under `[dashboard]`, dismissible. Home shows one dismissible tip pointing to Access while remote MCP is on and no ChatGPT or Claude is paired. `GET /api/devices` (operator only) gains `remote_mcp: {enabled, url, eligible}`. The public landing lists ChatGPT and Claude with a link to the guide.
- Follow-ups to an existing session from remote MCP and paired devices: `send_followup` / `get_followup` (`POST /api/device/followup`, `GET /api/device/followup/{id}`), behind `operate` and a new `[dashboard] allow_session_followup` (default off). A follow-up goes only to the named live session, through its host's collaboration mailbox as an operator message pinned to that session (`fleet_collaboration_session_v1`), when it is idle (also idle without a question); it is `delivered`, `accepted` (queued while the session works or its host is offline, expiring after 6 hours, or being dispatched), `failed` (`session_ended`, `session_replaced` with handoff guidance, never re-routed) or `unknown` (the host cannot confirm what became of it; never reported as failed on a lost answer). Access is checked again under the device-removal lock after the hand-off is audited, and a follow-up is handed to the host once and never re-sent: a send the host did not confirm is `unknown` and read back by its dispatch id on the Fleet node it was authorized for, counting only a request for the same session. A waiting agent with no formal question (one that asked in prose) now points to `send_followup`: `answer_with` on its `list_decisions` / `get_home` / `get_decision` item, an `answer_decision` refusal that names the exact `send_followup` arguments, and a `followup` hint on `list_hosts` agent rows and `capture_agent`. Idempotent per device key, stored durably, text cleaned and capped at 8 KB, rate-limited per device, and every state change is an audit line without the text.

### Fixed
- Remote MCP: a model can now find what `start_work` accepts. The new `list_work_options {host}` tool (operate) lists a host's project folders and its pipelines (exact name, one-line description; in pages), the same lists the phone's start form uses; `start_work` and `list_hosts` point to it, and a `start_work` refused for its pipeline or project now returns `valid_pipelines` and `valid_projects` to retry with. Names and folders are never shortened to fit. The device routes are unchanged.

### Documentation
- README (English and Korean): a "Tend from ChatGPT or Claude" section, a row in What You Get, and links in More Docs. New Korean step-by-step guide `docs/REMOTE_MCP.ko.md`. `docs/REMOTE_MCP.md` covers ChatGPT's current Plugins form (10 KB PNG icon limit), example prompts, and a troubleshooting table. The `/mcp` browser page names ChatGPT Plugins.

## [0.10.60] - 2026-12-07

### Added
- Remote MCP supports Client ID Metadata Documents (CIMD), the registration ChatGPT prefers: the authorization server metadata advertises `client_id_metadata_document_supported`, `private_key_jwt` and `RS256`/`ES256`, and `/oauth/authorize` and `/oauth/token` accept an `https` client ID on `chatgpt.com` or `claude.ai` (fetched over https to public addresses only, 5 s timeout, 5 KiB cap, no redirect off its origin), checked to name itself and list the redirect URI. Such a client authenticates with `none` (PKCE) or a signed `private_key_jwt` assertion (`iss`/`sub`/`aud`/`exp` checked, each `jti` once). The approval page shows the client's verified host prominently. Dynamic registration keeps working.
- Remote MCP speaks MCP 2026-07-28 statelessly next to 2025-06-18: `server/discover`, and tool calls without `initialize`, when the request carries the modern `_meta` version or header; `UnsupportedProtocolVersionError` (`-32022`) and `HeaderMismatch` (`-32020`) answers.

### Changed
- An unauthenticated `GET /mcp` that does not ask for HTML gets the same `401` OAuth challenge as `POST` (browsers still get the connection page).

## [0.10.59] - 2026-12-07

### Fixed
- Remote MCP: `/.well-known/openid-configuration` now answers 404. Tend is not an OpenID provider, and ChatGPT refused the connector ("Some app settings were rejected") while that path served the OAuth metadata under an OpenID name (#812).

## [0.10.58] - 2026-12-07

### Added

- Remote MCP works with ChatGPT's connector flow: the authorization server metadata advertises `refresh_token` and the client secret methods, `/.well-known/openid-configuration` serves the same document, dynamic registration issues a client secret to clients that ask for `client_secret_basic` or `client_secret_post` (verified at the token endpoint, on top of PKCE), clients registered for it get rotating refresh tokens (hourly access tokens, same device and scope, revoked with the device in Access), and `initialize` names the app icon, which `/favicon.ico` also serves. ([#811](https://github.com/Open330/tend/pull/811))
- Opening the remote MCP address in a browser shows how to connect instead of a 405. ([#809](https://github.com/Open330/tend/pull/809))
- On Mac, **Answer in Agent** opens a local provider dialog with terminal input focused and returns to the task once the dialog clears; the finish row shows the patch bound to Accept. ([#805](https://github.com/Open330/tend/pull/805))

## [0.10.57] - 2026-12-07

### Changed

- Remote MCP returns compact, paginated results sized for cloud agents. `get_home` gives counts and one-line items grouped by project and host. `list_hosts` gives per-host counts, and agents only with `host=`. `list_decisions` gives one line per item with its generation; `get_decision` has the detail. Every tool result is capped at 24 KB, with a cursor when more is available. ([#808](https://github.com/Open330/tend/pull/808))

### Note

- v0.10.56 was not published; its changes ship in this release.

## [0.10.56] - 2026-12-07

### Added

- **Stale** in Your turn offers Waiting on me, Snooze project, or Close on the CLI, Mac, web, and iOS after seven days without asker activity by default. Closing requires a preview and confirmation. ([#804](https://github.com/Open330/tend/pull/804))
- **Dismiss seen** hides Older cards on Mac and web and Older or Unknown rows in the CLI, with receipts and undo. Dismissed rows return on new activity. ([#807](https://github.com/Open330/tend/pull/807))

### Fixed

- Task patches include separate edits in files that were already dirty when the task started. Overlapping edits still require explicit confirmation, and Create PR verifies the accepted patch after a rebase. Home keeps unrelated checkouts with the same folder name separate. ([#803](https://github.com/Open330/tend/pull/803))

## [0.10.55] - 2026-12-06

### Added

- Remote MCP for cloud agents (ChatGPT and Claude.ai custom connectors) at the dashboard's `/mcp`, off by default (`[dashboard] remote_mcp`). Clients connect with OAuth 2.1 (PKCE, discovery, dynamic client registration). The owner approves each one in Access > Pair a device and picks its scope: `read`, `decide`, or `operate`. Remove in Access revokes it. The tools call the existing device routes: get_home, list_decisions, get_decision, answer_decision (revision-checked, returns before, after and a receipt), mark_reviewed, list_hosts, capture_agent, start_work. Every call is audited. See docs/REMOTE_MCP.md.

### Fixed

- The iPhone and web clients record exactly one receipt when replies are lost three times in a row and the app is relaunched. A weekly hosted job tracks app launch time against the test clock.

## [0.10.54] - 2026-12-05

### Fixed

- A project snooze now wakes on backlog or scheduled-work changes from other hosts, and projects are matched by a stable ID instead of the folder name.
- Batch triage on Mac, web and iOS keeps cards visible when only part of a batch fails, and `tend` CLI batch selections reject stale revisions instead of overwriting newer decisions.
- In a narrow Mac window, the finish controls in the floating task panel (Create PR, Commit Them, Clean up, Mark reviewed) are reachable by accessibility clicks.
- Reviewer panes that opt in are woken for held review requests, and `tend swap` dismisses Claude's startup announcement dialog.
- The iPhone lost-reply check is timed by the app's own clock, so simulator launch overhead no longer fails it.

## [0.10.53] - 2026-12-05

### Added

- Your turn groups decisions by project and host on CLI, Mac, web and iOS. Select cards or a whole group to mark them Waiting on me (outside Tend) or snooze a project until it changes. A snoozed project returns on a new or changed decision, a new result, or backlog or scheduled work, with the reason shown.
- Hand-started Claude and Codex in an existing tmux session reach Your turn without setup. `tend status` and `tend watch` start tendd on first use.
- `tend init claude-hooks` also installs Claude's PermissionRequest as a notify-only hook, so permission prompts reach Your turn in about 1.5 s.

### Changed

- Accept binds a Git task’s filed patch and review generation. Create PR checks the committed changes against that patch. An incomplete capture requires explicit confirmation. For tasks accepted before upgrading, file and accept a fresh result to use Create PR.

## [0.10.52] - 2026-12-03

### Added

- `tend fleet status --why` counts the decision queue by kind, action, age, host, outside waits and safe Older eligibility, without showing item contents.
- Mark a question as **Waiting on me (outside Tend)** with an optional note and re-check date. It leaves the Your turn count for a visible Waiting on you line and returns on the earliest of the chosen date, 30 days or its deadline, or when the asker updates it.
- Home suggests reviewing Older items that can be closed safely, at most once a day, using the same signed preview and receipts. Nothing closes automatically.
- A measured Mac first run (release app, clean HOME) runs nightly and on release, and uploads phase timings.

### Changed

- After Accept on a Home Your turn card, the Mac opens that task's panel, so Create PR and Clean up are in view.
- On web and iOS, Mine shows Fleet decisions addressed to your signed-in account or attached to Work you started or assigned to yourself. Unassigned urgent decisions stay visible. Token-only sessions and devices paired by a token open in All.
- Fleet send and wait distinguish a claimed request from one observed running, and show a linked pending approval on the original request.

### Fixed

- Task rows whose launch has ended with no live process or output show as Unknown instead of Working. A waiting-pane notice folds into its question only when the source and episode match exactly.
- The Mac finish row now shows Create PR, and its preview scrolls into view.

## [0.10.51] - 2026-12-02

### Added

- Open the Mac Usage Guide from Help for searchable English and Korean walkthroughs and three offline decision exercises.
- Preview older decisions by host and category before closing a batch. The owning host rechecks each item at confirmation and reports which items it closed, kept, or could not confirm.
- Create PR lists a task's uncommitted changes and offers **Commit them as "<task title>"** (Mac, web API, iOS, `tend work pr --commit`). It commits only the paths the task changed since it started, never edits that were already there, and exactly the tree the preview showed. This replaces the shell command.
- The Start box (Mac, web, iOS) and `tend new --dry-run` show **What you'll see next**: the provider's first-run dialogs (Claude theme, security notes, folder trust; Codex folder trust, hooks review) with the safe answer for each. Tend still never answers them.

### Changed

- Web and iOS can start Your turn in Mine when the viewer's scope is known. All remains available with the full count.
- Home shows which host owns a task’s finish action and identifies agent activity the host cannot verify.
- `tend new` on a clean checkout of the default branch starts the task in a separate worktree, on a branch of its own. Pass `--here` to run in the checkout. `--json` callers, retries and a dirty checkout keep running in place.

### Fixed

- Web and iOS recover remote decision receipts and failed task starts through the host that owns the request. When a reply is lost, Tend checks the original attempt before offering another retry.

## [0.10.50] - 2026-12-02

### Added

- Home and task details show Project, Task and Run, with host, checkout, branch and terminal under Run. Planned tasks and Scheduled to start items are listed separately, with scheduler wait reasons on web and iOS.
- `Message agent` and `Delegate to worker` show a read-only preview of the recipient before sending.

### Changed

- Home and Explore are the main destinations, with Watch inside Explore. Existing routes, CLI spellings, IDs and JSON fields are unchanged.

### Fixed

- Real Codex results bind to their task, and first-run provider prompts surface in Tend instead of stalling the start.

## [0.10.49] - 2026-12-02

### Added

- Global Ask and `tend ask --agent agy` support Antigravity CLI and continue an existing conversation across turns.
- One Start task composer on Mac, web and iOS, plus a consistent Your turn view across those clients and the CLI.
- Phone pairing and approved project folders for iOS.
- Clearer review actions, recent activity, and next actions for blocked agents.

### Changed

- The dashboard caches versioned assets, compresses API responses, and builds Home once per request.
- The Mac app reconciles changed fleet hosts without refreshing every host, and iOS avoids redundant polling updates.

### Fixed

- Dashboard sign-in preserves the original review target. The Mac Inbox shows canceled requests as closed.
- Global Ask explains how to enable it. Shell tabs explain when a shell stays attached or detached.
- Files makes long folder names easier to inspect, and Explore shows where similarly named agents are running.

## [0.10.48] - 2026-12-01

### Changed

- `tend watch` shows every session by default, including agents idle for
  over a day. Shift+E folds them (`--fold-earlier` starts folded), and the
  new Shift+P shows or hides agents without a pane. `tend status` keeps its
  compact summary.
- `tend status` leads with this host's Your turn count (the fleet total
  moves to the footer), says when panes are unobserved, and the default
  `--help` lists the everyday commands (`--all` for the rest).
- `tend mcp` runs on a two-worker runtime: 13 → 5 threads per agent on
  macOS, 34 → 4 on Linux.

### Added

- A task's agent is bound to its task before the provider starts, so even an
  instant result lands on the task and Accept closes it. A start that fails
  before a pane exists becomes a Your turn card with Retry, Edit draft and
  Discard (Retry is fenced so it never launches twice); on another host the
  card says where to decide.
- Create PR and Clean up work for tasks on other hosts: Mac, web and iOS
  send them to the owning host with a host- and run-bound preview, and show
  pending, partial or done receipts.
- A review request to an idle agent that Tend started wakes it with a
  one-line notice; other protected panes get a Your turn card and a held
  receipt instead of waiting silently.

- `scripts/first-run-real/`: a timed first task with real Claude Code and
  Codex from a fresh, isolated profile (your own aas accounts, a bare
  remote, a stand-in gh), from install to Accept, Create PR and Clean up.

### Fixed

- A real first task reaches Accept. `tend new` and Start a task with Claude
  Code: when the agent's turn ends, its response is filed as the task's
  result in Your turn (from the hook and the launch record, never the
  screen), so Accept closes the task. Before, a provider started without
  Tend's MCP never reported one and the task stayed In progress.
- `tend`'s "start here" starts the agent with its own permission prompts,
  as the README and Start a task do; it used to pass
  `--dangerously-skip-permissions`.
- From a plain terminal, `tend` and `tend new` open the agent's pane when a
  first-run or trust dialog is waiting, instead of printing a pane id with
  no way to reach it (a script gets the command that reaches it).
- `tend new` sets up the agent's hooks first (the same preview and
  confirmation as `tend`) when they are missing; without them Tend could
  not see a Codex task at all. Scripts get a warning with the command.
- Create PR on a task whose changes are not committed says where they are
  and how to commit just the task's files. `tend init` no longer marks a missing
  `cargo` red for a release install. `tend new` prints the task as
  `workspace/TASK-…`, the name `tend work pr` and `tend work cleanup` take.

## [0.10.47] - 2026-12-01

### Added

- Start a task shows what would block it before you press Start: no tmux
  (one-press `brew install tmux` when Homebrew exists, otherwise the exact
  command), no agent CLI, not signed in, or the folder not trusted yet. Each
  has its fix, keeps the draft, and returns to the same task; "couldn't
  tell" never blocks. The plain-agent fallback moved to Explore, and the
  README quick start matches the default start. A first-run gate (clean
  macOS runner, tmux absent, the built app, a stub agent; Start to Accept
  timed, fails past 10 minutes; Create PR checked separately) runs in CI
  and before each release.
- Your turn shows only the few: every card has Later (1 hour, tomorrow
  09:00, or until it changes), kept per operator across their devices and
  capped at a decision's deadline. Asks idle for 72 hours fold into Older,
  still counted; decisions past their deadline show under Overdue. One
  deduplicated Your turn count for the whole fleet appears the same on the
  CLI, Mac, web and iOS, with "N+" when a host can't be reached; account
  limit errors move to a separate "Needs account" line.
- A decision survives a relaunch: Home on the web and the iOS app keep a
  keyed answer or review decision (key, item, generation, draft) before
  sending it, scoped to the signed-in identity and dashboard. Reopened with
  one unconfirmed, they ask the new read-only
  `POST /api/decisions/submissions` what became of that key and say
  "Recorded earlier", or "Still pending — send again" with the draft back
  in its card; a changed item returns the draft for a new decision. Nothing
  is resent on its own. Sign-out or lost access clears what was kept.

### Fixed

- The iOS Home no longer stalls on a long Your turn list on iPad.

## [0.10.46] - 2026-11-30

### Added

- Accept closes the task: accepting the task's latest result records Accept
  and Done together (an older review never closes newer work). The card
  offers Create PR, which previews the destination and is enabled only when
  the task has its own branch, and Clean up, which closes the task's own
  agents and removes a clean task worktree, rechecking both at execution;
  panes Tend did not start and dirty worktrees are never touched. On Mac,
  web and iOS (operate scope).

## [0.10.45] - 2026-11-30

### Added

- Start a task from Home on Mac, the web and iPhone/iPad: one task, one
  agent, this checkout or its own worktree, with the checkout previewed.
- Tasks start with the provider's own permissions. A permission ask becomes
  an Allow once / Deny card on the task, bound to that exact request;
  Allow once needs operate scope. Running unattended is an opt-in per project.
- A decision is never lost on a bad connection: each submission carries a
  key reused on retry, and the card shows Recorded, Still pending or
  Answered elsewhere.
- `tend doctor --observe` shows which panes each provider's hooks observe;
  `tend status` and `watch` show decisions and working agents first and
  fold the rest into one Earlier line.

### Fixed

- `tend swap` and automatic resume no longer add a stray `--intent` flag
  to the relaunch command, which made the relaunched agent exit.
- The Mac Inbox labels an FYI "not your turn".

## [0.10.44] - 2026-11-30

### Added

- `tend new "prompt"` starts one task with one agent, in this checkout or
  its own worktree; tendd records the task's checkout once, and only Tend
  or the person can set it.
- A task's page shows its result next to the conversation on Mac, web and
  iOS, with what it changed read on the host that made it (the source
  host serves a bounded diff at the recorded revision, authorized per
  review item).
- Accept result on the review card, on Mac, iOS and the web.

### Changed

- Your turn means decisions: FYIs (declared by the asker) sit apart and
  clear when the person marks them Seen on any device. Every badge and
  `tend fleet` ATTN count decisions only, with "N+" for partial hosts and
  "?" when unknown. Idle agents fold into one Earlier row.

## [0.10.43] - 2026-11-30

### Changed

- Tend is easier to approach: the README leads with "start a task, see
  when it needs you, review the changes", with the Mac app first and tmux
  lessons under Advanced. The Welcome Guide is optional, and an empty Home
  on Mac, web and iOS offers one "Start a task" box and lists the sessions
  you already run (shown, never adopted).
- `tend --help` shows the everyday commands; Labs and Work authoring move
  under `--all`. Every old command name still works.
- The task contract (one task id, this checkout or its own worktree) that
  the new task loop builds on.
- CI measures time to first prompt and to a visible result on a fixture.

## [0.10.42] - 2026-11-29

### Changed

- The iOS app icon's badge is the Your turn number, the same as every other
  surface; tendd sends a silent badge update when it changes.
- Home's Finished lane ages agents by their last turn, counts only what it
  shows, and folds agents idle for over a week.
- Recorded operator approvals are shared with linked peers, and a Fleet
  approval opens on the host that authenticated the request.
- Worker delivery latency is measured by stage.

### Fixed

- Automation waits for a Claude weekly usage reset before resuming an
  agent stopped by the weekly limit.

## [0.10.41] - 2026-11-26

### Changed

- One Tend across Mac, iPhone/iPad and the web (PARITY P1–P6): one
  glossary with a CI vocabulary check and Korean fixes; one decision card
  (Answer…/Decline… with an optional reason, Accept/Return… with an
  optional note) on every surface; tendd's board now carries `counts`, and
  every client's badge is the Your turn number; one contrast target (text
  at least 4.5:1) and one radius set; Looks Good / 확인 완료 on iPhone and
  iPad (`POST /api/device/home/reviewed`).
- `[collaboration] close_unanswerable_after = "7d"` (default): tendd closes
  an agent's question once its asker has been gone that long, recorded in
  `tend review history`; `tend review keep` still wins; `"off"` disables.
- Worker reviews with a bounded contract run inline, without inbox round
  trips.

### Fixed

- "Gone since" no longer restarts at every tendd restart, so weeks-old
  questions about a gone session show their real age, and tend closes its
  own recovery and reply-wake items about a gone session.

## [0.10.40] - 2026-11-24

### Changed

- A Fleet event decodes only the hosts whose data changed. Each event
  fetches the whole Fleet snapshot (about 560 KB for 4 hosts and 165
  agents), and every host was decoded again although an event usually
  changes one or two; unchanged hosts now reuse what the last snapshot
  decoded. Home's projection also reads each agent's peer request once
  instead of twice. On optimized copies against the live fleet, 52% of
  host decodes were skipped and the app used about 7% less CPU.
- The menu bar cluster no longer checks the pointer 15 times a second
  while it rests near a menu bar. Mouse-moved events now say when the
  pointer moved; a check every 0.25 s only catches a move that sent no
  event (a warped pointer), and then polling resumes at the old rate
  until events come back. Hover, unfold and peek timing are unchanged.
  With the pointer resting near the menu bar on optimized copies against
  the live fleet, the cluster's checks fell from about 13.5 to 4 a second.

## [0.10.39] - 2026-11-24

### Fixed

- A Home card no longer shrinks with a jump a few seconds after it changes
  lane. Its "From …" mark sat beside the title, so a long title wrapped to
  another line while the mark showed, and when the mark went the card and
  every card below it jumped up. The mark is now on the card's bottom line,
  which stays one line, so the card keeps its height; the repo name gives
  way to it for those few seconds.

## [0.10.38] - 2026-11-24

## [0.10.37] - 2026-11-24

### Changed

- Home's lane moves cost much less to draw. A card that changes lane, and
  each card the move shifts, now glides as one piece: before, every text
  and shape inside it got its own animated frame on each frame of the
  glide and was laid out and drawn again. Frame-by-frame captures show
  the same glide as before. With a card moving every 6 s on optimized copies against the live
  fleet, the app used about 43% less CPU.

## [0.10.36] - 2026-11-23

### Changed

- Home no longer redraws every 15 s for an unchanged read of the other
  Fleet hosts' decision queues. The read replaced the queues even when
  nothing in them changed, which redrew the whole board and rebuilt the
  merged decisions each time.

### Security

- `cookie` 0.18.3 (RUSTSEC-2026-0594: private cookie nonces could repeat
  after a fork). It reaches Tend only through `wry` in the Windows app.

## [0.10.35] - 2026-11-23

## [0.10.34] - 2026-11-23

### Fixed

- `tend status` shows `⚠ did not start: …` in place of the last prompt
  while an agent's row still waits on, or failed at, the launch that left
  that note (column: `LAST PROMPT / NOTICE`).
- `tend agent start --json`, `tend work up --json` and the MCP start tools
  report an agent that did not start as `not_started` (`message`, the kept
  `pane` or native `session`, the pipeline `alias`), not only in the
  sentence. `work up` also records the kept pane on the alias. The app's
  and Fleet's start still get the sentence.
- `tend agent start --host native` waits for a `claude` or `codex` agent
  like a tmux launch does and reports `did not start: …` with its session
  kept.
- A new `claude` or `codex` agent in a tmux or rmux pane (`tend agent start`,
  `tend_start_agent`, `tend work up`, a peer call, the app's start) no longer
  sits silently on a startup screen. The launch waits, within a bound, until the agent can
  work. It answers only the setup dialogs of an agent it just launched that
  agree to nothing more (Claude's folder trust, Codex's update menu,
  bypass-permissions when asked for), and it reports `started`, `started on
  <account> because <other> was at its usage limit`, or `did not start:
  <reason>` (usage limit, sign-in or first-run screen, a dialog left for
  you, the agent exiting) on the result line and the agent's row.
- `[agent.<program>].account`: a pinned account at its usage limit, or
  `auto` with every account at its limit, no longer starts an agent into
  the limit screen. The launch says so up front and creates nothing. With
  `auto`, a Claude agent whose transcript shows its first prompt refused
  for the limit is started again on the next account.
- Windows Tend creates no longer keep the launch command as their name
  (`export`, `aas`, `zsh`; `tend init` turns `automatic-rename` off, so it
  stuck). A window for one agent is named after its task, alias, role or
  program, unique in its session; a new session's first window likewise; the
  watch `c` window after its directory; the `work up` runner `<WORK>-up`
  instead of `work-up`. A new session for an agent is named after the git
  checkout rather than the subdirectory it started in, and an agent's pane
  title is its alias or role. Existing windows are never renamed.
- docs/PUSH_SETUP.md: create the APNs key as Topic Specific for `dev.tend.ios`, as the push design requires, not Team Scoped. Also adds how to rotate the key.

## [0.10.33] - 2026-11-22

## [0.10.32] - 2026-11-22

### Added

- `tend review close <id>` closes exactly one question that can't be
  answered, and `tend review keep <id> --host <alias>` / `tend review close
  <id> --host <alias>` keep or close one on another Fleet host over the same
  route as the dashboard, with the same refusals and the holding host's
  `via_fleet` record. Refused from an agent's pane or under an agent.

- `docs/PUSH_SETUP.md`: the steps to turn on iOS notifications on the
  dashboard's host. It covers the App ID capability, the APNs key, and
  where each value goes in `[dashboard.push]`.
- Tend for iOS: `scratch-tendd.sh seed-gone` seeds two questions whose
  askers end, so they reach **Can't be answered** after the 15-minute
  grace. It prints their request ids and a nonce. A UI test, run only when
  given those (and only against a dashboard on this machine), then pairs
  for hosts and new work, keeps one question, closes the rest with Close
  all, and checks that Settings says the dashboard sends no
  notifications. Before it touches anything, it requires that the
  dashboard's only Can't be answered questions are exactly those ids,
  carrying that nonce.

### Changed

- The demo video (`docs/demo-video/`) is re-recorded on 0.10.31. Its menu
  bar shot now shows the popover listing the agents that need you, in
  agreement with its "4 agents need you" line (#689). All scenes, the iPad
  included, come from one take.

## [0.10.31] - 2026-11-22

### Added

- A 70-second product demo video, `docs/demo-video/tend-demo.mp4` (and
  `tend-demo-ko.mp4` with Korean captions), linked from the README: Tend
  for Mac's Home, answering an agent's question, deciding a finished
  result, Explore and steering an agent, the menu bar, then the iPhone and
  iPad apps. It is the real apps on a GitHub macOS runner and its
  simulators against the demo fixture; `.github/workflows/demo-video.yml`
  records the raw takes on a PR labelled `demo-video`, and
  `scripts/demo-video/edit.py` cuts and captions them
  ([docs/demo-video/README.md](docs/demo-video/README.md)).

## [0.10.30] - 2026-11-21

### Fixed

- `tend swap` no longer kills a Claude that was started but never prompted.
  Such an agent has no saved conversation, so the relaunch's `--resume <id>`
  stopped at "No conversation found" and left the pane at its shell. When
  its own config dir shows no transcript, it now starts a new conversation
  under the same session id (`--session-id`) on the new account, in the
  same directory with the same flags. This is checked again at the stop and
  after the exit. The result note starts with `fresh_start` and the job
  journal records it. Codex is unchanged: a never-prompted Codex was
  already skipped.
- Questions whose asker has exited now actually fold from present state.
  In 0.10.29 that judgement required every pane backend to be complete, and
  the cmux backend every host keeps ready is always partial, so it never
  ran: jiun-mini kept six week-old questions in Your turn and jiun-mbp
  three tend recovery items. Now it needs the process table read; agents in
  a backend tendd does not walk, or in another terminal, are found in the
  whole table.
- One agent tendd cannot name (a fresh `codex`, `claude --continue`) no
  longer holds every question on its host: it blocks only askers of its own
  kind, and, for folding, for at most an hour from when tendd first saw it.
  Close all never closes a question such an agent could still be asking.
  A Codex `app-server` is not counted as one.

## [0.10.29] - 2026-11-20

### Fixed

- A question whose asking agent has exited now leaves Your turn even when
  it was asked before tendd stored where its asker ran. tendd establishes
  the asker gone from the present: no live row for its session anywhere on
  the host, no process started on that session (`codex resume <id>`,
  `claude --resume <id>`), and its pane absent, held by another named
  session, or back at a shell. It does so only when the pass walked every
  pane completely and every agent process on the host belongs to a named
  session, so an agent tendd cannot name (`claude --continue`) keeps it
  from guessing. A session resumed by a swap or `tend reload`,
  even before its first prompt and in another pane, counts as alive. On
  jiun-mini this reaches the week-old questions `tend review cleanup` did
  not list; one of them (%8) turned out to have its asker resumed and stays.
- The grace before such a question folds is 15 minutes instead of 24 hours:
  long enough for an account swap, a daemon restart or a restore, and the
  question unfolds the moment its asker is seen again. It stays under
  Can't be answered, with Keep, until a person closes it.
- A tend recovery item about a request a person sent (from the console or a
  Fleet initiator) now closes once its recipient has been gone for 7 days,
  with no agent row at all, counted from when the row went (an older error
  before that does not count; an episode from before this release counts
  from the upgrade). Its answer only recorded a decision, and there
  was no one left for it; the original request stays, still interrupted.
  A recipient that is only failing or stopped keeps the item.

## [0.10.28] - 2026-11-20

### Added

- The `tend_swap_account` MCP tool takes `hosts`, a list of Fleet hosts
  (`local` is this one), to start the same swap on each at once, as `tend
  swap --host a --host b`: up to four in flight, each its own job under its
  own request key (`<request_key>:<host>` when the caller gives one, so
  every handle is held before anything is sent), with every host's result
  listed in order and `failed_hosts` naming the ones that failed.
- `tend swap --from <account>` (MCP `from`) swaps only the agents running
  on that account, within the usual scope: `--all --from home --to work`
  moves what runs on `home` and reports every other agent as skipped with
  the account it is on. An agent whose account cannot be identified is
  left alone. The flag is relayed to a Fleet host, which refuses it if its
  `tend` predates it.

### Fixed

- A daemon swap target that failed outside readiness now records why, as
  readiness failures already did: the stage it reached (`stopping_failed`,
  `launching_failed`, `verifying_failed`, …) with what went wrong there in
  tend's own words, the relaunch's account check
  (`verifying_failed: account_mismatched`) or the last effect the
  multiplexer refused in that stage (`stopping_failed: exit_refused`), and
  `worker_unavailable` when the job's worker could not start. It is stored
  with the target, so `tend swap --status` and the swap history keep it
  after the job's evidence is pruned.

## [0.10.27] - 2026-11-20

### Added

- `tend swap --host a --host b …` swaps on several Fleet hosts at once
  (`local` is this host, up to four in flight): each host runs its own job
  under its own request key, printed before anything is sent; the reports
  come host by host, and a host that fails neither stops the others nor
  goes unnamed. `--jobs` is now passed on to a Fleet host (relayed swaps
  used the host's default).
- Fleet relays apply Keep and Close all for questions nobody can answer on
  their own host (`fleet_decision_unanswerable_v1`, and
  `fleet_close_unanswerable_v1` while that host's `[review]
  close_unanswerable` is on). The holding host revalidates every item under
  its own locks; each closure keeps the person's real surface and actor,
  and the collaboration audit records the controller it came through
  (`via_fleet`). The relay sends them as `fleet_decision_keep` and
  `fleet_decision_close_unanswerable`, which a daemon without
  `decision_via_fleet_v1` refuses, so an updated relay over an older
  daemon fails closed. Only the dashboard's decision routes will send them; the
  raw Fleet command route and the IPC socket refuse them.
  (`docs/proposals/FLEET_UNANSWERABLE.md`, step 1 of 3.)
- Dashboard: Keep and Close all reach questions on another Fleet host.
  `POST /api/decisions/keep` and `/api/decisions/close-unanswerable` take
  `host`; a remote section of `GET /api/decisions` says what can be sent
  (`subject_check`, `close_unanswerable`) and why not
  (`unanswerable_note`: observe-only, Close all off there, or an upgrade).
  A host's answer about anything it was not asked to keep or close is
  refused. (Step 2 of 3.)
- Home keeps and closes questions nobody can answer on other Fleet hosts.
  The web and Tend for iPhone and iPad offer Keep, and one Close all per
  host whose relay takes it, each confirmation naming the host; a host
  that cannot take them says why (observe-only, Close all off there, or
  an upgrade). Tend for Mac now reads the decision queue of every Fleet
  host that sends one, so another host's questions nobody can answer fold
  out of Your turn and the badges there too; it opens them on the
  dashboard's Can't be answered group (which a link now opens) and never
  acts on them itself. New iOS and Mac strings are in Korean too. (Step 3
  of 3.)
- iOS: notifications from the dashboard's host (design: docs/proposals/
  IOS_APP.md, "Push"). Settings has a switch, and Your turn offers it once
  when the host sends notifications; iOS asks for permission only then. A
  notification says only which host needs you and how many. Tapping it
  opens Your turn, scrolled to that item and marked. With both the host's
  `allow_content` and the phone's "Show what was asked" on, it also shows
  the text and who asked, with **Looks good** and **Send back** on a result
  and **Answer** on a question. Each needs an unlocked phone, and decides
  only after a fresh read finds exactly that item still waiting, with the
  text the notification showed. Otherwise nothing is decided and the
  notification offers the item instead. The badge also follows the app's
  own count. Builds carry the `aps-environment` entitlement (development
  for Debug, production for Release).

### Changed

- `tend swap` stops and starts up to four agents at once on one Codex
  account home too, as on a Claude one; Tend's own hook-trust write into a
  home still goes one target at a time. With real Codex 0.170.0 on a
  disposable, unauthenticated home, 8- and 16-way simultaneous starts and
  stops kept `config.toml` valid (checked entries kept) and every sqlite
  store intact in 65 trials, 20 held 8 s (only Codex's own start counter
  lost increments). 20 fake Codex agents onto one
  account: ~42–48 s before, ~21 s now on a scratch bench.
- `tend swap` plans with one read of the panes and processes for all its
  agents instead of one per agent, and no longer reads a pane's processes
  again each time its plan is looked at. Planning 20 agents took ~0.1 s
  instead of 3–5 s on a scratch bench, so a large swap starts its first
  agent at once. Every agent is still checked again, live, right before it
  is stopped.
- `tend swap` waits on what the pane shows instead of fixed pauses where
  the screen can say so: `/exit` follows Ctrl-C once the draft is gone or
  Claude answers the key, the next key follows Esc once the turn is seen
  to stop, the agent's exit is checked every 100 ms, and the relaunch is
  typed once the shell is the pane's foreground process and its screen
  has held still for 200 ms. Without that evidence each wait is the old
  pause, which stays as its ceiling. Readiness is unchanged.

### Fixed

- A swap target that failed its readiness check now keeps why in the job's
  journal: the blocker or dialog tend recognized (an open question as its
  kind only, never the screen's text), or what an unsettled screen lacked
  (`no_agent_prompt`, `never_quiet`, `screen_empty`, `screen_unreadable`).
  `tend swap --status` shows it as the target's reason
  (`readiness_blocked: …`) once the daemon no longer holds the job's own
  report, as after a restart, for as long as the job's evidence is kept
  (30 days). The fleet's swap history had 47 failed targets whose cause
  could no longer be read.
- Tend for iOS: the **Can't be answered** group, its Close all report and
  the reasons a question went unanswered now read in Korean too, and its
  quieter text uses the app's readable inks.

## [0.10.26] - 2026-11-19

### Added

- Push notifications to paired iOS devices, sent by the dashboard's host
  straight to Apple with the publishing team's key (`[dashboard.push]`:
  `enabled`, `key_path`, `key_id`, `team_id`, `topic`, `environments`,
  `allow_content`; off by default). A phone registers its APNs token with
  `POST /api/device/push` (and drops it with `POST
  /api/device/push/remove`); `GET /api/device` says whether push is on. By
  default a notification carries only the host, a count, the badge and an
  opaque reference; the item's text only when both the host
  (`allow_content`) and the phone ask for it. New items alert at most once
  every 30 s per phone; what was there at start is not announced; a lower
  total sends a badge-only update. A bad push config (an unsafe or
  unreadable key, a malformed id) leaves push off with the reason in
  **access ▸ Devices**, never stopping tendd. Registrations live in the
  device store (`device_push`, schema version unchanged) and go with their
  device. A decision sent with `X-Tend-Via: notification` is audited with
  `"via": "notification"`.
- Web: Explore opens a session's or a window's detail, as Tend for Mac's
  session and window views do. Selecting a session or window in the tree
  (its chevron still folds it) shows its name, host, window and pane
  counts, and its panes as cards with their agent, status and latest
  activity; a card opens the pane. A window also shows the Mac's metrics
  (agents, working, need attention, subagents, child processes). They are
  linkable: `/explore#session=…&socket=…` and
  `/explore#window=…&session=…&socket=…` (the window as `@id` or
  `session:index`), with `&host=` for another Fleet host, so the same
  names on two tmux servers or hosts never collide. A window that is gone
  opens its session.
- Web: *Steer this Work* in Home's inspector for a Work, the Mac's Work
  prompt composer: the next instruction goes to every live agent of the
  Work at once (`POST /api/work-control/prompt`). Operator-only; as on the
  Mac, nothing is sent while one of the Work's hosts is in observe mode.
- Dashboard: `/welcome`, the landing for visitors (what tend is, the
  docs, sign-in) as a page of its own, without the workbench and under
  Home's strict content policy. A visitor whose reads answer 401 at `/`,
  `/home`, `/explore` or `/settings` is sent there and comes back to the
  same address after sign-in. That address is rebuilt from what the page
  names, so it never carries a credential: a `#token=` or legacy `?token=`
  is stored and scrubbed first.
- Dashboard: someone who may read but not operate (anonymous with
  `auth = "public_read"`, anyone with `auth = "none"`, a signed-in viewer)
  gets the shell read-only. Explore lists every host's panes and their
  state without asking for output, Messages shows the collaboration with
  details redacted, and Home says it needs an operator and offers
  *Upgrade with token* in the page, also in Settings with sign-in and
  sign-out. This is phase 1 of retiring `/workbench`
  (docs/proposals/WEB_HOME.md, wave 9).

### Changed

- `tend swap` works on up to 4 agents at once (`[swap] jobs`, `--jobs N`,
  1–16; `--jobs 1` keeps the old order), each still stopped, relaunched and
  checked in its own pane with every guarantee it had alone. Up to four of
  them are stopped and started on one Claude account home at once; a Codex
  home still takes one at a time. A host has at
  most 16 agents in progress across its swap jobs, and a daemon job prints a
  line as each agent settles. 20 idle agents moving onto one Claude account
  took ~27 s instead of ~89 s on a scratch bench. Jobs accepted by an older
  daemon resume one at a time.
- Web: links the old workbench made (`/#pane=…`, `#window=…`,
  `#session=…`, `#workspace=…&wsocket=…`, `#message=…`, `#thread=…`) now
  open in Explore or Messages instead of the workbench. A pane wins over a
  session or window in the same link; `workspace` narrows Explore to that
  workspace and says so when no live session matches. A `#token=` or
  `?token=` credential is stored and scrubbed first, never carried into
  the new address. `/workbench#…` goes through the same adapter (see
  Removed).
- Dashboard: a visitor who is not an operator opening `/` is no longer
  sent to `/workbench`, but to `/welcome` or the read-only shell (above).
- Web: Explore's pane view has *Share…* for operators where pane sharing
  is configured, the invitation dialog the workbench's pane drawer had
  (this pane or its window, view or prompt). Settings keeps *Manage
  shares…* for the list and revoking. Explore's pane output also falls
  back to the bundled Nerd Font symbols, as the workbench's did, and
  Settings has *Forget token* for a token this browser keeps (the
  workbench's *lock edit*).
- Close all for questions nobody can answer is on by default, by the
  owner's decision: its confirmation says each asking agent gets a reply
  that you dismissed it and that this cannot be undone. `[review]
  close_unanswerable = false` turns it off (docs/CONFIGURATION.md, Review).
- iOS: the app is in Korean as well as English, with Tend for Mac's
  wording wherever the two share a sentence.
- iOS: readability on real phones. Quieter text (meta rows, hints, times,
  empty lanes) now measures at least 4.5:1 on a card in light and dark;
  it was about 4:1 and 1.9:1. At large text sizes the lane strip wraps
  into two rows instead of cutting the lanes' names, a card's meta row
  wraps instead of dropping the host and project, and titles and results
  get one more line. A running Work no longer repeats "Working" in a box
  above its "Working" state. Version 0.2.0.

### Removed

- Dashboard: the classic workbench (wave 9, phase 3 of
  docs/proposals/WEB_HOME.md). `index.html`, `main.js`, `style.css` and
  the modules only it used (`pane-drawer.mjs`, `topology-model.mjs`,
  `work-model.mjs`, `workspace-rail.mjs`, `fleet-view.mjs`) are gone from
  the binary. `/workbench` now serves the shell under its strict content
  policy, for every principal: its old links open in Explore or Messages,
  and anything else goes to Home; a visitor whose reads answer 401 goes to
  `/welcome`, and one who may only read gets the read-only shell. What the
  shell does not carry over has a CLI or API: the Work metadata editor
  (`tend work plan`), Abort all agents of a Work (`POST
  /api/work-control/abort`; Explore interrupts one pane), the timeline
  (`tend timeline`, `tend stats --timeline`, `/api/timeline`) and the
  Terminals tab (`tend proc`, `/api/terminal-sessions`). Settings no longer
  links to the workbench.

### Fixed

- A question whose asker never came back after a tendd restart now still
  folds into "Can't be answered" when the asker's tmux pane is gone. Where
  each asker was last seen bound (pane, socket, server incarnation) is kept
  on the open question (`subject_bindings`) instead of only in memory. The
  same evidence rules apply: a tmux server restarted since still leaves the
  question listed.

- Fewer items for the person, at the source. A recipient interrupted by a
  usage limit or an error now counts as resumed only after ten minutes of
  work or idle: a capped agent that the `resume-after-limit` rule sends back
  to work for a moment, and that hits its limit again, keeps one recovery
  item instead of a new one every cycle. One capped session on one host had
  990 items in four days this way, none answered. A reply that is already a
  week old when its sender is found gone opens no reply-wake item (an
  upgrade opened one for every such reply, up to 73 days old, on three hosts
  in the same minute). `tend_request_attention` asks agents to put the
  decisions they need in one request and not to ask the same thing twice.
- iOS: the app now declares `NSFaceIDUsageDescription`. Start Work asks
  for Face ID, and without the key iOS can refuse the request on a phone
  with Face ID.

## [0.10.25] - 2026-11-19

### Added

- Tend for Mac's Home lists open review items on other Fleet hosts, each
  with **Decide on the Dashboard**. That opens the item on the dashboard's
  Needs you page (`/needs#item=<id>&host=<alias>`), and the person decides it
  there under the dashboard's sign-in; the app adds no way to decide it over
  IPC. tendd names the dashboard on `hello` (`dashboard_url`). The daemon's
  board keys another host's review as `review:<alias>:<id>`, so one id on two
  hosts is two items.
- Web dashboard Explore: the Mac's four orders (Topology, Latest activity, My latest prompt, Agent latest update; kept per browser under `tend.explore.sort`) and its filter, matching host, session, window name, pane id, command, path, agent alias, agent title and session id in any case, with "No matching panes" and "No panes detected" states and a shown/all count.
- The web Review sheet has the Mac's three modes: Digest (by project, the
  default), Cards (one result at a time) and Inbox (a list and the selected
  result). Each shows what was asked and the agent's report. Each ends in
  Looks Good, Later (to the end of the queue while the sheet is open) or
  Send Back, with the Mac's keys (E/L, H, R, O, J/K). The board carries
  `review.asked` and `review.result` for the results still to review.
- `POST /api/home/instruction` records an answer or a Send Back typed on
  the web as the decision Tend for Mac records (a `returned` review under
  the Mac's `home-answer:`/`home-sendback:` key), so it shows in `tend
  review history` and the Mac's history.

- Questions nobody can answer any more are folded out of Your turn. When an
  open question's asker (for tend's recovery items, the original request's
  recipient; for reply wakes, its sender) has been established gone for a
  day, by its own end hook, another agent starting in its pane, its pane
  gone from a complete tmux/rmux scan, or a shell left in its pane, the
  queue marks it `unanswerable` and lists it after every live item, with an
  exact `unanswerable_count` (`subject_check_v1`). Nothing closes it without
  a person. `tend review keep <id>` (`POST /api/decisions/keep`) keeps one
  in Your turn; `tend review cleanup` lists them, and `--questions --apply`
  (`POST /api/decisions/close-unanswerable`) declines exactly the listed
  ones with the reply Dismiss sends, only with `[review] close_unanswerable
  = true` (off by default; `close_unanswerable_v1`). See docs/REVIEW.md.
- Tend for Mac, the web Home and Tend for iPhone and iPad draw these
  questions in a collapsed **Can't be answered (N)** group at the end of
  Your turn, each with why ("Pane gone", "Session ended", …) and since
  when. They are left out of Your turn's count, the badges and the Mac's
  menu bar and Dock counts. **Keep** puts one back in Your turn; **Close
  all** appears only where the host turned it on, asks once, and closes
  exactly the listed questions, saying which it skipped. Each surface's
  history now lists tend's own closures with their reason, and a close
  with its cause. Mac's "Asker not listed" hint stays for questions not
  yet folded.

### Changed

- Web Explore decides what needs you by the same rule as Home and Tend for
  Mac: each agent's `needs_attention` from tendd's board, so a usage cap a
  limit policy will handle is no longer pinned, and one no policy covers
  is. An agent that asked is pinned and groups with the idle ones, as on the
  Mac.
- tend's own items in Your turn (peer recovery, replies for a gone
  sender) now close themselves. tendd runs the full cleanup at start and
  every hour, the backlog included, where before only `tend review cleanup`
  reached the backlog and nothing ran it. The week before an item can close
  for "nobody left to act on it" now counts from the condition (when the
  request was interrupted, or the reply arrived) rather than from the item,
  which was recreated and kept restarting the week; an item is listed for at
  least a day first. A recovery item for a request the person sent is still
  never closed for age, and agents' own questions are never touched.
  `tend review history` lists these closures with their reason (with
  `--json`, only when given `--closures`)
  (`decision_history_closures_v1`; `GET /api/decisions/history?closures=true`;
  over Fleet `fleet_decision_history_closures_v1`). Readers that do not ask
  get the history they decode today. Design: docs/proposals/STALE_QUESTIONS.md.
- iOS: a device paired to decide only now says why on In progress,
  Finished, Hosts and every agent or Work it cannot open, with one button,
  **Pair again with hosts and new work…**. That button asks the dashboard
  for a new key while the device keeps deciding with its current one; once
  an operator approves, the new key replaces the old one, and the old one
  is removed on the dashboard. If nobody approves the code, nothing
  changes. The app says when an operator allowed less than was asked for,
  or limited the device later. Hosts lists the hosts the queue covers,
  each with how many items need you, and the In progress count shows a
  lock instead of a 0.
- iOS: when `[dashboard] allow_work_start` is off, Start Work says so at
  the top: who can turn it on, and that deciding and watching keep
  working.
- README, README.ko and docs/INSTALL now list what each platform gets
  (macOS, Linux, Windows 11, iPhone and iPad), install Tend per platform,
  and explain using a phone: pairing, the `decide` and `operate` scopes,
  and the risk of `operate`. They say where things are not available
  (no App Store, Mac App Store or winget; unsigned Windows binaries; the
  Windows installer from the first release after v0.10.23). The landing page
  adds the Windows install and the phone and Windows apps. DASHBOARD.md
  opens with Home, Explore and Settings, and MACOS.md no longer says the
  app opens on the Work Command Center. `tend --help` describes Tend
  instead of saying "tend CLI".
- The README's demo GIFs and the landing page's screenshots are recorded
  again from the demo fixture. They show today's `tend watch`, the web
  Home and Explore, and the collaboration history, instead of the Muxa-era
  dashboard. `scripts/landing-shots/live.sh` captures the screenshots from a
  sandboxed tend. The Tend for Mac screenshots are unchanged.
- The dashboard's collaboration reader moved from the classic workbench into
  Explore → Messages (`/explore/messages`): messages, graph and sequence,
  the retained-history search, the range, room, Work, thread, kind and
  status filters, updates, replies and artifacts, and older pages. A pane or
  session in Explore opens it scoped to that pane or session, threads stay
  reachable after their panes close, and a link carries its host and scope,
  so the same message id on another Fleet host is never opened in its
  place. For operators, the workbench's `#message=` and `#thread=` links
  open there; links that also name a pane or workspace, and read-only
  visitors, keep the workbench's reader.

### Fixed

- Tend for Mac: Explore's rows keep the pane's name in a narrow sidebar (the
  status gives up its word first, and keeps its dot); Inbox rows are named
  after the agent's window instead of a cut-off "claude code"; Settings ›
  Accounts no longer repeats tendd's English reason under the explanation;
  Korean says 에이전트 and 페인 where it still said agent and pane.
- `install-tend.ps1`: the default install from a release asked for
  `tend-vX.Y.Z-.zip` and stopped (404) before changing anything, because a
  variable for the Start menu entry hid the target name. With v0.10.24,
  install with `-NoShortcut`, and pass `-NoShortcut` when upgrading an
  existing v0.10.24 install too, until its installed script is replaced by
  this release's. CI now
  checks the script for that kind of scoping mistake
  (`scripts/check-ps-scope.ps1`).

## [0.10.24] - 2026-11-19

### Added

- Windows releases: each tag publishes
  `tend-vX.Y.Z-x86_64-pc-windows-msvc.zip` (tend, tendd and tend-app) with its
  SHA-256, and `install-tend.ps1`, a per-user installer that checks the
  checksum, puts Tend on PATH, starts tendd at logon and tend-app with
  Windows, upgrades in place when run again and removes everything but your
  data with `-Uninstall` (docs/WINDOWS.md, *Install a release*). The
  binaries are not code-signed.

### Changed

- Tend for Windows shows the same Home board as the browser: Work units,
  helpers and the backlog from `GET /api/home`, and *Looks good* on a
  finished unit (`POST /api/home/reviewed`). Explore, Settings and Start
  Work stay in the browser.
- Tend for Windows' toasts carry the Tend mark instead of a blank icon (the
  notification registration now names a PNG of the app icon).

## [0.10.23] - 2026-11-18

### Added

- `GET /api/device/home` now includes the backlog: planned Work with its
  title, line, priority, pipeline and project, without its ticket
  reference. A paired device shows it but cannot start it, because that
  would name an existing Work.
- The iOS app's Home now reads the daemon's board from `GET
  /api/device/home` when the device may see hosts. The lanes are those of
  Tend for Mac: Work units with their stage bars, project groups, and
  Your turn in the daemon's order. Possible helper sessions, empty
  sessions, older units and reviewed results are folded behind their own
  buttons, as on the Mac. A Backlog column (a fourth segment on iPhone)
  appears when there is planned Work. A Work with stages or helpers opens
  a detail with its stages and agents. A device that may only decide, or
  a dashboard without the board, keeps the previous lanes.

### Changed

- The dashboard's OIDC sign-in now uses openidconnect 4.1.0, which moves
  ES256/ES384 ID-token verification to p256/p384 0.14 and a patched
  crypto-bigint (RUSTSEC-2026-0387). The cargo-deny exception for that
  advisory is gone.
- The iOS app draws the state colours and the accent from the shared
  design tokens (the macOS/iOS 26 palette), so an iPhone on iOS 17 or 18
  shows the same colours as Tend for Mac. Its surfaces come from the
  generated `TendDesignTokens.swift`, and the token test now compares
  hex values.

## [0.10.22] - 2026-11-16

### Fixed

- The dashboard's state colours are now the values the Mac app draws on
  macOS 26 and later. The red, orange, blue, purple and mint tokens use the
  26-series system palette (for example blue `#0088FF` / `#0091FF`, orange
  `#FF8D28` / `#FF9230`), as read from `NSColor.system*` on the Mac.
  Before, the dashboard used the classic hex values. The accent stays the
  default `#007AFF` in both appearances, which is what
  `controlAccentColor` gives. The Mac app itself is unchanged: it uses the
  system colours directly.

### Changed

- Tend for Mac now reads its surface colours and shell metrics from the
  shared design-token file. `apps/shared/Design/tokens.json` generates
  both the dashboard's `tokens.css` and `apps/shared/Sources/TendDesignTokens.swift`,
  and `TendTheme` uses the generated values. The Mac app and the web
  dashboard therefore change together, and a test fails when either
  generated file is stale. The values are unchanged.
- The dashboard's address (`/`) opens Home in the new shell, as Tend for Mac
  opens on Home.
  - **Explore** (`/explore`) lists every host's panes in the Mac's
    execution topology (host, session, window, pane) with All / Attention /
    Active and host-tree or status grouping. A pane of this host opens with
    its live output and a field to type to it.
  - **Settings** (`/settings`) shows the sign-in and access, opens access
    and sharing administration, and links the classic workbench.
  - The classic workbench moved to `/workbench`. Visitors who are not
    operators and the workbench's own `/#pane=…` style links are sent
    there.

### Added

- An `operate` paired device reads Home's board too: `GET /api/device/home`
  gives the app the lanes tendd computes for the dashboard and the Mac app,
  with only the fields the app shows. It has no pane ids or sockets, lists
  decisions as the queue does, and adds the decided items for Finished. A
  device that may only decide gets 403, and `/api/home` itself still refuses
  every device. `apps/shared/Fixtures` has a recorded board and its device
  view for the apps' decoders.

- tendd computes Home's board itself (`GET /api/home`), by Tend for Mac's
  rules:
  - a pipeline run's agents grouped into one Work unit with stages;
  - helper sessions folded into the unit they help;
  - orphan, probable-helper and empty sessions marked;
  - a usage cap covered by an automation rule kept in progress;
  - the decision queue interleaved into Your turn;
  - the backlog listed.

  The dashboard, the Windows app and the iOS app can draw the same lanes the
  Mac draws. `POST /api/home/reviewed` records Looks Good with the Mac's
  review key, so a unit marked in either place is marked in both.
- The dashboard's Home draws that board:
  - Work units with their stages;
  - folded helper, empty and older sessions;
  - the Backlog column;
  - Looks Good on a finished unit;
  - the Review list in the header, with its four time ranges.

  With an older tendd it lays out the queue and agents itself, as before.

- The iPhone and iPad app looks and reads like Tend for Mac's Home. It has
  the Mac's surfaces, type roles, state colours and cards, in light and dark
  mode with Dynamic Type. **Your turn**, **In progress** and **Finished**
  sit side by side on a wide iPad, as on the Mac. On iPhone a lane strip
  shows all three counts above the chosen lane. **Hosts** shows each host's
  state and agents, and an agent's latest result is rendered from Markdown.
  Seeing agents needs a device paired with hosts (`operate`); a device that
  only decides says how to pair again.

- A paired device with `operate` can start new work.
  `GET /api/device/work-options` lists whether `allow_work_start` is on, the
  host's pipelines, and the project folders its agents use.
  `POST /api/device/work` starts new work only. The dashboard mints the
  Work id and launches with `new_only`. The project and pipeline must come
  from those lists, and a route that would move the agents refuses the start.
  Every start is reserved in the device store before it runs and is never
  run twice for one idempotency key. A start that may have run is
  `unknown`, never retried. The intent is audited and synced before
  dispatch, or nothing starts. A device runs one start at a time, at most
  20 an hour. `[dashboard] allow_work_start` still gates all of it.


### Fixed

- The Windows app's desktop end-to-end test (`scripts/windows-app-e2e.ps1
  -Desktop`) drives the rebuilt Home again: a question's option, then Send,
  and Accept, in English or Korean (Home follows the system language). It
  had stopped answering anything since #598.
- Tend for Mac no longer re-evaluates its windows' scenes on every model
  publish. The app held the model as a `@StateObject`, so each Fleet
  snapshot, inbox poll or projection (about two a second on a busy fleet)
  re-ran the App's scenes, rebuilt the main menu and reset each window's
  root view, which re-propagated the environment to every view and
  re-laid out the window. The App now holds the model without observing
  it; the four menu items that enable on model state read a small object
  that publishes only when one of them changes. Two modifiers at the
  workbench's root (attention tracking and the account-swap sheet host)
  also stop observing the whole model. Measured side by side on two
  optimized copies against the live fleet: 16–18% less CPU with the
  window shown, about a third less with it hidden.
- Home's lane moves cost less to draw. A card changing lane glides as
  before, but text that changes during the glide (a "5 sec. ago", a new
  headline) now swaps at once instead of being re-rendered every frame,
  and the "From …" mark fades out inside its own card four seconds later
  instead of animating the whole board again. With a card moving every
  6 s on an optimized copy against the live fleet, the app used 18–20% less
  CPU.

## [0.10.21] - 2026-11-16

### Added

- A paired device with `operate` can read one agent's recent output.
  `POST /api/device/capture {host, session_id}` names the agent by its
  session, and the server picks that agent's pane from the Fleet snapshot,
  so a shell pane cannot be named. The output goes through Fleet under
  `[fleet] capture_policy` and comes back as sanitized text, the last 400
  lines and at most 64 KiB. A device runs one capture at a time. Every
  attempt is an audit line, without the output. `GET /api/device` lists it
  in `features`.
- **Tend for Windows** (`tend-app.exe`, `crates/tend-app`): the tray app
  around a local tendd's Home, like Tend for Mac's menu bar. Notification
  area icon with the Tend mark, the dashboard's Home in a WebView2 window,
  toasts for new questions and results on every Fleet host, start with
  Windows. It sends the dashboard token only to a server that proved it
  knows it and never hands it to the page. See docs/WINDOWS.md.
- Home in the Mac app has two card layouts, chosen in Settings → General →
  Home or with the toggle in Home's header. Status emphasis (the default)
  leads each card with its lane's colour stripe and a bold title, puts the
  question and its choices in an inset box, keeps host, project and time on
  one subdued line, tints Your turn cards, and labels In progress and
  Finished cards with their state. Compact list shows one row per item (a
  status dot, the title, the host, how long ago); selecting a row opens its
  details beside the board, where a decision is answered and a unit's agent
  answered, opened or marked Looks Good as before.
- Paired devices have a scope. `decide` is what phase 1 devices had, and
  every existing device keeps it. `operate` also lets the iPhone and iPad
  app see the hosts and their agents through `GET /api/device/fleet`, a cut-down
  Fleet snapshot. The app asks for a scope. The operator first looks the code
  up, which grants nothing, then approves with a separate, unticked box for
  `operate`. The device gets the lesser of the two. **Limit to deciding**
  narrows a device without unpairing it. Every operator route still refuses
  a device token of either scope. The device store moves to schema version
  2 in place.
- tendd keeps a Work queue (`work_queue_v1`): prompts it sends to an agent
  once that agent is free, and Work it starts once fewer than
  `[work_queue] max_busy_agents` (default 3) agents are busy. The queue lives
  in `$XDG_DATA_HOME/tend/work-queue.json` and survives restarts. Each item
  is claimed on disk before anything is typed or launched. tendd sends it at
  most once on its own. It never types to an agent that is working, waiting
  on you, at a usage limit, draining, or still holding an earlier queued
  prompt. A send or launch whose effect tendd cannot know shows as
  *uncertain*, and only a person settles it. This covers tendd stopping
  mid-send, a paste that failed after reaching the pane, Enter that was not
  confirmed, and a launch that failed partway. This release adds the daemon
  side; the CLI, MCP and Home come next.
- `tend work queue add|list|edit|move|cancel|rm|run-now|resolve|clear`
  manages the queue from the terminal. `add` takes `--agent`, `--work
  WORKSPACE/WORK[@ALIAS]` or `--new --cwd DIR`, and prints a request key so
  a retried add is not added twice. Agents get the same through the
  `tend_work_queue` MCP tool (add, list, cancel, run now). See
  docs/WORK_MODEL.md.
- A queued Work gets an id in a reserved form, `Q-<NAME>-<DATE>-<12 hex>`, and
  is started under a lease on its pipeline Run (`pipeline_queue_lease_v1`).
  Until the queue releases the lease, `tend work up`, the pipeline
  reconciler, `tend work start` and watch rules all refuse to register,
  claim, launch or join that Work. A launch interrupted by a restart stays
  held until you settle it in the queue.
- Home shows a Queued column while tendd's Work queue holds anything: each
  item's title, target and status, and why it is still waiting. Move items
  up or down, edit a waiting prompt, cancel, remove, or start one now. An
  item that may already have been sent is flagged; mark it sent, or say it
  was not sent or send it again after confirming it may arrive twice. The
  Start Work sheet gains Add to Queue, which queues the new Work on this Mac
  instead of starting it now.

### Fixed

- With none of the Mac app's windows on screen and the Fleet push stream
  connected, the 15 s reconciliation (re-listing sessions, runs, the
  execution snapshot and Ask state) runs every 60 s; the menu bar and
  notifications follow the pushed snapshots and mailbox events, and the
  automation rules (which decide which caps need you) are still read every
  15 s. With a window shown, until connected, or without a live push
  stream it keeps its 15 s period. Measured on an optimized copy with its
  window driven through shown, minimized, covered and hidden: 4 runs a
  minute while shown, none in each 30 s minimized or hidden. Home's decision drafts are
  dropped once their decisions are gone (the open answer stays), and the
  status bar groups the fleet's usage readings once per publish of the
  agents instead of on every chrome refresh: 45 groupings for 162 shown
  refreshes in the same run.
- A question on Home's Your turn can be dismissed in one click: **Dismiss**
  (also in the card's menu) closes it without an answer, on the host that
  holds it. It is recorded there as declined, so it leaves every client's
  queue. The asking agent, if it is still running, reads that the person
  dismissed it. Before, the only way to clear a wrong or outdated question
  was to type an answer. An agent's question that has waited over ten
  minutes and whose session its host does not list is marked **Asker not
  listed**: the agent may have exited.
- Windows: `tend init` can replace and remove its agent skill links. A
  directory symlink or junction was removed as a file, which Windows refuses
  with "access denied", so upgrading or uninstalling the skill failed.
- Windows: `tend work dispatch` and durable cross-host peer calls (with a
  `dispatch_id`) can journal their dispatch. Making the record durable opened
  its directory as a file, which Windows refuses, so every such dispatch
  failed before it was sent.
- A prompt send that tmux did not confirm is no longer reported as "nothing
  was sent". A paste that failed or timed out after tmux received it, or a
  backend that crashed mid-send, may already have typed the text. Those now
  say "it may have been typed" instead of offering a safe retry.
- The Mac app's window chrome (the root view, the side bar, the tab strips
  and the status bar) no longer redraws for every fleet heartbeat. Each
  observed the whole app model; they now draw from small inputs published
  only when what they show changes: the side bar's rail badges and, with a
  list open, that list's rows; the open tabs' titles, state dots and unread
  panes; the status bar's counts and usage text. With no workbench window
  on screen (hidden, minimized, covered, on another Space) the side bar,
  tabs and status bar wait, and catch up when a window is shown again; the
  window's own sheets still follow at once. Measured on optimized copies
  over the same 235 s of a live fleet, with the window shown, minimized,
  covered and hidden in turn: root view, side bar and status bar bodies
  went from 312 each to 5, 16 and 5; while minimized or hidden, from 68
  each to 0.

### Changed

- The dashboard's Home (`/home`, also `/needs`) is rebuilt as Tend for Mac's
  Home: the activity rail, Home tab and status bar; the header with Filter
  (host, project), Hosts and Start Work; Your turn, In progress and Finished
  side by side, grouped by project, with the Mac's decision and unit cards,
  words and order; a details panel with the agent's current state, a field
  to answer it or send the next instruction, its stages and agents. The
  Mac's two card layouts are there too (status emphasis, the default, and
  compact list), switched in the header. On a phone one lane shows at a
  time. It follows the browser's language
  (English or Korean) and colour scheme, and runs under a strict Content
  Security Policy. The workbench's "needs you" link now reads "Home".
- CI has a Windows job (windows-latest): clippy over the workspace and
  the tests of `tend-cli`, `tendd`, `tend-work` and `tend-app`, with rmux
  installed so the live rmux tests run. cargo-deny runs once per supported
  target instead of over their union, which flagged crates no build
  compiles; the two advisory ignores that worked around it are gone.
- Tend for Mac and the dashboard share one design-token file,
  `apps/shared/Design/tokens.json`; the dashboard's `tokens.css` is
  generated from it, and a test fails when it is stale or when the Mac
  app's surfaces, metrics or brand colours stop matching it.

- The app icon is the four rooms themselves. They fill the icon edge to
  edge and the graphite shows only in the corridors between them, where
  before a wide graphite plate framed a mark that covered 58% of the icon
  (the widest margin of any app in the Dock it was measured against). The
  same icon now appears on:
  - macOS and iOS;
  - the browser tab (a new `favicon.svg`);
  - the dashboard installed as a web app (a new `manifest.webmanifest` with
    its icons);
  - the landing page's Mac app tile, which still showed the pre-rebrand
    logo;
  - Windows: `tend-app.exe` now has an icon, and the taskbar and tray icons
    have the graphite plate, so they no longer depend on the taskbar theme.

  Every icon file is generated by `scripts/brand/tend_icons.py`
  (`docs/proposals/ICON.md`).

## [0.10.20] - 2026-11-16

### Fixed

- The Mac app's usage alerts no longer regroup the whole fleet's rate-limit
  readings on every fleet snapshot. A check that found nothing to announce
  is skipped while the agents' usage fields stay the same, until a reset,
  a cap lifting, a reading going stale or a receipt expiring could change
  the answer; an activity time counts only by how it orders the readings
  and whether it is fresh. Which reading is the freshest, the thresholds
  and the receipts are unchanged. In a Debug benchmark of an hour of
  snapshots from 4 hosts, the usage part of each ingest went from about
  0.26–0.39 ms to 0.04–0.09 ms.
- On Home in the Mac app, the side bar's divider no longer runs up through
  the traffic-light buttons. With the lists folded away, the activity rail
  sat in a split view whose divider spans the window's full height; the rail
  now sits beside it and draws its edge only below the title bar row.
- A decision card in Home's Your turn shows every option in full. Options
  were buttons cut to two lines and 240 pt; each option is now a full-width
  row with its number and its whole text wrapped beside it. The choice panel
  in the inspector wraps long options the same way.
- Home's Your turn lists the decisions from tendd's queue and the units whose
  agents wait in one order, the longest wait first, instead of every decision
  above every unit. In progress orders by each unit's latest change (a helper
  or a second stage moving counts) and Finished by when the unit finished,
  newest first.
- Home in the Mac app does far less work per redraw. Each finished card's
  review key (a SHA-256 hex string) was recomputed about four times per
  render; it is now cached per card and revision and hex-encoded without
  `String(format:)`, and the board decides which cards are hidden in one
  pass. Reading a large tendd response no longer rescans the whole buffer
  after every 16 KB read. A 15 s CPU sample of the idle app showed these
  paths at the top.
- Reading the decision queue no longer clones large responses, prompts and
  process lists for every running or idle agent before discarding those rows.
  The daemon copies only agents whose state or question needs a person;
  the decision ordering, limits and contents stay the same.
- A "Tend cannot verify the recipient binding" question no longer stays in
  Your turn forever when the agent that sent the original request is still
  running. The worker it went to had vanished (no agent row, nothing a
  person could unblock), but the item only closed once the sender was gone
  too, so a live coordinator kept it open indefinitely; some were weeks old.
  After the usual week with the recipient still gone it now closes as
  stale, recorded on the item. The sender's request itself is untouched and
  stays listed as interrupted for it. Requests a person sent, and
  recipients that are still there but failing, keep their item as before.
- The "reply arrived but its sender is gone" item pointed at
  `tend msg show`, which does not exist; it now names
  `tend msg list --scope all --request-id <id> --full`.
- Typing `exit` in the live tour while a step was opening could end the tour
  on a tmux error and a backtrace, without the closing summary. The tour
  checked once per poll that the sandbox server was alive, then made several
  tmux calls; an `exit` between them failed the next one. A failure after the
  server has gone now ends the tour the same way `exit` does.
- The idle Mac app stops publishing values that did not change. Home's
  decision poll (every 5 s) and backlog poll (every 15 s) assigned an
  unchanged status on each read, which redrew the whole board; the
  15-second projection rebuild replaced the agent, Work and Home lists even
  when nothing differed; pruning editor tabs after every Fleet event
  published and wrote the tab layout to the defaults several times; and
  every Inbox read rewrote the notification receipts. Each now publishes or
  writes only on a change. A process preview that no view shows no longer
  counts as a new Fleet snapshot, and typing a decision answer redraws only
  that card. `TEND_PERF_COUNTERS=<seconds>` prints debug counters for this
  work (body evaluations, publishes, projections, polls) to standard error.
- Home merges its decisions (the queue, review items and every host's
  questions, with their dates parsed and sorted) once per change of those
  inputs instead of on every redraw, and finds each asking agent through an
  index built with the agent list rather than a scan per decision. Tabs and
  Home's cards look agents up the same way.
- Home no longer redraws for every change anywhere in the Mac app. It
  watched the whole app model, so the Inbox's progress, Ask, a remote
  agent's heartbeat or the workspace revision each re-evaluated the entire
  board. It now watches its own board state: its units (replaced only when
  something Home shows changes, not when an agent's last-activity time or
  process list moves), the hosts' names and states, the connection, and
  what its decisions are built from, plus a 15-second clock so "5 min ago"
  and the day-old fold keep moving.
- While the Mac app's window is hidden, minimized, fully covered or on
  another Space, Home pauses its decision (5 s) and backlog (15 s) polls,
  holds new board state and stops its clock. Showing the window again
  applies what arrived and reads both feeds at once. Notifications, the menu
  bar and unread tracking keep running from the app model.
- The menu-bar cluster skips a Fleet snapshot that changes nothing it
  shows (each agent's state, name, place, connection and unread mark),
  measures the hover capsule only when one unfolds, and checks the pointer
  less often while it is far from every menu bar (down to twice a second
  1500 points away; 15 times a second near one, as before).
- Markdown in the Mac app's rows (agent responses, asked context) is parsed
  once per text and kept in a bounded cache, instead of on every redraw.

- CI builds with `--locked`, so a PR whose `Cargo.lock` is out of date fails
  instead of breaking `cargo install --locked` after release (v0.10.19
  shipped such a lock). Release binaries are built `--locked` too, matching
  the install docs.
- Tend for iPhone and iPad can be uploaded to App Store Connect: the app
  icon no longer carries an (unused) alpha channel, which the upload
  rejects, and the app declares that it uses only exempt encryption.

## [0.10.19] - 2026-11-15

### Added

- The dashboard's decision page is now Home, in the Mac app's three lanes:
  **Your turn** (the decision queue, as before), **In progress** (every
  Fleet host's working agents) and **Finished** (what was decided, then
  the agents that finished in the last day). It is served at `/home` as
  well as `/needs`; the tabs were Waiting and Decided.
- `GET /api/proof?nonce=N` on the dashboard: an HMAC of the nonce, this
  host's node id and the dashboard's address under the dashboard token,
  answered without a credential. A client (the Windows
  app) checks it before sending the token, so a process that took the
  loopback port while tendd was down cannot collect it.
- Dashboard: **paired devices**. A phone can pair with the dashboard and
  get its own credential that only reads and answers what needs you
  (`/api/decisions*`), on every host the dashboard covers. The phone asks,
  an operator approves its code under **access ▸ Devices** (shaped like
  the RFC 8628 device grant), and no secret passes through a link or the
  clipboard. Devices expire after
  30 days unused or 90 days in all, can be removed one by one or all at once,
  and their decisions are recorded as `app:<name>#<id>`. See
  [DASHBOARD.md](docs/DASHBOARD.md#paired-devices).
- **Tend for iPhone and iPad** (`apps/tend-ios`, phase 1, built from source):
  pairs with a dashboard as a device that may only decide, shows what needs
  you per host, answers questions and decides results through the
  dashboard's decision routes, and lists what was decided. iPad uses a
  sidebar like Tend for Mac. See
  [docs/proposals/IOS_APP.md](docs/proposals/IOS_APP.md).

- `tend review cleanup` applies those rules to the existing backlog: it
  prints what it would merge or close, and `--apply` closes it. Agents'
  own questions are never touched. The call (`system_ask_cleanup_v1`)
  takes a declared operator-console origin, as reading the queue does;
  that is not authentication, so the rules themselves are what keep it
  safe, and an applied run is written to the collaboration audit ledger
  with the observed caller.

### Fixed

- A tendd that is not the user's (started with its own XDG directories, as
  tests and scratch setups do) can now watch one rmux server of its own:
  `TEND_RMUX_SOCKET` names it, a socket path or the `$RMUX` value a pane
  advertises. Without it such a daemon saw no rmux pane at all, so on
  Windows its agents could never ask a question or be reached by a peer
  (`collaboration origin is not a hook-correlated tracked pane agent`).
  Only a process restricted to its own multiplexer reads it (such a
  daemon, or a CLI aimed at one); the user's daemon and an ordinary CLI
  ignore it.
- `tend doctor` no longer fails after an upgrade on a host where tend never
  installed the Copilot CLI hooks. With `copilot` on PATH it now warns and
  names `tend init --component copilot-hooks`; an upgrade does not write
  another program's hook config. A leftover `~/.copilot` without the CLI no
  longer adds a Copilot line. A `tend.json` that tend installed is still
  checked, and one missing a hook is still an error.

- The person's waiting list no longer fills up with tend's own items.
  Peer-recovery questions and gone-sender reply notices about the same
  session, for the same room, now share one item, and answering it applies
  to every request it covers. tend closes one of these items without an
  answer, keeping the row with the reason, time and closer recorded on it
  (`system_ask`), when its original request is gone or no longer waiting
  (finished, cancelled, recovered, reply read). It also closes one that
  has waited over a week when nobody is left to act on it: the original
  request's agent sender and its recipient are both gone. A request sent
  from the operator console or a Fleet initiator keeps its recovery item
  however old. Items from older versions, including the pre-rebrand
  `Muxa recovery` ones that were never cleared, are left for
  `tend review cleanup`.

### Changed

- The decision queue (`tend review queue`, the web Needs you page, the Mac
  app's Home) lists agents' questions, waiting agents and review results
  before tend's own items, which are marked (`system`, "from tend") and
  are the first to be cut when a page is truncated. The web page and the
  Mac app also reorder an older host's list that way.

## [0.10.18] - 2026-11-15

### Added

- Turn-boundary delivery for GitHub Copilot CLI. At the end of a turn,
  `tend hook copilot` offers the session the requests the user authorized
  for it, as Copilot's `agentStop` hook output `{"decision": "block",
  "reason": …}`, and Copilot runs them as its next turn instead of having
  them typed into the pane. The text tells the model to claim and reply
  with the `tend` command in its shell, since Copilot has no tend MCP
  server. Checked against Copilot CLI 1.0.110: a request offered this way
  was claimed and answered.

- `tend restore` reports every pane as it lands (restored, waiting on a
  startup dialog, or failed, with how long it took), and its `--json`
  document gives each pane an `outcome` and `seconds`, `totals.waiting_dialog`
  and per-phase `timings`. A restore run by tendd reports its progress while
  it runs (`progress` on `mux_snapshot_restore_status`, and the operation's
  message), and Tend.app shows it. `tend restore --jobs N` and
  `[snapshot] restore_jobs` set how many panes are launched at once.

- The Decided tab on the web "Needs you" page covers every connected Fleet
  host, as the queue does. A new read-only Fleet operation
  (`fleet_decision_history_v1`) brings a host's past decisions, read there
  as its operator console. An older or offline host is listed with what kept
  it out.

- Results on other Fleet hosts can be accepted, sent back or withdrawn from
  the controller's "Needs you" page. The decision goes to the host that holds
  the item (a new Fleet operation, `fleet_review_dispose_v1`, control-mode
  hosts only). That host checks the option against its own copy, records the
  operator as the decider, and reports what it then holds. A repeat is a
  no-op and a different decision is a 409, as for local items, and every
  attempt is in the decision audit with its host. Only the audited web route
  can send this operation.

- The web "Needs you" page and the Mac app's decision cards show the checks
  tend ran itself on a result (the Work's declared checks, `verification`)
  first: each check passed, or how it failed with its output tail. The
  agent's own account follows, without tend's copy of those checks in its
  evidence.

- GitHub Copilot CLI is a known agent kind, `copilot`. A pane running
  `copilot` (the Homebrew binary, or npm's `node` loader) is listed as a
  Copilot CLI agent, and the dashboard, `tend watch`, `tend timeline
  --agent copilot`, automation rules, the herdr bridge and Tend for Mac name
  it. tend watches Copilot; it does not launch it.
- Copilot CLI hooks. `tend init --component copilot-hooks` writes
  `~/.copilot/hooks/tend.json` (`$COPILOT_HOME`), and `tend hook copilot`
  turns Copilot's hooks into the row: the prompt, each tool and its
  command, a permission prompt as waiting, the turn's answer (read from
  Copilot's session log) and the session's end. The hook prints nothing and
  always exits 0, so it can never deny a tool. `tend doctor` checks the file
  when Copilot is installed. Checked against Copilot CLI 1.0.110; see
  `docs/COPILOT.md`.
- Esc on a Copilot permission prompt no longer leaves the row waiting.
  Copilot fires no hook for it, so tendd reads the session log
  (`$COPILOT_HOME/session-state/<id>/events.jsonl`) of each working or
  waiting Copilot row every two seconds and settles a turn that ended in
  `abort`, dated at the abort; a newer hook always wins.
  `[reconciler] copilot_session_log_enabled = false` turns it off.

- Configured accounts (`[[accounts.<provider>]]`) are ranked by observed
  usage. tendd credits a quota reading or a cap to an account only when the
  agent process that reported it runs with that account's environment, and
  only once the value changes under that process. A relaunched agent's row
  therefore never passes the previous account's numbers to the new one.
  `auto` launches and swaps skip accounts held capped and prefer the one with
  the most quota left. With nothing observed, the order is config order, as
  before. The record is `<data dir>/tend/account-usage.json`. Replaces #367.

### Changed

- `tend restore` is about three times faster: a 49-pane, 13-session
  snapshot came back in 8.7s instead of 30.2s. Panes are brought back side
  by side (at most one launch per CPU core at a time, 8 at most) instead of
  one after another, each agent is watched until it is up on its own, a slow
  or stuck pane no longer holds up the rest, and tend's marks are read and
  written in a few batched tmux calls per window instead of one per option
  (12.3s down to 0.6s on that snapshot). An agent stopped on a startup
  dialog is reported as waiting on it instead of passing for restored;
  Codex's update menu, which `agent_tui::startup_blocker` dismisses safely,
  gets one Esc (skip, nothing installed) and the restore carries on.

- `tend work done --summary` files its result record and completes the
  alias as one tendd operation (`work_done_record_v1`), and runs the Work's
  checks once instead of twice. A crash between the two halves is finished
  when tendd next starts, so a filed result is never left with its alias
  open. `tend_file_result` takes `complete: true` to do the same from MCP.

- A `work up` or `agent start` that another Fleet host sends this one runs
  inside its tendd too, through the same code as a local request, instead
  of a `tend` child. The controller gets the same exit code, JSON and error
  line. `TEND_WORK_UP_CHILD=1` / `TEND_AGENT_START_CHILD=1` bring the child
  back for those as well; the other Fleet commands still run the child.


- tendd takes and restores workspace snapshots itself (the Mac app's
  Snapshots, its automatic snapshot), instead of running `tend snapshot` /
  `tend restore` as a child. The snapshot code moved into the `tend-work`
  library with the rest of the Work code; the JSON documents, the time
  budgets and a failed restore's partial report are unchanged, and dropping
  the call (tendd stopping) stops the restore. `TEND_SNAPSHOT_CHILD=1`
  brings the child back.

- tendd starts agents itself for the Mac app's New Agent and the
  `agent_start` IPC request, instead of running `tend agent start` as a
  child. It reads the same config, pins the target's tmux server the way
  the child's `TEND_TMUX_SOCKET` did, bounds every tmux command it runs by
  the child's 30 s, and stops when the request is dropped. A request for
  an rmux server, or a native one whose `env` changes the daemon's own
  values (the Mac app's `PATH`), still runs the child.
  `TEND_AGENT_START_CHILD=1` brings the child back for every request.

### Removed

- The swap's answer to Codex's "Working directory · resume" menu. A swap
  relaunch has set `tui.resume_cwd="session"` since v0.10.17 and never
  meets it, and a worker launch never answered it. If it does appear, the
  swap stops at it and types nothing, as for any other unknown question.

### Fixed

- Windows: tendd notices an upgraded binary there even when the new one has
  the old size and modification time (the creation time now counts; Windows
  has no inode).

- A `tend` command pointed at a daemon that is not the user's (`--socket
  <scratch>`, or run with its own HOME/XDG setup) no longer reads the user's
  tmux or rmux server through its own `$TMUX`/`$RMUX`. Inside a real pane,
  `tend --socket <scratch> status` / `panes` used to merge every one of the
  owner's panes into the scratch daemon's topology. It now gets the same
  restriction as such a daemon (#546). `tend hook` is unchanged, since it
  names its own pane from those variables.

- Windows: orchestration policies with a `~/` root (and roots such as
  `/srv/runs` meant for a Unix node) are no longer refused, and a remote
  `work up` / `agent start` may carry the other host's Unix or Windows
  directory; the host that runs it still checks it by its own rule. Execute
  path reservations compare plain paths, not Windows' `\\?\` verbatim form.
  A Codex rollout replaced by rename with the same size and time is read
  again (Windows has no inode; the creation time tells it apart).

- A Copilot CLI model call that is being retried no longer turns the row
  red: a recoverable `errorOccurred` (Copilot fires one per retry) is a
  warning. When the retries run out Copilot fires no hook and only logs
  `session.error` (`errorType: "query"`); tendd's session-log read now settles that turn as an
  error with Copilot's message, as it settles Esc. Both observed on Copilot
  CLI 1.0.110 with the model connection cut mid-answer.

- Every Codex start tend composes now carries `-c
  check_for_update_on_startup=false -c tui.resume_cwd="session"`, not only
  the account swap's relaunch: snapshot restore and reload, `tend agent
  start`, work up and pipeline launches, MCP and Fleet-relayed starts. A
  restore of many Codex panes left every one of them on Codex's "Update
  available" menu, whose default row installs the update. One builder,
  `tend::codex_launch`, composes them all, and a test fails if a new launch
  path skips it. A `-c`/`--config` the user already passes for either key
  is kept.
- `tend::agent_tui::startup_blocker` names the startup dialog a launched or
  restored pane sits on. It returns the keys when the dialog needs no consent
  (Codex's update menu: Esc, which installs nothing), and none for a dialog
  tend must not answer or does not know, so that pane can be reported as
  waiting. Older Codex releases' `Press enter to continue` menus are
  recognised as open questions.

- A task to an idle worker could stay queued with no wake and no trace. A
  worker stop left `uncertain` (its `/exit` outcome unverified) paused all
  Tend input to its pane id indefinitely, so after a tmux restore reused that
  id, every typed wake to the new agent there was refused silently. The waker
  now closes an uncertain stop as exited once its fenced process has
  definitely exited. Separately, a request its idle worker has not received in
  any way after five minutes is marked `peer_interrupted` with the new reason
  `wake_undelivered`, so the sender learns of it instead of waiting.

- A restore starts each window at the size it was recorded with also when
  tmux recorded its layout in the newer JSON form; such windows used to
  start at 80x24.

- Claude's folder-trust prompt is no longer answered when its path wraps
  across rows, on any platform: a space dropped at the break could make
  another folder read as a trusted one. Such a prompt is left for a person.

- A tendd started with its own XDG directories (a scratch, test or demo
  daemon) no longer writes its socket into the user's tmux server as the
  global `TEND_SOCKET`. Its own `XDG_RUNTIME_DIR` made its socket its
  "default", so it passed as the user's daemon. It then followed an
  inherited `$TMUX` and pointed every newly spawned pane on the owner's
  server at a socket that went away with it. Only the daemon that owns the
  default data directory, with no XDG directory overridden to somewhere
  non-standard, heals. The account's home comes from the user database, so
  a redirected `HOME` does not count as the user's. Any other daemon watches
  only its own `TMUX_TMPDIR` (no tmux server without one) and ignores an
  inherited `$TMUX` or `$RMUX`. Under the same condition `tend init` neither
  reloads the running tmux server's config nor pins `TEND_SOCKET` on it.

- `docs/ACCOUNT_SWAP.md` now says where `[swap] relaunch = "respawn"`
  applies: the daemon's automation and `tend swap --local`. A `tend swap`
  daemon job still types into a pane that has its shell. It also says that
  a respawn drops variables exported in the pane's shell, and why `type`
  stays the default, with the measurements behind it.

- Windows: worktree set-aside and delete no longer refuse every worktree
  with "could not list processes"; process directories come from the OS
  process table instead of `lsof`. Listening servers are listed on Windows
  too, from `Get-NetTCPConnection`. Because a process whose directory tend
  cannot read (an elevated one) is skipped there, a delete on Windows first
  moves the set-aside tree to a fresh name, which Windows refuses while any
  process works inside, and deletes only the moved tree. Worktree receipts
  save on Windows at all now (they failed to sync their folder there).

- Windows: the tmux sidebar hooks keep their inner quoting under
  PowerShell, so new and selected windows get a sidebar again on rmux.
  `~` in account paths expands against `USERPROFILE` when `HOME` is unset,
  and Claude's folder-trust prompt is read for drive and UNC paths (on one
  row, character for character, so a wrapped or look-alike path is left for
  a person).

- An agent launched on a named tmux server (MCP `tend_start_agent`, and
  now tendd) looks up its new pane on that server only. A pane with the
  same `%N` on another server could be registered in its place.

## [0.10.17] - 2026-11-13

### Added

- Turn-boundary delivery for opencode. At a clean turn end, `tend hook
  opencode` returns the requests the user authorized for the session, and
  the plugin hands them to opencode's own prompt API (1.x `promptAsync`, 2.x
  `session.prompt` with `queue` delivery) instead of typing into the pane.
  An interrupted or failed turn gets none, and an offer is held back if the
  session was prompted again first.

### Changed

- A Codex swap relaunch starts with `-c check_for_update_on_startup=false
  -c tui.resume_cwd="session"`, so a relaunched pane never stops on Codex's
  "Update available" menu or its session-directory question; both were
  answered by keystroke before, the directory the same way (the session's).
  Worker launches still meet them, so the dialog entries stay as their
  fallback.

### Fixed

- Codex hook trust (follow-up to #521): the audit and carry-over ask the
  Codex release an agent actually runs (the swapped agent's own binary;
  aas's shim for launches and `tend doctor`) instead of whichever `codex`
  comes first on `PATH`: older releases hash hooks differently and reported
  trusted homes as stale. Codex is asked from an empty directory, so a
  home's own hooks are not mixed with the project hooks of `$HOME/.codex`
  (rtzr's "never trusted" hooks were those). `tend doctor` and the swap note
  print the home as Codex resolves it (`…/aas/profiles/…` once `asx` links to
  `aas`), and `tend agent start` / work launches onto a Codex account carry
  trust over too, not only swaps.

### Removed

- The `gemini` engine for `tend ask` (headless `gemini -p`, `GEMINI_API_KEY`),
  the last use of the Gemini CLI. A config written for it still loads with a
  warning: `[ask] agent = "gemini"` starts on `claude`, and an
  `[ask.providers.<id>]` table on the engine lists as no provider and can be
  removed with `tend ask provider remove <id>`. Earlier Gemini answers stay in
  Ask history; asking in one of those conversations says the provider was
  retired. Tend for Mac drops the engine from its provider list.

## [0.10.16] - 2026-11-13

### Added

- "Needs you" covers the Fleet: one section per host, each saying what it
  covers. A new read-only Fleet operation, `decision_queue`
  (`fleet_decision_queue_v1`), brings a host's whole queue; older hosts
  contribute their operator questions and waiting agents and say when older
  questions may be missing. A question on a control-mode host can be
  answered from the page after tend checks it is addressed to the operator
  console there.
- Webhook messages link to the agent's card on the dashboard's "Needs you"
  page (`[sinks.webhook] dashboard_url`, defaulting to the sign-in public
  URL); the generic payload carries it as `link`.
- Decide from the web: the "Needs you" page answers questions (an option
  or your own words, or decline) and accepts, sends back or withdraws
  results, through the same daemon paths as the Mac app. Operator-only with
  the session CSRF proof; repeats change nothing; each decision names who
  made it (`web:<email>`) and is audited to `dashboard-decisions.jsonl`.
  Dashboard pages can no longer be framed by other sites.
- The decision queue puts tend's own check results first. A result filed on
  a verified Work carries `verification` (each check's command, exit status
  and output tail, set only by tendd); `tend review queue` shows
  `[3/3 checks passed]` before the agent's words, and `tend review show`
  prints "checked by tend" ahead of the agent's summary and evidence.
- tendd verifies a result before the person sees it. When an agent files a
  result (`tend_file_result`, `tend work done --summary`) on a Work with
  declared checks, or on a request sent for one, or completes it with
  `tend work done`, tendd runs the checks in the Work's directory (time limit
  per check and in total, last 40 lines of output kept). All passing: the
  record carries each as evidence marked as run by tend (`"verified": true`).
  Any failing: nothing is filed, the Work stays in progress, and the agent
  gets `checks_failed` with the output.
- The web dashboard has a "Needs you" page (`/needs`, linked from the top
  bar): the decision queue and its history, phone-first, from the same daemon
  reads as `tend review queue` and the Mac app. Operator-only:
  `GET /api/decisions` and `/api/decisions/history` need the token or an
  operator sign-in, never a viewer, public-read or anonymous visitor.
- `[swap] relaunch = "respawn"` relaunches a swapped agent by respawning
  its pane through the login shell (a shell is left after the agent exits)
  instead of typing the line into the pane's shell. The default stays
  `"type"`. A shell running anything besides the agent is still typed
  into. Every relaunch now exports a fresh `TEND_SWAP_LAUNCH_ID`, reported
  as the outcome's `launch_id`; a relaunched process whose environment names
  another one gets no follow-up or draft.
- A Claude Code or Codex session that starts, resumes or compacts is told
  what it owes and awaits in the mailbox: requests it claimed and still owes a reply to, requests queued for it, its own
  requests waiting for replies, questions waiting for you, and replies ready
  to read. A few lines from its `SessionStart` hook; nothing is claimed or
  changed.
- `tend doctor` reports how agent-to-agent requests that expected a reply
  ended, for each of the last four rolling weeks by creation time: replied,
  expired, cancelled, still open, and how many carry `reply_overdue` or
  `wake_unsubmitted` as their latest recorded interruption, with shares. The
  daemon's collaboration health carries it as `weekly_outcomes`.
- A Work can carry acceptance criteria and declared checks:
  `tend work plan --accept TEXT --check CMD` (repeatable; `--no-acceptance`,
  `--no-checks`), the same flags on `tend work up`, and `acceptance` /
  `checks` on `tend_start_work`. They are stored on the Work's plan
  (`work_verify_v1`) with who declared them, run where the Work last started,
  and shown by `tend work show`. An agent cannot change acceptance or checks
  the person or another agent declared.
- A daemon swap registers its follow-up with the store before typing it,
  like every guarded prompt delivery, so the hook is attributed to tend
  (`origin: tend`), and reports whether the prompt hook that came back was
  that registered prompt (`follow_up.receipt`, "tend's receipt" in
  `tend swap --status`).

- `collaboration.hook_transport = "primary"` (default `off`, per host): a
  hook-capable worker is offered its queued requests at its own turn
  boundary instead of waiting to go idle and be typed into, and a sender is
  told at its turn boundary that replies are ready. Typed wakes remain for an
  agent that is idle with nothing offered in the last five minutes.

### Changed

- tendd runs `work up` itself instead of starting the `tend` CLI and
  waiting on it. This covers `work up` from the Mac app, the dashboard and
  IPC. The request, the config file, the environment and the result are the
  same as before. What changes: a daemon and CLI mid-upgrade no longer
  disagree about Work, errors carry their real cause rather than a stderr
  line, and a `tend` binary missing next to tendd no longer breaks it.
  `TEND_WORK_UP_CHILD=1` brings back the CLI child.
- tendd also launches pipeline agents whose dependencies just finished
  (`tend work reconcile --all`) itself, instead of starting the `tend` CLI.
  `TEND_RECONCILE_CHILD=1` brings back the child; `TEND_PIPELINE_CLI` still
  names a program to run instead. Agent start, snapshot restore and Fleet
  commands still use the child for now (see
  `docs/proposals/WORK_IN_CORE.md`).
- Account swap binds the conversation it resumes from the provider's own
  record for the exact process on macOS and for Codex too, not only for
  Claude on Linux. On macOS Claude's `sessions/<pid>.json` `procStart`
  (`ps -o lstart` in UTC) is compared with the process start to the second,
  and the aas profiles under `~/Library/Application Support/asx/profiles`
  are searched. A Codex TUI is bound to the rollout it has open, confirmed by
  that rollout's `session_meta` record. Where neither can be read the swap
  falls back to the registry and the command line as before; a record that
  disagrees with them leaves the agent alone, and so does a verified plan
  whose record cannot be read again right before the stop.

### Fixed

- opencode works with tend on macOS and with opencode 2.x, checked against
  the real opencode 1.19.5 and 2.2.7 TUIs:
  - `tend init` wrote the plugin under `~/Library/Application Support` on
    macOS, which opencode never reads; it now writes to `~/.config/opencode`
    (or `$XDG_CONFIG_HOME/opencode`) and removes the misplaced copy.
  - The 1.x plugin forwarded nothing: it piped through Bun's `$`, which has
    no `.stdin()`. It now spawns `tend` itself.
  - opencode 2.x replaced the plugin API and refused tend's plugin. `tend
    init` also installs `plugins/tend/tui.ts`, a 2.x TUI plugin that runs in
    the pane and translates 2.x's events (see `docs/OPENCODE.md`).

- A Codex swap no longer stops on "Hooks need review" because the new
  account's home lacks trust the user already gave. Codex keys hook trust by
  the `CODEX_HOME` path (`hooks.state."<home>/config.toml:<event>:0:0"`), so
  aas profiles sharing one `config.toml` still need an entry each, and a
  profile unused since tend rewrote its hooks kept the old hash. Before the
  relaunch, tend asks Codex's app-server (`hooks/list`) which hooks wait on
  review under the target home, and copies a `trusted_hash` only when Codex
  reports the same hook (same event, same current hash) trusted as the
  user's own under another account home on this machine
  (`config/value/write`, so Codex writes its own file through the symlink). Nothing the user never trusted is trusted; the menu is never
  answered. When it shows anyway, the swap ends `hook_review_pending` naming
  the pane. `tend doctor` (and `tend init` after rewriting the Codex hooks)
  lists homes whose trust is stale.

## [0.10.15] - 2026-11-12

### Added

- `tend work link WORK --github OWNER/REPO#N | --linear KEY` attaches an
  issue or pull request to a Work record, and `tend work refresh WORK`
  (or `--all`) re-reads its title and state. Read-only, no agent turn: `gh
  api` for GitHub, the GraphQL API with `LINEAR_API_KEY` for Linear
  (`work_external_v1`).
- `tend work dispatch-status` (and `tend_dispatch_status`) includes the
  result records filed on the dispatched Work: summary, decision asked for,
  evidence, and the person's disposition and note, refreshed on every read.
- Tend for Mac: Home's **Your turn** lane and the Review sheet show the
  daemon's decision queue. Questions agents asked you and requests for review
  are cards with the decision needed, the asker's options as buttons, their
  recommendation, and evidence chips. Answers and dispositions are recorded
  by tendd (a human-request reply, `review_dispose`). A commit or range opens
  a read-only Changes view of that revision in one click; a pull request opens
  in the browser. Older daemons fall back to the review list and the console
  mailbox.
- Tend for Mac records Home's decisions with tendd instead of in its own
  settings: Looks Good, Send Back, and answers typed or chosen for a waiting
  agent become review records (`review_record`), so `tend review history`
  shows them and Home hides a reviewed result from tendd's record. Existing
  Looks Good marks are recorded once and then removed from the app's
  settings.
- Tend for Mac: the Review sheet has a **History** of decided items, newest
  first, from tendd's `decision_history`: what was decided, what you said and
  when.
- `swap_health` reports `module_off` (capability `swap_health_module_v1`)
  when the daemon's account module is off. Tend for Mac then disables
  Settings › Accounts with what to set to turn it on, and hides the menu-bar
  account usage chip and its panel.
- Tend for Mac: Home shows a **Backlog** column of planned Work
  (`tend work plan`, `work_backlog_v1`) with **Start**, which runs
  `tend work up` from the saved plan.

### Fixed

- A tendd started on its own socket or config with its own `TMUX_TMPDIR` (a
  test, a demo) no longer discovers and tracks the user's real tmux agents
  in `/tmp/tmux-<uid>`; it watches only the tmux servers in its own
  directory.

### Changed

- Execute tasks no longer edit the same files at once by accident. An
  `execute` request now reserves the paths it names (no paths means the
  whole checkout), and tendd refuses a new one, or a move of one to a slot
  successor, that overlaps a reservation held by another agent; the error
  names the open request. An execute request must expect a reply and its
  recipient must have a known working directory. Set `allow_path_overlap`
  (MCP) or `--allow-path-overlap` (`tend msg send`) when sharing is intended
  (`collaboration_execute_overlap_v1`).
- Session-activity sampling lists tmux sessions and clients in one `tmux`
  call instead of two, every 5 seconds.

## [0.10.14] - 2026-11-12

### Added

- A Work backlog. `tend work plan WORKSPACE/WORK --title … --prompt …
  [--pipeline …] [--priority N]` records a Work without launching it,
  `tend work list --stage queued` lists the backlog in priority order,
  `tend work up WORK` starts a planned Work from its plan and moves it to
  in progress, and `tend work show WORK` prints what was asked, done and
  decided (the result records and their dispositions) even after the window
  closed. tendd now owns the Work store for IPC and the dashboard together
  (`work_backlog_v1`).
- Every agent row records where its current state came from:
  `state_source` in `tend status --json`, the IPC agent rows and
  `state.json` carries the kind of signal (`hook`, `provider_record`,
  `pane_inventory`, `screen`, `timing`, …) and when it was observed
  (capability `agent_state_source_v1`). Hooks, the Codex rollout poll, screen
  detection, the herdr bridge, discovery and each reconciler sweep stamp it.
- `tend status -v` lists each agent's state source and when it was observed
  (`~` marks a heuristic such as `~screen` or `~timing`), and `tend doctor`
  counts the live rows by source (`tend doctor -v` names the inferred ones).

### Changed

- MCP: `tend_wait` waits on any handle (a request id, Fleet requests
  included, a dispatch, a swap job, or a pane's next state change), and
  `tend_guide` takes a `topic` (`collaboration`, `room`, `launch`). The six
  tools they replace (`tend_wait_reply`, `tend_fleet_wait_reply`,
  `tend_wait_for_change`, `tend_dispatch_status`, `tend_collaboration_guide`,
  `tend_room_context`) are no longer listed but keep working, and their results
  name the replacement. `tools/list` drops from 52,864 to 50,149 bytes.
- MCP: `tend_status` also finds agents by task (`query`), lists recent
  prompts (`history_limit` without `pane`) and reads a Fleet host (`host`);
  `tend_send_prompt` and `tend_start_work` take `host`/`commit` for Fleet;
  `tend_agent_search` expands a hit with `event_id`. The eight tools they
  absorb stay callable but unlisted. 23 tools, 45,984 bytes.
- MCP: `tend_call_peer` is the one way to send a request (`exact` or
  `intent=notice` for exact mailbox delivery, `host` for Fleet), and it no
  longer waits for the reply by default (`wait=false`; the reply arrives as a
  wake). `tend_inbox` reads history and peer replies with `view`;
  `tend_update_request` also cancels and withdraws reply wakes (`action`).
  Ids the daemon stamps from your pane (`thread_id`, `workspace_id`,
  `work_id`, `run_id`) are no longer advertised. 16 tools, 26,607 bytes,
  about half of the 52,864 this stream started from.
- The installed Tend agent instructions match the new MCP surface and are
  shorter: the collaboration skill drops from 13,982 to about 6,000 bytes,
  the bootstrap from 3,798 to about 2,600, the workflow examples from 5,539 to
  about 3,000. Sending work is documented as returning at once, with the
  reply arriving as a wake. The collaboration guide's next steps name the
  listed tools.
- `tend_send_prompt` to a Fleet host (and the retired
  `tend_fleet_send_prompt`) is gated like a local send: only an Idle agent
  is typed into unless `force=true`, checked by that host's daemon under its
  pane input guard. Both this tendd and the host must advertise
  `fleet_send_prompt_gate_v1`; otherwise a non-forced send is refused.
  `tend fleet watch` and `tend fleet send` are unchanged.

### Fixed

- Dashboard OIDC sign-in, viewer accounts and pane/window sharing are back.
  0.10.12 removed them on the belief that no live config used them. One
  did: a dashboard published through a tunnel with `[dashboard.login]` and
  `[dashboard.sharing]`, which answered 403 after the upgrade. The code is
  restored as it was in 0.10.11, behind the `dashboard` cargo feature that
  only `tendd` builds with. Existing `[dashboard.login]` and
  `[dashboard.sharing]` sections, enrolled operators
  (`dashboard-operators/`) and share databases (`dashboard-sharing/`) work
  again unchanged. The 0.10.12 warning that called these sections ignored is
  gone.
- The BarShelf `tend Watch` widget (`widgets/tend-watch`) is back. 0.10.12
  deleted its source, but tend was its only home: BarShelf's gallery installs
  it from this repository, and four installed cards (this Mac plus three SSH
  hosts) were in daily use. It is restored unchanged and still reads the current
  `tend status --json`. The install command in `docs/WATCH.md` now points at
  this repository instead of a path in the BarShelf repository that never
  existed.

### Fixed

- One precedence rule now decides whether a daemon observation may change
  an agent row, replacing per-site timestamp checks. An older Codex rollout
  record or screen capture can no longer undo a newer hook, and a heuristic
  alone (screen text, a process name, a timer) can no longer stop a row a
  hook described. The sweep that stops rows whose pane has run no agent
  process for an hour now also needs the multiplexer to report a shell in
  the foreground, so an agent running behind a wrapper (`aas`, `node`) is
  never stopped by it.

## [0.10.13] - 2026-11-12

### Fixed

- The Tend for Mac download has its app icon again. 0.10.12 was built with an
  Xcode too old for the new Icon Composer icon, so the app showed a generic
  icon. Release and CI builds now pick Xcode 26 or newer and refuse an app
  that comes out without an icon.

## [0.10.12] - 2026-11-12

### Changed

- The web dashboard's HTTP server (axum, the embedded web assets, the
  router and its handlers) is now behind a `dashboard` cargo feature of the
  `tend` library, which only `tendd` enables. `cargo build -p tend-cli` and
  `cargo install --path crates/tend-cli` no longer compile axum, rust-embed
  or the server. The dashboard itself is unchanged.
- `docs/DIRECTION.md` tiers now match what tend is for. The review queue and
  decision record are Core. `tend stats` (with its report and activity views),
  `tend timeline` and the 16-step `tend onboard` live tour move to a new
  **Labs, frozen** tier: kept working, no new features. cmux and zellij are listed as adopt-only Labs
  backends (README host table, `docs/CMUX.md`); no further work is planned on
  them unless they show use. Their code paths are unchanged: `HostKind` is part
  of the IPC protocol and the Mac app, so removing them is not a contained
  change. `docs/MACOS.md` and the README describe the Mac app's Home screen.
- The macOS app shows each agent with its product's official logo, exactly
  as the vendor publishes it, instead of a stand-in SF Symbol. That covers
  Claude Code (the Claude spark), Codex (the OpenAI blossom) and
  Antigravity, plus the Anthropic symbol for the Anthropic API engine and
  the Gemini sparkle for the Gemini Ask engine.
  OpenCode's mark appears only where its brand minimum size and clear space
  fit, and its name shows everywhere else.
  - The logos appear on Fleet Home cards, stages and agent rows, Quick Look,
    the sidebar's agent rows, Command Center, the Watch inspector, Ask
    providers and answers, Automation rule chips, pipeline program chips,
    the Accounts provider groups, and the New Agent and onboarding agent
    pickers.
  - In the menu bar, a logo is drawn on its own, with no coloured disc.
    Claude and Codex faces also draw in the status item now. Before, they
    showed an empty circle.
  - The logos are third-party trademarks and are not covered by Tend's
    licence. Sources are in `apps/tend-macos/Resources/AgentLogos-NOTICE.md`.

### Added

- `tend review show` prints the command that opens each piece of evidence:
  `git show`/`git diff` (with `--stat`) in the recorded checkout, `gh pr
  view`/`gh pr diff` for a pull request, and the command for a test. A
  `commit:` anchor counts as evidence. Nothing is run for you.
- Agents file a finished result with one call: the `tend_file_result` MCP
  tool, or `tend work done --summary "..." [--commit SHA] [--evidence ...]
  [--decision-needed ... --option ... --recommend ...]` in a managed
  pipeline. Either files an open review item on the agent's Work alias (or
  its session) with the structured decision, so the person decides from the
  record instead of the pane. `tend work done` files the record before
  completing the alias, and repeating it returns the same record. The
  installed agent guide now says finishing work means filing it.
- `tend review queue` lists everything waiting on you in one ordered list:
  human requests (with options and recommendation), agents blocked in their
  pane, then open review items. `tend review history` lists what was decided:
  review dispositions with their notes and answered human requests with the
  answer. `tend attend --list` now shows open human requests and the review
  count too. Served over IPC as `decision_queue` / `decision_history`
  (`decision_queue_v1`).
- Review items and human requests can carry a structured decision: what
  needs deciding, the options, the asker's recommendation and typed
  evidence (commit, pull request, diff range, test command with its result
  and output tail, path). `tend review request` takes `--decision-needed`,
  `--option`, `--recommend` and `--evidence`; `tend_request_attention` takes
  `decision_needed`, `options`, `recommendation` and `evidence`, and `body`
  keeps working on its own. A tendd without `review_decision_v1` /
  `collaboration_human_decision_v1` gets the options and recommendation
  folded into the request text instead of losing them.

### Changed

- `tend_send_prompt` (MCP) now types only into an idle agent. A working
  agent, one at a permission prompt or menu, and an untracked pane are
  refused with `target_not_idle` and nothing is typed; pass `force=true` when
  a person asked for that keystroke. `tend watch` and Tend for Mac are
  unchanged. Daemon capability `send_prompt_state_gate_v1`.

### Removed

- `tend graph`, the interactive terminal collaboration graph. It was a fourth
  view of the same collaboration data that `tend watch`, the dashboard and Tend
  for Mac already show, and nothing in use depended on it. Its Korean-only
  guide (`docs/GRAPH.ko.md`) is gone with it. `tend graph` now fails as an
  unknown command; it never had config keys.
- The BarShelf `tend Watch` widget (`widgets/tend-watch`). The Tend for Mac
  menu bar covers the same summary. `tend status --json`, which the widget
  read, is unchanged, so a copy installed from the BarShelf gallery keeps
  working.
- The `tend-zellij-plugin` crate. It was a WASM stub the zellij backend never
  received data from. zellij support stays at the CLI baseline it already had
  (adopt-only: observe hooked panes and jump to them, no capture or send).
- Dashboard OIDC sign-in, viewer accounts and pane/window sharing
  (`[dashboard.login]`, `[dashboard.sharing]`, the `/auth/*`, `/share/*`,
  `/api/operators`, `/api/viewers` and share-admin routes, the access and
  shares dialogs, and the `openidconnect` dependency with the two advisory
  exceptions it needed). They were multi-user features in a single-user
  tool whose dashboard is off by default, and nothing in use depended on
  them. The loopback dashboard and its bearer token are unchanged; the token
  is now the only credential. A config that still has either section loads
  with a warning and the section is ignored. `/api/access` no longer reports
  `login` or `capabilities.pane_sharing`. Enrolled accounts and share
  databases under the data directory (`dashboard-operators/`,
  `dashboard-sharing/`) are no longer read and can be deleted.
- The Google Gemini CLI is no longer a supported agent. Google retired it for
  consumer tiers in June 2026 in favour of the Antigravity CLI (`agy`), which
  tend keeps supporting in full. Gone: the `gemini` hook adapter and its
  `tend init` component, the `gemini` launch profile (`tend agent start`,
  `tend start`, the MCP `start_agent`/`spawn_agent` enums, pipelines, the
  watch spawn form and the Mac app's New Agent sheet), discovery of `gemini`
  panes, and the `gemini_cli` agent kind. Existing installs keep working:
  `tend init` removes the hooks an older tend wrote into
  `~/.gemini/settings.json` (the rest of that file and agy's own
  `~/.gemini/config/hooks.json` are untouched), `tend doctor` reports any that
  remain, and `tend hook gemini` stays as a silent no-op until then. A config
  that still names `gemini` (`[agent.gemini]`, `mcp.guide.agent`, an
  automation rule's `agent`) loads with a warning; launching through it fails
  with the reason, and a rule's `gemini` filter matches no agent instead of
  widening to every agent. Stored rows with the `gemini_cli` kind load as
  `unknown`. The headless `tend ask` Gemini engine is unchanged in this
  release.

### Changed

- Account swapping is now an optional module, `tend-aas`. It covers
  `tend swap`, the `swap_account` automation action, `tend_swap_account`,
  swap jobs and `[agent.<program>].account` launches. A config switch,
  `[modules] accounts = true | false`, turns it on or off. When the switch is
  unset, the module is on only if the config already uses accounts
  (`[agent.<program>].account`, `[[accounts.<provider>]]`, a `swap_account`
  rule, or a `[swap]` table). A fresh install leaves it off, and an existing
  swap setup keeps working after the upgrade with no edit. `tend doctor`
  reports the module's state, and if this host has swap jobs from before
  while the module is off, it names the line to add. With the module off,
  `tend swap` and `tend_swap_account` say "the account module is not
  enabled" and send nothing, an account-routed launch starts the agent bare
  and says why, and a usage limit still shows as attention and still fires
  `resume-after-limit`. Release builds include the module (cargo feature
  `aas`, on by default); `--no-default-features` builds `tend` and `tendd`
  without it.
- opencode is supported at the same depth as Claude Code and Codex. The
  `tend init` plugin (`~/.config/opencode/plugins/tend.ts`) now forwards
  opencode's own session, prompt, tool, permission and question events, and
  `tend hook opencode` maps only their documented shapes: an opencode pane
  goes working on a prompt, waiting on a permission prompt or a question,
  idle with the turn's response, and error on a failed request (not on Esc).
  Subagent sessions no longer register as extra agents, prompting another
  session in the TUI moves the pane's row, and other sessions in the same
  directory no longer write to it. `opencode` panes are discovered by process
  name like `claude`, `codex` and `agy`, so an MCP-spawned opencode worker is
  recognised before its first event. Re-run
  `tend init --component opencode-hooks` and restart opencode to pick up the
  new plugin. See [docs/OPENCODE.md](docs/OPENCODE.md).
- tendd now bounds the files it used to grow forever. The collaboration audit
  ledger rotates to `collaboration-audit.ndjson.1` at 8 MiB
  (`[storage].audit_max_bytes`); `backups/` under the data directory keeps the
  newest 5 entries (`[storage].backups_keep`); completed mailbox threads are
  pruned after 90 days by default (`[collaboration].retention_days`, `0` keeps
  everything) at startup and hourly rather than only at startup; and launch
  archives in `spawns/` that never completed expire after 90 days. The audit,
  backup and mailbox caps can each be turned off with `0`. The directory
  sweeps (`backups/`, `spawns/`) and the hook-spool drain run only in the
  default daemon; see Fixed for why.

- tendd spawns far fewer processes on macOS. In a 35-pane benchmark of
  hook-owned Codex panes behind a wrapper, tmux and `ps` spawns dropped from
  about 1,360 to about 190 a minute. The wrapper-pane agent lookup is memoized
  instead of taking a full `ps` table every 3 s; a Working hook-owned pane is
  re-captured every 15 s instead of every tick; the reconciler takes one
  process table per tick instead of two; each IPC connection no longer spawns
  `ps -o comm=` for its caller (the executable is looked up in-process); and a Codex hook checks its
  ancestry with per-process queries once, instead of two full `ps` passes.
- Screen detection, the pane→session cache and periodic discovery now share
  one `list-panes` per host, reused for 2.5 s with concurrent callers waiting
  on the one in flight; in the same benchmark `list-panes` dropped from 40 to
  26 a minute. Requests, Fleet and liveness reconciliation still list fresh.

### Fixed

- A tendd started on its own socket or config no longer prunes or drains the
  operator's real data directory. Before release, the new `backups/`
  retention ran in every tendd, including those the e2e test suite starts
  with a temporary `--socket` and `--config` but no `XDG_DATA_HOME`. On the
  maintainer's Mac, test daemons deleted 42 of 46 real install backups. Now
  only the default daemon (canonical socket, default config) sweeps
  `backups/` and `spawns/` and drains the hook spool, and other daemons log
  that they skipped it. Backups are ordered by creation time, a pass holds
  `backups/.prune.lock` and stages each victim in its own marked
  `backups/.tend-prune/` before deleting it, so
  concurrent pruners cannot delete a backup they should keep; and the e2e and CLI integration tests run
  with private `XDG_DATA_HOME`/`XDG_STATE_HOME`.

- A reply no longer goes unannounced when the agent that asked has been
  replaced or has exited. The reply wake follows the sender's alias (or role)
  to the one session that now holds it. If no session does, a recovery item
  tells you a reply is waiting for nobody.
- A hook event tendd did not take is no longer lost silently. The CLI used to
  ignore an ingest the daemon refused (a protocol mismatch while the CLI and
  tendd are on different versions read as success) and dropped an ingest that
  failed outright. Both now go to a small bounded spool
  (`hook-spool.ndjson`); tendd replays the events that are still current when
  it next starts, and `tend doctor` reports pending and replayed failures,
  naming a protocol mismatch and its fix.
- A peer that claims a request and ends its turn without replying no longer
  leaves the sender waiting silently. Its `Stop` hook reminds it of the
  request id (at most three times, five minutes apart); if it stays idle
  without replying, the request is marked `peer_interrupted` with reason
  `reply_overdue`, the sender's wait returns, and a recovery item reaches you
  if the sender does not act.
- A peer wake that was typed into an idle agent but never submitted (an
  unsent draft, a swallowed Enter) is no longer assumed delivered. After two
  minutes with no claim and nothing recorded on the agent since the paste (no
  prompt, state change or response), tendd re-delivers it once;
  if that is not submitted either, the request is marked `peer_interrupted`
  with reason `wake_unsubmitted` and a recovery item asks you to check the
  pane.

- A prompt sent from the dashboard or through Fleet while a peer's wake
  message was being typed into the same agent no longer merges with it. Both
  used to land on one input line and be submitted together by a single Enter;
  now each prompt waits for the one before it to be submitted. Dashboard and
  Fleet prompts to a worker that is being drained for shutdown are refused
  with `worker_draining`, as `tend` prompts already were.
- On macOS, tendd no longer marks a tracked task as stopped when its process
  is still running under another user, and no longer starts a `kill` process
  for every pid-tracked row while holding the agent registry.
- The macOS app no longer freezes an action that runs the bundled `tend`
  command (registering a host, drafting a pipeline, starting an agent) when
  that command prints a lot of output or errors.
- Quick repeated changes in the macOS app, such as double-clicking an
  automation's on/off switch, now reach tendd in the order you made them.
- Closing a Live Pane while it is still attaching no longer leaves the
  attach session running in tendd; a failure to end a pane's session is now
  logged instead of ignored.
- Refreshing in the macOS app right after an action, while a background
  update is already running, now shows the new state instead of waiting up
  to 15 seconds for the next update.
- The Tend app icon is full size in the Dock on macOS 26 and later. It was a
  pre-rounded image, which macOS shrinks into a grey plate; it is now an Icon
  Composer icon (`AppIcon.icon`) the system draws in its own squircle.

## [0.10.11] - 2026-11-12

### Changed

- The macOS Settings window has nine tabs instead of ten: General,
  Notifications, Menu Bar, Accounts, Ask, Agents, Automations, Fleet and
  Advanced, each with its own icon. Behaviour, Modules, Runtime and Dispatch
  are folded into them (Fleet has Hosts and Dispatch sections), every tab uses
  the same grouped form, and the window can be resized. Notification and
  collaboration settings apply as you change them; a "Restart tendd to apply"
  bar along the bottom offers the one daemon restart when a saved change
  needs it. The Automations run log shows the last 10 entries with Show All,
  the usage-limit policy moves to Accounts, and the raw configuration file
  opens in its own window from Advanced.

### Fixed

- The "Restart tendd to apply" bar now clears when tendd is restarted outside
  the app (`tend daemon stop`/`start`, a service restart). tendd's IPC `hello`
  carries a random per-process `boot_id` (capability `daemon_boot_id_v1`,
  also shown by the new `tend daemon status --json`), and the app reads it on
  every refresh and reconnect. Config writes return the `boot_id` of the
  daemon that served them, so a save is tied to the daemon that has to restart
  rather than to the last one the app saw. Against an older tendd the app
  falls back to a fresh hello and the socket owner's pid, looked up only after
  a reconnect or a write, with `lsof` bounded to 2 seconds and killed if it
  overruns.

## [0.10.10] - 2026-11-12

### Changed

- The app icon lights all four rooms in their state colours (coral error,
  amber your turn, green done, paper working) instead of four white rooms on
  graphite. The web mark beside "tend" on the site and dashboard uses the same
  colours.

### Fixed

- Daemon restarts preserve swaps that are waiting for an agent to become idle.
  Untouched targets in public swap jobs resume automatically under the same job
  key, after checking that the same agent process is still there. Targets already
  stopped or typed into when the daemon went down still need a person to inspect
  them (`needs_reconciliation`). Closed agents are skipped as `target_gone`;
  deferrals that outlive their resume window are skipped as `resume_window_expired`.
  The window is the original idle deadline for idle-wait jobs, otherwise 30 minutes
  from first deferral. Cancellation remains in force; unavailable follow-up text
  is withheld.
- A question an agent ends on says what it asks about. A short question
  ("진행할까요?", "Shall I go ahead?") now keeps the sentence before it on the
  same line ("정식 수정 두 개만 따로 PR로 올려 머지할 수 있습니다. 진행할까요?").
  Opening an asked card in Home also shows the response behind the question,
  scrolled to the end, so the proposal it refers to is on screen.
- Settings no longer warns about double and missing notifications at once
  when tendd's Delivery is off, and dims Tend's notification switches while
  macOS denies Tend permission. Provider card fields have visible labels,
  the fleet host icon field is wide enough to type in, and run-log reasons,
  launch options, pipeline agent names, the Dispatch update notice and the
  installed CLI line show translated, readable text instead of internal
  tokens. Usage-limit choices report which one is selected, rule switches
  carry the rule's name, host state is spelled out next to its dot, and
  decorative icons are hidden from VoiceOver.

## [0.10.9] - 2026-11-12

### Removed

- AIR support. Nothing was using it, so it is gone from every layer:
  the `air_artifacts` field on collaboration requests and replies, the
  `--air-ref` flag on `tend msg send` and `tend msg reply`, the matching MCP
  arguments, the `AIR PLAN`/`AIR TRACE` badges in watch and the dashboard, the
  `air_handoff` guide entry, and the macOS AIR module (workflow export and
  import, run-evidence export, and the AIR Workbench launcher). Stored requests
  that still carry `air_artifacts` load normally; the field is ignored. A peer
  on an older version can keep sending it, and this version ignores it.

### Fixed

- The daemon removes terminal launch archives after 30 days, retaining live
  agents’ launch records and unfinished launch tickets.
- The Mac app lists swap accounts configured in `config.toml`, falling back to
  optional aas accounts through the daemon, and explains unavailable providers.

## [0.10.8] - 2026-11-12

### Fixed

- A Claude turn's last response is the text the `Stop` hook carries, not the
  transcript tail. The hook can run before Claude Code writes the final
  message, so tend kept the turn's earlier text. A turn that said "I'll ask
  you two questions", asked them in a dialog, and then finished showed as
  still asking, with that sentence as the question. The transcript still
  decides a rate limit and fills in for Claude Code builds that don't send
  the text.
- tend builds on Windows again. It had not compiled there for several releases
  (the IPC client, the listener scan and Linux-only helpers). On Windows,
  `tend servers` reports listening servers as unavailable for now.

## [0.10.7] - 2026-11-11

### Fixed

- Home stages multi-select answers locally: checkbox clicks update immediately,
  and Send selections reconciles the latest screen and sends one key batch with
  a single final Enter. Changed questions are rejected before sending; older
  remote runtimes show an update notice instead of accepting unsupported keys.
- Claude folder/settings trust and Codex hook review gates are visible through
  screen detection before hooks run. A blocked dedicated worker can recover
  after the person answers setup, using a fenced, read-only readiness probe.

- `tend swap --host <alias> … --when-idle [--idle-timeout …]` is accepted by
  the Fleet host. 0.10.5 sent the switches but the host's allowlist refused
  them ("`swap` does not accept \"--when-idle\" here").

## [0.10.6] - 2026-11-11

### Added

- An agent that ends its turn by asking you something in prose ("머지해도
  될까요?", "Should I drop the legacy path?") now counts as waiting on you
  instead of plain idle: `tend attend`, the tmux status segment, `tend peek`,
  the tendd notifier and the Mac app (Home's "Your turn" lane with the
  question and a reply field, the menu bar and Dock counts, an "asked you"
  notification) list it until the next prompt. tend infers this from the
  turn's last response; self-answered questions, quotes, code, courtesy
  closers and offers do not count. Rows carry `awaiting_reply`
  (`awaiting_reply_v1`); their state stays `idle`, so older clients are
  unaffected.
- tend's MCP server tells every agent to use `tend_request_attention` when it
  is blocked on a decision only the person can make, instead of only asking
  in prose.

### Fixed

- A long assistant response kept only its first 4 KB, losing its ending;
  responses now keep their start and end.

## [0.10.5] - 2026-11-11

### Added

- `tend swap --all --to same --when-idle` restarts each agent in place on
  its identified current account after it becomes idle, for example to pick
  up upgraded hooks and MCP configuration. Busy targets remain pending in
  daemon jobs for up to `--idle-timeout` (default `6h`); status shows pending
  targets and cancellation stops waiting. Unknown accounts are skipped,
  bare launches stay bare, and `--force` still stops mid-turn immediately.
  Available through `tend_swap_account` and Fleet `--host` as well.

### Fixed

- A second `tendd` started while one already serves the socket (for example
  launchd's copy next to one started by hand) now exits before loading or
  writing anything. Before, it loaded the registry, ran its notifiers and
  snapshotter, then failed to bind; with launchd restarting it every ten
  seconds, one host logged 550 such runs in 90 minutes, each rewriting
  `state.json` from a near-empty registry.
- A new Codex worker that stops at "Hooks need review" is now reported as
  waiting on that review (tend never trusts hooks for you) instead of "busy or
  has a draft". A Codex placeholder cut short by a narrow pane (`› Ask Codex
  to`) is no longer mistaken for a draft, so such workers are ready.

- `send_prompt` refuses untracked tmux/rmux panes instead of injecting into a
  colliding pane on the default server. Optional `socket` explicitly targets a
  server; optional `session_id` rejects a stale agent target. Both are available
  through `tend_send_prompt` and the IPC client. MCP uses its caller's tmux/rmux
  environment when `socket` is omitted; callers outside those hosts must supply
  it for untracked panes. Registered legacy rows without a socket retain their
  previous backend-default behavior. (#413)
- Retried `prompt_submitted` ingest events no longer duplicate prompt history,
  including retries against records loaded from disk after restart. Prompts
  strictly older than the latest ingested adapter event no longer revive stopped agents
  or overwrite newer prompt/activity data. The protocol now states the retry
  limits of other event kinds explicitly (#412).

- Workspace snapshots now keep a Claude or Codex agent’s environment-selected
  account home, so restore and reload resume it on the same account. Only
  `CLAUDE_CONFIG_DIR` or `CODEX_HOME` is saved; explicit account wrappers
  keep their selection. Older snapshots remain readable.
- `scripts/migrate-from-muxa.py` now renames MCP tool names left in prompt
  templates, skills and permission rules (`muxa_call_peer` → `tend_call_peer`,
  `mcp__muxa__muxa_status` → `mcp__tend__tend_status`). Before, a migrated
  pipeline prompt could tell agents to call a tool that no longer exists.
- `tend msg expire` and `--dry-run` use bounded IPC responses even for thousands
  of stale requests. Human decisions, recovery questions, `--quiet-only`, and
  exact-ID filters retain their existing protection. CLI `--json` now returns
  `{total, truncated, requests}` instead of full request objects: at most 100 small
  previews with ID, kind, sender/recipient labels (64 characters each), and queued
  date (oversized imported IDs are omitted). Text output retains those preview
  details and the explicit no-match message. Existing daemons fall back to the
  filtered expiry operation, retaining its safety checks; their old full responses
  can still exceed the IPC limit until the daemon is restarted after upgrading.
- `tend doctor` checks live bindings and workspace marks through the selected
  host, including `TEND_HOST=rmux` on Unix. Workspace marks are read from sessions
  alone, so SSH shells need no current client, window, or pane target. Checks
  require an existing rmux socket (a pane endpoint on Windows) and use rmux's
  no-start flag, so diagnostics never start a server.
- `tend doctor` now checks every provider home agents actually use, not just
  the active one: each configured `[[accounts.claude|codex]]` home and the
  home of every running Claude/Codex process of yours (its `CLAUDE_CONFIG_DIR`
  or `CODEX_HOME`, else its `HOME`'s default). A home with no tend MCP server,
  a disabled one, a conflicting `tend` entry or an unreadable config is listed
  with the number of processes reading it. Before, agents started under an
  account profile (aas or `[[accounts]]`) could run without tend tools and
  nothing warned.
- `tend init --component agent-mcp` also registers the MCP server in
  configured accounts' homes; the new `--all-homes` adds every home a running
  agent reads. Other homes get the MCP entry only, and uninstall still follows
  the ownership manifest.

## [0.10.4] - 2026-11-11

### Changed

- macOS: the shortcut that shows agents from any app is now off until you
  pick one in Settings › General › Home. It used to take ⌥Space from every
  other app by default; a shortcut you already picked is kept.

## [0.10.3] - 2026-11-11

### Added

- macOS: a review card shows the commands the agent ran since the request
  and what came back, from its own records, above the agent's report of
  the result (now labelled as such): the latest six calls paired with their
  results by call id, with provider-recorded errors and calls with no
  result yet. Long results keep their start and end; clipped text, and
  incomplete records, are marked, and each call shows the
  `tend agent read <event>` command for the full text. Read from this
  Mac's records over a new daemon request (`turn_evidence_v1`) bounded by
  the reviewed prompt's time; for an agent on another host the card says
  where to read them instead of looking its session up here.
- Agents record who caused their latest prompt when tend delivered it
  (`last_prompt_origin`, `prompt_origin_v1`): a person via tend, a peer,
  automation, or tend without a declared purpose; `unknown` when no tend
  delivery matched (typed in the pane, or generated by the provider). tend
  registers each prompt before typing it and stamps the provider's hook that
  reports the exact same text in the same pane, once, as it is recorded.
  Covered: IPC `send_prompt` (with an optional declared `origin`), local and
  relayed Fleet `send_prompt` (relays register through `expect_prompt`),
  collaboration wakes (peer), `fleet watch` (person) and the MCP Fleet tool
  (peer). Account-swap resumes, worker stops and the web dashboard stay
  `unknown` for now. macOS: every send from the app is declared as the
  person's, and Home's review queue decides "asked by you" from the
  recorded origin first, keeping the prompt-envelope text check only for
  unknown origin.
- `review_record` (`review_record_v1`): a claim and its disposition
  recorded in one transaction, for a person who says they reviewed a
  result. Needs an idempotency key; a retry returns the same item, an open
  item under the key is decided, a different decision conflicts.
- macOS: Home's review sheet lists explicit review requests (from agents or
  people, `tend review request`) above the results it gathers, with Accept,
  Return (with a note) and Withdraw. Looks Good on a result also records it
  with this Mac's daemon, asked and accepted in one step, keyed by the
  result and its exact state; the local mark still decides what Home hides,
  so nothing changes when the daemon cannot record. Scoped to this Mac's
  daemon: review stores on different Macs do not sync.

## [0.10.2] - 2026-11-11

### Added

- Work rows carry an `idle` detail when the board files an automatic Work
  as queued although an agent already worked on it: `finished_turn` (its
  latest response came after its latest prompt) or `turn_without_output`
  (prompted, no newer response captured). The board shows "idle" instead of
  "queued", which now means never started. Judged from each agent's own
  prompt and response times (agents now record `last_response_at`), not
  Work metadata, so editing a title changes nothing; explicit stages keep
  their meaning, and nothing moves a Work to review on its own. The field
  is additive; older clients still read the stage as before.
- `tend review request | list | show | accept | return | withdraw`: a review
  item is an explicit request that one result (a session, a Work alias or a
  collaboration request) be looked at, kept until someone accepts, returns
  or withdraws it. tend never creates one from what it observes. Requests
  can be idempotent (`--key`), each new request for a target takes the next
  generation, dispositions are final, and actors are declared, not proven.
  Stored owner-only in `reviews.sqlite3` with an event log; control
  characters are refused. `tend status-line --needs-attention` adds
  `◇ N to review · <oldest age>`. See `docs/REVIEW.md`.

### Fixed

- `tend restore` no longer leaves resumed Claude panes stuck on the
  "Accessing workspace — trust this folder?" prompt. Claude asks again on
  `--resume` when the relaunch bypasses a shell trust helper or a wrapper
  such as `aas` points it at another account's config. Restore now watches
  each relaunched Claude pane for up to 20s and answers the prompt only when
  the folder it names is the one saved for that pane. The whole dialog has
  to be on screen and nothing of Claude's running screen may be, so a
  conversation quoting the dialog is never mistaken for it. Restore sends at
  most one arrow press and confirms only after a capture shows "Yes"
  selected, never on "No, exit" (the default in current builds). A pane
  is reported for you to check and gets no follow-up nudge when it is left
  on the prompt (its folder differs, or the arrow did not land) or when its
  screen was not recognized within the time. The nudge also waits for
  Claude's own screen and never types into anything that looks like a trust
  dialog.

## [0.10.1] - 2026-11-11

### Added

- `tend servers` lists TCP servers still listening on this host that tend
  is associated with: under a pane where tend tracks an agent (matched by
  socket and pane, through ancestors older than the process), or inside a
  worktree tend created. Each row keeps that evidence and an honest status:
  its Work completed, agent stopped, idle, in error, needs input, working,
  or unknown. Association is not proof an agent started a process, and
  nothing is stopped. Only this user's processes are listed, by executable
  name and working directory, never argv; agent CLIs' own listeners are
  left out. A scan that could not run says so instead of reading as "no
  servers", and partial association (cmux panes, a missing daemon) is
  stated. Fleet `server_inventory` (`fleet_servers_v1`, relays
  `server_inventory_v1`) carries it, read-only.
- macOS: Home › Hosts › Leftovers has Worktrees and Servers tabs.
- `tend worktrees set-aside`, `restore` and `delete` clean up the worktrees
  tend created. Set aside moves a worktree with no blocker into
  `.tend-set-aside` next to it with `git worktree move`, so its files,
  ignored ones included, and its git data are kept; restore moves it back.
  Delete removes a set-aside worktree with `git worktree remove` (never
  `--force`); its local files cannot be brought back. Before either, the
  checked-out commit is pinned under `refs/tend/set-aside/<id>/<commit>`,
  which tend never removes. Each command prints its plan and needs `--yes`.
- Every change takes one lock shared by the CLI, the daemon and relays,
  checks the worktree again right before acting, and refuses when the
  request names another host, an older receipt generation, or a different
  branch or commit. The change is written down before git runs; an
  interrupted one is finished or undone from what is on disk at the next
  change, never repeated, and is reported as uncertain when the disk does
  not say.
- macOS: Home › Hosts › Leftover Worktrees sets worktrees aside (checkboxes
  and an in-sheet confirmation), restores them, and deletes set-aside ones
  for good, on hosts with control access. Fleet `worktree_change`
  (`fleet_worktree_change_v1`, relays `worktree_change_v1`) carries it;
  observe-only hosts and older relays are refused.

### Changed

- A worktree is offered for cleanup only when it also has no files git is
  told to ignore changes in (assume-unchanged, skip-worktree, sparse
  checkout), no merge, rebase, cherry-pick or bisect in progress, no git
  settings or refs of its own, no process running in it, no unfinished Work
  run (a Done stage waiting on a restart counts as unfinished) or dispatch,
  and is at least an hour old. A full process list now covers panes a
  backend cannot list, so cmux being active no longer blocks every
  worktree.
- Reading Work state for the inventory no longer touches the state file.

### Fixed

- Home and remote hosts no longer give up on a worktree listing before the
  host's 20-second scan can answer: the app waited 3 seconds and the Fleet
  controller 10.

## [0.10.0] - 2026-11-10

### Changed

- **Muxa is now Tend.** The project, CLI (`tend`), daemon (`tendd`), crates,
  macOS app (Tend, `dev.tend.mac`), environment variables (`TEND_*`), data
  and config directories, tmux options (`@tend_*`), MCP server and tool names
  (`tend_*`), and peer message envelopes (`[tend:req_…]`) all use the new
  name. Nothing reads the old names, so peers on different versions cannot
  exchange messages until every host is upgraded. Existing installs move
  over with `scripts/migrate-from-muxa.py`; see
  [docs/MIGRATING_FROM_MUXA.md](docs/MIGRATING_FROM_MUXA.md).
- New logo: one square split by a canted passage into four rooms. In the
  menu bar each room lights for one kind of agent state anywhere in the
  fleet: waiting on you (top right, amber), error (top left, coral),
  working (bottom right), finished (bottom left, green). Brand files are in
  `assets/brand/tend/`.

## [0.9.10] - 2026-11-10

### Added

- macOS: a notification when a 5-hour or weekly usage window crosses 80%
  and again at 95%, once per window on a fresh reading (Settings ›
  Notifications).
- macOS: a shortcut that works from any app (⌥Space by default, or
  ⌃⌥Space, ⇧⌘Space, Off in Settings › General › Home) brings Tend forward
  with the agents palette, those waiting on you first.
- `tend worktrees` lists the git worktrees tend created on this host and what
  would stop a cleanup from taking each: replaced or unregistered, locked,
  uncommitted, untracked or ignored files, a pane working in it (or panes tend
  could not see), commits not in its base or on no remote. Read-only; tend
  does not yet know whether a Work is finished and removes nothing. Tend now
  writes a receipt, marked inside the worktree's git directory, when it
  creates a worktree for a Work route or a dispatch, and lists only those.
- macOS: Home › Hosts › Leftover Worktrees shows every online host's
  receipted worktrees and what keeps each, read-only. The daemon answers a
  new Fleet `worktree_inventory` operation (`fleet_worktrees_v1`); relays
  advertise `worktree_inventory_v1`, and older relays are refused with an
  upgrade message.

## [0.9.9] - 2026-11-10

### Added

- macOS: **Home** replaces the Command Center and the Work list. Units of work
  sit in three lanes (Your turn, In progress, Finished), grouped by project,
  with host and project filters, host icons, and helper and empty sessions
  folded away. A card opens a quick look with a summary; the full pane is one
  step further. Start Work asks only for the task.
- Home answers, assigns and sends back work. A question shows option buttons
  when a choice is on screen and an answer field otherwise. Options are picked
  with arrow keys from the detected cursor, only after a fresh read shows the
  same question at the same pane and wait. A unit where several agents wait
  lets each be answered on its own.
- Home review (⇧⌘R) goes through results the person asked for, by time range:
  a digest (default), cards with swipes and home-row keys, or an inbox. The
  default Ask provider can summarize the batch and turn one reply into a
  message per agent, each shown and editable before sending.
- Permission prompts the user names can be approved from Home by rule, checked
  against both the screen and the agent's hook.
- Cards glide between lanes and show where they came from (Settings › General
  › Home). The menu bar shows Claude and Codex marks, and fleet host icons can
  be chosen.
- Daemon: `ask_one_shot` runs the configured Ask provider once in plan mode
  (`ask_one_shot_v1`). Fleet `send_keys` sends Up, Down, Enter, Escape and Tab
  only, refused on observe-only hosts and on relays without `send_keys_v1`.

### Fixed

- Claude worker readiness recognizes its framed composer when a custom status
  line replaces the default shortcut footer. The worker-only probe requires a
  composer at the screen tail and rejects relaunch echoes or unsent drafts;
  account-swap resume retains its existing prompt policy.


- Menu-bar chips unfold without a dwell delay, retain hover across a small
  margin, and fold after 0.2 seconds (0.45 seconds toward the peek). Pixel-only
  render keys and scale-specific bitmaps avoid hidden-value redraws and keep
  Retina chips sharp. Badges and hit testing follow the same avatar stack.
  A bounded glyph bitmap cache reuses symbols across animation frames.
  Cards activate the app for keyboard focus and switch directly between chips
  or overview; only a repeated click on the same destination closes the card.
- Home builds its work projection off the main thread once per snapshot,
  rather than repeatedly parsing agent history while drawing the board.
  Policy changes and periodic reconciliation keep time-based states fresh.
  Bursts keep one computation in flight and replace pending work with the latest
  input, rather than launching parallel calculations and discarding their results.
  The Home sidebar badge reuses this projection instead of rebuilding every Work
  during SwiftUI rendering.
- Fresh Claude/Codex peer workers now prepare recognized startup gates and
  verify a stable empty input composer before dispatch. Narrow folder-trust
  dialogs are handled without a model turn; changed launch identities,
  unknown approvals and timeouts never count as ready. New Claude peers receive only existing, non-private directory
  inputs as provider context roots; files never grant their parent directory.
  Codex receives no automatic additional writable roots. Folder trust may be
  persisted by the provider and enables project configuration. Direct worker
  starts now honor `worker_bypass_permissions` (default false) instead of
  unconditionally bypassing approvals; Work pipelines keep their execution profile.

- Dedicated Claude workers declare a process-local inbound-message policy so
  permission-mode differences do not strand delegated messages. Existing
  operator settings and tool approval permissions remain in effect.
- Provider approval pauses on handed-over collaboration requests now create a
  durable, immediate Tend Inbox recovery item. The original request stays open
  across restart and resumes without resending when the recipient continues.
- On macOS, a worker launch whose process has exited is now recognised as
  exited, so `tend workers release` frees it and tendd closes it on its own.
  Before, a closed pane left the launch holding room capacity forever, and
  the release command timed out after 3s instead of showing tendd's answer.

## [0.9.8] - 2026-11-06

### Fixed

- A user-authorized request to a human's primary session is no longer typed
  into its terminal, where it could merge with an unsent draft and be
  submitted with it. The session's Claude Code or Codex hook offers it at
  the next turn boundary instead (the end of the current turn, or the
  user's next prompt), and the agent claims it before acting, so a lost
  offer is never lost work. Stop continuations are capped at three per
  request, five minutes apart, and honour quiet notices and
  `wake = "never"`. Clients require `collaboration_user_authorized_v2`, so
  they refuse 0.9.7 daemons that still typed the request in.
- Fleet sends refuse `user_authorized` until relay and destination can
  negotiate it, instead of silently dropping the flag.
- The macOS release fails when the first notarization submission fails,
  instead of shipping a signed but unnotarized DMG.

## [0.9.7] - 2026-11-06

### Added

- An agent the user told to deliver work to a protected primary session can
  do so: `tend msg send --user-authorized`, `tend peer --user-authorized`, or
  MCP `user_authorized=true`. The primary takes the request on its next idle
  turn like operator-console work, instead of holding it until someone
  accepts it on the target. The flag is recorded on the request.

### Fixed

- macOS daemon installation preserves the installing shell's PATH for headless
  providers, and escapes executable/search paths in the LaunchAgent XML.
- `tend peer` exposes dedicated-worker routing to CLI-only agents, sharing the
  MCP permission and delivery contract. Protected-primary mailbox receipts
  explain how to recover without duplicating requests.

## [0.9.6] - 2026-11-06

### Fixed

- Tend.app installed with Homebrew opens even when macOS cannot reach
  Apple's notarization service. The release now staples the notarization
  ticket to Tend.app itself, not only to the DMG it ships in, so the app
  stops failing with "Apple could not verify Tend.app is free of malware".
- Tend.app no longer offers disabled Fleet hosts as Work targets or polls
  them for Work options.

### Changed

- An open watch history no longer reloads when only a worker's lifecycle
  changed; it opts into request-row invalidations. Ordinary send and cancel
  receipts from the CLI, MCP and watch ask for metadata instead of echoing
  the full instructions back over IPC. `--full`, synchronous peer calls and
  Fleet relays keep the full response.

## [0.9.5] - 2026-11-05

### Added

- Tend.app acts on agents where it shows them. A rate-limited Claude Code or
  Codex agent offers **Switch Account and Resume…** in its pane header, agent
  detail, Explore context menu, Command Center (with **Switch All…** for every
  capped agent on a host), the usage popover and its rate-limit badge. The
  sheet previews exactly what `tend swap` will do to each agent (from which
  account to which, and whether the cut-off turn is carried on) before it
  starts, and runs the swap as a daemon job on the agent's own host, local or
  Fleet. Other agents offer **Move to Another Account…** and, when blocked or
  failed, **Send "continue"**.
- Account switches the app started, or an automation started ("Follow
  Switch" in the run log), appear in the status bar while they run, with each
  agent's outcome and follow-up delivery, **Stop After Current** and **Retry
  Failed**.
- A **limit policy** — switch to another account and continue, wait for the
  reset and continue, or just tell me — is one choice in the rate-limit
  popover, the usage popover and Settings › Automations, written as the
  automation rules tendd already runs.
- The command palette gains switching limited agents, Fleet Dispatch and
  Show Files.
- Restoring a snapshot can tell the agents it caught mid-turn to carry on:
  the restore sheet offers "Tell the N agents that were mid-turn to
  continue" (off until turned on, then remembered). tendd's
  `mux_snapshot_restore` takes a `continue` text (`mux_snapshot_continue_v1`)
  and passes it to `tend restore --continue`; the plan marks those panes
  `mid_turn`.
- One attention summary feeds every count: the Inbox badge, the menu bar and
  Command Center's "Need attention" show the same number (agents that need
  you, peers' decisions and unread replies), Explore's badge counts unread
  panes, and the Dock both, each once. Commands still waiting on an agent no
  longer count. Command Center's counts open their lists, and the menu bar
  offers switching capped agents.
- Settings › Automations and the swap sheet show the swap service's health
  (`swap_health`) and why it cannot switch, when it cannot.
- Switches automation starts appear in the status bar on their own, like the
  ones started from the sheet.

- A swap checks what a target's relaunch needs before it touches the agent:
  the directory it runs in, a configured account's `env_file` (a regular
  file, unchanged since its relaunch was built), a directly-run pane's respawn shell (the one
  then used), and programs named by absolute path with their interpreters.
  A missing one fails that target with nothing done (`preflight_failed`),
  instead of stopping an agent that cannot be relaunched; the checks are
  journalled. Programs resolved through the pane's own PATH are recorded as
  unknown, not certified.

### Fixed

- Tend.app no longer rewrites a `swap_account` automation rule when it is
  edited: its `account` and follow-up `text` were dropped on save. The rule
  editor offers the action, and the run log names admitted swaps.
- A rate-limited agent counts as needing attention, and notifies (with a
  **Switch Account…** action), when no limit policy will act on it; before,
  capped agents were silenced on the assumption that an automation would
  resume them, while every resume rule ships disabled.
- "Add the Session-Limit Rule" was permanently disabled by the starter rule
  of the same name; the limit policy replaces it.
- "Your decision needed" and human-request notifications open the message in
  the Inbox instead of only switching the side bar, and "N more in Explore"
  is a link.
- `tend agent start` registers an agent launched without a prompt even when
  its CLI shows up in the pane a moment after the window does: it looks for
  it for up to 5 seconds rather than reading the pane once and silently
  leaving it to periodic discovery.

## [0.9.4] - 2026-11-03

### Added

- `tend doctor` reports the daemon's swap service: taking jobs, shutting down,
  halted by a fault, or unavailable with the reason it did not open (store
  owned by another manager, an incompatible store schema, no node identity),
  read through a new read-only, bounded `swap_health` request.
- The `tend_swap_account` MCP tool can `retry`, read (`status`) and `cancel` a
  swap job and `detach` from one. A start or retry runs under a request key
  (the caller's own or one minted before anything is sent) that every result
  carries, errors included, with the call to read the job again; nothing is
  sent twice. `tend swap --status`/`--cancel` take `--wait-secs` (0-120) to
  return the job as it is rather than wait for its end.

### Fixed

- The swap job journal no longer grows without bound: the effects and
  observations of jobs that ended cleanly more than 30 days ago are pruned,
  at most once a day and in short batches, while every job and target row
  (request key and digest, plan, outcomes, lineage, retry claims) is kept.
  A pruned job says so in `--status` and cannot be retried; anything
  uncertain or needing reconciliation is never pruned, and a failed run is
  reported by `tend doctor`. The journal moves to schema v3 in place; tend
  0.9.3 and older refuse a v3 journal (swap jobs are then unavailable until
  upgraded) instead of misreading pruned jobs.
- The daemon no longer keeps every finished swap job's full outcomes in
  memory for as long as it runs: running jobs keep theirs, and only the 64
  most recently ended jobs do too. An older job's status reads from its
  journal, as it does after a restart.
- A swap answers a relaunched agent's startup dialog only when the screen ends
  in that dialog (its footer, not the agent's own prompt) and only for the
  process resuming the planned conversation; a dialog's words quoted above the
  composer no longer get keys typed into it. A menu is read by its own rows (the
  run at its cursor's column right above its footer); one that could answer
  two dialogs is left alone. Claude's bypass-permissions warning is accepted
  only when the stopped agent's own arguments carry
  `--dangerously-skip-permissions` as an option and the relaunched process's
  do too, and trusting a folder's settings is never done for the user: the
  swap stops there and types nothing.

### Added

- `tend swap --cancel <key>` stops a daemon swap job at its next target
  boundary (nothing running is interrupted); `--detach` returns as soon as the
  job is accepted. A swap relayed with `--host` now carries a key minted by
  the caller, so a lost answer can still be followed up.
- `tend swap --retry <key>` retries an ended daemon swap job: only targets that
  failed before their relaunch, while the very agent planned still runs, are
  swapped again (first account, no follow-up); the rest are observed
  read-only and reported. One retry per target attempt, claimed atomically.
  The job store moves to schema v2 in place.

### Changed

- An automation `swap_account` no longer holds the automation engine while
  it waits for its pane, plans, or runs: it is admitted (at most two at a
  time, one per pane), recorded as `admitted` and charged to the guards at
  once, and its job's end is recorded under the same `operation` key when it
  comes. A wait that runs out is waited again rather than recorded as a
  failure, and a restarted daemon follows unfinished admitted swaps to their
  end without starting them again.
- A swap's follow-up is reported as what the transport said (`delivered`,
  `refused`, `unconfirmed`) and, separately, what followed within 20s: the
  agent's own prompt hook, screen activity, or nothing seen. The old "picked
  the turn back up" no longer claims more than that. Both are journalled and
  shown by `--status`; a kept session's follow-up is reported the same way.
- A swap types its follow-up, and puts back the half-typed draft, only into a
  relaunch whose own process arguments resume exactly the planned
  conversation. Otherwise the agent is relaunched and left alone, and the
  report says why (`continue_withheld`). `[swap] continue_evidence =
  "verified"` (or `--continue-evidence verified`) also requires the
  conversation read from the stopped process and the account confirmed before
  the follow-up; the default `binding` keeps today's behaviour for a normal
  resume.

- `tend swap` runs as a daemon job when the daemon offers swap jobs: it prints
  a request key, follows the journalled job, and `tend swap --status <key>`
  reads it back. Ctrl-C only stops waiting; nothing is re-sent or run locally
  after the request went out. Panes that run their agent directly are swapped
  by the CLI afterwards, bound to the agents the daemon planned. A daemon that
  runs swap jobs but cannot take one now refuses rather than being bypassed;
  `--local` swaps in-process, and older daemons keep the in-process swap.

### Fixed

- `tend snapshot` / `tend restore` keep tend's identity marks. A restored
  window comes back as its Work (and its issue), its session as its workspace,
  and each pane with its role, task and alias, so agents relaunched into it
  are recognised from their first hook instead of appearing as anonymous
  panes in unmanaged windows. Only sessions and windows the restore creates
  are marked, by id once the layout settles — an existing same-named session
  never becomes a managed workspace, and a new window that would inherit a
  different workspace than it was saved under is left unmarked. A target that
  already carries any mark of its kind is left alone, a restored alias is
  dropped if a live peer holds it in that server's room, and worker grants,
  launch and pipeline-attempt markers are never restored.
- Fleet inbox claims now atomically change only the requests the capped response
  can return. Unseen requests stay queued; primary protection is applied before
  the limit. Older daemons are rejected before claiming instead of silently
  falling back to an unbounded mutation.

- `tend workers prune --execute` refused every Codex worker with "no Codex
  composer on screen": it read the pane with its colour escapes, which hid an
  empty prompt. It now reads plain text, on the pane's own server, and also
  recognises a placeholder a narrow pane cuts short (dim and the start of a
  known placeholder; typed text is never taken for one).

### Changed

- `tend swap` resolves a named target or `--exclude` to exactly one live pane
  first (a bare `%81` finds `rmux:%81`). A name matching no pane, or the same
  `%N` on two servers, is reported instead of silently swapping nothing.
  Rows seen only on screen are listed by `--all`/`--limited` but swapped only
  when named with `--force`, and never sent a cut-off follow-up. For Claude
  on Linux, the conversation is read from the running process's
  `sessions/<pid>.json` (pid + start time): it makes an unregistered Claude
  swappable, turns a disagreement with the registry or the command line into
  a reported identity conflict, and is checked again right before the
  stop. Outcomes gain `session_id_source`, `conversation_verified` and
  `registered`.

- `tend swap --continue "<text>"` no longer sends the follow-up to every
  swapped agent. The wording and who gets it are now separate:
  `--continue-text` sets the text and `--continue-when limited|always|never`
  the policy (default `[swap] continue_when`, `limited`: only agents whose
  turn a usage cap or the swap itself cut off — never idle, finished or
  waiting-for-you agents). `--continue` stays as a deprecated alias of
  `--continue-text` and prints a notice; the MCP `tend_swap_account` tool
  gains `continue_text` / `continue_when` with `continue` as the same alias.
  Remote `--host` runs pass the new options, which an older host refuses
  instead of waking every agent; a blank wording sends nothing there too.
  Each planned follow-up records why in `continue_reason` (`rate_limited`,
  `cut_off`, `always`) — eligibility, not proof of delivery.

- Starting watch on the Work board or a topology screen loads only open-request
  metadata for hidden mailbox badges; completed-history previews wait until the
  operator opens the mailbox or collaboration screen.

- Collaboration writes stage only affected rows instead of copying full history;
  identical plain replies are safe to retry without repeating wakes. The Work
  board reuses mailbox revisions and fetches only open-request metadata, while
  Fleet mailbox reads enforce their existing 32-record limit before IPC transfer.
  Shared Codex origins resolve by exact session at the daemon without snapshot
  lookups, and `reload mcp --all --reconnect` includes current-image shared hosts.

- Adaptive short requests carry their request ID once in the shared JSON record;
  the reply hint refers to that ID. The body cap is now 768 UTF-8 bytes, still
  bounded by the complete 1024-byte instruction limit. Renderer cost matrices
  cover ASCII, Korean and escaped text, including sender results and reply receipts.

- Resolved Claude auto-mode setup dialogs no longer leave an indefinitely waiting
  agent: two positive idle-composer observations can repair the exact unchanged
  row, while current permission/selection UI and newer hooks retain priority.

- `tend dashboard` opens `tend watch` on its Work board, which now covers what
  the card console did: `Enter`/`o` follow the `▸` agent, and `c` copies and
  `K` closes it. `--since`, `--sort attention|activity|name`,
  `--include-paneless` and `--theme` carry over for the run, and so does
  `--sort active`: ACT/WACT is now attributed per pane and summed over the
  panes each Work holds now (an `ACT` column and the detail; `?` when a pane
  id is on two servers), where the card console split it by
  tmux session name and showed every Work in a session the same figure. The
  card console is removed. See docs/DASHBOARD_CLI.md.

### Added

- Replacement binaries are configuration-probed before MCP handoff or daemon
  restart; rejected binary/config pairs retain the live service. Explicit
  `reload mcp --reconnect` rebuilds closed cached clients without restarting
  agents, and reports transport health separately from cached revision data.
- Caller provenance canonicalizes pane evidence from the existing inventory,
  avoiding false rmux origin mismatches without extra discovery scans.

- Opt-in `collaboration.wake_payload = "adaptive"` delivers bounded read-only
  peer checks inline to idle workers using the shared inbox instruction JSON,
  removing the initial inbox read while retaining primary protection, quiet
  notices, explicit permissions, and persisted delivery recovery.

- `tend agent find` and MCP `tend_agent_find` locate current agents from a
  shared daemon inventory and bounded search index. Layout changes invalidate
  the inventory, concurrent refreshes share a scan, and session-ID lookups
  ignore mentions in other conversations. Ask execution ownership persists
  independently of Ask history and can be promoted by interactive evidence.

- `tend watch` has a Work board screen (`Alt-3`, `:screen board`,
  `--screen board`, `[watch] screen = "board"`): Works from the same projection
  as `tend dashboard`, those that need you first, with goal, issue and every
  Run's agents for the selected one, and `Enter` to the exact pane of its Run.
  `tend dashboard` is unchanged for now. On the board, `p`/`P` prompt the
  agent under the `Tab` cursor or every live agent of the Work and `R`/`A`
  interrupt them, with targets fixed when the prompt or confirmation opens and
  results that count unreachable agents; `:sort attention|activity|busy|name`
  (`--board-sort`) orders it apart from the topology sort; and the corner shows
  ACT/WACT for all sessions in `--since` (default today). `m` messages the
  agent under the cursor (recipient pane and session fixed when pressed; not
  sent to a replacement agent), `b` opens its mailbox and `i`/`e` claim and
  reply as that agent. The watch mailbox gains `x` to withdraw a queued request
  this console sent. Collaboration targets accept `session:<agent session
  id>` and origins accept `exact_session`, both refusing rather than falling
  back to a pane's new occupant (`collaboration_exact_session_v1`). The board
  detail counts each Work's open requests to and from its agents, and its
  workers with their long-idle, error and overlap flags.

- Opt-in versioned collaboration task contracts bind requests to daemon-created
  attempt IDs, exact basis commits and structured reported evidence. Read-only
  supersession retains late replies as history without completing newer work.
  Contract-aware IPC and Fleet fail closed against older daemons; mailbox schema
  v2 is enabled only on contracted writes and prevents older binaries silently
  discarding contract fields. Mailbox load errors no longer silently lose
  persistence through an in-memory fallback; non-schema load failures disable
  collaboration with a health/doctor diagnostic while other services stay online.
  Do not downgrade after using contracts: old daemons cannot read mailbox v2.
- Reply notifications and interruption recovery follow agent session identity
  after pane moves, so a sender's new pane receives its outstanding replies.

- `tend agent search` / `read` and MCP `tend_agent_search` / `tend_agent_read`
  find historical Claude/Codex conversation and command evidence using local
  Korean/English query expansion, event-time filters, source-attributed context,
  and paired tool results. A private resumable index reports partial coverage,
  parse gaps and truncation; transcript files remain unchanged.

### Fixed

- Codex Ask continuation places parent `exec` options before `resume`, so
  configured additional directories and sandbox controls work on later turns.
  CLI argument errors retain the actual error instead of only the help footer.

- Works on rmux (and other non-tmux backends) show up on the Work board.
  Their panes lost the `tend work` marks on the way into the Work projection,
  so every such Work was counted as an unlinked execution; `tend dashboard`
  also scanned tmux only and showed no Work at all on an rmux host. rmux rows
  are now read with their `@tend_*` marks (Work and issue) like tmux rows, so
  only windows explicitly marked as a Work become one.


## [0.9.3] - 2026-10-28

### Added

- Concurrent requests for a worker in the same room, provider and role share
  one launch. tendd records each launch (requested, launching, pane observed,
  then bound, failed or uncertain) and hands later callers the pending or
  running worker instead of spawning another. A launch that fails before it
  starts frees its slot; one tend cannot account for is held until it is
  released.
- `tend workers prune` retires workers tend launched that have sat idle
  (default 24h; `--error` adds errored ones). It is a dry run unless
  `--execute`. tendd reserves each worker and re-checks it right before the
  stop: the provider's own quit (`/exit`, `/quit`) is typed once, only at an
  empty prompt, and the pane is kept. Workers with open requests, a draft or
  a dialog are skipped, and primary sessions are never touched.
- The web dashboard shows Fleet hosts: one card per host with its state,
  version and agent counts, and an online host's agents when selected.
- `tend workers` lists every worker tend launched for peer work, host-wide:
  room, role, state, observed idle time (with its source), open requests, and
  flags for workers in error (never reused, so a replacement may be spawned),
  long idle, or possibly overlapping. Read-only, and only sessions positively
  known to be workers appear. `tend doctor` reports the same findings.
  Launches still holding capacity are listed too, and
  `tend workers release <launch-id> --reason <why>` frees an uncertain one.
- `tend swap --host <alias>` swaps agents on a control-mode Fleet host
  through the work-command transport, and the `tend_swap_account` MCP tool
  does the same for agents, here or on a host.
- `tend swap` relaunches agents in panes that run them directly
  (`exec claude …`, `aas e …` as the pane command) by keeping the pane open
  past the exit and respawning it in place on tmux and rmux, instead of
  skipping them. A half-typed prompt is typed back after the resume, and the
  report says whether the follow-up actually started a turn.
- `[[accounts.claude]]` / `[[accounts.codex]]` list accounts by the
  environment that selects them (`env`, or an `env_file` for tokens).
  `tend swap`, the `swap_account` action and `[agent.*].account` launches use
  them with no external tool, read a running agent's account from its own
  environment (so bare and hand-started agents are recognised), and check
  that a swapped agent landed on the account it was sent to. Providers with
  no entries keep using `aas`.
- `tend config export` / `diff` / `apply` share portable settings between
  hosts through any transport. Machine-specific settings never travel and are
  refused in a bundle; apply is three-way against the last-applied base, so
  local edits survive and changes on both sides are reported as conflicts.
  `diff` exits 0/1/2 like `kubectl diff`. `[config_sync]` lets a host choose
  its categories and ignore items.
- `tend fleet sync --from HOST --to HOSTS` previews automation rule changes
  across Fleet hosts; `--apply` backs up, conditionally saves, and reloads
  changed hosts. Target-only rules, pauses, and unrelated settings remain local.

### Changed

- Agent request notifications direct recipients to read one request with
  `tend_inbox(request_id=ID)` or `tend msg accept ID --json`. CLI
  `tend msg inbox --json` now returns the compact MCP message projection;
  scripts that need legacy full records must use `--json --full`. Progress
  authors retain stable identity without repeating room/socket metadata.
  Inbox instructions now omit the redundant recipient, routing/status fields,
  empty attachments and repeated revision aliases, while preserving explicit
  permission/paths, contracts, amendments and provenance signals. Fixed-byte
  regression budgets measure raw-body extra, escaping and reference wake
  separately; `--full` remains the audit compatibility path. CLI send/reply/
  cancel/attention acknowledgements no longer echo supplied bodies; use
  `--json --full` for their legacy full records. Reply IPC reads metadata by
  default.

- Watch loads preview history in 500-row pages. Full-body history widens its
  conservative page size only after the daemon acknowledges a payload budget,
  reducing round trips while retaining whole records and continuation cursors.
- Watch subscribes to mailbox revisions, reads bounded preview pages only when
  history changes, reuses them for console-sent history, and
  loads only selected conversation details. Full-body search keeps its complete
  matching behavior and refreshes only records whose summaries changed.
- Peer reports select the newest matching reply from metadata pages before an
  exact read. CLI default list scope resolves inside the authorized list call.
- Opt-in read views omit repeated task/reply bodies from outcome, progress and
  mutation responses. Existing full reads and legacy JSON receipts remain intact.
- CLI and MCP message lists query filtered, paged history in the daemon.
  Default lists omit task, reply and update bodies from IPC; full and exact
  reads retain their contracts. Older daemons use the same local query rules.
- Worker launch registration reuses the request's pane inventory when applying
  its process-fenced purpose grant, avoiding a second full discovery pass.
- MCP reload handles up to four independent profiles concurrently while
  preserving report order and per-profile failures and timeouts.
- Collaboration audit rows optionally measure encoded IPC response bytes and
  processing time without recording bodies. The cost audit reports measured
  samples separately from legacy rows and model-facing output bytes.
- Agent discovery guidance selects tool names before reading a single schema.
- Collaboration requests reuse their fresh pane observation for caller evidence
  and participant discovery, avoiding a second inventory scan without adding a
  cross-request authorization cache.
- Ask waits fetch only their turn, and watch scopes history refreshes to the
  selected conversation. Optional wire filters retain older-client behavior.
- Codex polling shares one parsed tail and reuses settled, unchanged files;
  hook timestamps, quota recovery, rotation and truncation still invalidate or
  reconcile against current state. Recently written files bypass reuse.
- Screen detection gives idle hook-owned Codex panes a settling capture and
  bounded fallback instead of capturing every tick. Known rmux locations avoid
  extra inventory scans, with fresh resolution if a pane moved.
- MCP initialization points to the collaboration guide with a compact contract,
  reducing instructions repeated by MCP hosts across tool descriptions.
- Global Ask publishes bounded Codex/Claude assistant progress through the
  existing revision stream, without exposing tool payloads or reasoning or
  treating progress as completion. CLI waits use notifications where available.
- Fresh Ask conversations receive compact preparation guidance to avoid broad
  tool catalogs and repeated instruction reads while preserving project rules.

### Fixed

- `tend reload mcp --all` no longer ends in `Error:` when the only thing left
  is a client tend cannot refresh. It says when no shared Codex profile needed
  a refresh, lists the clients that need a reconnect under a heading, names a
  standalone Codex CLI's session so it can be resumed after a restart, and
  exits 2 (unfinished) instead of 1. Unacknowledged host requests still fail.
- `tend swap` types a dialog answer one key at a time. Claude's input
  layer read Down+Enter arriving in one write as a single unknown sequence,
  so the folder-trust prompt stayed up.
- `tend swap` reads panes with their colour escapes stripped. Claude colours
  each word of a dialog footer apart, so on a real screen its folder-trust
  prompt went unrecognised and the swap stalled on it.
- `tend swap` no longer reports a relaunch as resumed while the pane still
  shows the shell's echo of it: a quiet screen counts only once the agent's
  own prompt is visible, so a trust dialog that draws seconds later is still
  answered.
- `tend swap` no longer stops an agent that was active in the last 20 seconds
  without `--force`; a long tool call leaves the state idle while the turn
  runs. A pane whose root is `sh script` or `sh -c …` is no longer treated as
  a shell prompt to type into.
- `tend swap` no longer types its follow-up into a startup dialog. Claude's
  folder-trust prompt on a fresh account (where Enter means "No, exit"), its
  auto-mode tour, and Codex's folder trust, "Working directory · resume",
  "Resume goal" and "open in another app" are answered the way the agent was
  already running; any other dialog stops the swap with a note.
- `tend swap` quits Claude with `/exit` instead of a signal, keeping background
  work and worktrees through the exit dialogs. A session that owns scheduled
  tasks stays on its account. Agents stopped mid-turn by `--force` now get the
  follow-up prompt under `continue_when = "limited"`.
- `tend swap --to auto` treats a bare agent as running on the active account,
  so it is moved to another account rather than onto the one it already uses.
- Mac Fleet snapshots index panes once per host instead of scanning all panes
  for every agent. Socket ambiguity and host isolation retain their prior
  behavior while avoiding quadratic matching work on large workspaces.
- Mac usage displays reuse RFC 3339 formatters and bound their parse cache,
  avoiding repeated ICU setup on every agent comparison and UI update.
- Mac IPC skips cancelled requests still waiting in a transport queue. Live pane
  previews parse terminal styling off the main actor and wake promptly when
  their view or app becomes active, rather than waiting for idle backoff.
- Mac app Work commands run independently per host instead of blocking terminal
  input and background refreshes on the control IPC queue. Snapshot and state
  reads have separate bounded transports; workspace projections compute off the
  main actor and reject stale results. Unchanged connection status no longer
  triggers another UI update. Runtime settings display installed build metadata.
- A collaboration wait (`tend msg wait`, MCP `tend_wait_reply`) survives a
  daemon restart. tendd answers an interrupted wait with a retryable
  `restarting` response instead of aborting it after the drain timeout, and
  the client asks again with the same request id for what is left of the
  original deadline. A connection closed without any answer is reported as
  "tendd closed the connection before answering" rather than
  `json error: EOF while parsing a value`.
- `tend doctor` checks the provider home the session runs under: an active
  `CLAUDE_CONFIG_DIR` or `CODEX_HOME` whose config lacks the tend MCP server
  is reported with the command that installs it, instead of passing because
  the ownership manifest only re-checks files init wrote.
- Agent integration writes to `.claude.json` take Claude Code's own
  `.claude.json.lock` and keep a compact file compact, so a one-entry edit no
  longer rewrites the whole file or races a running session.
- Fleet automation sync creates missing configuration directories, recovers
  incomplete reloads on retry, and serializes concurrent applies. Config
  documents report absolute paths so backups stay beside the daemon's file.
- `reload mcp --all` explains standalone Codex CLI owners that are outside the
  shared app-server API instead of only giving a generic manual-reconnect hint.
- Bounded Ask progress no longer reprints the retained 32 KiB tail when it rolls.
  Watch subscribes to Ask changes independently of agent hook activity.
- Peek qualifies pane geometry queries with the caller's session and window,
  so `prefix + q` stays open when an older rmux server reports a linked window
  ID as ambiguous across sessions.
- Codex command lines are read for their subcommand only after global
  options, so a prompt containing `review` or `exec` no longer stops a Codex
  reviewer from being recognised, and an app-server started with `-c …` is
  identified for MCP reload.
- tendd keeps its socket: a second daemon leaves a running one's socket
  alone, shutdown removes only the file it bound, and a deleted socket file is
  bound again within seconds.
- `tend mcp` starts while tendd is restarting or its registry is large,
  follows upgrades in place once idle, and identifies macOS Codex profiles.
  `tend reload mcp` judges a server stale by the binary it is running, not by
  its start time.
- Agents with no pane (headless CLIs whose hooks still reach tendd) are
  capped by `[reconciler] paneless_max_live_rows` (default 256) and collected
  after 5 minutes once stopped, and the dashboard no longer counts them.
  Dashboard assets are versioned per build so browsers never mix builds.
- `tend swap` reports success only after the resumed conversation settles
  with the agent still running and no ownership banner or startup error, and
  names a Codex app-server outside the pane that may still own it.

## [0.9.2] - 2026-10-22

### Added

- `tend graph` explores session/window/pane hierarchies and collaboration
  requests/replies in an interactive terminal graph, including over SSH.
- Agent launches can select an aas account with available quota, with bounded
  account queries and provider-checked account pins.

- Sidebar navigation: `prefix + e` toggle, watch transition with `s` or a header
  click, current window/pane markers, and live sharing of watch's saved sort order.

- `tend sidebar show/toggle/hide`: a persistent left/right native agent explorer,
  automatic sidebars in visited windows, and reversible focus zoom that keeps
  the explorer visible without moving or restarting work panes.

- Watch pane IDs use the same server-aware colors as peek across tree rows,
  inspector rosters, capture titles, preview headers and collaboration routes.

- Peek `from`/`to` rows show the remote window, plus the session when different,
  while omitting shared location components. Endpoint snapshots retain location.

- `prefix + q` gives pane addresses stable server-aware colors across card titles,
  creation history and message peers, while retaining relationship line colors.

- `prefix + q` separates pane creation history (`Pane spawned by`) from message
  connections. Active-pane creation edges use gray dashed lines and exact creator
  sessions; Tend launches archive body-free provenance under `tend/spawns`.

- Address a role in a work instead of a pane:
  `tend msg send callabo/CAL-8111/implementer …` (also `…/role@alias` and
  `…/@alias`, and on `tend_send_message`/`tend_call_peer`).

- `prefix + q` / `tend peek` shows registered roles, primary/worker purpose,
  incoming/outgoing request links and reported reply state. It uses a bounded
  metadata snapshot without reading bodies or consuming messages.
- `tend msg withdraw REQ…`, `tend msg send --withdraw REQ`, the
  `tend_withdraw_reply_wake` MCP tool and `withdraw_reply_wakes` on
  `tend_send_message`/`tend_call_peer` let an agent say it gave up on or
  replaced its own request. The late reply stays readable and unread but no
  longer wakes it; the recipient's work is untouched. Human decisions and
  peer recovery are excluded, and Fleet sends reject withdrawals.

### Fixed

- Peek pins its invoking client, view session and window before opening a popup,
  and keeps pane jumps in that view instead of inheriting a detached base session.

- Sidebar focus now follows native active-window/pane flags, with a fixed context
  header. Watch's live layout excludes sidebar terminals and reclaims their space.

- `prefix + q` centers padded Links boxes within panes and attaches arrows to
  their borders. Boxes move below prompts when needed, without floating nodes.

- `prefix + q` keeps collaboration roles and request state in a separate panel
  below prompts/responses. Spatial arrows connect visible pane panels without
  covering their text, and full pane addresses such as `rmux:%37` remain visible.
- High-level peer calls reuse workers and create a missing worker using configured
  provider permissions by default, without adding bypass flags. Naming a protected
  primary sends generic work to a same-provider worker; `context_bound=true`
  preserves requests that need that primary's exact conversation. Low-level
  exact-recipient messages and existing queued requests retain their ownership.
- Requests no longer strand on a vanished pane. Before delivery, a request
  follows its recipient's session to a new pane. A request sent to a role,
  alias or path moves to the one live worker now holding that slot when the
  original session is gone, for example a replaced reviewer. Delivered
  requests never move, and ambiguous slots are never guessed.
- Requests to tend-launched workers no longer sit queued forever as
  `deferred: protected_primary`. Pipeline agents with a `role` launch as
  workers (`purpose = "primary"` opts out), and exact existing sessions can
  be promoted with `tend identity purpose worker --session ID`.
  Queued requests are delivered on the session's next idle turn. `work up`
  refuses worker agents on a daemon too old to keep their purpose.
- The daemon no longer rewrites `state.json` (about 110KB) on every hook
  event. An unchanged registry is not written, a change confined to
  activity timestamps is batched for up to 30 seconds, and every other change
  is still written immediately. On a busy host this removes about 80% of the
  writes. Mailbox changes also stop committing an extra SQLite write to
  re-stamp the schema version each time.
- Old peer replies no longer keep coming back. A reply the sender already
  read with `wait` is no longer announced afterwards, and replies that piled
  up while the sender was busy arrive as one wake (up to five, oldest first)
  instead of one per idle turn. Each entry says how long ago a stale request
  was made. Whether a wake is sent is now decided by the mailbox at delivery
  time, so a read or withdrawal in the meantime always wins.

## [0.9.1] - 2026-10-19

### Added

- tend runs natively on Windows (PowerShell) with rmux as the pane host — no
  WSL needed. IPC moves to a named pipe and commands are written for
  PowerShell. The process table comes from `sysinfo`. `tend daemon start`
  detaches tendd through WMI, and `tendd --log-file` writes its own log. rmux
  endpoints follow a server across restarts, though its pipe name changes.
  Watch popups, hooks, status, messaging, snapshot/restore, `reload mux` and
  the PowerShell profile autostart are verified; the gaps are listed in
  `docs/WINDOWS.md`.
- `tend restore --boot` and the `restore-at-login` init component restore
  the newest snapshot after a reboot. The hook rebuilds only into a
  multiplexer server with no sessions, starting it if it is down, and
  otherwise changes nothing. It is registered as a systemd user unit, a
  `LaunchAgent`, or a Task Scheduler task.
- The dashboard sharing browser smoke test also runs on Windows, against a
  private rmux label.
- Agents can explicitly request required human attention with `tend msg attention`
  or `tend_request_attention`. Tend for Mac aggregates these durable operator
  requests across Fleet hosts, displays pending decisions in Attention/Inbox and
  the Dock badge, and posts per-device deduplicated notifications that open the
  exact request. Replies resolve on every connected client, including after the
  originating terminal closes; disconnected hosts retain their last messages.

### Fixed

- On Windows and macOS, the dashboard sharing and operator databases and the
  automation ledger honour `XDG_DATA_HOME` like every other tend store.
  Before, a sandboxed daemon shared the user's real ones.
- A snapshot no longer records a shell profile's `tend daemon start`, caught
  mid-flight, as the pane's program, so a restore stops typing it into the
  new shell.
- The dashboard sharing smoke test opens shares through the pane drawer; its
  old share button had been removed from the dashboard.
- tendd on Windows also stops cleanly on Ctrl+Break, the console stop a
  supervisor can send to its process group. Dashboard socket labels shorten
  Windows pipe paths too.
- Collaboration host scope accepts namespaced pane IDs such as `rmux:%N`
  across windows and sessions. Room-local aliases and role selectors retain
  their scope, and duplicate pane IDs across servers remain ambiguous.
- Tend.app builds with Xcode 27: the embedded `tendd`/`tend` build no longer
  hands Xcode's `MACOSX_DEPLOYMENT_TARGET` to the host proc-macros, which then
  failed to load (`can't find crate for tokio_macros`). The deployment target
  still applies to the shipped binaries.
- `tend reload` resumes the right conversation on macOS. It reads each pane's
  argv with its argument boundaries instead of the joined `ps` line, so an
  initial prompt is no longer replayed word by word (a Codex argument error)
  and a quoted `--append-system-prompt` value survives. The agent and its id
  now come from the pane's own command line: a stale registry row no longer
  puts a Claude id on a Codex pane, a screen-detected row takes the id its
  command names, and a Codex pane with no id is matched to the one thread
  begun in its directory after it started. An agent started with an
  instruction whose conversation is still unknown is left for a person
  instead of being relaunched as the same task again, and `continue` goes
  only to agents whose conversation actually came back.

## [0.9.0] - 2026-10-15

### Added

- `tend reload` tells agents it cut off mid-turn to carry on: once each
  resumed agent's screen settles, it types `continue` (change it with
  `--continue TEXT`, skip it with `--no-continue`). Only agents that were
  working when the snapshot was taken get it. `tend restore` does the same only
  with `--continue`, since an old snapshot's turn may no longer be wanted.
- `tend swap` moves agents onto another `aas` account and resumes each
  conversation in its own pane: every rate-limited agent by default, named
  panes, or `--all` (`--force` for mid-turn agents). The account is the next
  eligible one from `aas candidates`, a named one (`--to`), or round-robin
  (`--spread`); a follow-up prompt carries the cut-off turn on. Defaults live
  in `[swap]`. See docs/ACCOUNT_SWAP.md.
- Automation action `swap_account`: on a usage cap, switch accounts right away
  instead of waiting for the reset.
- Human decision requests and interrupted-peer recovery preserve the original
  request and its authority. Agents discover optional human-action support
  before using it; an interruption or timeout does not close the work.
- `tend msg update REQUEST BODY` sends quiet guidance or progress on an existing
  request. `tend msg list --request-id REQUEST --after-update SEQUENCE --json`
  reads only newer updates without repeating the task or final reply.
- Browser onboarding provides a continuous interactive terminal walkthrough,
  with keyboard navigation and a unified landing-page design.

### Changed

- MCP prompt history defaults to 20 entries, with a normal maximum of 100;
  `full=true` explicitly requests larger or complete history. Fleet status
  defaults to compact health, counts and at most 20 active agents per host.
- MCP request-body reads require an exact request ID unless `full=true` is
  explicit. Follow-up MCP mutation receipts for replies, progress and
  cancellations omit repeated task and routing data; delivery and reply receipt
  remain distinct from a recipient's declared work result.
- Collaboration guidance favors completion notifications and checkpoints over
  repeated short polls. Fleet reply waits default to 30 seconds, and MCP
  initialization explains exact tool discovery and schema reuse.
- CLI inbox text includes the reply obligation, permitted paths, attachments and
  progress updates. `tend msg wait --timeout` aliases `--timeout-secs`, and a
  bare `tend msg send --notify` enables notifications.

### Fixed

- MCP agent creation, Work startup, peer spawning and pane control resolve the
  target's tmux or rmux server before running lifecycle commands. rmux pane IDs
  retain their namespace in agent-facing responses; ambiguous servers are
  rejected instead of falling back to another host. Confirmation and managed
  ownership checks remain required for destructive actions.
- `tend daemon start` uses the installed service manager when appropriate,
  avoiding a second manually launched daemon alongside the managed service.
- Screen detection reapplies unchanged terminal evidence when an agent's
  recorded state has drifted, allowing restored sessions to recover correctly.
- The website avoids an initial fallback flash and supports keyboard
  continuation through browser onboarding.

## [0.8.58] - 2026-10-15

### Added

- Run `tend` with no subcommand to open tracked agents or choose an installed
  agent to start in the current folder. First-agent setup previews the required
  hook and tmux changes; cancelling also cancels the launch. MCP is optional.
- `tend onboard --quick` prepares practice agents for a three-step watch and
  attend demo without agent API calls. The empty watch screen offers agent
  creation and, outside tmux, the short demo.
- `tend msg expire --older-than <age> [--dry-run]` expires requests nobody
  claimed, whoever sent them, including senders that no longer exist.
- `tend reload mcp [--codex-home DIR | --all]` refreshes a shared Codex
  app-server's Tend MCP connections without restarting it or starting a turn:
  it writes a binary revision into the owned MCP entry, reloads, and verifies
  each loaded connection (exit 2 while a refresh is still pending).
- `tend ask --new` starts a fresh provider conversation, and
  `tend ask provider use <id>` makes a provider the default (`[ask] agent`).
- `tend agent move` / `tend window move` relocate live agents and whole windows
  without restarting them.
- Automation starter rules (disabled by default) installed by `tend init`.
- The dashboard collaboration reader is resizable, keeps its reading position,
  and navigates retained history.

### Changed

- Status rows show what an injected prompt is instead of its markup:
  `⟳ <task summary>` for a finished Claude background task, and
  `↳ <Kind> request from <sender>` for a tend peer request.
- `tend status` shows agents as a session / window / pane tree, like
  `tend watch`, with each session's state counts. Grouped `~view~` sessions
  fold onto their base, and paneless agents are listed last. `--flat` keeps
  the previous one-row-per-agent table; `--json` is unchanged.
- `tend --help` groups commands by purpose. Several commands moved under a
  parent; the old names still work as hidden aliases:
  `logs` → `daemon logs`, `sync`/`prune`/`panes` → `registry …`,
  `run`/`attach`/`detach`/`register` → `proc …`,
  `report`/`activity` → `stats report`/`stats activity` (`--since`/`--theme`
  work on either side of the view), `host` → `fleet host`.
- Agent-facing collaboration output is compact. `tend msg wait` and the MCP
  wait/report tools report `delivery_state`, `final_reply_received` and
  `reported_status`, a wait timeout exits 2, and `--body [--output FILE]`
  prints only the reply. `tend msg list` shows 20 metadata rows by default
  (`--limit 0` for all, `--full` for bodies, `--request-id` for one request).
  `--full` / `full=true` return the previous complete records.
- `tend doctor` groups checks into a tree (tendd, Hooks, Agent integration,
  tmux, Config). Passing sections fold to one line; `-v` lists every check.
  It also warns about requests left unclaimed for over a day.
- A wake that goes out anyway names the recipient's unread one-way notices.

### Fixed

- Onboarding sandboxes pin discovery to their own tmux server and disable
  importing the caller's Codex sessions. Explicit XDG directory overrides now
  apply on macOS too, keeping sandbox state and history out of user data.

- `tend stats` splits an interval that crosses midnight between its days.
  Before, a state held overnight (an agent left waiting on a question) was
  credited whole to the day it ended, putting 15h of WAIT on a morning that
  was 10h old. Totals are unchanged.
- `tend stats` / `report` recorded no attached or hands-on time (WACT/ACT
  `-`) for workspaces on rmux: session activity sampled only tmux and herdr.
  rmux is sampled now. Its session ids are kept apart from tmux's
  (`rmux:$N`), and a client is identified by its pid, so a reattach is not
  counted as input.
- `tend stats` lists day rows newest first when no `--sort` is given.
  Previously they were ranked by prompt count, which shuffled the dates.
- `tend panes` lists a grouped pane once, with `+N views`.
- `tend restore` / `tend reload` relaunch agents correctly:
  - **Wrapped agents.** A pane started with its command (as `tend agent start`
    does) is recorded as that command, wrapper included. Before, the snapshot
    took its child: `node …/codex` without the `aas` wrapper, so the
    account-specific resume failed.
  - **Instruction-launched agents.** Resuming an agent that was launched with
    its first instruction no longer sends that instruction again; flags and
    their values are kept.
  - **Parenthesised instructions.** An agent whose command contained
    parentheses, such as an instruction mentioning "(commit, push)", was taken
    for a process title and left out of the restore. When the argv was
    captured, only the program argument is judged now; older snapshots are
    re-judged when they are read.
- Run from a plain terminal or a tmux shell, `tend status` listed agents
  living in rmux as raw `rmux:%N` ids. `status`, `dashboard` and `attend` now
  name panes from every active host, matched to the agent's server. When no
  live listing exists they fall back to the session tendd recorded. `tend
  sync` discovers agents on every active host.
- After a multiplexer restart (`tend reload`, an rmux upgrade), agents keep
  their identity. A resumed session moves to the pane its hook reports. An
  idle resumed agent is rebound, or registered if its row was reaped, from its
  `--resume` / `codex resume` id. A dead session left on a reused pane id is
  stopped once its pane has run no agent for an hour. Before, collaboration
  could address another agent's pane, or a service pane, under a stale id.
- The workload scan dropped panes whose agent had no child processes, losing
  most idle agents' workload.
- Screen detection no longer flips a restored Codex pane between idle and
  stopped every few seconds until its first hook.
- A pending request is offered only to a recipient delivery accepts. A reused
  pane id in another window made tendd retry a refused wake on every tick and
  flood the log.
- tendd and headless `tend ask` turns no longer inherit the session env
  (`CLAUDE_CONFIG_DIR`, messaging socket) of the agent that started tendd, so
  asks run as the configured account. Headless turns set `TEND_ASK=1` for
  user hooks, and a failed turn shows the reason the CLI printed on stdout.
- `tend doctor` no longer starts a stray rmux server on the default tmux
  socket when scoped by `TEND_TMUX_SOCKET`. It also no longer warns about a
  missing `TEND_SOCKET` pin on the default socket, or about systemd when a
  shell rc starts tendd.
- `tend daemon logs | head` exits quietly instead of panicking on a closed
  pipe.
- Security: rustls 0.23.46 (RUSTSEC-2026-0346 and three related advisories:
  TLS secrets in `Debug` output, data sent after ECH rejection, unbounded
  brotli certificate decompression, ServerHello key-exchange downgrade).
- Prompts sent to agents use explicit bracketed-paste boundaries before
  submitting, and multiline text survives.

## [0.8.57] - 2026-10-11

### Added

- `tend stats --timeline` shows when each project had an agent working, on a
  real clock axis: one block per day by default, or `--layout range` for one
  row per project across the whole range so many projects fit on one screen.
  `--hours 9-24` and `--cell 15` fix the window and the cell width, and
  `--group-by session|agent` swaps projects for sessions or agent kinds.

### Changed

- Tend for Mac is easier to read. Content text no longer drops below 11pt:
  body text is 13pt, supporting text 12pt, badges and timestamps 11pt.
  Terminal text in the Live Pane preview and in attached panes uses one
  high-contrast palette (bright black, red and the bright yellows were
  1.5–3:1). Ghostty now runs with `minimum-contrast = 3` and a readable dim
  opacity, at the same 13pt size as the preview.
- The Live Pane preview follows the newest output unless you scroll away,
  trims trailing blank rows, and shrinks wide panes (down to 10pt) to fit the
  panel before it scrolls sideways.
- An agent's status reads the same everywhere. A rate-limited agent (tendd
  reports its stopped turn as `error`) shows **Limited** with its reset time
  instead of **Error**, and is no longer counted, notified or badged as
  needing attention.
- Explore shows a status once per row and pins agents that need attention
  above the host tree. The Work Command Center opens with a one-line summary
  and a "Look at now" list covering every host. The agent inspector shows its
  status once and previews long responses with Show more.
- Editor tabs drag like VS Code's. An insertion bar marks the drop point, a
  tab can move to the other group's strip or editor, the outer edge of an
  editor opens a new group, and Option copies instead of moving.

### Fixed

- Grouped sessions (two terminals on one workspace: `name` plus `name~view~N`)
  list every pane once per member, and Tend treated those listings as
  separate panes. Codex threads in a grouped session failed to bind ("not
  bound to a pane") although their prompt was on screen. Dashboard work
  control typed a prompt or Ctrl-C into a grouped pane once per view. Share
  pins on grouped panes always failed, work snapshots doubled runs, and fleet
  doubled pane counts. View names were also persisted into the activity log
  and history, where session exclusions missed them. Every place that counts,
  matches, persists or scans panes now sees each physical pane once, named by
  its base session.
- Opening an empty remote or local file showed a blank page that looked like
  a failed load; it now says the file is empty.

## [0.8.56] - 2026-10-02

### Added

- `tend upgrade` snapshots the workspace before swapping binaries. Afterwards
  it lists the agent tool servers (`tend mcp`) still running the old build,
  grouped by owner. For each owner it gives the command to run:
  `codex app-server daemon restart` (with its `CODEX_HOME`) for Codex's shared
  server, or an agent restart / `tend reload` for pane agents. It also prints
  the `tend restore <snapshot>` commands that rebuild the pre-upgrade
  workspace. `tend doctor` runs the same check. Killing a `tend mcp` is no
  refresh: agents do not respawn it.

### Fixed

- Codex 0.160+ runs every TUI's hooks, MCP servers and shell commands from
  one shared `codex app-server`. Those processes inherit the pane variables of
  whichever pane started the server, so every Codex reported that pane's
  session/window/pane in collaboration, and replies went to the wrong agent.
  Tend now detects the shared server from process ancestry and identifies a
  thread by its exact Codex thread id (`_meta.threadId` on MCP calls,
  `$CODEX_THREAD_ID` for `tend msg`/`tend peers`). Collaboration origins carry
  that id, and tendd matches it before the pane.
- Codex threads under the shared server are bound to their real pane:
  - **Exact resume:** from an exact `codex resume <id>` process.
  - **Unique cwd:** from the one free pane running Codex at the thread's cwd.
  - **Screen prompt:** when several Codex panes share that cwd, from the pane
    whose screen shows the thread's latest prompt.

  Binding happens when the thread's first prompt hook arrives, and again on its
  first collaboration call. `/new` inside a bound TUI hands the pane to the new
  thread. Ambiguous evidence, such as an identical prompt in one cwd, leaves
  the thread unbound with a clear error rather than borrowing another pane's
  identity.
- Daemon startup no longer re-seeds a closed Codex thread onto the pane its
  prompt history recorded. Behind the shared server that pane belonged to a
  different agent.
- Agent guidance (MCP instructions, skill, bootstrap) asks for one
  `tend_collaboration_guide` call for identity, peers and launch preferences,
  and says to report location from `self` rather than `$TMUX_PANE`.
- Rust 1.99 clippy lints pass.

- Local Mac app builds derive their marketing version from the workspace,
  matching the bundled CLI and daemon. Refresh Welcome, release highlights,
  Korean install instructions, and dashboard landing screenshots; document
  Codex rollout polling, quota evidence, and activity sorting.

## [0.8.55] - 2026-10-01

### Added

- Dashboard **Workspaces** rail lists every tmux session, since tend's layout
  makes a session a workspace. It used to list only workspaces started with
  `tend work up`, so a fleet of unmanaged sessions read "0/0 · 0 works". Each
  entry shows windows, agents, a rolled-up state and its Work count; managed
  workspaces merge with the session of the same name, and names repeated
  across tmux servers read `name · socket`. Selecting one scopes the Work
  board, unlinked executions, the Sessions navigator, the Agents/Panes tables
  and the Timeline, kept in the URL fragment. Presentation only: no Work is
  created and no window is tagged. With no managed Work at all, the summary
  cards and empty board collapse into one line pointing at `tend work up`,
  and the Sessions navigator comes first.
- Dashboard pane output is live. The drawer and window tiles subscribe to the
  new operator-only SSE route `GET /api/panes/{pane}/output/stream` instead of
  polling `/output` every 1.5 s / 3 s. The daemon runs one capture loop per
  pane only while someone watches, captures every 300 ms and sends the text
  only when it changed; `gone` reports a closed pane. Streams are bounded (32
  panes, 8 viewers per pane, 429 beyond; 30-minute lifetime) and a window
  streams at most six tiles, polling the rest. The client reconnects with
  backoff, pauses while the tab is hidden, and falls back to polling against
  a daemon without the route.
- Dashboard pane output renders Nerd Font icons (powerlevel10k/starship
  prompts, Claude Code and Codex status lines) instead of empty boxes. The
  daemon embeds a Private-Use-Area subset of Symbols Nerd Font Mono v3.5.1
  (MIT; see `crates/tend/src/dashboard/web/fonts/`), loaded through a
  `unicode-range` fallback so normal text is unchanged. The shared-pane page's
  CSP now names `font-src 'self'`.
- Dashboard **Sessions** navigator organized the way tend tracks agents:
  session → window → pane. A keyboard-navigable, filterable tree with
  rolled-up state (error > waiting > working > idle) and counts; a session
  view listing windows; and a window view that draws panes with tmux's own
  geometry (new read route `GET /api/windows/{window}/layout`), with live
  output tails for operators and a window-scope share button. The Agents
  table shows `session › window › pane` breadcrumbs, and `#session=`,
  `#window=` and `#pane=` restore the selection.
- Dashboard pane drawer for talking to an agent. Clicking an agent or pane
  row opens a drawer with the pane's live output, a composer (Enter sends,
  Shift+Enter adds a line, IME-safe), abort and share; `#pane=<id>` links to
  it, and a header **agents** chip jumps to the Agents table. It replaces the
  per-row prompt/abort/share buttons and the `window.prompt()` box. Backed by
  the new operator-only `GET /api/panes/{pane}/output` (plain text, escapes
  stripped, newest lines with tmux scrollback, bounded); viewers and anonymous
  `public_read` visitors cannot read it.

- Dashboard operator sign-in through any OpenID Connect provider
  (`[dashboard.login]`). Access requires membership in `required_group` from
  the ID token's group claim; the bearer token keeps working for API clients
  and as the fallback. Cookie-authorized writes require the public `Origin`
  and `X-Tend-Operator: 1`.
- Operator enrollment for dashboard sign-in. A holder of the dashboard token
  can register a signed-in account outside `required_group` as an operator on
  `/auth/enroll`; later sign-ins go straight in. `required_group` is now
  optional, and `[dashboard.login] enrollment = false` restores group-only
  sign-in. Enrolled accounts are stored by issuer and subject in a private
  SQLite file, listed and removed from the dashboard's **access** dialog
  (`GET /api/operators`, `POST /api/operators/{id}/remove`), and removal ends
  their sessions immediately. Wrong tokens are limited per pending enrollment
  and globally backed off.
- Read-only viewers for dashboard sign-in. An account matching
  `[dashboard.login] viewer_group` or a viewer rule (`email:<address>`,
  `email:*@<domain>` or `sub:<subject>`; email rules need `email_verified`)
  can read the dashboard like a `public_read` visitor, and every write returns
  403. Operators manage rules in the dashboard's new **access** dialog
  (`GET/POST /api/viewers`, `POST /api/viewers/{id}/remove`), which also shows
  the current account and how it is authorized; `viewer_rules` in the
  configuration are shown read-only. Removing a rule ends its sessions. A
  viewer can become an operator with **upgrade with token**. Accounts matching
  nothing still get no access. `/api/access` and `/auth/session` report `role`.

### Changed

- Dashboard: the rail's scope and the Sessions navigator's selection are now
  separate. The rail writes `#workspace=<name>` (plus `&wsocket=` only when the
  session name exists on several tmux servers) and scopes the page; the
  navigator's `#session=`/`#window=`/`#pane=` only choose what its detail side
  and the pane drawer show, so clicking a window no longer rescopes the page
  or the Timeline filter. Old `#session=` links are migrated to the same scope
  once on load.
- Dashboard: while the rail is scoped to a session, the Sessions tree shows
  only that session, expanded, with a **show all sessions** switch; the filter
  box works inside the scope.
- Dashboard: the Collaboration panel follows the rail scope — only messages
  whose sender or recipient pane is in the scoped session, with pane-less
  participants (the console, agents outside tmux) kept only when they talked
  to an in-scope one — and its header reads **scoped to <name> · clear**.
- Dashboard: the Workspaces header is a count badge with the wording in its
  tooltip, instead of text that truncated to `18 sess…` in the narrow rail.
- CI runs the dashboard's JavaScript tests
  (`node --test crates/tend/tests-js/*.test.mjs`) on Node 22.
- A 401/403 from a dashboard control request now re-reads `/api/access`
  instead of assuming the credential is gone, so a refused request no longer
  hides an operator's controls until the page is reloaded.

- Local Fleet mailbox notifications use in-process revisions instead of a
  subscription to the daemon's own IPC socket. Host refreshes read only the
  selected host, and pipeline readiness checks no longer clone every Run.
- A saturated Fleet host command queue returns an explicit retry error without
  blocking command routing to other hosts.

### Fixed

- Codex lifecycle status refreshes from timestamped rollout events every two
  seconds when hooks miss updates, including resumed sessions created on older
  dates. Recover active or completed turns from stale errors without inventing
  recent activity; historical quota records cannot overwrite newer work.
- `tend watch` corrects stale Codex pane bindings using explicit resume session
  IDs and live process ancestry, so activity updates and latest sorting apply to
  the actual tmux session. Discover agents launched through `aas`, recognize
  current Codex working/composer footers, and retain deliberate quota clearing
  in UI snapshots.
- Codex quota windows follow their reported duration, including weekly-only
  primary windows. Saturated utilization and credit balances no longer imply
  a blocked turn; only explicit blocking evidence changes lifecycle state.
- Dashboard: with no managed Work, the unlinked tmux windows were hidden with
  the empty board. They are now a compact, collapsible **Windows not tracked
  as Work (N)** section (collapsed by default then, remembered per browser),
  scoped by the rail, whose rows open the window in the navigator.
- IPC observation subscriptions now stop on daemon shutdown, including blocked
  stream writes, without consuming the five-second request drain deadline.
  In-flight mutation handlers retain their existing drain guarantee.
- Pipeline reconciliation workers now have a 60-second deadline and bounded
  output capture, stop when the daemon shuts down, and back off after failures.
  Already-launched tmux agents remain available for the next reconciliation.
- `tend work reconcile` now returns a failure after trying the remaining Runs
  when a claim or launch fails, so the daemon can apply its retry delay.

## [0.8.54] - 2026-09-25

### Added

- **Answer agents from their notifications.** Tend for Mac's agent
  notifications have Open and Mark as Read buttons, and one waiting for
  input has Reply…: the text goes to the agent's pane through tendd's
  `send_prompt`, and a reply that cannot be sent comes back as a
  notification carrying the text.
- **Side-by-side diffs and Viewed marks in Changes.** A Unified / Split
  switch, a Viewed box per file with "N of M viewed" (a mark clears when the
  file's diff changes), and `j` / `k` / `v` in the file list.
- **Every host in one place.** ⌘J badges each agent with its host and ranks
  agents across hosts (⇧⌘J follows the same order), and the usage popover
  shows a provider account shared by several hosts once, with live-session
  cost per host.
- **Onboarding that ends with a running agent.** The Welcome Guide starts
  your first agent, fixes a missing tmux or agent CLI with Copy and Run in
  Shell, asks for notification permission with the reason, and tours the
  workbench and its shortcuts. After an upgrade a short What's New window
  opens instead of the whole guide, and empty Explore and Inbox views say
  what to do next.
- **Compare a snapshot with what runs now before restoring it.** Tend for
  Mac's Restore Snapshot sheet marks every session, window and pane as
  missing now or running, lists what is new since the snapshot (a restore
  never closes it), and sums it up — "2 sessions to recreate, 5 already
  running, 1 new since snapshot". The Restore button says what it will do,
  and with tendd's `mux_snapshot_plan_v1` an "Only missing sessions" switch
  can be turned off to also fill in the windows and panes running sessions
  lack. `tend restore --json` adds `state`, `new_windows` and
  `new_sessions`, and the dry-run text lists what is new since the snapshot.

## [0.8.53] - 2026-09-25

### Fixed

- **Tend for Mac builds with Xcode 16 again.** v0.8.52's app build failed on
  the release runner, so v0.8.52 was never published; this release carries
  everything listed under 0.8.52. The app now posts notifications through
  `UNUserNotificationCenter`'s callback APIs, which are safe to call from the
  main actor with the macOS 15 SDK, and the DMG packaging prints the compiler
  errors when the build fails instead of only `BUILD FAILED`.

## [0.8.52] - 2026-09-25

### Added

- **Tend for Mac works like an editor.** The side bar's title row and the
  editor tab strip double as the title bar, so the window chrome is one
  compact row instead of a toolbar over a tab bar. The activity bar, side bar,
  tabs and status bar follow VS Code's Modern themes, and a flat design system
  replaces stock bezeled buttons, segmented controls and fields across the
  workbench. The embedded terminal no longer claims ⌘W, ⌃Tab, ⌘1–9 or ⌘, —
  only its own copy, paste, scroll and line-editing keys — and ⌘W closes the
  focused editor before it closes the window. New: ⌘J jumps to an agent (the
  ones needing you first, ⌘1–9 opens a result), ⇧⌘J goes to the next agent
  needing attention, ⌘B toggles the side bar, ⇧⌘T reopens a closed editor, and
  ⌘/ lists every shortcut.
- **Tend for Mac tells you when an agent needs you.** A macOS notification
  when an agent starts waiting for input or a choice, errors, or finishes a
  turn; clicking it opens that pane. An agent that finished or started waiting
  since you last looked keeps a dot on its tab and Explore row, the Explore
  icon counts them, and the Dock badge counts them with the agents needing
  attention. The pane you are looking at never notifies, and permission is
  asked the first time there is something to say. Settings › Behaviour turns
  each kind, the sound and the Dock badge off.
- **Start an agent from Tend for Mac.** ⌥⌘T starts the default agent in the
  focused pane's folder; ⌥⇧⌘T opens a sheet for the agent, folder, host
  (control-mode fleet hosts included) and placement — split, window, session
  or a Tend terminal. tendd runs `tend agent start --json` for it
  (`agent_start_v1`). `tend agent start` outside tmux no longer fails its own
  `--direction` check.
- **Usage and rate limits in Tend for Mac.** The status bar shows the 5-hour
  and 7-day usage of each provider that reports it (Claude, Codex), orange
  from 80% and red from 95% or when capped, with reset times, live-session
  cost and the capped agents one click away. Each agent shows a context-window
  meter and, when capped, when it can continue.
- **Review an agent's changes in Tend for Mac.** A Changes module on panes
  and Work (⌃⇧G) lists the repository's staged, unstaged and untracked files —
  or everything since the branch base — with a unified diff. Comments on lines
  or ranges collect into a review that goes back to the agent as one prompt,
  previewed first.

- **Snapshots are taken for you, and restoring one is safe to press.**
  tendd takes an automatic workspace snapshot every 15 minutes when the
  workspace changed, keeping the newest 10 (`[snapshot]
  auto_interval_minutes`, `keep_auto`; `0` turns it off); snapshots taken by
  hand or by `tend reload` are never pruned. `tend restore --only-missing`
  recreates only the sessions the server lacks and never adds panes to one it
  already has, and the dry run now says per session "will create", "exists —
  skipped" or "exists — only missing windows and panes will be added".
  `tend snapshot --list`,
  `tend snapshot --delete <id>`, and `--json` on `snapshot` and `restore`
  make all of it scriptable.
- **Save and restore snapshots from Tend for Mac.** Explore "…" → Save
  Snapshot / Restore Snapshot…, also in the command palette. The restore
  sheet lists snapshots (automatic ones badged), previews each as session ›
  window › pane with what every pane will run, dry-runs the restore, and
  shows per-pane results. It always restores only the missing sessions.
  Needs tendd with the `mux_snapshot_v1` capability.

- **`tend reload` restarts the multiplexer and puts the workspace back.**
  Picking up a new tmux/rmux server build means restarting it, and a restart
  discards every pane process and every agent conversation; rebuilding thirty
  panes by hand is not realistic. `tend snapshot` captures the shape —
  sessions, windows, panes, geometry, working directories — plus each pane's
  own command line, which has to be read before the restart because it lives
  in the process table. `tend restore` rebuilds from a snapshot and prints the
  plan unless `--run`. `tend reload` does all three, refusing to run inside
  the server it is about to kill, and `--snapshot DIR` reuses an existing
  capture so an interrupted restore can be retried.

  A pane tend tracked comes back on its own conversation: the provider's
  session id is spliced in as `--resume` when the captured command line does
  not already carry one. Four things the obvious implementation gets wrong are
  handled: a session *group* lists each window once per member (what
  `tend workspace view` builds for a second terminal), so a 32-pane workspace
  would otherwise restore as 380 panes; `select-layout` renumbers panes by
  geometry, so directories are set per final index rather than inherited from
  `split-window -c`; keys sent to a shell that has not reached a prompt are
  swallowed, so the restore polls for the shell instead of sleeping a guessed
  interval; and servers that rewrite their own argv into a status line (puma)
  are reported for a human rather than replayed as a command.

  Agents are matched under their host namespace: the registry names a pane
  `rmux:%12` while the host's own control commands report the bare `%12`, so
  without it no pane would ever be recognised as an agent's and no
  conversation would resume.

### Fixed

- **A restore types into a pane only once its shell is listening, and says
  "relaunched" only when the program is running.** A shell still working
  through its startup files has no line editor yet; a startup that prints
  first looked ready, and the `cd` and relaunch typed then could be swallowed
  by anything in that startup reading the terminal — while the restore
  reported the pane relaunched. tend now waits for the pane's terminal to
  leave canonical mode (the line editor reading keys), and afterwards counts a
  pane as relaunched only once its program is seen holding it; otherwise it
  is reported as not confirmed, with the reason.

- **`tend reload` can bring the server back it just killed, and no longer
  doubles a workspace.** A snapshot recorded the server by the short socket
  name tendd keeps on a pane, which resolves only against a live server —
  so after `kill-server` every command went to `/dev/null` and the restore
  failed on its first `new-session`. Snapshots now record the socket's
  absolute path, and an absolute path is used as given. On macOS no pane's
  command line was captured at all (`ps --ppid` is a GNU flag), so nothing
  was relaunched; the BSD form is used. A restore into a server that already
  has the sessions — a retry, or tmux-continuum rebuilding its own save on
  server start — added every pane a second time; it now creates only what a
  window lacks, types into idle shells only, and `reload` waits for
  continuum to finish before filling in the rest. An agent pane whose
  command line is unknown is reported with the `--resume` it would need
  instead of being skipped silently, and the error for an unknown target
  server names the actual flag, `--mux-socket`. Agents are matched to panes
  on the snapshot's own server: every tmux server numbers panes from `%0`,
  so a snapshot of a second server used to pick up the default server's
  agent for the same pane number and splice its `--resume` onto whatever
  that pane was running.

- **`tend peers`, `tend msg` and `tend identity` speak for the right pane on
  every host.** The CLI built its collaboration origin by reading `$TMUX_PANE`
  and shortening `$TMUX` to a socket name, which is only correct on tmux. Hook
  stamping and the pane scan namespace a pane by its host — `rmux:%102` — and
  keep rmux and cmux endpoints as full paths, so on those hosts the origin
  matched no tracked agent and every one of those commands refused with
  "collaboration origin is not a hook-correlated tracked pane agent", naming a
  pane whose agent was running perfectly well. The CLI now shares the MCP
  server's origin, so the two cannot disagree again.

### Changed

- **New Shell is ⌘T in Tend for Mac** (was ⇧⌘N), as in every terminal.

## [0.8.51] - 2026-09-23

### Fixed

- **Detaching a pane ends its parked read at once again.** 0.8.49 made a
  session wait look again after any wake without new output, which also
  swallowed the wake an attach or detach sends — so a detaching client's read
  held its connection for the full 15-second deadline. An attachment change
  now ends the wait, as it did before.
- **Apple Intelligence leaves out answers it gave without its tools by
  what it was given, not by what it said.** The on-device model keeps no
  session, so tendd replays the conversation on every turn — and a small
  model replayed its own earlier "I cannot access other applications",
  true before 0.8.48 gave it the workspace tools, sooner than call them.
  0.8.50 recognised that answer by its English wording, which missed other
  phrasings and other languages. tendd now records on each Ask entry
  whether the turn had the workspace tools (`workspace_tools`), and a turn
  that has them replays only turns that had them too; the helper's wording
  filter is gone. Entries written before this version carry no such
  record, so an Apple Intelligence conversation from 0.8.48–0.8.50 starts
  its replay afresh once.
- **The Apple Intelligence helper is found in `~/Applications` too, and the
  app no longer promises a helper tendd cannot find.** A Homebrew tendd now
  looks in `~/Applications/Tend.app` after `/Applications/Tend.app`, and
  skips a copy it cannot execute. Settings › Providers now finds the helper
  the way the running tendd does — beside the daemon, then in an installed
  app — and probes that copy, so an app opened from Downloads beside a
  Homebrew tendd no longer reads "Runs on this Mac" while every turn fails. `tend work init` now offers the `apple` engine
  when the helper is inside an installed app rather than only on `PATH`.
- **Global Ask exports keep their shape.** An answer's own headings move
  under the export's `##` sections, a code fence left open by a cut-off
  answer is closed — in Markdown and in *Copy as Prompt*, where the
  wrapper's tags would otherwise read as code — and *Copy as Prompt*
  escapes a closing `</assistant>`, `</user>` or `</conversation>` inside a
  message and quotes in the provider name. Saving to a file whose title starts with a dot no
  longer makes a hidden file, and a failed save shows as a warning instead
  of beside a checkmark.
- **The Ask sidebar's status filter filters.** Active lists conversations
  still being answered and Attention those whose last turn failed; before,
  both showed every conversation.
- Settings › Providers says that `private-cloud` does not work yet, as the
  configuration guide does, and `docs/MACOS.md` describes the Ask container
  instead of Ask inside the Inbox.

## [0.8.50] - 2026-09-20

### Fixed

- **A conversation in which Apple Intelligence once said it could not see
  your agents now recovers on its own.** 0.8.49 told the model that such an
  earlier answer was out of date; with three of them in a row in the replay,
  the on-device model still repeated itself on one run in three, and putting
  the live session list into the instructions made it worse, not better — a
  small model keeps the story it told three turns ago. So when the workspace
  tools are available the helper drops those turns from the replay: a short
  answer that is nothing but the model's "I cannot access external
  applications" boilerplate is left out, and a long answer that merely
  mentions the phrase stays. Against the real conversation that showed the
  problem: ten runs, no refusals, seven of them reading the sessions.

## [0.8.49] - 2026-09-20

### Changed

- **Global Ask has its own place in the sidebar.** It used to be a row inside
  the Inbox container, next to the Operator Inbox, with its history as an
  "Ask" scope of the Inbox view — but a question to a provider is not a
  request from an agent. The activity bar now reads Work · Explore · Inbox ·
  Ask · Shells. The Ask container lists the selected provider's
  conversations, newest activity first, with a filter and a New Conversation
  button; picking one opens it in the editor. The Inbox keeps to agent mail
  and loses its Ask scope, and its badge no longer counts a question still
  being answered — the Ask container's does.

### Fixed

- **The Apple Intelligence provider reads your agent sessions even in a
  conversation where it once said it could not.** The workspace tools arrived
  after 0.8.47, so a conversation started before them holds an earlier turn
  in which the model said, truthfully then, that it cannot access other
  applications — and the on-device model repeated that answer rather than
  reach for the tools it now has. The helper's instructions now say outright
  that such an earlier answer is out of date and that a question about the
  user's agents means calling `list_agent_sessions`, not answering from
  memory. Checked against the real conversation that showed the problem:
  the model called the tool on every run instead of never.
- **A session's exit is no longer reported before its last output can be
  read.** The PTY reader and the process watcher are separate threads, so a
  child that printed and exited could be reaped, and `exited` published,
  before its final bytes had been read off the PTY. A client that stops
  reading at `exited` then missed them — the same race made the
  `session_wait_wakes_for_output_instead_of_polling` test fail on most CI
  runs. The exit now waits for the reader to reach end-of-file, up to half a
  second so a grandchild holding the PTY open cannot hold the exit back, and
  a session wait re-checks for output after every wake instead of returning
  whatever a wake for a resize, an end-of-file, or nothing at all happened
  to find.

## [0.8.48] - 2026-09-20

### Added

- **Apple Intelligence is a Global Ask provider.** A new `apple` engine runs
  the Mac's own Foundation Models — no API key, no vendor account, nothing
  to install. It is a built-in provider on macOS 26 and later, listed beside
  `claude`, `codex`, `gemini`, `anthropic` and `openai`, and `model` chooses
  between the two system models: `on-device` (the default; 8,192-token
  context, never leaves the Mac) and `private-cloud` (Apple's Private Cloud
  Compute; macOS 27, 32,768 tokens). `tend ask --agent apple`, `tend ask
  provider add … --engine apple` and Settings › Providers all speak it.

  Foundation Models is a Swift-only, in-process framework with no CLI, so
  tendd cannot call it and there is nothing to drive in print mode. The
  engine therefore spawns `tend-afm`, a small helper that now ships in
  `Tend.app/Contents/Helpers` beside tendd: one JSON request on stdin, one
  JSON answer on stdout, the reason for a failure as the last line of
  stderr. tendd finds it beside its own executable, then in
  `/Applications/Tend.app` (a Homebrew tendd serving an installed app), then
  on `PATH`; `[ask.providers.<id>] executable` names another copy. The
  helper keeps the app's macOS 13 floor — the framework is weak-linked and
  every use sits behind `#available` — so on an older Mac it runs and says
  what is missing rather than failing to launch. The helper also compiles
  without the macOS 26 SDK, which is a trap for whoever builds the app: it
  would ship a provider that can never answer. So its build step looks for
  an installed Xcode whose SDK has Foundation Models and compiles the helper
  with that one, whichever Xcode builds the app, and a Release build that
  finds none fails instead of shipping it. Private Cloud Compute and
  `LanguageModelError` exist only in the macOS 27 SDK, so those uses are
  compiled in by FoundationModels module version, not just guarded by
  `#available`: built with an Xcode 26 SDK — what a macos-15 release runner
  has — the helper answers on-device and reports that this build has no
  private-cloud model.

  Like the API engines it has no session to resume, so the store is its
  thread: tendd replays the conversation on every turn, cut to 6,000
  characters for the on-device window. Characters only estimate tokens, so
  when the model still reports an overflow the helper drops the older half
  of the replay and tries again, down to the bare prompt, before giving up.

  The agent CLIs can look at the workspace because they have a shell; a bare
  model cannot, and asked "can you read my tend agent sessions?" it answered,
  truthfully, that it has no access to other applications. So on a Global Ask
  turn tendd hands the helper its own socket, and the helper gives the model
  two read-only tools backed by `tend status --json` and `tend recap`:
  `list_agent_sessions` and `read_agent_session`. The model decides when to
  call them, the lists are cut to fit the on-device window, and it can only
  read — never send input to an agent. `on-device` keeps what it reads on the
  Mac; `private-cloud` sends it to Apple's Private Cloud Compute with the
  question. One-shot turns (`tend work init`) get no tools.

  Being installed is never the interesting question for this provider, so
  Settings › Providers asks the helper (`tend-afm --probe`) instead and shows
  the system's own answer — Apple Intelligence turned off, the model still
  downloading, a Mac that is not eligible — and offers neither an API key
  field nor a sign-in, because there is no key. The built-in row is listed
  on every host, so one `config.toml` can serve a Mac and a Linux box; a
  turn on a host that cannot run it fails with a plain "runs only on macOS".
- **Global Ask answers can leave the app.** Until now the only way to take an
  answer anywhere was to select text by hand (or the Copy button on a code
  block). Every exchange — in the Ask tab and in the Inbox's Ask scope — now
  has a share menu, also on right-click: **Copy Answer**, **Copy Question**,
  **Copy as Markdown**, and **Copy as Prompt**. The conversation header gains
  **Export**: copy the whole conversation as Markdown or as a prompt, or
  **Save as Markdown…** to a file named after the conversation.

  *Copy as Prompt* is for handing a thread to another agent: the exchange
  wrapped in `<conversation>` / `<user>` / `<assistant name="…">` tags under a
  line saying where it came from, ending on a blank line for the instruction
  that is yours to type. Markdown export leads a conversation with its title
  and a `Global Ask · provider · date` line, and a single turn is just the two
  messages. A turn with no answer says why — failed, with the error, or not
  answered yet — instead of exporting an empty section.

### Fixed

- **"Reload tendd" no longer fails with "the existing tendd did not stop within
  five seconds" when the daemon is a Homebrew binary that was started by
  hand.** The app stopped a `/opt/homebrew` tendd only through
  `brew services stop`, which exits 0 with a "not started" warning when the
  process was launched from a shell rather than as the service — so nothing
  ever signalled it and the wait always timed out. The app now sends SIGTERM
  to the socket owner after the service stop as well.
- **The Welcome guide's "Open Settings…" buttons open the tab that fixes the
  row.** The Global Ask row lands on Providers, the tendd connection row on
  Runtime and the work folder row on General, instead of whichever tab
  Settings showed last.
- **Tend.app builds on a Mac that has only Xcode 26.4-or-later SDKs.**
  `Scripts/build-app.sh` failed in the libghostty step with every libc symbol
  undefined: those SDKs' `libSystem.tbd` offers arm64e but no longer plain
  arm64, which is what Zig 0.15.2 links its build runner as. The script's
  compatibility check searched the whole file for `arm64-macos`, and the
  macOS 27 SDK names it in a few re-exported sub-libraries while libSystem
  itself does not — so the SDK read as compatible and then failed to link.
  The check now reads libSystem's own target list. The SDKs this build has
  always preferred are still tried first, so a release runner gets the one it
  always got; then any other installed SDK Zig can link against; and when
  none qualifies, the newest SDK Zig's libc++ still compiles against (it does
  not against the macOS 27 headers) is wrapped in a generated
  `.build/zig-macos-sdk`: symlinks into the real SDK, plus a copy of
  `libSystem.tbd` with arm64 listed beside arm64e. Only Zig's host link reads
  it; Xcode still links the app against the real SDK. A macos-15 release
  runner has an SDK that qualifies as it is, so nothing changes there.
- **`Scripts/build-app.sh` no longer needs `xcode-select` repointed.** When the
  active developer directory is the Command Line Tools — changing it takes
  sudo — the script uses the installed Xcode for that build.

## [0.8.47] - 2026-09-13

### Added

- **The workbench is fully drivable from the keyboard, with `⌘P` and `⌘⇧P` in
  front.** `⌘P` opens Quick Open over sessions, windows, panes, native shells,
  work and agents; `⌘⇧P` opens the command palette for navigating, creating
  work and shells, refreshing, and managing editor tabs. While either is open
  the two keys switch between destinations and commands without closing the
  search field. The **Navigate** and **Editor** menus list every shortcut, so
  the keyboard surface is discoverable rather than folklore.

  Ranking is defined rather than fuzzy-by-default: exact title, then title
  prefix and substring, then context substring, then fuzzy — with recency only
  breaking ties, and an empty query showing recent destinations. An exact pane
  title outranks a same-named window. Editing the query selects the best
  *enabled* result while a background refresh preserves whatever the user
  selected, so a list that updates underneath does not move the target.
  Identical names on different hosts or tmux sockets stay separate
  destinations. Opening a result pins its editor — it never sends terminal
  input or starts a session.

  IME composition keeps its native key handling, including Korean candidate
  selection and the Enter that confirms a composition, and plain Tab outside
  the palette still traverses focus normally.

  Editor navigation covers `⌘1`–`⌘9`, `Ctrl-Tab`, editor groups (`⌘⌥←`/`⌘⌥→`),
  split (`⌘\`), pin (`⌘⌥Enter`) and close (`⌘W`, which never terminates the
  session). Closing an editor in a background group no longer moves focus out
  of the group the user is in, and dismissing an exited shell synchronizes to
  the surviving editor once rather than leaving the model pointing at a
  removed group.

  Pane and work send results now occupy a fixed-size status area beside Send,
  so neither a success nor a long error reflows the composer, and a draft
  edited while a send is in flight survives that send completing. See
  [Keyboard navigation](docs/MACOS.md#keyboard-navigation).

- **`[automation.rule.ask_condition]` puts a natural-language check in front of
  a rule's fixed action.** The condition runs *after* the deterministic event,
  filters, timing, and guards have already selected a candidate, and it can
  only ever withhold the action the rule already declares — it never chooses
  one. A rule without the table behaves exactly as before.

  It is a judgment, not an agent turn: only the `openai` and `anthropic` API
  engines are accepted, the request carries no tools, and CLI providers are
  refused because they cannot be held to that. Every failure mode is a
  non-match — invalid JSON, a timeout, a missing key, unavailable context, a
  provider error, and the judge's own `unknown` verdict. `observe_only` is the
  default, so a new condition records what it would have done and acts on
  nothing.

  What bounds the spend is deliberately separate from what bounds the rule: a
  judgment attempt is reserved in the persistent ledger *before* the call, at
  most one per `(rule, pane, episode)` so a restarted daemon does not retry an
  episode, under a non-configurable global ceiling of 30 attempts/hour and at
  most two concurrent judgments — a slow provider must not stall the
  deterministic scheduler. A match is re-checked against current context,
  state, and configuration before the action fires, because a match is a
  statement about the pane as it was.

  The privacy boundary is the point to read before enabling this: each
  judgment sends bounded recent pane text (at most 12,000 characters) to an
  external API, which is disclosure and may be billed even in observe-only
  mode. `tend automation test` stays free and deterministic and reports
  `ask_required` rather than guessing; the app's **Try condition** is the
  explicitly billed one-turn test, and it never executes an action. Requires
  daemon capability `automation_ask_v1`, so an older daemon refuses the rule
  instead of silently dropping the condition. See
  [Optional Ask condition](docs/AUTOMATION.md#optional-ask-condition).

- **Settings → Advanced edits `[agent.<program>]` launch options as a form.**
  The segmented Launch options / Raw TOML editor covers provider defaults and
  existing pipeline agent panes; pipelines are still created and restructured
  in Raw TOML.

  The form exists to make one distinction visible that raw TOML hides: no
  `options` key (inherit the next default), `options = []` (explicitly
  suppress inherited arguments), and `options = [...]` (replace them) are
  three different states, and the middle one is invisible in a text editor
  until it surprises someone. One row is one literal argument with no shell
  splitting, so `--model` and its value are separate rows and a value with
  spaces needs no quoting.

  Saves are optimistically concurrent — the request carries the configuration
  text it was based on, and a file changed underneath is a conflict rather
  than an overwrite. Only the requested option fields are rewritten;
  unrelated TOML, comments, and legacy `[mcp.guide]` settings survive
  verbatim, and unsaved raw and form edits do not overwrite each other.
  Options apply to new launches, not to running agents. Requires daemon
  capability `config_launch_v1`. See
  [Advanced launch options form](docs/CONFIGURATION.md#advanced-launch-options-form).

### Fixed

- **A tendd restart no longer reports itself to the macOS app as a failure.**
  Every restart burned the full five-second handler drain before re-exec, and
  the app gave up on its own three-second socket timeout first — so adding a
  Fleet host, which asks tendd to reload, disconnected the app with the errno
  text `read failed: Resource temporarily unavailable` instead of registering
  the host.

  The drain never ended early because `read_session_wait` — the event-driven
  terminal read the app holds open per live pane — parks a `spawn_blocking`
  thread for as long as the client asked for, up to 30 seconds. Blocking tasks
  cannot be cancelled and `JoinSet::abort_all` only drops the join handle, so
  the handler sat in the drain until that wait expired on its own, while every
  other streaming handler had already returned. The wait is read-only and
  performs no mutation, so shutdown now abandons it the way it already
  abandoned subscriptions, and the daemon re-execs immediately.

  The app reads the situation correctly on both sides of that: a read that
  hits its receive timeout, and a connection tendd closed before answering,
  now say tendd may be restarting rather than handing over an errno. Neither
  is retried automatically — a read failure cannot prove tendd did not already
  apply the request, and replaying a mutation would double-apply it — so
  recovery stays with the reconciliation poll, which now backs off from 750ms
  instead of waiting out its fifteen-second period.

- **The macOS app no longer stops tendd from starting at login.** Replacing a
  running daemon ran `launchctl disable` on the legacy `dev.open330.tendd`
  label before unloading it. `disable` is not scoped to the session: it writes
  a persistent override into
  `/var/db/com.apple.xpc.launchd/disabled.<uid>.plist` that survives the reboot
  and outranks the plist's own `RunAtLoad`, so a single replace left the agent
  silently skipped at every later login — a correct plist on disk, tendd absent
  until the app was opened by hand. The app now only boots the label out, which
  is scoped to the session the socket race is actually fought in, and tolerates
  the daemon having already been reaped by that bootout.

  Installing clears the override rather than tripping over it: `tend init`
  runs `launchctl enable` before bootstrapping, since a disabled label
  bootstraps cleanly and then never runs, which made a reinstall look like it
  had worked. `tend doctor` reports the override by name ahead of its load
  check — `launchctl print` fails the same way for "never installed" and
  "installed but disabled", and only one of those is the installer's to fix.

## [0.8.46] - 2026-09-09

### Added

- Native rmux discovery, namespaced pane identities, endpoint-aware capture
  and input, and watch navigation. rmux's tmux compatibility environment no
  longer makes its panes appear twice or routes commands to native tmux.

### Fixed

- Multiple terminals can view different windows of one rmux workspace.
  Tend creates private grouped views before selecting a window, reuses the
  invoking client's view on subsequent jumps, and cleans temporary views up.
  Bare-terminal attaches also avoid changing another terminal's selection.
- Auto-view hooks use the event's `hook_client` identity, which rmux provides
  even when `client_name` is empty. Group creation uses the resolved session
  name because rmux 0.10 interprets a `$N` target as a new group name.
- Window, session, and pane-title renames now use the selected backend and
  endpoint. Grouped window ids are qualified with a session so rmux does not
  reject them as ambiguous; CLI buffer-based window naming works as well.
- Watch window creation, pane splitting, prompt submission, interrupt, close,
  and window previews now support rmux. New windows are created detached
  until the invoking client can select them independently.
- Workspace/work and agent launches, pipeline input and layout changes,
  `tend peek`, and config reloads use the native rmux endpoint inside rmux.
  Popup callers retain their rmux pane identity and initial selection.
- rmux pane enumeration reads the socket after the complete metadata format,
  preserving workspace marks and session groups instead of mistaking a
  workspace id for a socket path.

### Validation

- Added a disposable rmux server regression with two PTY clients, grouped
  view reuse and cleanup, rename, lifecycle controls, input and capture,
  CLI buffer naming, peek, and the actual auto-view hook.
- Isolated native tmux integration tests from inherited rmux environments
  and compatibility shims.

## [0.8.45] - 2026-09-08

### Added

- **`tend doctor` reports a workspace whose mark and session name disagree.**
  A workspace's identity is a tmux session option, and the session *name* is
  the fallback used when nothing claims it. The mark outranks the name on
  purpose — that is what lets an adopted or renamed session keep working — but
  when a session carries the workspace's own name *and* another session claims
  the workspace, a launch passes the named one by and says so only in its
  result line, after the window is already open. doctor now names both
  sessions, and separately reports a workspace claimed by more than one
  session, where a lookup takes whichever tmux lists first. Nothing is refused
  and nothing lands anywhere new: this is the disagreement said out loud.

- **Marked broadcasts now cross physical hosts in `tend fleet watch`.** A pane
  row's `Space` mark carries its host alias and complete pane identity, so a
  local `%1` and a remote `%1` are two exact recipients rather than one
  ambiguous screen position. `m` freezes that set and gives every recipient
  its own ordinary durable request, sequentially: `local` uses the controller
  daemon directly, while remote aliases use their existing Fleet relay.

  Fleet preflights remote authority before the first request leaves. An
  observe-only host or one missing `collaboration` / `collaboration_get` is
  shown as **will be refused** and is never called; a later recipient is still
  attempted after any delivery failure. The result keeps one row and request
  id (or refusal/error) per recipient. Delivered agents lose their marks, while
  refused and failed agents remain marked for a deliberate retry.

- **`[agent.<program>]` configures the model and flags every tend-started
  agent launches with.** Which model an agent runs is not a property of the
  surface it lands on, so it is keyed by provider rather than attached to one
  launcher, and every path that starts an agent now resolves through the same
  place: `tend agent start`, `tend work start`, a `tend work up` pipeline,
  `tend_start_agent`, the automatic peer spawn behind `tend_call_peer`, and the
  native PTY host. Before this, four of those five filled the field with an
  empty list and only `[mcp.guide].options` reached anything — which made a
  model look configurable while applying to exactly one provider on one path.
  Keying by provider is also the safety property: `--model` names different
  things to different CLIs, so the guard that kept one CLI's model away from
  another is now structural instead of repeated per launch site.

  A pipeline agent takes its own `options`, because panes in one line-up are
  not doing the same job — a reviewer reading a diff need not run what wrote
  it — and `tend agent start --option` / `tend work start --option` pin one
  launch. Anything named explicitly replaces the configured list rather than
  extending it, so an override never puts `--model` on the command line twice.
  `tend work up --dry-run` prints each pane's resolved arguments, `tend_guide`
  advertises them per provider so an agent choosing a non-default CLI sees what
  it will get, and an unrecognised key (`[agent.claud]`) fails the load instead
  of sitting inert. `[mcp.guide].options` keeps working for the one provider
  `[mcp.guide].agent` names.

- `tend init` now ships `agent-instructions`, `agent-skills`, and `agent-mcp`
  in standard/full presets for Codex and Claude Code. A canonical collaboration
  bundle lives beside tend config, personal skills link to it, and managed global
  entry points teach agents when to use it. MCP setup merges Codex pane environment
  forwarding and preserves existing servers. A private ownership manifest supports
  updates, drift diagnostics in `tend doctor`, and component-specific removal.
  Existing dotfile symlinks and locally modified integration files are preserved.

### Fixed

- **Session marks are written to a session id, not a session name.** tmux
  resolves a bare name by exact match, then as a pattern, then as a *unique
  prefix*, and the last of those is silent: with no session named `callabo`
  and `callabo-set` the only one starting with those letters,
  `set-option -t callabo` succeeds against `callabo-set`. tend picked its
  session by exact match in Rust and then handed the name back to tmux, so
  that guarantee was lost at the boundary — for the workspace marks and for
  the `new-window` target that places work. Both now carry the session id
  from the listing that matched, `adopt_workspace`/`mark_workspace` refuse
  anything that is not one, and `WorkspaceInfo` exposes the id beside the
  name it displays. The `=name` spelling is not the fix here: tmux 3.4
  refuses it for `set-option`, though `kill-session` accepts it, which is why
  `tend workspace close` was already safe.

- **The live tour no longer presses Enter on the learner's behalf.** Step 8
  asks them to press Enter, and it completed when the prompt log grew. Splitting
  a pane starts a shell, and that shell draws a prompt of its own — so whether
  the step waited for the learner or walked straight past them came down to
  whether bash reached its first prompt before or after the tour noticed the
  split. On a machine with a moment to spare it waited; on a loaded one it did
  not, and the learner watched an instruction they were given disappear and the
  agents arrive unbidden.

  A shell's own first prompt is no longer logged. It stands for nothing the
  learner did — `history 1` at that point is empty, which is why the line was
  always blank — so every entry in the log is now a prompt they caused, and the
  step waits for one. Reproduced by delaying the split pane's shell by 400ms,
  which walked past step 8 in three runs out of three, and passes in three out
  of three now.

- **`scripts/live-tour-smoke.py` waits for the tour rather than betting on the
  clock.** It failed twice in a week on unrelated pull requests and both times
  re-ran green, which is the point at which a suite that gates every PR stops
  being evidence. Two mechanisms, neither of them the tour being slow. A step
  wait asked for the step number to be *exactly* its target, so a step the tour
  passed through faster than the driver sampled had, as far as the driver was
  concerned, never happened — it then waited out its whole timeout with the tour
  several steps ahead. And the wait for the tour to exit was twelve fixed reads
  of the pty rather than a deadline: a read returns the instant the pty reaches
  end of file, and a process closes its descriptors *before* it becomes
  reapable, so the nominal 24 seconds was measured here at 10–24 microseconds
  once output stopped.

  Every wait is now a condition with a generous deadline, and the pty is drained
  on its own thread so no check can stall the tour by not reading it. Steps are
  waited for as "reached, or past", which is what the escape hatch already
  needed and what a counter that only goes up actually means. Failures carry the
  step reached, the steps seen on the way, and the tail of the screen. Nothing
  was relaxed to make it pass: it now also holds step 8 open to check the tour
  is still asking for the Enter, and the check that a skipped split leaves the
  agents a pane to move into — which the old cadence never actually reached —
  now runs. A full run takes 12 seconds rather than 70.

## [0.8.44] - 2026-09-05

### Fixed

- **`tend peek` works on front-ends that render tmux panes themselves.** Its
  overlay is a `display-popup`, which tmux draws through a *client* — and two
  kinds of front-end leave it without one, each failing in its own direction.
  cmux drives panes with `capture-pane`/`send-keys` and attaches no client at
  all, so sessions sit at `attached=0`, `display-popup` fails with "no current
  client", and — since tmux resolves key bindings per client — `prefix + q`
  never fires either. A control-mode client (`tmux -CC`: amux, iTerm2's tmux
  integration) is sent pane content and nothing else, so the popup is accepted
  and dropped: the command runs, exits 0, and waits on a pane nobody renders.
  Typed into a pane, peek used to paint a full-client layout into one pane's
  viewport, with no client geometry to place it by. It now reads the client
  before drawing anything and, where the overlay cannot reach a human, prints
  the same per-pane report `--plain` produces and says why on stderr — so the
  report still pipes cleanly and nobody has to retype the command. An
  inconclusive reading (no server, a tmux too old for the format) still draws,
  leaving working clients untouched.

- **`tend doctor` describes the tmux front-end instead of prescribing fixes
  that cannot apply.** On a server with no attached client it reported the
  managed binding as live (`prefix+s opens tend watch`) when no client existed
  to run it. On a config-isolated server — amux starts its engine as
  `tmux -f /dev/null -L amux -CC` precisely to keep the user's `~/.tmux.conf`,
  and any session-restoring plugin in it, out — it read the absent binding and
  absent `TEND_SOCKET` pin as a broken install and prescribed `tend init` and
  `tmux source-file ~/.tmux.conf`, the second of which imports the very config
  the server exists to exclude. doctor now reports the client's rendering mode
  and the server's `#{config_files}`, treats a missing binding on an isolated
  server as expected, marks an installed binding no viewer can run as such,
  and downgrades the socket-pin warning to a note when tendd is on the default
  path unpinned panes already fall back to. Servers the user owns get exactly
  the advice they got before.

## [0.8.43] - 2026-09-05

### Added

- **Tend for Mac ships as a notarized DMG on the release.** A new
  `apps/tend-macos/Scripts/package-dmg.sh` builds Release, signs every nested
  executable before the bundle around them, packages a DMG, submits it to
  Apple, staples the ticket, and refuses to finish unless `spctl` reports
  `accepted, source=Notarized Developer ID` — what a stranger's Mac decides
  about the file, rather than what the signing machine believes. The release
  workflow's `macos-app` job does the same on a tag, in a keychain it creates
  and deletes for the job. Without signing secrets it still builds, warns,
  and uploads a workflow artifact, so a fork stays green and no release ever
  carries a DMG Gatekeeper would refuse. The Mac App Store is not an option
  for tend: the app runs the operator's own binaries, talks to a daemon that
  outlives it over a socket in `/tmp`, and reads arbitrary project
  directories, all of which the App Sandbox forbids.

- **`brew install --cask open330/tap/tend-app` installs the Mac app.** The
  app has no Sparkle and no updater of its own, so Homebrew is not a nicer
  way to install it, it is the only way an installed copy ever moves
  forward. `tap-bump` now writes the cask from the release's DMG checksum
  alongside the formula, and leaves it untouched when a release carries no
  DMG rather than pointing at a download that 404s. The cask is `tend-app`,
  not `tend`, because the tap already ships a formula of that name. Its
  `zap` clears the app's own preferences and caches and deliberately spares
  `~/Library/Application Support/tend`, which holds the `config.toml` the
  daemon and CLI read too.

### Changed

- **A Shell tab is just a terminal.** The Terminal/Raw switch, the escaped
  hex dump behind it, and the 256 KiB byte buffer that fed it are gone.

### Fixed

- **`tend onboard` says a terminal is missing instead of pretending you quit.**
  The live tour hands the learner a real interactive shell and follows what
  they type into it. With no terminal on stdin that shell read EOF and exited
  before step one could be read, so the tour built a whole sandbox — its own
  tmux server and daemon — printed the first step, and reported "Stopped
  early", which is exactly what a learner who gave up would have seen. It now
  refuses up front, in both languages, and names `tend onboard --print`, the
  guide that teaches the same sixteen actions with nothing but stdout. The
  installer script goes further: piped into a shell with no `/dev/tty` at all,
  a container or a CI step, it prints the written guide rather than failing.

- **Tend.app keeps running when its last window closes, and the Welcome
  guide closes only itself.** Finishing the guide could close the workbench
  instead, and the app then had no window at all; tendd, host monitoring,
  and the menu-bar scene now outlive every window.

- **`tend fleet attach --fit` restores the tmux window when its terminal
  hangs up.** The fit guard restored window size, sizing policy, zoom, and
  active pane only when the tmux client detached normally. Ending the PTY
  around it (Tend.app's Live Pane **Stop**, a closed terminal, `kill -HUP`)
  killed the process before any destructor ran and left the target pane
  zoomed and sized to a viewport that no longer existed. SIGHUP/SIGTERM are
  now forwarded to the tmux or ssh child and the wait returns normally, so
  the guard restores the window on every exit path.

- **Tend.app renders Markdown block structure in summaries and responses.**
  Agent recaps, latest responses, collaboration bodies, and Inbox previews
  no longer collapse headings, paragraphs, lists, and tables into one run of
  text; pipe tables render as grids in the Inbox and Ask views.

- **Tend.app minimum window size keeps the Live Pane usable.** The bottom
  panel header, prompt composer, and status bar are no longer clipped at the
  smallest supported window, and the read-only preview uses an installed
  Nerd Font for prompt glyphs when one is available.

- **Hook ingest attributes a tmux pane inside a cmux tab to tmux.** A tmux
  server started from a cmux.app tab hands every `CMUX_*` variable to its
  pane shells, and host detection let those inherited variables win over a
  real `$TMUX`/`$TMUX_PANE`. Agents were stamped with the cmux socket, so
  `tend_room_context`/`tend_call_peer` from such a pane failed with
  "collaboration origin is not a hook-correlated tracked pane agent" and the
  macOS Explore tree showed the pane without its agent. tmux now wins the tie;
  cmux is detected only without a tmux pane or with `TEND_HOST=cmux`.

- **Tend.app read-only Live Pane keeps the pane's colors.** The preview
  renders the daemon's raw capture (`capture_raw_base64`) with SGR colors and
  attributes through the same sanitizing scanner; older daemons fall back to
  the plain text path.

- **Operator Inbox failures are per host.** One unreachable host no longer
  hides the whole Inbox behind a banner; its last messages stay visible, the
  failure clears when the host recovers, and blocked/declined requests are
  listed as decisions instead of waits.

### Added

- **Codex context-compaction recaps now feed tend summaries.** The daemon
  observes the TUI's visible `Conversation recap` without altering hook-owned
  state or activity timestamps, persists it in the existing recap field used
  by watch/Fleet views, and `tend peek` reuses its fresh pane capture so the
  summary is available before the next detector tick.

- **A pipeline agent's pane split follows the window.** `direction` defaults
  to `auto`: tend splits along the target pane's longer side, so a line-up
  that grows past two agents stays readable instead of collapsing into thin
  columns. `right` and `down` stay available as explicit choices, in
  `config.toml` and in Tend.app's pipeline editor.

- **Automations: tend can act on what it observes.** A rule engine in tendd
  watches the agent events it already collects and, when a rule matches,
  waits and then acts. The first rule that matters: an agent that hits its
  session limit is sent `continue` a couple of minutes after the limit
  resets (`wait = "{{reset}}+2m"`), or after a fallback delay when the cap
  carries no reset time.
  Rules live in `[[automation.rule]]`, guards are not optional (master
  switch, per-rule enable, pause, per-hour cap, cooldown, a re-check at fire
  time, one firing per limit episode), and every firing is recorded.
  `tend automation list|log|enable|disable|pause|resume|test|add|remove`
  drives it from the terminal; `automation_*` requests (`automation_v1`) do
  the same from Tend.app. Nothing fires until a rule exists.

- **The whole configuration is editable from Tend.app.** `config_read` and
  `config_write` (`config_edit_v1`) hand the daemon's `config.toml` to a
  client and take a replacement back, parsed and validated before it lands,
  refusing a write whose base text changed underneath. `tend config
  path|show|set|check` is the same thing from the terminal. Tend.app's
  Settings grew Automations, Behaviour, and Advanced tabs on top of it.

- **Ask providers are the operator's list, not a fixed five.** A provider
  is now an instance in `[ask.providers.<id>]` with an `engine`
  (`claude`, `codex`, `gemini` CLIs; `anthropic`, `openai` APIs), so two
  Anthropic keys, a work and a personal OpenAI account, or a second Claude
  Code binary can sit side by side. `tend ask provider add|remove` and
  Tend.app's Providers pane compose the list; the five tend ships stay
  available with no config at all. `tend ask` and Global Ask accept any
  instance id. API providers replay
  the conversation from tend's own store, take the key from a one-turn
  credential, tendd's environment, or a variable named in
  `[ask.providers.<id>] api_key_env`, and honour `[ask.providers.<id>]
  model`. New `ask_providers` / `ask_provider_configure` requests
  (`ask_providers_v1`) and `tend ask providers` / `tend ask provider set`
  expose the list with what each provider still needs. `[ask]
  permission_mode = "plan"` runs CLI turns read-only.

- **Tend.app Settings › Providers is the one place to set up Ask.** Each
  provider shows whether its CLI is installed (found on the login-shell
  PATH, with version) or its API key is saved in the Keychain, offers Log
  In / Save Key / Model, and the default-provider picker only lists
  providers that can answer. The Global Ask bar lists the same providers,
  folds "New Conversation" into the conversations menu, and opens that
  settings tab from a gear instead of its own sheet.

- **Pipelines drafted from a description.** `tend work compose "<what you
  want>"` and tendd's `work_compose` request (`work_compose_v1`) ask the
  selected provider for one pipeline in the exact JSON `tend work pipeline
  set` accepts, validated with the same rules, without writing anything.
  Tend.app's "Describe with an agent…" (Start Work presets, Command Center
  "Describe…") opens a composer: describe the line-up, see the draft as
  launch stages with the model's notes, refine it with follow-ups, then
  open it in the visual editor or save it to the library (optionally with a
  catch-all route). `agy` joins the pipeline program allowlist.

- **Tend.app speaks Korean.** Every user-facing string moved into a String
  Catalog with a Korean translation for all 762 keys, counts use plural
  rules instead of assembled fragments, and daemon vocabulary (host states,
  collaboration kinds, Ask status) gets display names instead of
  capitalized wire values. Settings › General has a Language picker
  (System / English / 한국어) with a Relaunch button. Product names stay
  English: Work, Explore, Inbox, Shells, Live Watch, Global Ask.
  `Scripts/l10n-sync.py` merges an export back into the catalog and
  `--check` (and a unit test) fails while any key lacks Korean.

- **Tend.app welcomes a first launch.** A Welcome window opens the first
  time a version runs (and from Help › Welcome Guide… or Settings ›
  General): what the four surfaces are for, a live setup checklist (tendd
  connected, tmux and agent CLIs found on the login-shell PATH with
  versions, Global Ask enabled, Work folder set, SSH hosts registered) with
  the matching actions, and how a Work item flows from Start Work through
  the pipeline to the Inbox and Live Watch.

- **Tend.app Inbox selects an agent instead of leaving.** Clicking a
  "Needs attention" row keeps you in the Inbox and shows that agent's
  request card (what it waits on, its open operator requests, latest
  prompt, host and pane) with an explicit **Open in Live Watch** button; the
  row and its context menu offer the same jump.

- **Tend.app Shells tab is a place to open shells.** The sidebar header
  gains "+" for a local shell and a host menu that opens an `ssh` shell to
  any online fleet host; an empty tab explains itself with a New Shell
  button; exited shells stay listed with their exit status until you remove
  them instead of vanishing, and a shell that exits no longer throws the
  sidebar back to the Work board.

- **Tend.app Start Work shows real choices and the pipeline picture.** The
  Command Center lists configured pipelines as launchable cards drawn in
  launch stages, the Start Work sheet previews the matching route, suggests
  workspaces, offers pipelines and message skills as pickers, and an empty
  config offers tend's built-in presets (`solo`, `pair`, `triad`) with
  one-click install through `tend work preset apply`.

- **Tend.app edits pipelines visually and keeps them in sync across hosts.**
  The Command Center treats this Mac's pipelines as the library, shows per
  host whether each pipeline is in sync, different, or missing (read through
  tendd's new `work_command` operation), and syncs them with one click;
  routes stay per host with their own switcher. Start Work launches `tend
  work up` on the chosen host with a project folder there, and a visual
  editor composes agents, prompts, split directions, and `after` edges
  (saved through `tend work pipeline set`) while an inline Routes list edits
  `[[route]]` entries (`tend work route set/remove`).

- **tendd runs `tend work …` on any control host.** The `work_up` request
  gains an optional `host` (a `[fleet.hosts]` alias; absent or `"local"` is
  unchanged), and the new `work_command` IPC kind runs one allowlisted `tend
  work options|preset|pipeline|route …` argv, with optional stdin, bounded
  to 30 s and 1 MiB, returning exit code, stdout, and stderr. Observe-only
  hosts may run just `work options`. Remote argv travels as a new
  `work_command` relay operation when the host's relay advertises it, and
  otherwise over a one-shot `ssh -o BatchMode=yes … <tend_path> 'work' …`
  command with single-quoted arguments, so hosts still running an older tend
  keep working. Advertised as `work_command_v1`.

- **`tend work options` and `tend work preset`.** `tend work options
  [--json]` prints the routes, pipelines, message skills, built-in presets,
  and ticket agent a Work launcher needs, so Tend.app and other GUIs never
  parse `config.toml` themselves. `tend work preset list` shows the built-in
  `solo`, `pair`, and `triad` line-ups, and `tend work preset apply <name>
  [--route <regex>] [--overwrite]` writes one as `[pipeline.<name>]` through
  `toml_edit` — validated as a full `Config` first, refusing to replace an
  existing pipeline without `--overwrite`, and appending a `[[route]]` only
  when no route with that `match` exists — so a fresh config becomes
  launchable without spending an agent turn.

- **`tend work pipeline` and `tend work route` edit `config.toml` from the
  shape `work options` prints.** `tend work options --json` now carries the
  raw `prompt` template on every pipeline and agent, so an editor can
  round-trip an entry. `tend work pipeline set <name> --from-json <path|->`
  validates one pipeline the way a launch would (allowlisted programs,
  unique aliases, `after` edges that resolve and do not cycle, `direction`
  right or down) and writes `[pipeline.<name>]` through `toml_edit`,
  replacing an existing pipeline where it stands and leaving every other
  section, comment, and value alone; `tend work pipeline remove <name>`
  refuses while a `[[route]]` still names the pipeline unless `--force`,
  which also clears `pipeline` on those routes. `tend work route set --match
  <regex>` adds or updates the one `[[route]]` with exactly that `match`
  (`--pipeline`, `--workspace`, `--cwd`, `--position <n>`, `--clear-*`;
  `worktree` and `prepare` are never touched) and `tend work route remove`
  deletes it. Every command validates the merged file as a whole `Config`
  before an atomic write, refuses without touching the file otherwise, and
  prints only JSON with `--json`.

### Changed

- **Tend.app says "Hosts" everywhere the user can see it.** "Fleet" remains
  only in protocol and type names. Explore's grouping and sort choices
  persist across launches, and the Inbox badge is populated right after
  connecting instead of after the Inbox is first opened.

## [0.8.42] - 2026-09-01

### Fixed

- **Long MCP waits now use fewer host continuation turns.** A 24-hour audit
  on an actively used machine found 849 Codex host
  continuation turns around 523 long `tend_wait_for_change` cells. Those
  continuations alone carried 124 million input tokens, almost all cached.
  Tend now tells Codex to resume the same yielded cell in 60-second intervals,
  warns against starting a second Tend wait, and steers durable peer work
  through `wait=false` plus tendd's existing idle-gated reply wake.

- **MCP results are compact and stop echoing data the model just supplied.**
  JSON results no longer contain pretty-print whitespace. Send, reply, cancel,
  local/Fleet peer-call, and reply-wait receipts keep correlation ids, status,
  resolved routing, and the new structured reply without copying the original
  request body, provenance, and timestamps back into later model turns.

### Changed

- **A no-argument `tend_status` is now a bounded fleet summary.** It preserves
  pane, host, socket, session/window, state, model, and attention information
  needed for routing without embedding every agent's prompt, response, and
  workload tree. Pass `full=true` for the canonical complete topology, or
  `pane` for focused detail. On the audited machine this reduced the default
  status payload by more than 90 percent.

- **MCP startup guidance now fits below Claude Code's 2 KiB instruction
  boundary.** Safety and routing rules remain in the startup contract while
  detailed reviewer/subagent/AIR workflows stay available on demand through
  `tend_collaboration_guide`.

## [0.8.41] - 2026-09-01

### Fixed

- **Two terminals on one workspace no longer hide every agent from
  collaboration.** tmux lists a pane once per session that shows it, and a
  session *group* shows one window through several sessions — which is exactly
  what tend's own `tmux-auto-view` builds, giving each attached client a
  `<session>~view~<pid>` member of the group. Every pane in such a session was
  therefore listed twice, and the participant resolver treated the second row
  as an ambiguity and skipped the pane. With a second terminal attached there
  were no participants, no origin and no peers: `tend msg send`, `m` in
  `tend watch` and `tend_call_peer` all refused with *"collaboration origin is
  not a hook-correlated tracked pane agent"*, advising a restart of an agent
  that was working fine — and the whole thing healed itself the moment the
  second terminal detached, which is the worst way for a bug to behave.

  Rows that agree on server, window and pane are now recognised as one pane
  seen twice, with the durable session naming it rather than a per-client view.
  The ambiguity that matters — one pane id on two servers — still refuses. The
  origin resolver, the participant table and the pending-pane resolver all
  shared the shape and are all fixed.

### Added

- **Tend for Mac is now a task-oriented Fleet workbench rather than a shell
  wrapper.** Explore, Work, Operator Inbox, Global Ask, collaboration and
  detachable Ghostty-backed shell surfaces share stable editor tabs, readable
  Markdown request/reply views, resumable Claude Code or Codex conversations,
  host/session/window summaries and exact-pane navigation. Provider API keys
  remain optional one-turn credentials and are never persisted by tendd.

- **Fleet, Ask, Pipeline, Inbox and native PTY updates are event-driven.** New
  revision subscriptions replace high-frequency polling, while host-scoped
  mailbox invalidations fetch only the node whose durable mailbox changed.
  Terminal readers park on bounded output waits instead of opening 20–125
  empty reads per second, and detach wakes a parked reader immediately.
  Coalesced refreshes, immutable snapshot indexes, adaptive selected-pane
  capture and slow authoritative reconciliation retain correctness after
  reconnects without paying the old idle cost. Current relays forward mailbox
  revisions without copying request bodies; older nodes continue through the
  documented reconciliation fallback until upgraded.

- **`Space` marks agents in `tend watch`, and `m` then addresses all of
  them.** Composing once for several agents meant sending several times, which
  is both tedious and how the wording drifts between recipients. Marking uses
  the same resolution `m` does, so what you mark is what you would have
  messaged, and a mark names the agent *session* — a pane whose agent was
  replaced is dropped rather than quietly addressed, and the composer says how
  many marks it could not account for.

  Each recipient gets its own ordinary request rather than a new broadcast
  primitive: per-recipient authorization, provenance, idle-gated wake and reply
  threading only exist per request, and one send that fans out inside the
  daemon would have none of them. Delivery is sequential, a failure stops
  nothing, and the result popup keeps one row per recipient — request id, or
  the error and the fact that nothing was retried. A fan-out that reports "sent
  to 5" cannot say which of the five did not get it.

- **Enter reads a full ask answer.** The `A` history could only ever show an
  answer's first screenful: the detail pane under the list is a few rows tall,
  `|` grows it to most of a popup and no further, and nothing scrolled. A
  headless agent's reply is routinely longer than that, and the rest of it —
  already stored, already paid for — had no reader anywhere in tend.

  `Enter` (or `o`) now opens the selected entry in a reader that shows the
  question and the whole answer. `j`/`k` scroll a line, `PgUp`/`PgDn` a page
  with one line of overlap, `g`/`G` jump to either end, and the foot of the box
  tracks which lines are on screen. `Esc`, `Enter`, or `q` steps back to the
  list; `A` closes the panel outright.

  The reader owns every key while it is open, so `d` and `D` cannot delete the
  answer being read out from under it, and it addresses its entry by id rather
  than by row: the history is re-fetched from the daemon on a timer, and an
  index would silently re-point at a neighbour when an answer lands or is
  deleted. An entry that disappears anyway drops back to the list with a hint
  instead of painting a blank page.

- **`C` opens a window in watch, where `prefix + c` cannot reach.** Creating a
  plain shell window next to running work meant leaving the console: attach to
  the session, press `prefix + c`, then find your way back. Watch already knows
  which session every row belongs to, so the round trip was the only thing
  standing in the way.

  `C` now creates one bare shell window in the session the cursor is inside —
  session, window, or pane row, since all three name a session — and hands the
  terminal to it, exactly as `prefix + c` does from inside an attached session.
  No agent and no composer: the window is named by tmux and starts in the
  directory the selected row works in, rather than wherever the console
  happened to be launched from. A directory that has since been removed is
  dropped instead of failing the command.

  Shifted, like `R`: creating a window and renaming one both reshape the
  session rather than move through it, and neither belongs one stray keystroke
  away from the navigation keys.

### Changed

- **The `tend watch` filter opens on `/`, not on any keystroke.** A letter no
  binding had claimed used to start a search under the cursor. That made typing
  ambiguous in both directions: a mistyped key silently filtered the table down
  to nothing, and every binding added since took a character away from the
  filter it could never start with.

  `/` is now the only way in. Before it, a letter is either a binding or a
  no-op that answers `press / to filter`; after it, every key — `q`, `j`, `C`,
  the whole reserved set — is an ordinary filter character, so no search term
  is out of reach. Esc and Ctrl-U still clear the filter and back out.

## [0.8.40] - 2026-09-01

### Added

- **tendd re-execs onto a new binary on its own.** Installing tend never
  restarted the daemon: the package manager writes the new build and repoints
  `PATH`, the running process keeps its open inode, and no service manager
  intervenes because `KeepAlive` and `Restart=always` react to a process
  *exiting*. On a live host that left a six-day-old build serving, answering
  `protocol mismatch: server=4 client=6` to every call until it was killed by
  hand.

  tendd now watches the path it would re-exec through — `argv[0]`, followed
  through symlinks, since on a Homebrew install the upgrade happens at the far
  end of the `bin/` link — and re-execs when that path resolves to a different
  file on two consecutive polls. The second poll is what keeps a half-finished
  install from being adopted: an upgrade writes a temporary file, renames it,
  and repoints a symlink, and a poll landing between those steps sees a file
  that is real and about to be replaced again. Identity is device, inode, size
  and mtime, so a write-in-place install that reuses the inode is still seen.

  The daemon replaces itself in place rather than exiting for a supervisor to
  catch, so this behaves the same under launchd, systemd, or a bare terminal,
  and a failed re-exec leaves the old image running rather than a hole where
  the daemon was. `[daemon] restart_on_new_binary = false` turns it off for
  deploys that own their own restart ordering; `binary_poll_secs` (default 30)
  sets the cadence.

- **The Homebrew formula says what an upgrade does not do.** Its `caveats`
  now note that a running tendd is not replaced by the install, name the
  30-second window the daemon takes to pick the new build up, and give
  `tend daemon restart` for anyone who wants it now.

### Fixed

- **A daemon left running across an upgrade now says so, and can be fixed
  where you read about it.** `brew upgrade` (and `cargo install`) replace the
  binary on disk but never the process already running on it: launchd's
  `KeepAlive` restarts tendd when it *exits*, and nothing about a swapped
  Cellar symlink makes it exit. Measured on a live host: a daemon started six
  days before an upgrade kept serving from the old build, answering `protocol
  mismatch: server=4 client=6` to every CLI call, and the MCP server refused to
  connect at all.

  Three things closed the gap. `hello` now carries the daemon's crate version,
  so `tend doctor` and `tend watch` can report skew *before* it turns into a
  failed request — the window where both halves agree on the protocol and
  disagree on everything else was previously silent. `tend watch` promotes the
  skew to a bar naming both versions and a `:daemon restart` command that fixes
  it without leaving the TUI, instead of clipping a bare `protocol mismatch` at
  terminal width with no remedy attached. And the remedy itself is now
  `tend daemon restart` rather than `tend upgrade`, which was actively wrong on
  a Homebrew install: `tend upgrade` is `git pull` + `cargo install`, writing to
  `~/.cargo/bin`, which the Homebrew prefix shadows on `PATH` — it built a
  binary the user never executed and left the daemon exactly as stale.

  `hello` also steps down to the protocol a refusing daemon names, and `restart`
  and `stop` are sent unversioned. Without this the fix was unreachable from the
  problem: `tend daemon restart` opens with a `hello`, which the stale daemon
  refused, so the one command that resolved the skew could not be run against a
  daemon skewed far enough to need it.

- **Selecting two components that share a file no longer throws one of them
  away.** Each component planned its edit by reading the file from disk, which
  is right for the first one to touch a path and wrong for every one after it:
  `apply` writes each result in turn, so the second edit — computed from text
  that had never seen the first one's block — silently overwrote it. Nothing
  looked wrong, because every component's own plan was accurate: the dry-run
  reported `~ edit ~/.tmux.conf (tmux-popup) [+9 lines]`, the user confirmed
  it, and the block was not there afterwards. A stale `prefix + s` binding
  could survive any number of reinstalls that way, and `doctor` then blamed a
  stray `bind-key` that did not exist.

  `~/.tmux.conf` is the reported case (`tmux-popup` with `tmux-statusline`,
  which `--preset standard` selects together), and `config.toml` has the same
  shape: `ask`, `collaboration` and `dashboard` each own one table in it. Every
  planner now folds onto what the plan already holds for that path — which
  `plan_tmux_env` was alone in doing — and records that as its `before`, so the
  backup `apply` takes is the file as it stood a moment earlier rather than as
  it stood before the whole run.

## [0.8.39] - 2026-08-31

### Fixed

- **A reply must carry a body.** `create` refuses an empty request body;
  `reply` refused nothing, so an argument that did not survive its shell closed
  the request with an empty answer in it — and, the request now being terminal,
  the real answer could never be posted to that thread. The sender saw
  `completed` with an empty body, which reads as a reviewer who had nothing to
  say rather than as a delivery that went missing. A blank or whitespace-only
  reply is now `EmptyMessage`, leaving the request claimed and still
  answerable, and the stored body is trimmed the way a request body already
  was. This holds for every terminal status: a decline with no reason tells the
  sender as little as an empty completion does.

- **A release syncs the Homebrew tap again.** `tap-bump` listens for
  `release: published`, which worked while a human published each draft and
  stopped the moment the release workflow started publishing for itself:
  GitHub does not start workflows from events raised with the automatic
  `GITHUB_TOKEN`. v0.8.38 published cleanly and left the formula on v0.8.37,
  with nothing failing anywhere to say so — the worst shape a break can take.
  The release run now *calls* `tap-bump` as a reusable workflow once the
  publish job succeeds. The event trigger stays for releases published by
  hand, and the two cannot double up, since the automated publish raises no
  event to begin with.


## [0.8.38] - 2026-08-31

### Fixed

- **`--placement window` no longer collides with a window named after its own
  session.** Adding a window to an existing session failed with `create window
  failed: index 0 in use`, and removing every other window did not help. Tend
  resolved a pane/window/session target to the owning session's *name* and
  passed it to `tmux new-window -t`, which takes a **window** target: a string
  with no colon is looked up as a window in the caller's current session before
  it is tried as a session. Tend's own topology makes that collision the common
  case rather than a corner — one session per workspace, whose first window is
  usually named after it — so `-t junia` found the window `junia` at index 0 and
  refused to create anything there. The target is now the session *id* with a
  trailing colon (`$7:`), which cannot be read as a window name and leaves the
  index for tmux to choose.

  Reading the target had the same flaw with a quieter ending: asked plainly for
  `--target junia`, tmux answered with the id of whichever session owned a
  window named `junia` — the caller's — so the window was created there, in the
  wrong session, without an error. A name is now resolved as a session first
  (`junia:`) and falls back to the plain form, which is what a window-name
  target needs and the only form ids accept. A failing launch also names the
  resolved target,
  since the address tmux was given is not the one the caller typed. Covered by
  a regression test that drives the real binary against a private tmux server
  laid out that way, through all four addresses tend accepts — session id,
  session name, window id, pane id.


### Added

- **MCP agents can call an explicitly authorized agent on any Fleet host.**
  `tend_fleet_call_peer` sends a durable structured request to an explicit
  host and live pane; it never auto-selects or spawns remotely, defaults to
  review/read-only, and requires remote `mode = "control"`. Its bounded wait
  returns an exact `pane_key` for `tend_fleet_wait_reply`, which retrieves the
  reply by durable request id even after the target pane exits. A new
  `collaboration_get` relay capability rejects mixed-version nodes before the
  controller sends an unsupported frame.
- **Collaboration history now has stable causal and Work identity.** Requests
  carry canonical thread/parent, workspace/Work/Run, artifact, and link
  metadata. Managed pane metadata fills missing Work identity; CLI and MCP
  callers can provide or override it. Parent links are validated in-room and
  cannot cross participant pairs or conflict with the parent thread.
- **History can be filtered and paged without loading it all into the web
  dashboard.** The indexed query supports time, Work/workspace, thread/parent,
  kind, status, and exact room filters plus newest-first keyset cursors. `tend
  msg list` exposes compatible conjunctive filters with local `--offset` /
  `--limit`, preserving its legacy bare-array JSON and older-daemon behavior.
- **Collaboration is visual, in both terminal and browser.** Watch's collab
  screen toggles its table and chronological lifeline sequence with `v`,
  `:layout sequence`, `--collab-layout sequence`, or `[watch] collab_layout`.
  The web dashboard adds a cross-room participant graph, aggregated directional
  request/reply edges, room/edge sequence drill-down, filters, and load-more.

### Changed

- **Watch `M` follows hierarchy scope instead of collapsing parents to one
  pane.** A window shows its whole room and a session shows every room grouped
  by window. Aggregate views are read-only; pane history retains compose,
  claim, reply, and incoming/sent actions.
- **The durable mailbox is now indexed SQLite.** The historical
  `collaboration.json` path maps to `collaboration.sqlite3`; existing JSON is
  imported transactionally once and retained as a migration backup. Optional
  `retention_days` prunes only fully delivered terminal threads at daemon
  startup, never partial causal chains or live/unread state.

### Security

- **Dashboard collaboration details require strict token-auth mode.** In
  `public_read` and `none`, the API and graph retain topology/status metadata
  but redact request/reply bodies, provenance, paths, artifacts, links, and AIR
  references; supplying a PAT does not unredact a `public_read` server.
- SQLite, WAL, and shared-memory files are owner-only (`0600`). The retained
  legacy JSON remains a duplicate body copy outside retention; operators
  should archive or remove it under equivalent controls when rollback is no
  longer needed, and must not run an older daemon against it after migration.

## [0.8.37] - 2026-08-28

### Added

- **A spawned peer is addressable before its agent registers.**
  `tend_call_peer` with `spawn_if_missing` waited for the new pane to become a
  participant before sending, which codex can never satisfy: it fires
  `SessionStart` when its first prompt is submitted, not when its TUI boots —
  measured at no hook through 116s of idling, then one 0.4s after the first
  prompt, against claude's 0.62s from launch. So the sender waited for a
  registration that the request it was holding would have caused, the call
  failed with advice to check hooks and retry, and the retry it named
  (`target="pane:%N"`) hard-errored as well — leaving only the `tmux
  capture-pane` polling this model exists to avoid.

  A request may now carry a *pending pane* recipient: tendd queues it
  immediately, delivers it once the pane reads idle, and the first agent
  session to register on that pane adopts it, after which the request is
  session-pinned like any other. The relaxation is deliberately narrow — only
  an explicit pane selector resolves this way, only within the sender's room,
  only for a pane tend launched or discovery classified as an agent CLI, and
  only for providers that can report readiness at all, so a spawned `opencode`
  pane still fails fast rather than queueing work nothing would deliver. A
  pane's startup approval gate still blocks delivery, because the bundled
  screen manifests classify it as waiting rather than idle. `spawn_timeout_secs`
  becomes a grace period (default 10s) instead of a deadline.

- **The live tour's ending names the keys `tend init` binds.** It taught
  `tend watch` as something you type — true in the sandbox, where nothing is
  installed — and stopped there, so a learner who finished went on typing it
  instead of pressing `prefix + s`. The closing summary now lists `prefix + s`,
  `S`, `D`, `q` and `,` with what each opens, and a test holds that list
  against the bindings `tend init` actually writes: a hand-kept copy of
  somebody else's keys goes stale the first time they change one, and this one
  tells the learner what their own machine will do.

  It also points at oh-my-zsh's `tmux` plugin for `ta` / `ts` / `tl`, rather
  than writing them into anyone's shell rc. That plugin builds them as
  functions with session-name completion; a plain alias would not have it, and
  ours would shadow the better version depending on load order.

### Fixed

- **An alias reserved with `--alias` reached the daemon the launch was talking
  to.** `mark_agent` registered the name against `paths::default_socket()`
  regardless of `--socket`, `TEND_SOCKET`, or a socket set in config. Against
  any other daemon the name was taken in a room that knew nothing about the
  pane, while the room that owned it never heard — so its next minted handle
  could hand the same name to a second pane, and two panes answered to one
  alias. With no daemon on the default socket the reservation was skipped
  silently, which is the arbitration this call exists to perform.
  `StartRequest` carries the socket now, `Client::socket()` reports it, and
  `agent_start_carries_the_callers_socket` pins the wiring, and
  `scripts/alias-socket-check.py` — run by hand, not in CI — reserves `codex` in
  a sandbox and asserts the next pane mints `codex2`.

### Changed

- **The live sandbox is now the only `tend onboard` tour and the default.** The
  20-step Rust and POSIX-shell simulations, their mock renderers, the hidden
  `--emit step-table` parity contract, and the parity/split-arrow drivers are
  gone. `tend onboard --print` now follows the live tour's sixteen steps.
  `scripts/onboard.sh` remains a no-install entry point by downloading and
  verifying a temporary release binary, but no longer carries an offline
  fallback implementation.

- **`tend msg send`, `reply`, and `cancel` print a one-line receipt instead of
  the whole stored request.** They dumped every field of the record — each
  timestamp, each `null` — which buries the two facts the caller wants (it went
  through, and whether an answer is coming) under thirty lines of JSON. `--json`
  still prints the record.

- **`tend msg list` and `tend msg inbox` show the reply.** They printed the
  request and its status and stopped there, so the sender saw their own question
  marked `Completed` with the answer they came for nowhere on screen.

- **Caller provenance is printed only when it is worth knowing.** Every
  ordinary request is `matched`, and stamping `[via cli pane=%2 pid=3874566
  matched]` on each of them turned a mailbox into a debug log. A `mismatched`
  or `unverifiable` origin still says so.

### Added

- **`tend daemon start|stop|restart|status` owns the local daemon lifecycle.**
  The CLI resolves the selected socket from its normal flag, environment,
  config, and XDG precedence instead of making operators spell a uid-scoped
  `/tmp` path. Start is detached and idempotent, status requires a real IPC
  handshake, restart proves that the image generation advanced, and stop
  drains the daemon's durable writers through a new owner-socket IPC request.
  The shellrc autostart hook now calls `tend daemon start --quiet`, so a test or
  onboarding daemon on another socket can no longer fool `pgrep -x tendd` into
  suppressing the user's daemon.

- **`tend onboard --tour live` — the onboarding stops simulating tend and
  becomes it.** Sixteen steps in two acts, against a sandbox on its own tmux
  server: Act I is real `tmux new-session`, a real second window, a real detach
  proving the work kept running, and a real reattach; Act II adds two scripted
  agents to the learner's own window and walks them through real `tend watch`,
  `tend attend`, `tend msg send @claude` and `tend msg inbox` over a real
  mailbox. The states are produced by feeding `tendd` the same hook payloads
  the agent CLIs send, so nothing on screen is drawn.

  Narration goes through tmux's own status rows rather than a pane or a popup:
  a narration pane would be split and zoomed by the very exercises Act I
  teaches, and `display-popup` is modal and does not expand `#{}` formats.
  Because the narration never owns the keyboard, no step can wait on a
  keypress — each one polls real tmux and real tend state and advances when the
  learner has actually done the thing, which is why the tour is driven with
  real commands instead of a quiz. `scripts/live-tour-smoke.py` types those
  commands in CI and checks the tour keeps up.

  Each invocation now allocates its own private PID-scoped directory, daemon,
  and tmux socket. Concurrent tours cannot erase or reuse one another's state,
  and failed tmux, tend, or hook commands stop with their actual error instead
  of leaving the learner at a step that can never advance.

  The sandbox is torn down on every exit path, including `Ctrl-C`.

  No step is a dead end. The sandbox server starts with `-f /dev/null`, so a
  learner who rebound their prefix is not told to press `Ctrl-b` and left
  stranded; any step offers `F12` to move past it after 45 seconds, and
  `--no-quiz` offers that from the first step; and skipping performs whatever
  the learner would have done, so Act II still has a session to put its agents
  in. The first step prints its instruction rather than painting it, because
  nobody is attached to a status bar yet. `F2` switches the narration language
  mid-tour.

  The scripted agents look like agents. Each pane tails a transcript the tour
  appends to, so the session *grows* — a prompt, tool calls, and, when codex
  goes to `waiting`, the approval prompt that explains why. `tend watch`'s
  inspector and preview both render the selected pane's live screen, so a fleet
  parked on one static line makes those features look broken and makes the tour
  assert what it should be showing. Windows are named after the Work rather
  than after whatever is running in them, so the topology reads as
  `checkout · 3 agents` instead of `tend` and `bash`. None of it shells out to
  an agent CLI, and each transcript says so on its first line.

  Sixteen steps, not nine, and one action each. Compressing them put two
  instructions on a line — "see both: Ctrl-b s · then leave: Ctrl-b d" — which
  reads as one and leaves the learner unsure which half registered. `Ctrl-b s`,
  `tmux ls`, `Ctrl-b ;` and `tend msg list` are steps in their own right now;
  the learner's shell reports what it ran, so a step whose action is a command
  can be detected rather than bolted onto the end of another cue.

  The fleet stays on screen. The learner's pane was zoomed so `tend watch`
  could have the whole screen, which hid the two agents that had just arrived —
  the step confirmed an arrival the learner could not see, above an instruction
  to look at the whole Work, over a blank pane. `main-vertical` gives them at
  least 80 columns on the left and stacks claude and codex on the right, which
  is both what watch needs and what the next four steps are about.

  The sandbox stopped reading the caller's `~/.tmux.conf`. It never passed
  `-f`, so the sandbox server loaded it — bindings, options and, the one that
  actually bit, hooks. tend's own `tmux-auto-view`, on by default since
  v0.8.36, binds `client-attached` to hand an arriving client its own
  session-group view; inside the sandbox that fired the instant the learner
  ran `tmux attach`, moved them straight back out, and ended the tour at step
  six with `[detached (from session tend-onboarding)]`. `--tmux-config` still
  supplies one deliberately; the default is `/dev/null`, and
  `scripts/config-isolation-check.py` holds it there.

  `exit` is a way out, not a crash. Typing it in the learner's pane closes the
  pane, and with it the last window, the session and the sandbox server the
  tour polls several times a second — which surfaced tmux's own `no server
  running on …` at somebody who had just typed `exit`. The loop treats a
  vanished server the way it treats `Ctrl-b d`, and `scripts/exit-check.py`
  holds it there in CI.

  The ending prints before the teardown rather than after it. Stopping a
  daemon and waiting for it to actually exit takes a couple of seconds, and the
  learner spent them looking at a blank terminal before the part worth reading
  arrived. Everything that does not depend on the teardown goes out first; the
  one line that claims the sandbox is gone waits until it is.

  The block printed when nobody is attached stopped fighting the shell. It was
  written beside a prompt bash had already drawn, which doubled
  `tend-onboarding $` and ate characters out of the line under it. It clears
  the line first, carries a progress bar, and re-issues the prompt itself —
  and the prompt now shows a one-line reminder of the current step above it,
  through `PROMPT_COMMAND` rather than `PS1`, because `$(cat …)` strips the
  trailing newline and ran the reminder into the prompt.

  The tour ends by saying what to do next: the commands it taught, the parts it
  had no room for (`peek`, `stats`, `timeline`, `work up`, `doctor`), how to
  install tend for real, and links to the README and the install guide in the
  reader's language.

  The learner presses Enter rather than typing `claude`. `claude` is neither
  tmux nor tend — the two things the tour teaches — and the sandbox only
  pretends to have it, so asking for it taught a command that does not exist
  outside the tour. The step asks for Enter and says the tour is setting the
  practice agents up.

  `tend watch` gets two steps instead of half of one, because it is the way
  into everything else: one to open it, one that names `j`/`k`, `h`/`l`,
  `Enter` and `?` and asks them to look around before `q`. Watch owns the
  keyboard while it runs, so leaving it is the only transition the tour can
  see — and it is the one worth gating on.

  Every pane says who it is on its own border, and says what just happened to
  it. `pane-border-status` plus `select-pane -T`, so the label is drawn by tmux
  in the border it was already drawing. The mailbox steps had been asking the
  learner to believe a message left one box and arrived in another, across
  three boxes with nothing to tell them apart.

  The scripted beats are named constants held to their steps by a test.
  Inserting a step upstream had twice moved what a bare integer pointed at
  without failing anything: the send-on-skip fixup fired one step early, so
  `F12` reached claude's inbox before anything was in it and the tour exited on
  the error.

  The learner starts the agent themselves. Splitting a pane is one step and
  typing `claude` in it is the next, because a pane that turns into an agent on
  its own teaches that panes become agents by magic. `claude` resolves to a
  shim on the sandbox `PATH`, so what comes up is the tour's screen and the
  real CLI is never invoked — and the pane the learner ran it in is the pane
  the hook registers, which is what turns "a pane is an agent" from a sentence
  into something they did.

  The tour runs in a workspace of its own. It has its own `HOME` and a
  `checkout-service` tree — the files the scripted agents say they are reading,
  so `cat crates/checkout/src/auth.rs` answers — and every pane starts there,
  so `ls` shows the practice project and `tend watch` stops printing the
  learner's real path as an agent's cwd. This is a convincing workspace rather
  than a jail: `cd /` still works, because a real filesystem confinement needs
  bubblewrap or a mount namespace and neither is available unprivileged on
  every platform tend runs on.

  Codex's approval prompt answers. A prompt reading `[y] yes  [n] no` that
  swallows the keystroke invites the learner to do the one thing the tour has
  made impossible; pressing `y` now appends the tool output and fires the hook
  a resuming agent fires, so the row in watch goes back to `working`. claude
  answers the learner's question through the mailbox rather than only on its
  own screen, straight away — a reply they can find with `tend msg list` is
  what a durable mailbox is for.

  The steps say what their commands do: that `attend` goes to whichever agent
  has been blocked longest and lands you in its pane, and that `Ctrl-b ;`
  returns to the pane you were in before. The placeholder session is removed as
  soon as the learner has one of their own, so the `tmux ls` that step 3 asks
  for shows their session and not the tour's plumbing. And the step is part of
  the shell prompt while they are detached, instead of printed underneath a
  prompt bash had already drawn — which read as the shell having gone away.

  Every step opens by saying what the last action did — `✓ second window
  created, see both in the top row` — because a tour that only ever says what
  to do next leaves the learner typing commands and guessing whether any of
  them landed. tmux's own status row is left alone for the same reason: the
  narration had been painted over the window list, so pressing `Ctrl-b c`
  produced no visible result anywhere on screen.

- **`scripts/tend-sandbox.sh` — a throwaway tend that cannot reach the real
  one.** The isolation the demo recordings had grown privately is now a
  supported command: `up` / `daemon` / `env` / `status` / `down` over a private
  `TEND_SOCKET`, `TEND_CONFIG` and `XDG_DATA_HOME`, an isolated tmux server
  pinned through `TEND_TMUX_SOCKET`, and a `tmux` PATH shim so child processes
  land on that server too. `up` refuses to nest inside an existing tmux session
  unless told otherwise, checks that `tend` and `tendd` are the same build, and
  tears down anything a previous run left behind before building. `status`
  distinguishes healthy from partial and names every artifact it found; `down`
  reaps daemons the pidfile lost track of, waits for them to actually exit, then
  verifies and reports what survived. Every artifact lives below a mode-0700
  root carrying an ownership marker, so a same-named `/tmp` path is refused
  rather than deleted, and tmux uses an explicit socket path that stays stable
  across `TMUX_TMPDIR` changes. A pidfile is only trusted after its process is
  confirmed against this sandbox's exact config, while custom-named `tendd`
  binaries remain discoverable; starting the daemon again reuses the healthy
  process rather than creating a socket race.
  `scripts/sandbox-smoke.sh` holds it to that, asserting teardown is total from
  each state a crash can leave.
  `docs/demo-setup.sh` is the first consumer and now carries only the fixture.

### Changed

- **`scripts/onboard.sh` runs the real `tend onboard` without installing it.**
  It fetches the release archive for the host into a temporary directory,
  verifies its published SHA-256, runs the live tour, and deletes the archive.
  Unsupported platforms, missing tools, and network failures now produce a
  clear error instead of entering a separately maintained shell tour.

### Fixed

- **The demo fixture could not be rebuilt.** `docs/demo-setup.sh` wrote
  `[watch] view = 'work'`, a value that stopped existing when the watch view
  enum became `session` / `window` / `pane`, so `tendd` refused the config and
  every GIF regeneration failed at daemon start.
- **Pasting into an attached tend-owned PTY is safe and complete.** The attach
  relay now enables bracketed paste, forwards the restored framing to the child
  PTY so multiline input is not executed line by line, ignores leaked platform
  shortcut keys, and restores the parent terminal state on every exit path.
  Embedded bracket markers are removed before forwarding so clipboard control
  bytes cannot close the paste early and execute the remainder as keystrokes.

## [0.8.36] - 2026-08-27

### Added

- **Every terminal on a workspace gets its own current window.** New
  `tmux-auto-view` init component, on by default: two tmux hooks hand an
  arriving client its own session-group view, so two terminals on one workspace
  stop following each other's window switches. Both hooks matter —
  `client-attached` covers `tmux attach`, and `client-session-changed` covers
  `switch-client`, which is what `tend watch`'s Enter does and what a terminal
  that was already open goes through. `tend workspace view` does the work and
  can be run by hand; it is a no-op for a session's sole client and reuses one
  view per terminal, so nothing accumulates. Views are named
  `<session>~view~<pid>` and vanish on detach. Opt one session out with
  `tmux set-option -t <session> @no_auto_view 1`.
- **`R` renames the session, window, or pane under the cursor in `tend
  watch`.** The form opens prefilled with the current name and cursor at the
  end, since renaming is usually an edit; Enter on an untouched prefill is a
  cancel rather than a write. Window renames go through tend's naming policy —
  whitespace normalized to `-`, and a name already used in that session refused,
  because tmux matches `session:window` targets by prefix. A pane has no name in
  tmux, so that level sets the pane title, which is the string watch displays.
- **New `tmux-window-names` init component**, on by default: turns off tmux's
  `automatic-rename` and binds `prefix + ,` to `tend window rename`. A window
  is a Work Run under tend's model, so naming it after whatever process is
  running in it overwrites the Work with `node` or `claude` the moment an agent
  starts.
- **Minimum supported Rust is now 1.89.** Nothing in the tree requires it
  today; the floor moves so future work can reach for stabilized std APIs
  without the design bending around an old one. Raised while the project is
  young enough for the cost to be small.
- **The daemon arbitrates a room's handle namespace.** A room-local handle
  had three writers — the `@tend_agent_alias` pane option, a launcher's
  explicit alias, and a registered identity — each enforcing its own rule
  against its own view, so every ordering between them produced a different
  way for one room to answer to `@claude` twice. The daemon is the only
  place that sees all three, so allocation now goes through it via
  `collaboration_issue_handle` (local IPC protocol 6, capability
  `handle_namespace_v1`), which also tracks handles promised to callers that
  have not written them yet. Lifetimes are unchanged: a handle still lives
  on the pane option and outlives the agent restarting in place, while a
  registered identity still belongs to one agent session. Without a daemon
  to referee, a pane stays unnamed rather than being named from a partial
  view.
- **Every agent pane gets a handle, so peers are addressable by name rather
  than by `%1242`.** The first agent of a runtime in a room becomes
  `@claude` / `@codex` / `@gemini` / `@agy` / `@opencode`, a second of the
  same kind becomes `@claude2`, and so on. tend mints it on the session's
  first hook event — the one installed by `tend init` — and immediately for
  a pane `tend agent start` opened, which also reports it in `--json`. The
  name is stored on the pane as `@tend_agent_alias` so the slot keeps it
  across tendd, CLI, and agent restarts, and a pane that already carries a
  pipeline or hand-set alias is never renamed. `resolve_target` has always
  understood `@alias`; what was missing was anything that minted one.
  Allocation runs under a per-room file lock, because the claim is a
  read-modify-write over a shared namespace and tmux user options have no
  compare-and-set — re-checking after the write cannot close that, since the
  pane writing second can finish its check before the first write lands. The
  claim itself goes through `set-option -o`, so a pipeline's explicit alias
  wins whichever side of it the minting lands on.

### Changed

- **Operator messages now carry their body directly by default, without making
  agent delegation equally permissive.** The new default `wake_payload =
  "operator_full"` claims and injects requests sent by the resolved operator
  console (watch/dashboard), while agent-originated MCP and CLI requests remain
  body-free mailbox notices. Explicit `notice` and `full` retain their strict
  all-notice and all-direct behavior. This is a delivery policy, not an
  authorization signal: `work_mode = "execute"` cannot promote an agent request.
- **Work pipelines now have daemon-owned, generation-aware Run state.** The
  selected pipeline, rendered desired aliases, dependency graph, Run
  generation, and each alias's `pending`/`running`/`blocked`/`done`/`failed`
  state persist in an owner-only store. `work done` is an atomic
  alias-generation event, automatically reconciles newly-ready downstream
  aliases, and rejects stale completions; restart/re-prompt invalidates the
  affected downstream closure. `work list` and `watch` render this durable
  state, including aliases that do not have panes yet. Local IPC protocol 5
  advertises this contract as `pipeline_runs_v1`.
- **Peer reply waits and idle wake delivery are event-driven.** Durable
  collaboration mutations now advance a retained mailbox revision that wakes
  every interested waiter. `tend_wait_reply`, `tend_call_peer(wait=true)`, and
  `tend msg wait` use one bounded `collaboration_wait` IPC request instead of
  500 ms mailbox polling, while the daemon waker reacts to mailbox revisions
  and agent Idle transitions instead of a two-second scan. A slow 30-second
  reconcile remains only as a recovery backstop. MCP instructions explicitly
  steer agents away from `sleep`/raw `tmux capture-pane` monitoring loops.
  New clients fall back inside the same tool call when an older daemon rejects
  `collaboration_wait`, and confirmed peer spawning now arms the transition
  stream before pane creation instead of polling registration every 500 ms.
- **Route-owned environment preparation is accepted by every binary.** A
  `[[route]].prepare` command can provision the rendered `cwd` once before a
  new Work window is created, remains inert during `--dry-run`, refuses
  unresolved placeholders, and cannot be combined with `[route.worktree]`.
- **Multi-node Fleet watch now follows native watch interaction semantics.**
  `j`/`k` and arrows navigate siblings with singleton-parent fallback, while
  `J`/`K` keep the fast global agent-pane jump. The renderer now uses the same
  configured watch theme without Fleet-only hard-coded colors, and `tend init`
  adds `prefix+S` for Fleet while retaining `prefix+s` for local watch.
- **Ask, durable messages, and mailboxes remain available when a remote host
  makes the Fleet hierarchy visible.** `a`/`A`, `m`, and `M` retain their
  native roles, including Ask agent switching, message kind/mode persistence,
  shared `/` skills with in-watch add/remove, and mailbox claim/reply. Remote
  collaboration stays owned by the selected node and travels over the existing
  exact-pane SSH relay behind an explicit capability gate.
- **`tend peek` names each pane by its handle and its tmux id.** The
  `prefix + q` overlay now prints `@claude %1242` in every pane's header,
  next to the jump digit — the digit addresses the pane inside peek, but
  peer calls, `tend send`, and raw tmux are addressed by the other two, and
  peek is where you are already looking to work out which pane is which. A
  narrow box gives up the pane id before the handle and the runtime name
  before either, dropping each rather than clipping it: a truncated
  `%1242` or `@claude2` is still a well-formed address for a different
  pane.

### Changed

- **`scripts/onboard.sh` now runs the real `tend onboard`.** It fetches the
  release binary for the host into a temporary directory, verifies its
  published SHA-256, runs the onboarding, and deletes it — a download, not an
  install: no daemon, no config, no PATH entry. The embedded shell simulation
  remains the fallback for `--no-download`, an unsupported platform, a missing
  checksum tool, or no network, so the pipe-to-`sh` entry point keeps working
  offline. The fallback was realigned to the real tour's step decomposition and
  keys — the splits are one step, detach and reattach are two, pane movement
  takes `→`, and the attention sort takes `Alt-T` (the macOS compose glyphs
  `†`/`ˇ` included) rather than a stand-in `t`. `tend onboard --emit
  step-table` publishes the key each step waits for, derived by walking the
  real gates, and `scripts/onboarding-parity.py` presses exactly those keys at
  the fallback in CI so the two cannot drift apart again.

### Fixed

- **Onboarding no longer dead-ends on `Alt-T`, and arrow keys no longer quit
  it.** The `Alt-T` gate was the tour's only step without an `Alt`-free path,
  so a terminal that composes Option instead of sending Meta — the macOS
  default — could never satisfy it. The gate now also accepts the compose
  glyph (`†`, `ˇ`), and two missed attempts surface the terminal
  setting from `docs/WATCH.md` plus `→` to move on. Separately, a lone
  `ESC` byte that arrives in its own read is reported as `Esc`, so an arrow key
  relayed through tmux or a slow pty could tear the tour down mid-step; both
  the tour and the tmux track now confirm an `Esc` before quitting and
  reassemble the split sequence. `scripts/onboard.sh` read one byte per key
  and so quit on *every* arrow key; it now classifies the escape tail the same
  way and accepts the real `Alt-T`.

## [0.8.35] - 2026-08-22

### Added
- **Google Antigravity CLI (`agy`) is a first-class agent.** agy replaced the
  Gemini CLI upstream but shares none of its hook contract, so tend's existing
  Gemini support was silently inert against it: agy reads
  `~/.gemini/config/hooks.json` (or `<workspace>/.agents/hooks.json`), not the
  `hooks` key of `~/.gemini/settings.json`; its lifecycle is
  `SessionStart`/`PreInvocation`/`PostInvocation`/`PreToolUse`/`PostToolUse`/`Stop`;
  and its payloads are camelCase protojson keyed on `conversationId`. A new
  `AgentKind::Antigravity`, adapter, and `tend hook agy` handler cover all six
  events. Neither prompts nor responses appear in any agy payload, so
  `PreInvocation` and `Stop` read them out of the transcript agy points at —
  `PreInvocation` only on `invocationNum == 0`, the turn boundary, so a
  multi-invocation turn doesn't restate its prompt. `tend init` gains an
  `agy-hooks` component that owns one named key in agy's `hooks.json` (leaving
  plugin and `/hooks`-authored entries alone), `tend doctor` grew a matching
  check, and `agy` panes are discovered, launchable (`tend agent start --agent
  agy`), filterable in `tend timeline`, and reported to the omp sink under their
  own `antigravity` slug rather than as `gemini`.

  `tend hook agy` is deliberately fail-open and byte-silent on stdout: agy reads
  a hook's stdout as a verdict and treats a non-zero exit or a `decision`-less
  reply as `tool call denied by pre-tool hook`, so a tend parse error or a down
  daemon must never be able to block the user's tool call.

  A bundled `agy` screen manifest supplies the one state agy's hooks cannot:
  `WaitingInput`. agy fires no hook when it raises an approval prompt, so
  hook-authoritative precedence gains its first carve-out — a row whose kind
  reports `hooks_report_attention() == false` stays screen-inferred, and the
  detector applies the attention signal (and only that) to the **real** row
  rather than minting a synthetic one. Claude Code, Codex, the Gemini CLI and
  opencode are unaffected. Unlike the other bundled manifests, agy's patterns
  were derived from a real agy 1.1.17 session rather than written blind.
  See [docs/ANTIGRAVITY.md](docs/ANTIGRAVITY.md) and
  [docs/SCREEN_DETECTION.md](docs/SCREEN_DETECTION.md).

- **Central SSH fleet management adds a physical host → session → window →
  pane(agent) control plane.** `tendd` now maintains one isolated persistent
  OpenSSH stdio relay and last-known cache per configured node, with stable
  UUID identity, duplicate-node protection, bounded reconnect/concurrency,
  keepalive health, revision-gap reconciliation, and explicit
  observe/control authorization. `tend host` manages inventory plus
  Kubernetes-style labels/annotations and selectors; `tend fleet` and
  `tend watch --fleet` provide status, focused hierarchy navigation, high
  density inspectors, lazy pane/window capture with real tmux geometry,
  exact prompt delivery, and separate-TTY remote attach. The same cache is
  exposed through authenticated dashboard APIs and three explicit MCP tools.
  The relay opens no TCP listener, forces SSH forwarding off, keeps prompt
  bodies out of audit logs, bounds/sanitizes terminal data, and never retries
  mutations. See [docs/FLEET.md](docs/FLEET.md).

  The controller is itself an always-present first-class `local` node, even
  when remote Fleet connections are disabled. It exposes the same topology,
  selectors, capture/send/attach, dashboard, and MCP surfaces through an
  in-process adapter. Kubernetes-style system labels identify the local
  hostname/OS/architecture, while user labels and annotations remain editable
  through `tend host label local` and `tend host annotate local`.

  Human host tables are terminal-width aware and concise by default; labels
  move behind `--show-labels` or explicit `-L` columns, while `-o wide/json`
  preserve richer output. A Fleet selection containing only `local` now opens
  the full native `tend watch` experience without a redundant host row. The
  multi-node view shares watch themes, view/expansion/sort choices, swarm mode,
  dense inspectors, `/` message skills, exact capture/send/attach, and uses a
  Fleet invalidation stream with a slow reconciliation poll instead of fixed
  high-frequency full redraws.

- **Agents can call a colleague naturally through Tend MCP.** Connected Claude
  and Codex conversations now map `@peer`, provider/alias/role targets, and
  registered `/skills` to `tend_call_peer`. The high-level tool expands the
  template, selects a healthy peer deterministically, sends a durable request,
  and can wait for its structured reply. Calls default to `REVIEW · READ-ONLY`;
  execution requires an explicit task authorization, and creating a new pane
  requires separate user confirmation. `tend_peer_report` retrieves prior
  structured replies for phrases such as “`@peer`'s report”; reserved routing
  refuses to substitute GitHub or invent a PR when no explicit PR number or
  GitHub PR URL grounds that workflow. Repository/cwd context alone is not
  sufficient.

## [0.8.34] - 2026-08-14

### Changed

- **A hook subcommand no longer aborts on an unreadable `config.toml`.**
  `tend hook …` now falls back to compiled defaults and puts the parse error
  on stderr instead of exiting non-zero. Every other subcommand still fails
  loudly. This matters because agy reads a non-zero hook exit as its verdict
  (`tool call denied by pre-tool hook`), so one TOML typo would otherwise have
  blocked every tool call in every agy session with nothing naming the cause.

- **Session and window rows can send contracted messages without hierarchy
  descent.** Pressing `m` on a parent deterministically targets the first live
  tracked agent in numeric window/pane order, with the exact resolved pane
  shown in the composer title. Exact pane selections remain unchanged.

- **Message composers now have reusable `/` skills.** Register templates with
  `tend skill add` or `[message.skills]`, then press `/` in an `m` composer in
  watch/dashboard or a watch `a` composer to filter and insert one at the
  current cursor. Existing draft text is preserved, so skills can be added
  while composing a longer message or combined repeatedly. Watch palettes also
  add/update with `F2` and confirm removal with `Delete` (`Ctrl-A`/`Ctrl-D`
  remain aliases). Skills remain text-only: selection never auto-sends or
  changes request kind, send mode, ask agent, or ask permissions.

## [0.8.33] - 2026-08-13

### Changed

- **Session and window inspectors are now operational rollups.** A selected
  session shows scope, presence, the highest-priority attention item, latest
  activity, and a compact window roster with its pane children. A selected
  window adds aggregate process/shell/subagent load, peak context, total cost,
  collaboration mailbox state, and a live one-second snapshot that preserves
  the window's real pane split geometry. Active and attention panes are
  highlighted; zoomed windows fill the canvas with the active pane. Small
  inspectors and backends without geometry retain the responsive pane roster,
  while an explicitly selected pane still provides the full single-pane view.
- **Watch Inspector work is bounded and stays off the input path.** Each frame
  now builds and sorts the topology once, session rosters stop at the visible
  height, and a ready window mosaic skips its duplicate text roster. Window
  captures run asynchronously with bounded pane parallelism and cache parsed
  ANSI until the next one-second snapshot. Tree spinners redraw at 4 fps and
  only while an active state is actually visible.
- **Focused watch trees navigate by hierarchy level.** In the default
  `tree_expansion = "focus"` mode, `j`/`k` now move between sibling sessions,
  windows, or panes instead of stopping on every visible descendant. A
  one-node sibling group automatically falls back to its parent's siblings, so
  a lone window or pane never traps navigation. Use `l`/Right to descend and
  `h`/Left to return to the parent. Each explicit descent selects the first
  child immediately and keeps that path visible even below the configured
  automatic `view` depth, so panes remain directly selectable. The `always`
  and `manual` policies retain visible-row traversal.
- **`tend watch` now messages as the operator console, not as the pane it was
  opened from.** Previously the launch pane's agent was the represented sender,
  so `m` silently refused on exactly one row — the row you were sitting on when
  you pressed `prefix+s` — and messaging was unavailable altogether when watch
  was opened from a shell pane. The human at the keyboard is the sender now, so
  every row is addressable from anywhere and no agent has to occupy the launch
  pane. `--caller-pane` still lands the cursor on your current pane and still
  travels with the request as audit provenance; it just no longer supplies the
  sender's identity. MCP and `tend msg` are unchanged: an agent calling them
  still speaks for its own pane, and its replies still route back and wake it.
- **Watch's `M` mailbox follows the cursor.** A console has no pane for a reply
  to be delivered to, so replies live on the request in the recipient's
  mailbox. `incoming` is now the selected agent's mailbox and `sent` is the
  console's dispatch log across every target; `i` and `e` act as the selected
  agent, since claiming and replying are the recipient's moves.
- **Under host scope, `m` on a row with no agent no longer guesses.** The
  lone-peer shortcut is a room convenience; with the cursor as the selector and
  the table spanning the host, it degrades to keystrokes and says which row is
  the problem instead of quietly addressing the launch window's agent.
- **`tend dashboard` sends as the operator console too.** Same reasoning and
  same consequences as watch: the launch pane's agent is an ordinary recipient,
  a dashboard opened from a shell can message, and `b` shows the mailbox of the
  card under the cursor while `i`/`e` act as that agent. Its reach is still the
  room — the dashboard does not follow `[collaboration].scope = "host"`.

### Fixed

- **A workspace open in two terminals is one tree again.** A tmux session group
  shares one window list across several sessions — the supported way to put two
  terminals on two Work windows of one workspace — and `list-panes -a` walks
  sessions, so it reports every pane once per member. Topology showed the same
  workspace two or three times over, with the agent attached to whichever copy
  was scanned first and the rest rendered as bare panes. Grouped sessions now
  fold onto the member the group is named after, deduplicated by pane; if that
  session is gone the choice falls back to the lexically first id so it stays
  put across ticks. `watch` sums `attached_clients` across the group, since the
  members it no longer shows are still terminals on that workspace. `PaneInfo`
  and `SessionInfo` carry `#{session_group}`, both `serde(default)` for peers
  built before the field.

- **A refused IPC request no longer reports "no active agents".** `snapshot`,
  `by_pane`, and their timeout variants handed the response straight to a
  lenient decoder that read the absent `agents` array as an empty registry, so
  every daemon refusal became a confident, wrong, and perfectly stable answer
  — and exited 0. The failure this hides in practice is a mixed install: a
  `tendd` predating the protocol 5 bump answers `protocol mismatch: server=4
  client=5` to every call, and `tend status` reported no agents for a full day
  on a host with 58 registered. Refusals now surface as `RuntimeError::Daemon`
  carrying the daemon's own message, a protocol mismatch adds the restart it
  needs, and a genuinely empty registry still reads as empty.

- **Jumping from watch no longer drags a second terminal off its window.** The
  jump addressed the target as a bare pane id, which names a pane but not a
  session; tmux filled the gap from recent client activity. Under a session
  group — `tmux new-session -t <session>`, the supported way to keep two
  terminals on two Work windows of one workspace — the same window is linked
  into several sessions, and the guess was routinely wrong: measured on tmux
  3.4, jumping one client pulled it into the grouped sibling and dragged the
  other terminal's view along, re-coupling the terminals the group exists to
  separate. Jumps now address the window as `<session_id>:<window_id>`,
  preferring the asking client's own session when the window is linked there
  and otherwise the pane's recorded session, so a cross-session jump is
  deterministic instead of activity-dependent. The bare-shell path carried the
  same defect more visibly — its pre-attach `select-window` moved a grouped
  bystander session and left the session it then attached to on the wrong
  window — and it now targets the session it is about to attach. That attach
  also addresses the session by id rather than by name, which matched by
  prefix (`callabo` against `callabo-set`).

- **`tend upgrade` no longer strands an old daemon when no service manager is
  usable.** A capable tendd now drains and re-execs itself on the exact socket
  being upgraded, preserving its pid and launch context. The CLI confirms the
  replacement by an IPC generation advance instead of a connect-only timing
  guess, and source, Homebrew, and release-binary upgrades share the same
  restart path. Native service managers remain the compatibility fallback for
  older or stopped daemons. SIGTERM/SIGINT wins atomically over any in-flight
  restart request, so an explicit stop cannot be accidentally re-armed.
- **A stale or non-participant row no longer disables watch's messaging.**
  `tend register` task rows and just-stopped agents look like agents in the
  topology but are not collaboration participants; pointing at one now costs
  that row its mailbox instead of dropping the room and downgrading `m` to
  keystrokes for the rest of the session.
- **Console replies no longer accumulate forever.** With no pane to wake, a
  console-sent reply used to stay in tendd's pending set and be re-scanned every
  two seconds, and to count toward an unread badge nothing could clear.
- **Watch's inspector no longer prints a permanent `0 unread`.** Nothing is ever
  addressed to a console, so the sender-side unread count is dropped there
  rather than rendered as a zero that reads as "no mail anywhere".

## [0.8.32] - 2026-08-12

### Changed

- **Watch sessions now reveal windows on focus instead of all at once.** The
  default `tree_expansion = "focus"` behaves like an accordion: focusing a
  session opens its windows and folds the previous session; pane view likewise
  opens the focused window's panes. Set it to `"always"` for the original fully
  expanded depth or `"manual"` for navigation-key-only disclosure.
- **Watch no longer repeats one status down a single-child hierarchy.** An
  expanded session with one window, or window with one pane, leaves its state
  cell empty and lets the child carry the same information. Collapsed parents
  and real branch points keep their aggregate state, while all hierarchy rows
  remain independently selectable for attach, spawn, inspect, and close.
- **Peek identifies the most recently prompted pane even when ages tie.**
  Relative labels intentionally collapse exact timestamps into buckets such as
  `1h ago`, which made several panes look equally recent. `prefix + q` now
  marks the pane with the exact newest prompt timestamp as `last · 1h`;
  exact ties are all marked instead of being ordered arbitrarily.
- **The curl onboarding preview no longer downloads Tend.**
  `scripts/onboard.sh` is now the entire 20-step fullscreen shell tour. ANSI
  rendering preserves the virtual shell, tmux status line, window/pane layout,
  and Tend watch interactions without fetching an archive, creating temporary
  files, or checking the host architecture. The installed `tend onboard`
  command remains the native Ratatui version of the same hands-on tour. After
  a completed shell tour exits the alternate screen, it now prints concise
  Homebrew, direct-download, and install-guide next steps.

## [0.8.31] - 2026-08-11

### Added

- **The onboarding tour can run before Tend is installed.** The new
  `scripts/onboard.sh` curl entrypoint selects the latest pre-built CLI for
  x86_64/arm64 Linux or macOS, verifies its published SHA-256 checksum, runs
  `tend onboard` from a temporary directory, and removes it on exit. It does
  not install binaries, edit config, start the daemon, or require a live tmux
  session.

### Changed

- **The README recordings show what tend actually does now.** The old GIF
  predated a month of work: it was rendered before the demo fixture was
  last enlarged, so it showed three sessions in a small popup with a
  footer of keys that no longer exist, and nothing of the inspector,
  mailbox, ask, split cycling, or the swarm view. There are now two —
  `docs/demo.gif` for triage (sixteen sessions, `|`, the swarm, `tend
  attend`) and `docs/demo-collab.gif` for collaboration (`b`, `m`,
  `a`/`A`) — because one recording covering both ran 45 seconds.

  The fixture behind them was rebuilt to match: ~18 agents across every
  state tend renders including rate-limited and error, several sessions
  carrying two agents, live Task subagents, a seeded mailbox sent through
  the real `tend msg` path, and stubbed agent CLIs so the ask feature
  answers instantly, for free, and identically on every render. Every
  pane is painted with a frame matching the prompt it was seeded with, so
  the inspector and preview show an agent rather than an empty box.
  `docs/demo-teardown.sh` is new, `docs/demo-seed.sh` is gone, and
  `docs/demo-README.md` documents the parts that are load-bearing rather
  than the story arc from four releases ago.

## [0.8.30] - 2026-08-07

### Fixed

- **Detail panes keep the author's line breaks.** The wrapper collapsed
  every newline into a space, so a bulleted answer, a quoted block or a
  multi-paragraph reply all arrived as one grey wall — in the ask panel,
  the collaboration mailbox, and anywhere else the shared wrapper renders
  a body. Line breaks are content: they survive now, runs of blank lines
  collapse to one so shape does not cost the whole pane, and continuation
  rows align under the `body:` / `ask:` gutter. Wrapping is measured in
  display cells, so wide glyphs stop one short of the border instead of
  spilling past it.

### Added

- **`Tab` picks the agent in the ask composer, and filters the history in
  the panel.** Two different jobs: choosing who to ask belongs next to the
  question, where the composer title names the target before Enter commits
  to it; the panel is for reading, so its `Tab` cycles all → claude →
  codex without silently repointing the next question. Each agent keeps
  its own conversation — a claude session id means nothing to codex, so
  switching has to switch threads rather than corrupt one — and switching
  back resumes where that agent left off. `n` resets only the current
  thread.
- **`tend init --component ask` turns it on, and the wizard offers it.**
  Same grant shape as collaboration: enabling ask lets tendd spawn an
  agent CLI that bills your account, so it is asked for where the user is
  already deciding what tend may touch rather than compiled in. Ships in
  the `standard` preset and pre-checked in the picker — leaving it dark is
  what makes `a` answer "ask is disabled" with nothing pointing at the
  fix. A configured `agent` is preserved: choosing codex was deliberate,
  and re-running init must not quietly repoint your questions.
- **`a` asks the configured agent a headless question; `A` browses the
  answers.** Spinning up a whole session to ask one thing was the only
  option, and it is a heavy one. `a` sends the question to tendd, which
  runs the agent in print mode and captures the answer; `A` opens a
  mailbox-shaped history (`j`/`k` to select, `|` to grow the detail pane,
  `n` for a fresh conversation) that survives restarts in
  `$XDG_DATA_HOME/tend/ask.json`.

  Print mode rather than a parked interactive session, because a TUI gives
  no machine-readable "the answer ends here" — reading a reply back would
  mean scraping a moving target. It is not the slower choice either: both
  CLIs resume a conversation by id, so every question after the first
  reuses the cached context the first one paid for, which is exactly what
  a parked session was meant to buy. The thread continues until `n`.

  tendd owns execution so an answer survives the watch popup closing, and
  a `running` entry left by a daemon that died is re-labelled failed at
  load rather than hanging forever. Configure under `[ask]`; off by
  default, since enabling it lets the daemon spawn a CLI that bills the
  user's account.

## [0.8.29] - 2026-08-06

### Added

- **The spawn form takes a session name.** Empty derives one from the
  directory, shown as an `(auto: …)` placeholder instead of guessed behind
  the user's back; a typed name is sanitized the same way (`.`/`:` → `-`)
  and still deduplicated against live sessions.
- **`Ctrl-V` pastes in every input surface.** Terminals that deliver it as
  a plain keypress got nothing before; the composer, spawn form, and
  command palette now read the system clipboard through the same backend
  cascade the copy path uses (tmux buffer, pbpaste, wl-paste, xclip, xsel).

### Fixed

- **Pasting into the spawn form filtered the table instead.** The
  bracketed-paste handler covered the composer and the palette but not the
  spawn form, so a paste while `n` was open fell through to the search
  fallback and the table started filtering underneath the form.
- **Long spawn prompts wrap downward instead of clipping at the border.**
  The form grows a row at a time (capped at half the body), width-aware so
  wide glyphs never overflow; dir and name keep a single scrolling line.

## [0.8.28] - 2026-08-06

### Added

- **`tend upgrade` works without a source clone.** Most users have no
  checkout, and "clone the repo first" is a dead end from a release binary.
  The command now resolves its own install channel: inside a source tree it
  keeps the git-pull + cargo-install flow; a Homebrew-managed binary (Cellar
  in the canonical path) delegates to `brew upgrade tend`; anything else
  self-updates from the GitHub release for this platform — download the
  target archive and its `.sha256` sidecar, verify, swap `tend`/`tendd` in
  place atomically with the previous binaries parked as `.bak`, restart the
  daemon, verify the socket. Asset naming and archive layout were measured
  against the real v0.8.27 release, which is how the sidecar's
  `tend-<tag>-<triple>.sha256` name (no `.tar.gz`) and the nested
  `tend-<tag>-<triple>/` directory were caught before shipping.

## [0.8.27] - 2026-08-06

### Added

- **`n` spawns a new agent session from inside watch.** The console could
  observe, attach, message and collaborate — but starting work still meant
  leaving it to hand-build a session. `n` opens a three-field form (working
  directory, agent, first prompt); Enter creates a detached tmux session
  named after the directory (deduplicated, never reusing an existing one)
  and launches the agent with the prompt already on its command line, so it
  boots working instead of waiting for someone to type. Launch flags mirror
  callabo-resolve's, permission bypass included: a fire-and-forget session
  parked on its first permission prompt never runs the command it was
  created for. tend's hooks pick the new session up within seconds and it
  appears as a row like any other.
- **The `|` split is saved.** Cycling list/inspector writes
  `watch.inspector_split` to config.toml the same way runtime sort changes
  are saved, so the divider a user put in place survives the popup closing.
- **Narrow tables fold SUMMARY instead of truncating names.** At the 30/70
  split every column got squeezed and the session *names* were the casualty
  — four-character scraps identifying nothing, next to a summary column
  that was itself unreadable at that width. Below 60 table columns SUMMARY
  folds away and the name column grows into the slack, capped at 30 so it
  does not trade an unreadable summary for a field of trailing blanks. DUR
  and ACT survive at any width: six columns each, and part of the row
  identity.
- **Mailbox request bodies wrap.** The detail pane rendered the body as one
  truncated line under a hard seven-row cap, so expanding it just added
  blank rows under an ellipsis. Body and reply now share the pane's actual
  height, fold-style.
- **Session view drops the STATE column: DUR + ACT tell the timing story.**
  The SESSION cell's leftmost cluster already shows every state as
  icon-with-count, so a 12-column STATE said the same thing twice while
  SUMMARY starved. (The old default-swap matched `state` but the shipped
  default is `state_age` — the swap never fired, which is how both columns
  ended up on screen.) Configured column lists are untouched.
- **`|` in the mailbox cycles the selected-request detail: compact → half →
  expanded.** Long request bodies are the point of opening the mailbox;
  six fixed rows made anything substantial unreadable.
- **`|` cycles the watch list/inspector split: 50/50 → 70/30 → 30/70.** The
  split was hard-coded at roughly half-and-half; reading a long prompt in the
  inspector or scanning a wide table both wanted the other bias. Presets over
  free resize: two keystrokes reach any of them, and a resize mode would cost
  a modal state for a knob with three useful values. Also in the palette as
  `:split`. Session-local — a glance preference, not configuration.
- **`[collaboration] scope = "host"` lets `m` send a request to the row under
  the cursor, any window.** The default keeps the same-window rule — putting
  agents in one window is the consent that lets them talk — but a watch user
  driving a whole host reads the cursor as the recipient, and being told to
  attach to each session first makes the console pointless. Under host scope
  an explicit `pane:%N` target may address any tracked agent; the origin (and
  the reply's destination — this watch's `b` mailbox) remains the launch
  agent, so sender identity is never forged. `peer`, `@alias` and `role:`
  stay window-scoped: a pane id is unique on the host, an alias is only
  unique within one room, and host-wide alias matching would invite
  misdelivery.

### Fixed

- **Attach landed in the right session but the wrong window.**
  `switch-client -t <pane>` resolves only the session; the client arrives on
  whatever window that session had current. The pane's window has to be
  selected *after* the switch — after, so the shared current-window mutation
  is confined to the session being entered instead of rearranging a bystander
  the way the old pre-switch `select-window` did.
- **`m` no longer refuses to type when collaboration is unavailable.** No
  room, no peer, collaboration disabled, or a row outside this window — the
  composer still opens, in a keystrokes-only form against the selected pane,
  with the reason the contract modes are missing shown as a hint. `Tab` and
  `Ctrl-E` explain instead of cycling: what this form cannot do is dress
  keystrokes up as a request.
- **The caller flags never arrived: `display-popup` does not expand formats.**
  The previous fix passed `#{client_name}`/`#{pane_id}` in the popup command,
  but tmux hands that string through verbatim (measured on 3.4) — so tend
  received the literal text, aimed `switch-client -c` at a client named
  `#{client_name}`, and every Enter became a silent no-op: nothing moved at
  all. The managed binding now goes through `run-shell`, which does expand at
  the keypress, and the popup itself is pinned with `display-popup -c` so it
  opens on the pressing client too. Watch additionally drops caller values
  that still contain `#{` — a stale binding degrades to the old guess instead
  of a dead Enter. End-to-end verified: the argv reaching the popup command is
  the real `/dev/pts/N` and `%N`.
- **The client that pressed the key is now named by the key binding itself.**
  Even with `switch-client -c`, the pin was filled in by asking tmux for "the
  current client" — an activity-based guess a popup cannot make reliably, so
  with two terminals attached the *other* one could still be moved. Measured
  live: a popup opened from `/dev/pts/67` answered `/dev/pts/87`. The managed
  `prefix+s` binding now expands `#{client_name}` and `#{pane_id}` at the
  keypress — the one moment that identity is unambiguous — and passes them to
  `tend watch --caller-client/--caller-pane`, which pins every later focus
  move and seeds the collaboration room and opening cursor. Re-run
  `tend init --component tmux-popup` and source `~/.tmux.conf` to pick the
  binding up; without the flags watch falls back to the previous behaviour.
- **Enter in `tend watch` moved a terminal the user was not looking at.** The
  jump pre-positioned with `select-window -t "<session>:<index>"` *before*
  switching anyone, and a session's current window is shared state — so any
  other terminal already attached to that session jumped on the spot, to a
  window nobody asked it to show. The name-based target was a second hazard:
  tmux matches session names by prefix unless anchored with `=`, and real
  session sets collide (`callabo` against `callabo-set`; 16 such pairs on the
  host this was found on). Address the pane id instead, which cannot be
  ambiguous, and let one `switch-client -c <client> -t <pane>` resolve session,
  window and pane for the asking client only.
- **The collaboration room could be resolved from another terminal's session.**
  Asking tmux for "the current client's pane" resolves against whichever client
  it last saw activity on, so with two terminals attached it answers for the
  other one. Measured inside a popup on `callabo-set`, the unpinned query named
  `%771 callabo-recorder` while `$TMUX` correctly named `%691 callabo-set`.
  That pane seeds the room, so `m` reported peers for a window the user was not
  in. `$TMUX` is rewritten by tmux to the popup's own session and is the
  authority; the client query is not a usable fallback and is gone.
- **`tend watch` acted on the wrong terminal when two were attached.** Enter
  jumped the user's *other* tab to the target while the tab they pressed it in
  went somewhere else, and `m` reported no peers in a window that plainly had
  them. One cause behind both: `prefix+s` runs watch inside a `display-popup`,
  where tmux leaves `TMUX_PANE` empty, so pane resolution fell back to the
  session id parsed out of `$TMUX` — the popup's *target* session, which is not
  always the session the client is displaying. Measured inside one popup, the
  two paths named different panes (`%771` vs `%773`). Ask the client what it is
  looking at first. `switch-client` now also pins `-c`: without it tmux picks
  the current client from recent activity, which is how the wrong tab moved.

### Added

- **`Shift-Tab` crosses between a prompt and a request without retyping.**
  `Enter` types keystrokes into a pane; `m` sends a durable request with a kind,
  a work mode and a reply. They look alike from the composer and are not alike
  at all, and keeping them on separate keys meant memorising which key produced
  which. Merging them was the wrong fix — it would hide *which one is being
  sent*, and "I thought that carried `read_only`" is not a mistake worth
  enabling. So: one surface, one key to cross between the two, and the draft
  comes along. `Tab` still cycles request kind and `Ctrl-E` still toggles work
  mode; transport is its own axis.
- **`tend doctor` checks the tmux binding that will actually run, and prints
  where `config.toml` lives.** The marker-block check proves the managed
  `prefix+s` is *in* `~/.tmux.conf`, not that tmux would run it: duplicate
  `bind-key` definitions resolve last-one-wins, and a running server keeps what
  it read at startup. Either way doctor stayed green while `prefix+s` opened an
  inset popup too narrow for the watch inspector's 120-column minimum — which
  reads as "the inspector is on but I never see it". The config line is one
  more line of output and removes a guessing game: `dirs::config_dir()` is
  `~/Library/Application Support` on macOS and `~/.config` on Linux, so advice
  to edit `~/.config/tend/config.toml` is wrong half the time and the edit
  lands in a file nothing reads.

- **`tend init --component collaboration` turns the agent mailbox on.** Enabling
  collaboration means a peer's request may type a wake prompt into your pane, so
  it stays a grant rather than a compiled default — but the only way to give that
  grant was to know `[collaboration]` exists and hand-write it into a
  `config.toml` that `tend init` never creates. Nothing surfaced the option, so
  `m` and `b` in `tend watch` answered "agent collaboration is disabled" on every
  fresh machine with no hint about where to go next. The component asks for the
  grant where the user is already deciding what tend may touch, and ships in the
  `standard` preset. An existing `wake` is preserved: a deliberate `never` means
  "mailbox, but stay out of my panes", and re-running init must not re-arm it.

## [0.8.26] - 2026-08-05

### Fixed

- **`Alt-I` now says which way it toggled the inspector.** `:inspector` set a
  footer hint; `Alt-I` ran the same toggle and said nothing. That silence is
  what makes the binding look broken — the inspector is enabled by default, so
  the first press *hides* a panel rather than summoning one, and below 120
  columns neither state renders anything at all. It reads as "`Alt-I` only
  works if I press it twice", when in fact the first press worked and turned
  it off.

## [0.8.25] - 2026-08-05

### Fixed

- **`tend watch`'s popup is wide enough for its own inspector.** The
  `prefix + s` binding opened watch in a `-w 90%` popup, but the wide-screen
  inspector needs 120 columns of *inner* width and an inset popup spends that
  budget twice — 90% of a 134-column terminal is 120, then the border takes 2
  more, handing watch 118. The cutoff sat at roughly a 136-column terminal, so
  on most displays `Alt-I` appeared to do nothing. watch now gets the same
  borderless full-client popup peek already uses. Existing installs pick this
  up on the next `tend init`.

### Documentation

- `docs/WATCH.md` explains why `Alt` bindings do nothing on macOS (Option is a
  compose key until the terminal opts out), with the fix for Ghostty, iTerm2,
  and Terminal.app, and a pointer to the command palette — which covers every
  `Alt` binding without any terminal configuration.

## [0.8.24] - 2026-08-05

### Added

- **`tend peek` — `display-panes` with context.** Takes over `prefix + q`
  with a borderless fullscreen popup that repaints the current window's pane
  layout: each pane's live screen is captured and dimmed as a backdrop, with
  a box over it carrying that pane's agent state glyph, session summary,
  latest prompt (stamped with how long ago you sent it), latest response,
  and a `model · ctx% · 5h%` strip. The box
  claims only the rows it needs (never more than two thirds of the pane), so
  the terminal underneath stays readable; panes running a plain shell get a
  bare digit badge instead. Pressing a pane's digit jumps to it (windows
  with ten or more panes accumulate digits, with `Enter` to commit an
  ambiguous one) and the footer carries the global attention count. Install with
  `tend init --component tmux-peek` (uninstall restores stock
  `display-panes`); `tend peek --plain` prints the same per-pane lines as
  text.

### Fixed

- **`tend init` no longer writes this host's socket path into
  `~/.tmux.conf`.** The `tmux-env` block pinned
  `TEND_SOCKET=/tmp/tend-<uid>.sock` on every install, which is wrong on any
  other machine that shares the file through a dotfiles repo — and redundant
  on this one, since every tend binary derives that same path itself. Only a
  socket that tendd's config points somewhere custom still gets pinned.
  Existing installs have their stale pin scrubbed on the next `tend init`.
- **`tend peek`'s prompt age is legible.** The timestamp on the box border
  carried the exact style the overlay uses for the dimmed pane capture
  behind it, so the one number telling you whether a prompt landed a minute
  or a day ago read as background noise.

## [0.8.23] - 2026-08-03

### Added

- **Direct filtering and familiar navigation in `tend watch`.** Printable text
  now filters immediately, while `/` explicitly arms search for queries that
  begin with a reserved browse key. Empty-query navigation supports `hjkl`,
  arrows, `gg`/`G`, Home/End, Page Up/Down, Ctrl-U/D, `q`, `?`, `r`, and `o`.
  A new `:` command palette exposes refresh, preview, copy, attention/events,
  inspector, sort, view, kill/abort, help, and quit actions with Tab completion.
- **Watch inspector and event inbox.** Wide terminals can keep the selected
  pane's live capture visible alongside the table, and completion, error, and
  attention transitions remain available in a 50-entry in-process inbox with
  an unread count.
- **State-age and workload context.** The default state column includes time in
  the current state, and selected-row details can show child process/subagent
  workload without requiring a permanently visible extra column.

### Changed

- **Session navigation keeps context visible without adding keystrokes.** The
  selected multi-pane session shows its agent rows automatically, but vertical
  navigation still moves between sessions until Right/`l` deliberately enters
  child selection. Single-pane sessions avoid a duplicate child row, selection
  gutters stay aligned, and the existing detail row remains visible for both
  parent and child selections.
- The default watch sort now prioritizes attention state, groups by session,
  and orders each group by latest activity. Runtime sort actions persist their
  selected preset to the watch configuration.

### Fixed

- **Every NAME column collapsing to raw `%42` pane ids on a busy host.** The
  synchronous tmux wrapper waited on the child while its stdout/stderr pipes
  went unread, so any payload larger than the pipe capacity blocked tmux in
  `write` — it never exited, the 1 s timeout killed it, and `list_panes`
  returned an empty inventory that made every status row fall back to a raw
  pane id. The capacity is not the assumed 64 KB: once a user's total pipe
  pages cross `fs.pipe-user-pages-soft`, Linux hands out one-page pipes, and a
  box running dozens of agents crosses that line — an 8 KB pipe against a
  ~10 KB `list-panes -a` payload flapped between correct and broken run to
  run. Both pipes are now drained on reader threads for the whole wait, so
  output size no longer matters. Also fixes the same stall in the paste path
  (`load-buffer` stdin) and in `capture-pane`, whose scrollback payloads clear
  a small pipe routinely.

## [0.8.22] - 2026-07-21

### Added

- **Control plane + MCP server (`tend mcp`).** tend can now *drive* agents,
  not only observe them. A new `tend mcp` subcommand runs a Model Context
  Protocol stdio server so a coding agent can orchestrate the others — wire it
  into Claude Code with `claude mcp add --scope user tend -- tend mcp` (see
  [docs/MCP.md](docs/MCP.md)). Tools: `tend_status`, `tend_recent_prompts`,
  `tend_send_prompt`, `tend_capture_pane`, and `tend_wait_for_change`. It is a
  hand-rolled, tools-only JSON-RPC 2.0 server (no new dependencies; not the
  `rmcp` SDK) and refuses to start when the daemon socket is unreachable.
- **Control IPC methods** (`PROTOCOL.md`): `send_prompt { pane, text, submit }`
  injects keystrokes into a pane (resolving the backend by pane-id namespace,
  and committing the line with a trailing Enter when `submit`) and `capture
  { pane }` returns a pane's visible contents. `send_prompt` refuses backends
  without the new `send_text` capability with a structured error. The daemon
  threads its full multi-host backend set into the IPC server
  (`Server::with_backends`) for namespace-scoped routing. The socket stays
  owner-only (`0600`).
  - **Wrong-target keystroke hardening.** Control ops are pinned to the
    **specific tmux server** the pane's agent row was recorded on (`tmux -S
    <socket>`), not an env-global socket — a pane id like `%5` exists on every
    server, so an unpinned send/capture could hit the wrong one. A pane in a
    KNOWN-but-unobserved namespace (e.g. `herdr:` on a tmux-only daemon) is
    refused with a `namespace unavailable` error instead of falling through to
    the primary backend. The plain (watch preview / dashboard) `capture_pane`
    stays on the default server; only the control path targets a recorded
    socket.
  - **`send_prompt` reports `{ sent, submitted }`** so the text-send and the
    submit-CR outcomes are distinct: a caller that sees `sent:true,
    submitted:false` knows the text already landed and must retry only the
    submit, never the whole prompt (which would double-inject). The submit CR
    is attempted only after the text lands.
  - **Argument-injection & multi-line hardening.** tmux `send-keys` uses `--`
    so text starting with `-` isn't parsed as a flag; text with an embedded
    newline or a trailing `;` is injected via a bracketed paste
    (`load-buffer` + `paste-buffer -p`) so newlines don't submit line-by-line
    and a trailing `;` (which tmux would eat as a command separator) survives.
  - **`subscribe` lagged marker is now opt-in** (`subscribe { lagged_markers:
    true }`). It defaults off so a pre-marker client isn't broken by the
    `{"event":"lagged"}` frame; the server silently continues past an overflow
    for un-opted clients. tend's own `watch` / `mcp` client opts in.
- **`PaneBackend::send_text`** capability (and its server-pinned
  `send_text_on` / `capture_pane_on` variants): tmux (`send-keys -l --`, or a
  bracketed paste for multi-line / trailing-`;` text) and herdr
  (`pane.send_text`) support keystroke injection; zellij does not
  (`write-chars` only reaches the focused pane).
- **Screen-manifest fallback detection.** Agent CLIs tend has no hooks for
  (`cursor-agent`, `amp`, `copilot`, `aider`, `goose`) now surface their state
  on tmux hosts by matching TOML manifests against a pane capture — the
  fallback-detection model herdr validated, with hooks staying authoritative.
  Classification is `blocked → working → idle`, else keep-previous; blocked is
  strict (only unambiguous approval UI) so a false "needs input" is avoided.
  Five conservative manifests ship bundled; override or add your own at
  `$XDG_CONFIG_HOME/tend/agents/*.toml`. Rows are synthetic, so a real hook
  evicts them the moment it claims the pane (precedence: hooks > herdr bridge >
  screen detection). A `tendd` `[screen_detect]` task (on by default, 3 s)
  captures candidate panes across the multi-host backend set. See
  [docs/SCREEN_DETECTION.md](docs/SCREEN_DETECTION.md).

## [0.8.21] - 2026-07-21

### Added

- **Homebrew tap.** `brew install open330/tap/tend` installs pre-built
  `tend`/`tendd` binaries (macOS + Linux, arm64 + x86_64) with a
  `brew services`-compatible `tendd` service. A new `tap-bump` workflow
  rewrites the formula in Open330/homebrew-tap whenever a release is
  published (requires the `TAP_GITHUB_TOKEN` secret; skips with a notice
  otherwise).
- **multi-host observation (daemon).** `tendd` now observes every backend
  in `tend::active_backends()` at once (tmux + herdr during a migration)
  instead of a single env-detected backend. One reconciler runs over the
  whole set — each tick observes every backend concurrently and reconciles
  each observation under its own `HostKind`, so a herdr timeout can't reap
  tmux rows (completeness stays per-host); the workload scan, paneless-codex
  correlation, and cross-host age-out all key off the *complete-this-tick*
  host set, so a row on an unobserved (or chronically-unanswerable) host ages
  out while every host that answered stays governed by its own pass and keeps
  its metadata. Discovery, the
  pane-session cache, and history enrichment enumerate the set and union
  their scans; session-activity sampling runs one tracker that polls every
  host's foreground source (tmux clients + herdr focused workspace) into a
  single race-free ledger; the herdr bridge/report tasks spawn whenever
  herdr is in the set, not only when it's the sole backend. See
  `docs/MULTI_HOST.md`.
- **cross-multiplexer unified console (CLI).** `tend watch` and the
  pane-listing surfaces now aggregate across *every* active host at once
  instead of the single env-detected backend — during a tmux→herdr
  migration both sides show in one view. `watch`'s refresh fans
  `list_panes()` and the per-host session sources (tmux `list-sessions`,
  herdr `workspace.list`) across the backend set concurrently and concats
  the rows (namespaces keep them distinct: tmux `%N` / herdr `herdr:…`).
  When the row set spans more than one host, each row gets a subtle dim
  host tag (`tmux`/`herdr`) on its SESSION/PANE cell; single-host users see
  no change. Attach (Enter in `watch`, `tend attend`) dispatches per row on
  the pane id's namespace, so a `herdr:` row focuses via herdr even when the
  shell is tmux-primary (and vice versa); unrecognized ids fall back to the
  process-global backend. `tend panes`, `stats`, and `timeline` enumerate
  panes across the set too, and `tend panes` prints a per-host empty hint
  for any host in the set that contributed zero. Live pane captures
  (`watch` preview, `dashboard`) resolve the capturing backend by namespace.
  `current_pane`/status-line ("where am I") stay single-host by design. See
  `docs/MULTI_HOST.md`.
- **herdr web dashboard panes view.** The dashboard's `/api/panes` route
  (and the timeline's pane→session map) now populate on herdr hosts. The
  daemon threads its active pane backend into the dashboard; when the host
  is herdr the pane-cache refresh sources rows from `HerdrBackend::list_panes()`
  over the socket and folds them into the scanner's result shape instead of
  the tmux multi-socket scanner (which sees nothing on herdr). Panes carry
  their herdr-native fields (`herdr:<id>`, workspace as session, tab as
  window) plus a synthetic `"herdr"` socket identity for the UI's
  socket-filter chip. `TEND_TMUX_SOCKET` scopes tmux sockets only and is not
  applied to herdr panes; the tmux path is unchanged. See `docs/HERDR.md`.
- **herdr watch session view.** `tend watch --view session` (the default
  view) now populates on herdr hosts: sessions are derived from herdr
  workspaces over the socket (`workspace.list`) instead of `tmux
  list-sessions`, so each workspace shows as a session row keyed by its raw
  `workspace_id` with the workspace **label** as its display name (falling
  back to the id). The DUR column lights up from the existing
  session-activity ledger (keyed by the same `workspace_id`), and Enter-twice
  attach is host-dispatched to herdr's `pane.focus`, never a tmux-only
  action. See `docs/HERDR.md`.
- **herdr session foreground time.** The foreground-time ledger now works on
  herdr hosts: instead of `tmux list-clients` (which finds no server on
  herdr), the sampler queries the focused herdr **workspace** over the herdr
  socket (`workspace.list`) and credits foreground time to it, keyed by the
  raw `workspace_id` so `tend stats`/`report` ACT numbers and
  `tend watch --view session` populate exactly as on tmux. Only the sampling
  source branches; all downstream accounting is shared. Known limitation:
  herdr exposes no client-attach state, so focus time accrues even when the
  server is detached with no client attached (inflates ACT for always-on
  detached servers; mitigation out of scope). See `docs/HERDR.md`.
- **herdr backend (Phase 1).** tend now observes agents inside
  [herdr](https://herdr.dev) panes: a full `PaneBackend` over herdr's local
  socket API (`pane.list`/`pane.read`/`pane.process_info`/`pane.focus`, so
  pane inventory, live captures, pid maps, and watch-attach all work with
  no plugin), hook correlation via `$HERDR_PANE_ID` (rows are namespaced
  `herdr:<pane_id>`), host auto-detection inside herdr panes plus a
  `TEND_HOST=herdr` override for the daemon, and a cross-host reaping
  guard so a tmux-backend daemon never reaps live `herdr:`/`zellij:` rows
  (and vice versa) while both hosts are in use. Verified end-to-end
  against herdr 0.7.4 (protocol 16). See `docs/HERDR.md`.
- **herdr event bridge (Phase 2).** On herdr hosts the daemon now
  subscribes to herdr's `pane.agent_status_changed` stream and translates
  it into synthetic tend rows, so agents tend has no hooks for (cursor,
  amp, copilot, …) still appear in `tend status`/`watch`/stats:
  `working`→working, `blocked`→waiting, `idle`/`done`→turn-stop; unknown
  agents map to `AgentKind::Unknown` carrying the herdr agent name.
  Real hook events stay authoritative — a hooked agent owns its pane and
  bridge state never clobbers it. Verified live against herdr 0.7.4. See
  `docs/HERDR.md`.
- **herdr reverse path (`pane.report_agent`).** On herdr hosts the daemon
  now pushes tend's authoritative hook-derived state for REAL
  (non-synthetic) `herdr:` rows into herdr's own UI: a transition
  subscriber maps `Working`→`working`, `WaitingInput`/`WaitingChoice`/`Error`
  →`blocked` (carrying the notification/error text), `Idle`→`idle`, and
  `Stopped`→`pane.release_agent` (handing authority back to herdr's
  detection). Reports carry `source = "tend"`, a herdr-aligned agent slug,
  the real session id, and a monotonic `seq`. Synthetic bridge rows are
  never reported back, so the two directions can't feedback-loop. Failures
  are best-effort and non-fatal. Verified live against herdr 0.7.4. See
  `docs/HERDR.md`.

### Fixed

- **The `tend Watch` BarShelf widget no longer goes blank after a tend
  upgrade.** The widget pinned `schema_version === 1`, so the schema 1→2 bump
  that shipped subagents and workload made every payload fail to parse: the
  card fell back to "Unavailable"/"SSH source offline" on every host at once,
  with `unsupported tend status payload` in the widget log. `status --json` is
  additive by contract, so the widget now parses forward across schema
  versions and only reports an unsupported payload when the fields it actually
  reads are gone. That case, and a missing/outdated CLI, are now classified at
  the failure site (`SourceFault`) instead of re-matched from prose, so the
  card names the fix ("Update tend Watch") rather than showing a generic
  offline state — and an actionable fault is never hidden behind the
  last-good-render fallback the way a dropped SSH connection is.
- **herdr backend hardening (review follow-ups).** Several correctness fixes to
  the herdr support: (1) foreign-host rows the daemon can't observe (e.g. a
  `herdr:` row left after switching the daemon back to tmux) now age out to
  `Stopped` after the paneless-orphan timeout instead of ghosting forever;
  (2) nested-host policy is now consistent — **herdr wins presence ties over
  tmux** in *both* host detection and hook pane-stamping (herdr launched from
  a tmux shell is the common case; its shells inherit the outer `$TMUX_PANE`),
  with `TEND_HOST=tmux` as the escape hatch for the rarer tmux-inside-herdr
  nesting; (3) socket presence uses `try_exists()` so a stat error
  (EACCES/EIO/stalled automount) degrades to a transient error instead of an
  authoritative "no panes" that mass-reaps; (4) the socket request loop now has
  an aggregate read deadline (a chatty server streaming unrelated lines can no
  longer wedge reconcile/watch) and per-`pane.list` process-info enrichment is
  time-budgeted; (5) the web dashboard on a herdr host now merges the tmux
  scan with the herdr pane list instead of replacing it, so tmux panes no
  longer vanish from `/api/panes`/timeline during mixed-host migration. See
  `docs/HERDR.md`.

- **multi-host CLI/daemon wiring (review follow-ups).** Correctness fixes to the
  cross-multiplexer console: (1) `tend watch` session rows are now grouped by a
  host-namespaced key, so a tmux session and a herdr workspace that share a raw
  id (both named `w1`) stay two distinct rows with correct per-host pane counts
  instead of merging into one corrupted row — display names, the activity ledger
  lookup, and DUR still key off the raw id (host id-spaces are disjoint), only
  grouping/identity/sort-tiebreak use the composite; (2) `watch`'s initial "where
  am I" cursor resolves `current_pane()` across the backend set in env-preference
  order (first `Some` wins) so a herdr pane launched from tmux lands on the
  env-preferred host; (3) daemon discovery passes and the CLI's cross-host pane
  enumeration (`tend panes`/`stats`/`timeline`/`attend`) now fan out
  concurrently — a slow or unreachable host no longer serializes behind (or
  blocks the runtime on) the others, and a failed host contributes an empty
  result; (4) the web dashboard's single-backend scanner is documented to bind to
  the env-preferred host (`backends[0]`), matching the pre-multi-host daemon. See
  `docs/MULTI_HOST.md`.

- **multi-host core hardening (review follow-ups).** Correctness fixes to the
  backend set and reconciler so one permanently-unreachable or chronically-slow
  host can't poison the others: (1) herdr auto-detect now *connects* to the
  socket instead of `try_exists()`ing the file, so a stale socket left by a
  crashed server no longer ghosts a dead herdr backend into a tmux-only daemon's
  set forever; (2) the env-preferred host now leads the auto-detected set, so
  `backends[0]` (the "primary" the dashboard and watch cursor use) is the host
  the shell actually lives in (`TEND_HOSTS` keeps its verbatim order); (3) the
  workload scan/update runs over the union of *complete* observations and only
  governs rows whose host was observed complete this tick — a chronically-
  incomplete host's rows keep their workload metadata instead of being frozen or
  reset for every host; (4) the cross-host ghost age-out is keyed on the
  complete-this-tick kinds, so a host that can't answer past the inactivity
  window ages out its rows like a host outside the set (transient incompleteness
  is safe — the threshold is the 24h paneless window, not one tick); (5) paneless-
  codex cwd correlation runs once per tick over the union of panes from all
  complete hosts, so its many-to-one ambiguity guard sees candidates on every
  host and won't mis-adopt a row whose codex lives in the other host's pane at
  the same cwd; (6) the merged session-activity sampler now applies each source
  independently — a failing source (e.g. tmux on a herdr-only machine with no
  `tmux` binary) contributes nothing and no longer closes the other host's open
  foreground intervals, only its own keyspace is left untouched. Single-host
  behavior is unchanged throughout. See `docs/MULTI_HOST.md`.

- **`code_mode_host` codex sessions now correlate to their tmux pane instead of
  splitting into two rows.** Such a session runs its turns — and fires its
  hooks — from a shared, detached `app-server` (parent PID 1, no `TMUX_PANE`),
  so the real hook row landed paneless even while the session lived in a pane,
  and discovery's synthetic placeholder on that pane never merged with it. The
  reconciler now rejoins them: when a paneless codex hook row's `cwd` uniquely
  matches the `pane_current_path` of a pane already carrying a synthetic codex
  placeholder, the real row adopts that pane and the synthetic is demoted. Only
  unambiguous 1:1 matches act — a cwd shared by several codex panes is left
  alone. `PaneInfo` now carries `current_path` for this.

### Added

- **`tend Watch` (widget 0.4.1) keeps the state dot on the agent's name.** A
  row that carries a subagent tree is taller than a plain one, and the default
  center alignment slid its dot down beside the caption while every other
  row's sat on the name. The row now aligns on the first text baseline.

- **`tend Watch` (widget 0.4.0) now shows the swarm.** Agents with parallel
  work carry a load badge (`◇` subagents, `▸` shells, `+` other children) and
  expand into one line per named Task subagent in flight — the same glyphs as
  `tend watch --view swarm`. A new **Show subagents in flight** setting turns
  the tree off; the locked-screen cache keeps the counts and subagent kinds but
  drops their descriptions, which are prompt text.

- **Orphaned agent rows are now reaped instead of accumulating forever.** A row
  with no pane, no surface, and no pid — the shape a codex session driven
  through a detached `app-server`/remote bridge lands in, since its hooks carry
  no `TMUX_PANE` and its ancestry terminates at launchd — was governed by none
  of the converge paths (`reconcile` reaps only pane-dead rows, `reap_dead_pids`
  only pid-tracked rows, `gc` only `Stopped` rows). Such rows lingered
  indefinitely and inflated `tend watch`'s `+N paneless` count. The reconciler
  now ages them out to `Stopped` after `[reconciler] paneless_stale_timeout_secs`
  (default `86400` = 24h; `0` disables), after which the existing GC removes
  them. Only registry rows are affected — the underlying tmux session is never
  touched.
- **`tend prune`** clears those orphan rows on demand instead of waiting for the
  24h sweep. `--older-than <dur>` (default `1h`) spares recently-active
  sessions, `--all` removes every orphan, `--yes` skips the confirmation.
  `tend stats` now nudges when stale orphan rows exist.

## [0.8.19] - 2026-07-10

### Fixed

- **macOS launchd no longer starves latency-sensitive IPC under heavy system
  load.** The LaunchAgent now uses the `Interactive` process class because
  tend's Unix socket cannot receive launchd's XPC-only adaptive priority boost.
  Re-running `tend init` fully reloads the plist so process-class and resource
  changes take effect instead of merely restarting the cached job.
- Reconciler passes exceeding one second now emit a structured warning with
  pane listing, workload scanning, and store update timings.

### Security

- Dashboard startup logs no longer include the bearer token in a URL fragment;
  persistent daemon logs contain only the non-sensitive base URL.

## [0.8.18] - 2026-07-10

### Added

- **Agent rows now carry `tmux_socket` and `tmux_session` on the wire**
  (additive, optional). The reconciler backfills both from its multi-socket
  pane scan each tick, and hook adapters send the pane's server socket path
  from `$TMUX`, so pane ids are no longer ambiguous across tmux servers
  (e.g. a dedicated `tmux -L amux` server vs the default one). Clients such
  as amux join agents to workspaces by session name instead of guessing by
  pane id.
- **Socket-aware liveness and dedup**: an agent tagged with a server socket
  is only considered alive while *that* server has its pane, and two agents
  on same-numbered panes of different servers are never collapsed as
  duplicates.
- **`tend status --json`** emits a versioned, display-oriented snapshot for
  desktop integrations such as the bundled BarShelf menu-bar widget.

### Fixed

- **Codex hooks on macOS can recover their tmux pane after a paneless start.**
  Hook ancestry now uses a lightweight process snapshot, and later real events
  replace stale discovery placeholders instead of leaving duplicate rows.

## [0.8.17] - 2026-07-08

### Fixed

- **`tendd` could become live-but-unresponsive again under overlapping
  status-line and hook clients.** The IPC server now reserves a handler permit
  before `accept()`, so connections over the daemon's concurrency budget wait
  in the OS backlog or time out client-side instead of consuming another daemon
  file descriptor. Client disconnects such as `Broken pipe` are treated as
  normal closures, and idle request connections are reaped faster.

- **tmux `status-line` calls could amplify a degraded daemon.** The status-line
  path now uses a tight IPC deadline and returns an empty line on timeout
  before shelling out for pane metadata, keeping tmux refreshes fast even when
  the daemon is slow.

- **Codex panes launched through the npm `node` wrapper could be missed on
  macOS.** Discovery now normalizes command basenames, so `/.../bin/codex`
  descendants are classified as Codex and panes such as `iac:0.0` regain their
  status-line icon after daemon restart or `tend sync`.

## [0.8.16] - 2026-07-07

### Fixed

- **`tendd` could wedge into refusing every connection after a burst of hung
  hook clients.** Each agent tool call spawns a short-lived `tend hook`
  connection; under a stall these accumulated on the daemon with no bound,
  and once the process hit its file-descriptor soft limit (256 on macOS
  launchd) `accept()` began returning `EMFILE` — which propagated out of the
  accept loop and killed it, leaving a live-but-deaf daemon. Hardened the IPC
  server so this failure mode is no longer reachable:
  - `accept()` errors are non-fatal: on `EMFILE`/`ENFILE` the loop logs and
    backs off briefly instead of exiting, so the listener always recovers.
  - Concurrent connection handlers are capped by a semaphore well under the fd
    budget; connections over budget are shed immediately rather than queued.
  - The per-connection request loop has an idle-read timeout, so a client that
    connects but never sends a complete request (or `EOF`) can't pin an fd.
  - `Subscribe` streams emit a periodic keepalive so a dead `tend watch` client
    is detected and reaped promptly instead of lingering on an idle daemon.
  - The launchd plist / systemd unit now raise the fd soft limit to 4096 as
    defense-in-depth.

- **Hooks could block the agent's critical path when the daemon was slow or
  wedged.** `tend hook` ingest had no timeout, so a stalled daemon stalled the
  agent (observed: hook processes blocked for minutes, one per tool call). The
  IPC client now bounds every round trip — a tight deadline for hook ingest
  (fail fast to a best-effort no-op) and a general deadline for all other
  queries and the subscribe handshake — so a degraded daemon can never hang a
  caller.

- **`tendd` did not exit promptly on `SIGTERM` during startup discovery**,
  adding a multi-second tail to every restart and pushing operators toward
  `SIGKILL` (which in turn wedged launchd's relaunch). Startup discovery now
  races against the shutdown signal and is cancelled cleanly.

## [0.8.15] - 2026-07-06

### Added

- `tend stats --graph` now renders a graph-only WACT timeline with buckets that
  adapt to the selected range.
- `tend dashboard` adds a session-card TUI for live capture, prompt composition,
  and session ACT/WACT totals.

### Changed

- `tend stats` table output is now focused by default, showing
  `WACT`/`ACT`/`WORK`/`WAIT`/`BLK`/`PROMPTS`/`LAST`; `--verbose` keeps the
  diagnostic columns.
- ACTIVE/WACT attribution is tighter and can exclude mouse-driven tmux ticks via
  `[stats] count_tmux_input`.
- `tend watch` surfaces pane workload trees and bounds tmux refresh calls.

### Fixed

- Restored CI checks and ignored quick-xml advisories from the Windows-only
  notify dependency path.

## [0.8.14] - 2026-06-16

### Fixed

- **`tend watch`/`tend status` were slow to first paint when stale tmux sockets
  piled up** — `list_panes()` enumerated every socket file under
  `/tmp/tmux-<uid>` and spawned a `tmux -S <sock> list-panes` per file. Orphan
  sockets left behind by tmux servers that exited abnormally (tmux never
  unlinks another server's socket, and a container without a working
  `/tmp` reaper never sweeps them) turned into hundreds of process spawns per
  refresh (~0.5s with ~220 orphans), surfacing as a visibly late first paint.
  `enumerate_sockets()` now drops dead sockets with a cheap `connect()` probe
  before spawning tmux, so cost scales with *live* servers, not orphan files.
  Measured: `tend status` 485ms → ~20ms with ~220 orphans present.

## [0.8.13] - 2026-06-16

### Fixed

- **`tend watch` reflected pushed state changes a beat late** — a streaming
  transition updated the row in place but never re-sorted, so with
  `sort = ["state", …]` (the sort key is itself a pushed field) the badge
  changed instantly while the row's position lagged up to 5s until the next
  full fallback refresh. Pushes now re-sort immediately, preserving selection
  by pane id; the surgical merge plus a stable sort means only the changed row
  moves (no row-jump jitter).

### Changed

- **`tend watch` repaints only when something changed** — the render loop no
  longer does a full redraw on every input-poll tick (~62 fps) while idle. It
  repaints on input, a refresh outcome, or a preview recapture, plus a 1s idle
  cadence that keeps the Activity column's relative timestamps current.

## [0.8.12] - 2026-06-15

### Added

- **`--json` and `--markdown` shortcuts on `tend stats` and `tend report`** —
  both commands now accept the two boolean flags (mutually exclusive). On
  `stats` they override `--format`; on `report` they opt out of the new
  default tables. `report` also gained `--theme` and `-v/--verbose` so its
  table mode matches `stats`.

### Changed

- **`tend report` now renders tables like `tend stats`** instead of always
  emitting Markdown — a range header followed by one bordered table per
  breakdown (day/project/agent/session), each with the shared `TOTAL` footer.
  The previous Markdown output is still available via `--markdown`, and
  `--json` emits the four section documents as a JSON array.
- **`stats`/`report` split hands-on `WORK ACT` from engaged `ACT`** — engaged
  time no longer inflates from scrollback or idle attach; hands-on active time
  counts prompts, thinking, and keypress ticks only.

## [0.8.11] - 2026-06-12

### Fixed

- **Codex rate-limit detection now catches the common cases** — the initial
  reader only flipped to `error` on a non-null `rate_limit_reached_type`,
  which codex rarely sets, so a genuinely rate-limited session still showed
  `working`. It now also treats window saturation (`used_percent >= 100`) and
  credit-plan exhaustion (`primary`/`secondary` null with
  `credits.has_credits:false`) as caps. The credit check is guarded on both
  windows being null so a window-plan row carrying an incidental
  `has_credits:false` is not misread as a cap.

## [0.8.10] - 2026-06-12

### Added

- **Codex rate-limit detection** — Codex exposes no error/rate-limit hook, so a
  usage cap (often one that blocks a turn before it even starts) never moved a
  Codex row's state. The reconciler now reads each live Codex session's rollout
  file (`~/.codex/sessions/.../rollout-*.jsonl`), maps its `payload.rate_limits`
  (`primary` → 5-hour, `secondary` → 7-day) onto the existing rate-limit
  columns, and flips the row to `error` when Codex stamps a reached cap.
  Emissions are change-guarded so the poll doesn't disturb the stuck-state
  sweeps. Toggle via `[reconciler] codex_rollout_enabled` (default `true`).

### Fixed

- **Bound `ACT` by observed human presence** — `tend stats`, `report`, timeline,
  and dashboard active-session totals now clip prompt/tmux-input padding to the
  matching `HUMAN` presence interval. This prevents short foreground visits from
  being inflated by the default 60s-before/5m-after active window, so a
  session's `ACT` no longer exceeds its observed foreground/interaction time.

## [0.8.9] - 2026-06-11

### Added

- **Background tasks in `tend status`** — arbitrary processes can be surfaced
  as pid-tracked rows. `tend register --name X [--pid N]` adopts an existing
  process (defaults `--pid` to the calling shell); `tend run` PTY sessions
  auto-register with the child's pid. Liveness is governed by pid (not tmux
  pane): the reconciler flips dead pids to `stopped` and the GC evicts them
  after the usual TTL. A name collision with a real agent is refused;
  duplicate task names are disambiguated.
- **Periodic discovery** — `[discovery] interval_secs` (default 30, `0` =
  run-once-at-startup) reruns the tmux agent scan on a timer, so a fresh
  agent session shows up in `tend status` within the window instead of only
  after its first hook. Reuses the reconciler's existing `tmux list-panes`,
  so the cost is negligible.

### Changed

- **IPC protocol bumped to v3.** The new `task` agent kind is downgraded to
  `unknown` for clients that negotiated an older protocol, so an older
  `tend status`/`watch` can still deserialize snapshots that contain task
  rows.

## [0.8.8] - 2026-06-10

### Added

- **`[ui] icons` glyph toggle** — choose `unicode` (default) or `ascii`
  agent-state markers. The ASCII set (`* > ? ! o ~ x`) is for terminals whose
  font lacks the Geometric Shapes glyphs or substitutes a mismatched-size
  fallback font for them. Applies across `status`, `status-line`, `attend`,
  and `watch`; webhook notifications keep Unicode.

### Changed

- **`tend stats` notes are quieter** — the table now reports only that
  explanatory notes exist and points to `--verbose` / `tend doctor`; pass
  `--verbose` (`-v`) to print the full methodology text. JSON and markdown
  output still carry the complete notes array.

### Fixed

- **WaitingInput marker no longer renders oversized** — replaced `◐`
  (a half-circle codepoint that many terminals draw from a mismatched-size
  fallback font) with `▶`, which lives in the basic Geometric Shapes block
  alongside the other single-cell state glyphs.

## [0.8.7] - 2026-06-08

### Fixed

- **Session state markers stay visible with long names** — session view now
  renders multi-agent state summaries before the session name, so narrow
  columns or very long session names clip the name instead of hiding the
  status markers.

## [0.8.6] - 2026-06-08

### Fixed

- **Claude idle prompts no longer look like blockers** — Claude Code's
  `idle_prompt` notification now stays informational instead of flipping rows
  to `WaitingInput`. User-blocking signals such as permission prompts,
  elicitation dialogs, and choice-style tools still surface as attention states.
- **Legacy idle-prompt snapshots are normalized on restart** — previously
  persisted Claude rows whose only blocker was `Claude is waiting for your input`
  hydrate back to `Idle`, keeping `tend watch` consistent with Codex rows.
- **Status markers use balanced glyphs** — `tend watch`, tmux status-line,
  and webhook notifications now share single-cell geometric markers so idle,
  waiting, working, and error states render at a consistent visual size.

## [0.8.5] - 2026-06-08

### Changed

- **`tend watch` agent counts** — session rows and the watch header now summarize
  multiple agents with the existing state glyphs instead of spelling out
  `N agents`. Single-agent views keep the simpler `1 agent` / session-name
  display, and one-off state counts omit the trailing `1` (for example,
  `? ●2`). The default session view also drops the separate `ST` column because
  the SESSION label now carries the full per-session state summary; pane view
  and explicitly configured `state` columns still keep it.

## [0.8.4] - 2026-06-08

### Added

- **Engaged ("active") time estimate** — `tend stats` and `tend report` now
  surface an `ACT` / "Active (engaged)" column next to `HUMAN`, with `active` /
  `active_secs` in the JSON output and `--sort active`. It is the union of three
  signals, each of which an idle attach never triggers: windows around each
  submitted prompt (60s before, 5m after); **tmux input ticks** — the daemon now
  samples each client's `client_activity` and records a `tmux_input` interaction
  whenever it advances (a keypress or scroll), so *reading* while attached counts,
  not just typing; and `thinking` time (present while an agent is blocked on you).
  A pane left attached but untouched no longer balloons the figure the way raw
  `human` presence does. `active` is not bounded by `human`. In the terminal
  table `ACT` takes the slot previously held by `WORDS` (kept in `--format json`
  / `markdown`) so the full layout still fits a ~128-column terminal; the compact
  layout shows `ACT` too. ACTIVE is **de-duplicated across concurrent sessions**
  (a human does one thing at a time): each instant is attributed to the most
  recently touched session ("last touch"), so per-session `ACT` values sum to a
  grand total that stays within real elapsed time instead of multiplying it.
  Window padding is configurable via `[stats] active_lookback_secs` /
  `active_timeout_secs` (default 60 / 300).

## [0.8.3] - 2026-06-08

### Added

- **Scope exclusions for noisy monitoring sessions** — `tend stats`,
  `tend report`, and `tend timeline` now accept `--exclude-pane` and
  `--exclude-session`. Values can be repeated or comma-separated, support
  case-sensitive `*` / `?` wildcards, and are applied before totals are
  computed so monitoring panes do not skew reports.
- **Rolling month and previous calendar month ranges** — `--since month`
  selects the rolling last 30 days, while `--since last-month` /
  `"last month"` selects the previous local calendar month across stats,
  report, timeline, activity, and the dashboard timeline API.

### Fixed

- **Range parser guidance** — unsupported `--since` values now print the
  accepted keywords, duration syntax, date syntax, and timestamp syntax instead
  of a terse invalid-duration error.

## [0.8.2] - 2026-06-08

### Added

- **Daily timeline heatmaps** — `tend timeline --view heatmap` prints a
  terminal contribution-map style summary, `tend timeline --day YYYY-MM-DD`
  focuses one local calendar day, and the dashboard renders a clickable daily
  heatmap above the lane graph.
- **Previous calendar week ranges** — `--since last-week`, `"last week"`,
  `previous-week`, and `prev-week` now select the previous local
  Monday-Sunday calendar week across `tend stats`, `tend report`,
  `tend activity`, `tend timeline`, and the dashboard timeline API. CLI range
  parsing for stats/activity/report also accepts `YYYY-MM-DD` local day
  ranges, matching timeline.

### Fixed

- **Timeline heatmap week alignment** — CLI and dashboard heatmaps now render
  ISO-style Monday-first weekday rows, so `--since last-week` visually lines
  up with its Monday-Sunday range.

## [0.8.1] - 2026-06-06

### Added

- **`tend timeline --sort`** — timeline output can now sort groups and lanes
  by `latest`, `name`, `duration`, `working`, `waiting`, `error`, `human`, or
  `foreground`, with short aliases like `dur`, `work`, `wait`, `err`, and
  `tmux`. The TUI also adds `s` to cycle sort modes without restarting.

### Fixed

- **cargo-deny CI after the zellij plugin bridge** — documented and ignored
  the upstream `zellij-tile 0.44.3 -> clap 3` unmaintained advisories that do
  not currently have a safe upgrade path, and allowed the permissive `0BSD`
  license used by zellij plugin transitive dependencies.

## [0.8.0] - 2026-06-05

### Added

- **tend-owned terminal sessions** — `tend run <command...>` can now launch
  agent commands without tmux. The daemon owns the child process inside a
  PTY, keeps a bounded output buffer, and exposes session lifecycle,
  capture, input, resize, attach-count, and terminate operations over IPC.
  `tend attach <session>` reconnects a local terminal to that session, while
  `tend detach <session>` marks it detached for dashboard/session state.
- **Session surface identity** — agents now carry an optional `surface`
  separate from the legacy `pane` field. This lets tend-owned `pty:*`
  sessions persist and collect prompt history without being mistaken for
  tmux/zellij panes by the reconciler.
- **Dashboard terminal capture** — the dashboard has a read-only terminal
  sessions tab backed by authenticated `/api/terminal-sessions` routes.
  Captured output is bounded and rendered with `textContent` on the
  frontend.
- **opencode hook support** — `tend hook opencode` now normalizes common
  opencode session, message, permission, and tool events. `tend init`
  installs a queued plugin wrapper instead of doing synchronous shell-outs
  from high-frequency event handlers.
- **Zellij plugin bridge** — a new `tend-zellij-plugin` WASM crate forwards
  terminal pane metadata through `tend zellij-plugin-snapshot`, with a
  freshness TTL in the zellij backend so stale snapshots do not masquerade
  as live pane inventory.
- **`tend timeline`** — new interactive TUI and JSON timeline built from the
  activity ledger plus live agent/tmux spans. The default overview groups
  lanes by session, supports `--session`, `--agent`, and `--group-by`, and
  includes pan/zoom/focus navigation for work/wait/error/human/foreground
  intervals. The dashboard now includes the same session-grouped timeline
  panel.
- **`tend watch` latest sort** — `latest` is now the user-facing name for
  newest-activity-first sorting. Use `l` in the TUI or `--sort latest`;
  existing `a`, `activity`, and `act` aliases remain supported. Runtime sort
  changes are saved back to `[watch].sort`.

### Fixed

- **PTY/session hardening from review** — session ids now include an atomic
  counter to prevent same-millisecond collisions, `tend run` forwards the
  caller's environment and `TEND_SOCKET`, attach cleanup decrements
  `attached_clients` on error paths, the IPC socket is chmodded immediately
  after bind, oversized IPC JSON lines are rejected, and exited PTY sessions
  are pruned after a TTL.
- **`tendd` only self-heals the tmux global `TEND_SOCKET` for the
  canonical daemon.** At startup `tendd` writes its socket into the tmux
  server's global env so panes spawned before it can still reach it — but
  it now does so only when running on the default (XDG / `/tmp`) socket or
  the one named in config. An ephemeral instance started with an explicit
  `--socket` / `TEND_SOCKET` override (a dashboard demo, an e2e test) no
  longer clobbers the global env that the primary daemon and `tend init`'s
  `tmux.conf` pin own; previously such an instance, on exit, stranded every
  pane spawned in the meantime on a now-dead socket
  (`daemon not reachable at …`). Note: a *non-default primary* daemon
  should set its socket via config (or the `TEND_SOCKET` pin) rather than a
  bare `--socket` flag if it needs pre-existing panes auto-healed.

- **`tend watch` prompt composer** — delay the submit key briefly after
  injecting prompt text into a tmux pane, so Codex treats `Enter` as a
  distinct submit key instead of folding it into a fast paste/input burst.
- **tmux shell-outs from `tendd` now find the binary, the right socket, and
  preserve their format separators.** Three independent failures piled on
  top of each other under macOS launchd:
  1. **Binary not on `PATH`.** launchd's gui-domain inherited
     `PATH=/usr/bin:/bin:/usr/sbin:/sbin`, missing both `/opt/homebrew/bin`
     and `/usr/local/bin`. `Command::new("tmux")` then failed with "No
     such file or directory" before tmux ever ran.
  2. **Bare `tmux list-panes -a` hit the wrong default socket.** Once tmux
     could spawn, its default-socket lookup pointed at a temp dir the
     user's server wasn't bound to, so the daemon got exit 0 with zero
     rows.
  3. **POSIX locale corrupted format output.** With `LC_ALL` unset, tmux
     transliterated the literal TAB byte we used as a field separator —
     and every non-ASCII byte in `#{pane_title}` — to `_`, so the bytes
     that did come back parsed to zero rows.

  Each step lined up so the reconciler ran with `live_panes = []`, reaped
  every paned agent on every 30 s tick, and lost the `last_prompt` /
  `started_at` set by the next inbound hook event.

  Resolved by adding two helpers in `tend::tmux`:
  - `tmux_binary()` resolves the binary once per process via `$PATH`
    probe + Homebrew fallbacks.
  - `tmux_command()` returns a `Command` pre-configured with the resolved
    binary and `LC_ALL=en_US.UTF-8`.

  `tmux::list_panes()` now enumerates the known socket dirs and aggregates
  rows across every server it can reach, instead of relying on tmux's
  default-socket lookup. Every tmux shell-out site across `tendd`,
  `tend-cli`, and the library now routes through `tmux_command()`.

### Changed

- **Default `tend status` / `tend watch` columns tightened to NAME / ST /
  ACT / LAST PROMPT.** `KIND` and `MODEL` are no longer in the default
  view — operators get one row that leads with identity, then state, age,
  and content. Both columns remain available via `[watch] columns` for
  users who want them back.

## [0.7.0] - 2026-06-02

### Added

- **`tend watch` prompt composer** — pressing Enter on a selected row now
  opens a compact bottom input bar for sending a prompt directly to that
  agent's tmux pane. A second Enter on an empty composer keeps the old
  attach behavior, so operators can prompt first or attach intentionally.
  The same Enter prompt path works from preview mode, including the live
  pane preview.
- **Terminal themes** — `classic`, `oh-my-tend`, `focus`, `ops`, `mono`,
  `high-contrast`, and `minimal` presets are now available. `tend watch`
  themes cover TUI chrome, footer hints, selection, and state markers.
  `tend status`, `tend stats`, and `tend activity` also accept
  `--theme <THEME>` for styled table output.
- **Shared `[ui] theme` config** — human-facing terminal output can now
  share one visual default from `[ui] theme`. `tend watch` inherits it
  unless `[watch] theme` is set, preserving a watch-only override when
  desired.

## [0.6.0] - 2026-06-01

### Changed

- **`tend watch` now defaults to session view** (`[watch] view`'s default
  flipped `pane` → `session`). One row per tmux session — collapsing the
  panes in a session onto its most-recently-active agent — is the
  fleet-at-a-glance shape for operators juggling many sessions, and surfaces
  the `DUR` (session foreground-time) column by default. The finer-grained
  one-row-per-agent view is still a flag/config away: `tend watch --view
  pane` or `[watch] view = "pane"`. No wire/protocol change — purely the
  default value of a CLI-side setting; configs that pin `view` explicitly
  are unaffected.
- **`PROTOCOL_VERSION` bumped 1 → 2.** Adding new variants to wire-visible
  enums (`AgentState`, `NotificationLevel`) is breaking because serde
  rejects unknown variant values on deserialize — an old client receiving
  `waiting_choice` from a new daemon (or vice versa) would crash rather
  than ignore. The daemon `chmod`s the new protocol on its socket and
  rejects mismatched requests with `{"ok":false,"error":"protocol mismatch: …"}`.
  **`tendd` and `tend` (the CLI) must upgrade together.** Existing adapters
  that pin `protocol: 1` keep working only against a v1 daemon.
- **`Transition.agent` is now `Arc<Agent>`** (was `Agent`). The in-process
  `tokio::sync::broadcast` channel that fans out state-change events
  to the notifier task, in-process sinks, and every live `tend watch`
  IPC subscriber clones the payload once per subscriber per `recv()`.
  With the post-v0.5.0 dashboard SSE handler holding a long-lived
  subscription on top of the existing notifier + watch CLIs, an `Agent`
  carrying ~4 KB of `last_prompt` and ~4 KB of `last_response` was
  showing up as a meaningful fraction of `Store::apply` wall time
  under modest fanout (≥ 4 subscribers). Wrapping the agent in an
  `Arc` keeps the per-subscriber cost a refcount bump instead of an
  `Agent`-sized allocation + memcpy, and shrinks `Store::apply`
  end-to-end time by ~30% at N = 16 subscribers on the
  `crates/tend/benches/store_apply.rs` microbenchmark.

  **Wire format unchanged.** `serde::Serialize` on `Arc<T>` is
  transparent (serializes as `T`), and `Arc::deserialize` always
  produces a fresh, single-strong `Arc<T>` — so newline-delimited JSON
  flowing over the unix socket between `tendd` and `tend watch` /
  dashboard SSE looks identical on the wire. No protocol bump.
  Internal API consumers that match on `Transition.agent` will need
  to deref through the `Arc` (e.g., via `&*t.agent` or implicit
  `Deref`), which the in-tree consumers already do.
- Workspace `serde` now enables the `rc` feature so `Arc<T>` derives
  `Deserialize` automatically — required by the change above.

### Added

- **`activity.ndjson` duration ledger** — `tendd` now appends closed agent
  state intervals and closed tmux foreground intervals to a bounded
  `$XDG_DATA_HOME/tend/activity.ndjson` file. `tend stats` / `tend report`
  read it for windowed `WORK`, `WAIT`, `ERR`, `TMUX`, and `BLOCK` columns,
  while falling back to legacy `session-activity.json` totals until the
  first foreground interval lands. Foreground intervals close on detach or
  when a tmux session disappears, so duration remains reportable after the
  session is gone.
- Prompt history and agent state intervals now persist the observed tmux
  session name alongside the pane/session id, so new `tend stats --group-by
  session` rows keep the human-readable session name even after tmux deletes
  the live session.
- **`AgentState::waiting_choice` + `NotificationLevel::needs_choice`** —
  menu-style user blocks (Claude Code's `AskUserQuestion` and
  `ExitPlanMode`) now land in `waiting_choice` instead of being lumped
  in with free-text `waiting_input`. The operator can tell at a glance
  "pick an option" vs "type a reply / approve permission". The Claude
  adapter routes both `AskUserQuestion` and `ExitPlanMode` `PreToolUse`
  hooks through `needs_choice`; the matching `PostToolUse` →
  `ToolCompleted` recovers `waiting_choice` → `working` (same recovery
  path that already existed for `waiting_input`). Carries through to
  the notifier (still wakes you), webhook sink (`default_on_states`
  includes both; tag `"needs choice"`, glyph `?`), dashboard
  `/metrics` (counted as its own bucket), the reconciler stuck-state
  sweeper (uses the same `stuck_waiting_timeout`), and the `tend
  watch` TUI (`LightYellow` next to `WaitingInput`'s `Yellow`). See
  PROTOCOL.md "v1 → v2" for the wire-format delta.
- **`tend attend`** (alias `go`) — jump straight to the agent that needs
  you. The daemon already knows which agents are blocked on a human
  (`WaitingInput` / `WaitingChoice` / `Error`); this turns that into one
  action. A bare `tend attend` focuses the pane that's been blocked
  longest (oldest `state_entered_at`); `--cycle` rotates to the next
  blocked pane *after* the current one in `session:window.pane` order,
  wrapping — meant to be bound to a tmux key
  (`bind-key a run-shell "tend attend --cycle"`) so you can tab through
  everything waiting on you. `--list` prints the ranked queue (glyph,
  location, kind, how long blocked, last-prompt snippet) without jumping.
  Reuses the same `jump_to_pane` machinery as the `tend watch` Enter
  action, so the tmux/zellij and inside/outside-multiplexer cases are
  handled identically; agents with no pane are skipped (nothing to focus).
  No protocol change — it's a pure CLI consumer of the existing
  `snapshot` query.
- **`tend watch` quick actions** — the picker is no longer read-only.
  Four new keybindings act on the currently-selected row:
  - `c` — copy the agent's last prompt to the system clipboard
    (`pbcopy` / `wl-copy` / `xclip` in order; falls back to a
    `/tmp/tend-clip-<ts>.txt` dump with a hint when none are
    available).
  - Capital `K` — kill the pane via `tmux kill-pane -t <pane_id>`,
    behind a y/N confirm popup. Shift is required so a fat-fingered
    `k` (which moves the cursor up) can't blow up a pane.
  - Capital `R` — abort the agent's current turn by sending Ctrl-C
    to the pane, also behind a confirm popup. Documented as "abort
    current turn" rather than "restart" because we don't reliably
    know the original launch command across the Claude / Codex /
    Gemini wrappers.
  - `?` — toggle a help overlay listing every binding (existing +
    new). The default footer also gains a `?  help` hint so the
    overlay is discoverable.

  Confirm popups default to "No" (only `y` / `Y` / Enter accept;
  Esc / Tab / arrows / any other key cancels). Action results land
  in a transient ~2 s footer hint (`✔ killed pane main:2.0` /
  `✗ kill-pane failed: …` / `✔ copied prompt via pbcopy`). Disabled
  actions (e.g. `K` on a paneless row, `c` on a row with no last
  prompt) surface a one-line "not applicable" hint instead of
  silently doing nothing.

- **Slack/Discord webhook sink** for state-transition push
  notifications. New `[sinks.webhook]` config table with
  `enabled` / `endpoint` / `endpoint_env` / `flavor` / `on_states`
  / `rate_limit_secs` keys. Defaults forward only `WaitingInput`
  and `Error` transitions — most agent transitions are routine
  `Idle ↔ Working` and would spam. Auto-detects Slack
  (`hooks.slack.com` → `{"text": "..."}`) and Discord
  (`discord.com/api/webhooks` → `{"content": "..."}`) from the
  URL; falls back to a generic flavor that posts the full
  `Transition` JSON. Per-`(kind, session_id, state)` in-task
  rate-limit (default 60s) prevents flapping permission loops
  from paging the operator 30 times a minute. Best-effort by
  design — failed POSTs log at WARN and drop, no on-disk queue,
  no retry backoff. The webhook URL is the secret on Slack and
  Discord, so prefer `endpoint_env` over inline TOML.
- **`tend logs`** — tail tendd's stdout/stderr without remembering
  `/tmp/tendd.log` and `/tmp/tendd.err`. Default streams the last 30
  lines of both files (configurable via `-n/--lines`) then follows
  `tail -f`-style until Ctrl-C. Flags: `-N/--no-follow` for one-shot
  output, `--err-only` to skip the stdout log, and `--filter <substr>`
  for case-insensitive substring filtering. Lines containing `ERROR`
  or `panic` render red, `WARN` yellow, when stdout is a TTY (honors
  `NO_COLOR`). On Linux hosts where the systemd user unit handles
  tendd — and so logs go to journald rather than `/tmp` — falls back
  to `journalctl --user -u tendd`, printing the exact command in the
  header so users can run it themselves.
- **`tend upgrade`** — one-command source-build update flow.
  Walks up from the cwd to find the tend source repo, then runs
  `git pull` → `cargo install --path crates/tendd --locked --force`
  → `cargo install --path crates/tend-cli --locked --force` →
  daemon restart (`launchctl kickstart -k` on macOS,
  `systemctl --user restart tendd` on Linux, falling back to
  `pkill -USR1` and a `nohup` respawn) → IPC socket probe to
  verify the new daemon is responsive. Flags: `--no-pull` builds
  from the current HEAD, `--no-restart` skips touching the daemon,
  `--dry-run` prints the plan without doing anything.

### Fixed

- **`tend watch`'s `c` (copy prompt) action now works in headless
  / remote / tmux sessions.** Previously the priority list
  (`pbcopy` → `wl-copy` → `xclip`) treated `xclip` as viable
  whenever the binary was on PATH — which surfaced
  `xclip exited with 1` on SSH hosts where `$DISPLAY` is unset.
  Two changes:
  - **Priority list now leads with `tmux load-buffer`** when
    `$TMUX` is set. Lands the prompt in tmux's paste buffer
    (`prefix + ]`); on tmux 3.2+ with `set -g set-clipboard on`
    it also forwards via OSC 52 to the host terminal's clipboard
    — single backend covers most of the "remote dev over SSH"
    case.
  - **Pre-flight env checks + cascade on failure**: `wl-copy`
    requires `$WAYLAND_DISPLAY`, `xclip` / `xsel` require
    `$DISPLAY`. If any backend fails (NotFound or Failed) we move
    to the next one instead of surfacing the failure. The
    `/tmp/tend-clip-<ts>.txt` fallback at the bottom is the
    safety net.
  - Added `xsel` as another X11 candidate for users who don't
    install xclip.
- **`tend watch` no longer redraws every row on every transition.**
  v0.5.0's push-based subscribe was only used as a "wake" signal:
  each Transition triggered a fresh `client.snapshot()` call and the
  watch replaced its entire agent list. Even though only one row had
  changed on the daemon side, every row's STATE / LAST PROMPT /
  model / cost values were rewritten — visually indistinguishable
  from constant churn. The user perceived this as "all columns
  updating even when nothing should be changing".

  `RefreshOutcome` is now an enum: `Full(FullRefresh)` for the
  periodic 5 s sync (and the priming wake from `run`), and
  `SingleAgent(Agent)` for push deliveries. The subscribe arm in
  `refresh_task` ships the `Transition.agent` payload directly via
  `SingleAgent` instead of triggering a snapshot. `apply_outcome`
  finds the matching `(kind, session_id)` row and replaces just
  that one entry — every other row keeps its prior bytes. New rows
  whose `session_id` we haven't seen are appended; the next `Full`
  tick handles sort order. The fallback poll still catches up after
  `Lagged` drops on the broadcast.
- **STATE no longer gets stuck on `Starting` (cyan) for agents whose
  first event doesn't carry an explicit transition.** v0.5.0
  introduced row creation via `or_insert_with(Agent::new)` in
  `Store::apply` — a fresh row defaults to `state = Starting` and
  most events flip it explicitly (`Started → Idle`,
  `PromptSubmitted → Working`, etc.), but `Heartbeat`,
  `ToolCompleted`, and (occasionally) `RateLimited` carry only side-
  effect data with no transition. If one of those was the *first*
  event for a session — most commonly Claude's statusLine
  Heartbeat landing on a synthetic discovery placeholder — the row
  stayed cyan indefinitely. `mutate_for_event` now ends with a
  catch-all: any event for a `Starting` agent promotes to `Idle`.
  Synthetic placeholders that have *never* received a hook event
  remain `Starting` (the catch-all only fires once an event lands)
  and explicit transitions (Working/WaitingInput/Error/Stopped)
  still win because they leave the state non-`Starting` before the
  catch-all runs.


- **`tend watch` no longer flickers the STATE column through
  `Starting` for steady-state rows.** With v0.5.0's push-based
  `Subscribe`, every transition triggers a fresh snapshot fetch; if
  any of those snapshots momentarily contained a `Starting`
  placeholder for an `(kind, session_id)` we already knew was in a
  steady state (`Working` / `Idle` / `WaitingInput` / `Error` /
  `Stopped`), the row briefly repainted cyan before settling back.
  `apply_outcome` now keeps the previously-known steady state for
  rows where the snapshot's `Starting` would otherwise overwrite
  one — brand-new rows still come through as `Starting`, and real
  daemon-driven transitions still propagate.

- **STATE column now reads `WaitingInput` while a Claude
  `AskUserQuestion` menu is open**, not `Working`. The Claude
  adapter routes `PreToolUse` for known user-blocking tools
  (`AskUserQuestion`, `ExitPlanMode`) through
  `NotificationFired { NeedsInput }` instead of `ToolStarted`, so
  the row turns yellow while the operator is being asked something.
  The matching `PostToolUse` lands as `ToolCompleted` and the
  state machine flips back (see below).
- **Tool activity recovers a row from `WaitingInput`** instead of
  leaving it stuck. `mutate_for_event` now flips
  `WaitingInput → Working` on either `ToolStarted` (Codex resuming
  after a permission grant — the next tool fires) or
  `ToolCompleted` (the matching post-hook for the
  `AskUserQuestion` case above). Auto-recovers Codex's
  permission-grant gap without needing the timeout sweep.
  `Error` state is preserved through `ToolStarted` so a real
  failure isn't masked.

- **`tend watch` paints its first frame instantly** instead of
  blocking on the priming snapshot (~50–100 ms tmux + IPC) and the
  v0.5.0 streaming-subscribe ack (~5 ms). Reordered `run()` to draw
  the empty table scaffold immediately after terminal setup and
  defer both compute_refresh and `subscribe()` to the background
  refresh task, with an immediate wake to force the first real
  refresh. The total time-to-data is unchanged; the perceived popup
  latency drops from "blank for ~80 ms then content" to "scaffold
  instant, rows fill in within ~80 ms".

### Added

- **`tend doctor`** — end-to-end diagnostic command. Answers "is tend
  working correctly?" without making the user know paths or
  service-manager incantations. Six checks render as cliclack-styled
  lines with `✔ / ✗ / ⚠` glyphs and actionable hints: tendd IPC
  responsiveness (1.5 s timeout), service-manager loaded state
  (`launchctl print` on macOS, `systemctl --user is-active` on
  Linux), unit/plist file present on disk, per-agent hook entry in
  Claude/Codex/Gemini settings, tmux marker blocks (popup +
  statusline) in `~/.tmux.conf`, and recent ERROR/panic lines in
  `/tmp/tendd.err`. Exits 0 regardless of failures so it composes in
  scripts; the summary footer counts issues and points at
  `tend init` / `tend upgrade`.
- **`stuck-WaitingInput` sweep** (Codex permission-grant recovery).
  New config knob `[reconciler] stuck_waiting_timeout_secs` with
  the same shape as `stuck_working_timeout_secs`. Specifically
  fixes Codex's hook-surface gap: `permission_request` flips a row
  to `WaitingInput`, the user grants permission, Codex resumes —
  but Codex never fires another hook, so the row stays yellow
  indefinitely. With `stuck_waiting_timeout_secs = 600` the
  reconciler recovers it after 10 min of inactivity. Default `0`
  (disabled).
- `Store::mark_stuck_idle` was generalized to
  `mark_stuck_idle_from(state, threshold)` so the reconciler runs
  one pass for `Working` and another for `WaitingInput`, with
  independent thresholds. `Reconciler::with_stuck_waiting_timeout()`
  is the matching builder method.

## [0.5.0] - 2026-05-04

### Added

- **`tend watch` is now push-based** instead of polling. New
  streaming `Subscribe` IPC RPC: client opens a long-lived unix-
  socket connection, daemon writes one JSON-encoded `Transition` per
  state change. The TUI's background refresh task races the
  subscription stream against a much slower fallback poll
  (`STREAMING_FALLBACK_INTERVAL = 5s`, was 500 ms unconditionally).
  State changes now hit the screen in ~milliseconds; idle CPU drops
  to effectively zero. The fallback poll handles `Lagged` drops on
  the broadcast and reconnects after daemon restarts. Falls back
  cleanly to historical 500 ms polling against an old daemon that
  doesn't speak the streaming variant.
- **`Reconciler` stuck-Working sweep**: new
  `[reconciler] stuck_working_timeout_secs = N` config (default `0`,
  disabled). When non-zero, every reconciler tick auto-flips agents
  whose `state == Working` and whose `last_activity_at` is older
  than the threshold to `Idle`. Insurance against missed
  `Stop`/`TurnStopped` hook firings — without it a single dropped
  hook would leave a row glowing green forever. Each flip emits a
  synthetic `Transition` so subscribed `tend watch` instances see
  the correction live. Off by default to preserve the historical
  "state changes only on explicit events" guarantee; opt-in to a
  reasonable value (`300` for 5 min) for interactive use.

### Changed

- `Transition` (was `Serialize`-only) is now also `Deserialize`. The
  type is on the IPC wire as a result of the streaming subscribe
  RPC. In-process consumers (sinks, notifier) are unaffected.
- `lib::Client::subscribe()` (new method) returns `TransitionStream`,
  a small async handle whose `recv()` yields the next `Transition`.

## [0.4.5] - 2026-05-02

### Fixed

- **`tend init` no longer hits `Bootstrap failed: 5: Input/output
  error` on re-run against an already-installed launchd agent.**
  Two changes:
  - `launchctl bootstrap` immediately after `bootout` raced launchd's
    teardown — the previous agent's state wasn't fully reaped before
    we tried to re-register, and launchd returned EIO. Added a
    1500 ms sleep between bootout and bootstrap. The fresh-install
    path (no prior bootout) doesn't hit the sleep at all.
  - Fast-path skip when the agent is already loaded (`launchctl
    print` succeeds): just `kickstart -k` to pick up any binary path
    changes and return. Avoids the teardown-then-rebuild cycle on
    every `tend init` re-run, and side-steps the EIO race entirely
    for the common idempotent case. Reported by a user re-running
    the wizard on a machine where v0.4.2 had already wired the
    plist.

## [0.4.4] - 2026-05-02

### Fixed

- **`tend init` no longer races the service manager's spawn** — the
  `--start-daemon` action is now suppressed when `tendd-systemd` or
  `tendd-launchd` is in the plan. Previously both fired on every
  install and the wizard's direct `nohup tendd &` won the socket-bind
  race against the manager's child, producing an orphan tendd that
  *worked* immediately but wasn't supervised — `pkill -9 tendd` left
  it gone with no auto-restart, and `launchctl print` showed
  `active count = 0 / state = spawn scheduled`. The shellrc-only path
  (where no real manager owns the lifecycle) still gets the
  start-daemon action so `tend init` leaves tendd responsive in the
  same session.
- **Pre-flight label** — `tendd already running` rendered with a `·`
  bullet even when tendd was *not* running, which read as a
  contradiction. Replaced with state-dependent text:
  `✔ tendd responding` vs `· tendd not running (will be started on apply)`.

## [0.4.3] - 2026-04-30

### Fixed

- **`tend init` daemon-liveness check now probes the IPC socket
  instead of `pgrep`** (#20). — both pre-flight ("tendd already running"
  green tick) and the `--start-daemon` action's "is it already up?"
  short-circuit. The pgrep approach was misleading after a v0.4.0
  incident where a stale tendd pid lingered with its socket gone:
  pgrep said "running", we skipped the spawn, and the user's next
  `tend status` still failed with `daemon not reachable`. Socket-
  connect captures the only thing that actually matters — "is the
  daemon answering" — and a true cold-start errors in microseconds.
- **Replaced the static 300 ms post-spawn sleep with bounded
  polling** (3 s timeout, 20 ms interval). Slow VMs / CI runners
  used to race tendd's socket bind and surface a misleading "tendd
  not responding" warning right after a successful spawn; the poll
  loop adapts.
- **`locate_tendd` (macOS launchd plist) now also checks
  `/opt/homebrew/bin/tendd` and `/usr/local/bin/tendd`** so a
  brew-installed tendd lands at the correct path on first install.
  Cargo path stays first.

### Internal

- New `init::util` module deduplicates `uid_string()` (was in both
  `detect.rs` and `files/launchd.rs`) and hosts the new
  `default_tendd_socket()` / `tendd_responsive()` /
  `wait_for_tendd()` helpers. Six new unit tests cover the polling
  helper end-to-end against a real `UnixListener`.

## [0.4.2] - 2026-04-30

### Added

- **`tendd-launchd` component** (#19). — macOS auto-start parity with the
  Linux `tendd-systemd` component. `tend init` writes
  `~/Library/LaunchAgents/dev.open330.tendd.plist`, then runs
  `launchctl bootstrap gui/<uid>` + `kickstart -k` so the agent is
  loaded immediately and re-launched on every login. Uninstall does
  the inverse (`launchctl bootout` + plist removal). Resolved through
  the standard marker-block / outcome flow, so dry-run + uninstall
  work the same as everywhere else.
- **`tendd-shellrc` component** — cross-platform fallback for hosts
  with no service manager (containers, BSD, WSL1, minimal Linux,
  CI sandboxes). Appends a `# >>> tend managed (tendd-shellrc) >>>`
  block to the user's primary shell rc (auto-detected from `$SHELL`
  → `~/.zshrc` for zsh, `~/.bashrc` for bash, fish config dir for
  fish, `~/.profile` otherwise) that lazy-starts `tendd` from the
  next interactive shell.
- **`--start-daemon` flag (default `true`)** — at the end of `tend
  init`, if `tendd` isn't already running, spawn it detached. Closes
  the gap reported on macOS where the wizard finished cleanly but
  `tend status` / `tend watch` failed because the daemon had never
  been started. Override with `--start-daemon=false` for dotfile
  bootstraps that prefer to manage the daemon out-of-band.

### Changed

- **Smart daemon-manager selection.** `Preset::Standard` /
  `Preset::Full` now pick exactly one daemon-manager component
  (`tendd-systemd` / `tendd-launchd` / `tendd-shellrc`) based on the
  host OS, and the wizard's multi-select hides the OS-irrelevant
  candidates (no more "tendd: systemd user service" option on
  macOS). `Detection::recommended_daemon_manager()` further degrades
  to `tendd-shellrc` when systemctl/launchctl is missing on a host
  that would normally support them — the `Preset::Standard` ⇒
  working install invariant holds even in stripped-down envs.

## [0.4.1] - 2026-04-30

### Fixed

- **Critical: `tend init` no longer kills running tmux sessions** (#18). The
  v0.4.0 post-apply verification step shelled out to
  `tmux -f <conf> start-server \; kill-server` to syntax-check the
  edited `~/.tmux.conf`. The `-f` flag only scopes the config file —
  the command still attached to the user's *default* tmux socket and
  the trailing `kill-server` killed every running session on the box.
  The check has been removed entirely; the modest upside (parse
  validation after a write we control end-to-end) was not worth the
  catastrophic blast radius. Users see the diff in the review step
  before apply, and `tmux source-file` surfaces any error when it
  runs. The "tmux config syntax check" line in the final summary is
  gone too.

## [0.4.0] - 2026-04-30

### Added

- **`tend init` install wizard** (#17). Interactive (cliclack-styled flow:
  pre-flight → multi-select → review → apply → verify) and
  non-interactive (`--preset {minimal,standard,full}`, `--yes`,
  `--component`, `--no <id>`, `--dry-run`, `--uninstall`) entry points
  cover both the "first install" and "in CI / dotfile bootstrap" cases.
  Components: tmux popup + status-line, Claude / Codex / Gemini hook
  merge, `tendd` systemd user service, web dashboard token. Each
  component owns a `# >>> tend managed (id) >>>` marker block (or a
  command-prefix match in JSON / TOML), so `--uninstall` is a clean
  surgical reverse rather than a delete-all. Auto-detects existing
  agent configs and pre-checks the matching components in the picker.
  Backups land at `<file>.tend-backup-<unix_ts>` before any write.
  Companion `scripts/install.sh` is a 30-line `curl | sh` bootstrap
  that hands off to `tend init`, so all real install logic stays in
  one auditable place.

## [0.3.2] - 2026-04-30

### Added

- **Web dashboard `LIMITS` column** (#16). Brings the dashboard to
  parity with the CLI `tend watch` rate-limit rendering shipped in
  v0.3.1. The data was already on `/api/agents` — only the frontend
  was missing. Three render states matching the CLI:
  - red `⛔ 5h in 2h 14m` — currently capped (with tooltip surfacing
    `last_notification` so hover shows the upstream message).
  - yellow `5h 84%` — utilisation ≥ 80% on either window.
  - dim `5h 31%` / `—` — non-warning utilisation / no data.
- JS helpers (`isCurrentlyCapped`, `scopePrefix`, `formatRelativeUntil`)
  mirror the Rust renderer 1:1 so behaviour drift between the two
  surfaces stays trivially portable.

## [0.3.1] - 2026-04-30

### Added

- **Claude Code rate-limit detection** in `tend watch` (#15). Three-layer
  signal pipeline:
  - **Statusline `rate_limits` JSON** (primary, official): parses
    `rate_limits.{five_hour,seven_day}.{used_percentage,resets_at}` from
    Claude Code 2.1.80+'s documented statusline schema. Plumbs both
    windows' percentage + reset times through `Heartbeat` onto the
    agent row.
  - **`StopFailure` hook** (mid-turn 429s): new
    `tend hook claude --event stop_failure` entrypoint.
    `error == "rate_limit"` emits the new `AgentEvent::RateLimited`;
    other error kinds (auth, billing, server) flip the row to `Error`
    with the upstream message.
  - **Transcript fallback** (older Claude Code, sub-agent caps): scans
    the JSONL tail for `error:"rate_limit"` + `apiErrorStatus:429`
    markers on synthetic assistant entries, plus the legacy
    `"You've hit your limit"` / `"Claude usage limit reached"`
    `tool_result` form. Two-tracker walk so a normal turn after a
    `continue` correctly clears the cap signal.
- New `limits` column for `[watch] columns`. Renders three states:
  red `⛔ 5h in 2h 14m` cap badge (rate-limit active), yellow
  `5h 84%` warning (≥80% utilisation), default-or-dim
  utilisation/empty fallback. Uses relative-time formatting — no
  syscall, no locale dependency, no UTC fallback ambiguity.
- New detail-line placeholders: `{rate_limit}` (mirrors the column,
  human-readable), `{rate_limit_resets_at}` (RFC 3339, machine-
  readable), `{rate_limit_scope}` (`5h` / `7d` / `unknown` / `-`).
- `RateLimitScope` and `RateLimitSource` enums on the public API.
  `Agent` gains `rate_limit_5h_pct`, `rate_limit_5h_resets_at`,
  `rate_limit_7d_pct`, `rate_limit_7d_resets_at`, `rate_limited_until`,
  `rate_limit_scope`, `rate_limit_source`. `AgentEvent::RateLimited`
  is a new variant; `AgentEvent::Heartbeat` gains optional rate-limit
  fields. All additions are serde-additive — old peers and on-disk
  `state.json` keep loading without a `STATE_SCHEMA_VERSION` bump.

### Changed

- `apply_heartbeat` now derives a soft cap when statusline utilisation
  hits 100% on either window, and auto-clears it the moment the next
  heartbeat reports utilisation back below saturation. Hard caps
  (`StopFailure` / `Transcript`) persist until the next `Started` or
  a successful `TurnStopped` (a successful turn is empirical proof
  the cap isn't blocking).
- `TurnStopped` with a captured response now lifts the row out of
  `Error` state and clears any active cap. Previously a transient
  429 followed by a successful retry left the row stuck red until a
  full session restart.

## [0.3.0] - 2026-04-29

First **beta** release. Pan-agent observability across Claude Code,
Codex, and Gemini CLI is feature-complete; APIs are stabilizing but
minor breaking changes are still possible until 1.0. opencode
integration deferred — see [#14](https://github.com/Open330/tend/issues/14).

### Added

- `tracing::instrument` + structured `debug!`/`trace!` events on hot paths
  (`Store::apply`, snapshot writes, reconciler ticks, IPC handlers, SSE
  fanout). All fields are structured (no `format!` in hot paths).
- `GET /api/metrics` JSON endpoint exposing agent counts, event/snapshot/
  reconcile counters, and SSE subscriber count. Lock-free atomics in
  `AppState`. Reuses the existing dashboard auth middleware. JSON shape
  unstable until 1.0; `#[doc(hidden)]` at the crate root.
- `events_received_per_sec_1m` deliberately omitted from the metrics
  payload — accurate 1-minute rates need a ring buffer; operators can
  compute rates from successive scrapes instead.
- **Zellij CLI baseline** (`feat/zellij` branch). tend now runs against
  zellij as a first-class host alongside tmux. The CLI baseline (no
  plugin install required) supports `tend status`, `tend watch`,
  `tend hook`, `tend recap`, and Enter-to-jump via
  `zellij action focus-pane-with-id`. Pane-classification discovery,
  live pane preview, and hook ancestry walks are gated off via
  `BackendCaps` until the WASM plugin lands in `feat/zellij-plugin`.
- **`PaneBackend` trait + `Arc<dyn>` plumbing.** `crate::backend` now
  hosts `PaneBackend`, `BackendCaps`, `HostKind`, `TmuxBackend`,
  `ZellijBackend`, and a `default_backend()` constructor. Reconciler,
  discovery, hook ancestry, watch refresh + live capture, daemon
  enrichment, and the read-side CLI commands all consult the shared
  backend instead of `crate::tmux::*` directly. `Arc<dyn PaneBackend>`
  is itself a `PaneBackend` so the daemon constructs one at startup
  and threads `.clone()`s without juggling lifetimes.
- **`TEND_HOST=tmux|zellij`** env override. Wins over auto-detect from
  `$ZELLIJ` / `$TMUX` for nested-multiplexer setups.
- **Hook adapter reads `$ZELLIJ_PANE_ID`** in addition to `$TMUX_PANE`.
  Ancestry walk consults `caps().pane_pid_map` and skips on hosts
  where the lookup is structurally unsupported.
- **`examples/tend.zellij.kdl`** layout starter for zellij users.
- `tend watch` preview popup gains a content-axis toggle (`c`): flip
  between the agent's last prompt + last response and a live snapshot
  of the tmux pane itself, captured via `tmux capture-pane -ep` and
  rendered with ANSI colors preserved through `ansi-to-tui`. Same
  shape as tmux's `prefix + s` choose-tree preview. Re-captures on
  every refresh tick (debounced to ≤2 Hz) while the preview stays
  open. Geometry (popup ↔ fullscreen, `f`) and content (prompt ↔ live
  pane, `c`) are independent axes — both compose freely.
- `[watch.preview] default_content` config knob picks the overlay's
  first-paint shape: `"live_pane"` (default) or `"prompt_response"`.
  `c` still toggles in either direction at runtime regardless of the
  default. The flipped default lines `tend watch` up with tmux's
  `prefix + s` first-impression — operators primarily using tend as
  a session picker get the same instant visual context.
- `tend::tmux::capture_pane(pane_id)` — minimal wrapper around
  `tmux capture-pane -ep -t <pane>` for callers that need the live
  pane contents with ANSI escapes intact.

### Changed

- `tend watch` preview now opens straight into the live pane view
  instead of the prompt/response text view. The text view remains a
  one-keystroke toggle (`c`) away, and `[watch.preview]
  default_content = "prompt_response"` opts back into the previous
  default for users on text-focused workflows.
- Tighten public API surface for the upcoming beta. Internal task
  wiring (`Snapshotter`, `Reconciler`, discovery helpers) is now
  `#[doc(hidden)]` — still callable from the workspace bins, but
  excluded from rustdoc and treated as semver-exempt. The stable
  surface is `Config`, `Error`, `Agent`, `Store`/`SharedStore`,
  `Transition`, `ReconcileReport`, `PromptRecord`, `PromptHistory`,
  `HistoryEntry`, `AgentEvent`/`AgentId`/`AgentKind`/`AgentState`,
  `NotificationLevel`, plus the `PaneBackend`/`HostKind` family.
  `PROTOCOL_VERSION` / `HISTORY_SCHEMA_VERSION` / `STATE_SCHEMA_VERSION`
  remain pub but are documented as unstable wire formats.
- `Config::load` now validates dashboard bind / token / sink endpoint
  rules at load time and emits a clear error instead of crashing later
  during daemon startup. Dashboard-specific rules are gated behind a
  `validate_for_daemon()` so CLI commands like `tend watch` and
  `tend status` are unaffected by daemon-only misconfiguration.
- `[watch] columns` / `widths` / `[watch.detail] template` placeholders
  emit a `tracing::warn!` when unknown keys are encountered, instead
  of silently dropping them at render time.
- README and CLI now reflect that opencode integration is deferred —
  the four-adapter claim was inaccurate. Existing three-adapter coverage
  (Claude Code, Codex, Gemini CLI) is unchanged.

### Removed

- `reconcile::TmuxLiveness` (back-compat shim with no remaining
  callers). Backends are themselves `LivenessSource` via a blanket
  impl on `PaneBackend`.

## [0.2.0] - 2026-04-28

### Added

- Event-driven snapshot of the agent registry to
  `$XDG_DATA_HOME/tend/state.json`. `Store::apply` (plus `gc` /
  `reconcile`) wakes a writer task via `tokio::sync::Notify`; the
  writer debounces (default 200 ms) and writes via temp-file +
  atomic rename + parent-dir fsync. Idle daemons produce zero disk
  traffic; bursts collapse into one write. Configurable via
  `[state]` (`enabled` / `path` / `debounce_ms`).
- Restart rehydrate is layered: `state.json` hydrates first, then
  `enrich_from_history` replays the most recent `prompts.ndjson`
  entry for any pane the snapshot missed (real `session_id` +
  `last_prompt` recovered without waiting for a fresh hook), and
  finally discovery synthesizes placeholders for whatever's left.
  Synthetics are now the fallback, not the primary mechanism.
- `[watch] hide_paneless = true` (default): hide agents that aren't
  bound to a tmux pane from `tend watch`. They're not actionable
  anyway (`Enter` is a no-op), so the picker stays focused; the
  footer surfaces a `+N paneless` count so the rows aren't lost.
  `tend watch --include-paneless` flips the filter for one
  invocation without editing config.
- IPC handler drain on shutdown. `Server::run` tracks handlers on a
  `JoinSet` and drains them with a 5 s bounded timeout before
  returning, so `Store::apply` calls landing during shutdown make
  it into the snapshotter's final flush. The snapshotter listens on
  a dedicated channel so it's the literal last task to die.

### Changed

- `state.json` and `prompts.ndjson` are chmod 0600 — same posture as
  the IPC socket, since both files carry user prompts/responses.
  Tempfiles inherit the mode through `rename(2)`.
- `Server::run` shutdown path now drains in-flight handlers before
  unlinking the socket. The previous behavior was fire-and-forget,
  which left a small lost-update window when an ingest landed mid-
  shutdown.

## [0.1.0] - 2026-04-26

First tagged release. End-to-end agent observability for tmux: a daemon
(`tendd`) ingests hook events from Claude Code, Codex, and Gemini CLI and
surfaces state via a CLI (`tend status`), a tmux status-line one-liner, a
fullscreen TUI dashboard (`tend watch`), an opt-in HTTP/SSE web dashboard,
and opt-in desktop notifications. 92 tests green.

### Added

- Single `tend` library + two binaries (`tendd`, `tend-cli` shipping the
  `tend` binary). Versioned wire protocol over a 0600 unix socket.
- Hook adapters for Claude Code, OpenAI Codex, and Google Gemini CLI.
  opencode is deferred (SSE / TS-plugin path, not shell-hook).
- Web dashboard via `tendd --dashboard`: read-only HTTP UI with
  `/api/health`, `/api/agents`, `/api/panes`, plus a live SSE stream at
  `/api/events` (snapshot + transition + lagged events). Embedded
  HTML/JS/CSS via `rust-embed`. Loopback-only by default; non-loopback
  binds require both `allow_public = true` and a non-empty bearer token,
  enforced once at startup. Constant-time token comparison via `subtle`.
- Multi-socket tmux pane scanner — discovers every running tmux server
  under `$TMUX_TMPDIR` / `/tmp/tmux-$UID/` (1 s per-socket timeout) and
  folds results into a single `ScanResult` with per-socket error
  isolation. TTL-cached (`PaneCache`) so HTTP handlers don't re-fork
  tmux per request.
- `docs/DASHBOARD.md` — operator's guide for the web dashboard
  (binding, auth, deploy patterns).
- `tend status` — session-aware, deduped, ANSI-colored table; honors
  `NO_COLOR`.
- `tend watch` — fullscreen ratatui TUI at 2 Hz. Lists tracked agents
  on top and untracked tmux panes below; `Enter` jumps to the selected
  pane via `tmux select-pane` + `switch-client`, or `tmux attach-session`
  when launched from a bare shell. Drop-in replacement for `prefix + s`.
- `tend watch` configurable columns and widths via `[watch]` /
  `[watch.widths]` in `config.toml`. Default order leads with the last
  prompt; `model` / `ctx` / `cost` are opt-in.
- `tend status-line --pane` — tmux `status-right` one-liner, scoped to
  `$TMUX_PANE` by default.
- `tend hook claude-statusline --forward CMD` — tees Claude's status-line
  JSON to tend and a downstream tool (e.g. `ccstatusline`) so users can
  stack both.
- `tend recap` — show the last prompt for a given pane.
- `tend sync` and automatic backfill on `tendd` startup — scans
  `tmux list-panes` for known agent CLIs and registers synthetic
  entries, so a daemon restart doesn't blank out live agents. Toggle
  via `[discovery] enabled = ...`.
- Desktop notifications on `*→WaitingInput`, `*→Error`, and
  `Working→Stopped` transitions. libnotify on Linux, NSUserNotification
  on macOS, WinRT toast on Windows. Opt-in via `[notifier]`.
- Korean README translation (`README.ko.md`).
- Example wiring: `examples/tendd.service` (systemd user unit),
  `examples/tend.tmux.conf`, `examples/claude-settings.json`,
  `examples/claude-settings-with-ccstatusline.json`.
- CI: rustfmt, clippy `-D warnings`, workspace tests on Linux + macOS,
  MSRV 1.88 check, and `cargo-deny`.

### Changed

- Workspace consolidated from 5 crates (`tend-core`, `-runtime`,
  `-adapters`, `tendd`, `tend`) into a single `tend` lib plus the two
  binaries. No public API or wire-protocol changes — the prior split
  was internal scaffolding.
- `TRANSITION_CHANNEL_CAPACITY` raised 64 → 256 to give long-lived SSE
  subscribers headroom against pane-burst events.
- Workspace leans on `strum` for enum derives and `RUST_LOG` for log
  filtering; redundant config knobs removed.
- `tend watch` now includes untracked tmux panes alongside tracked
  agents in the same selectable table.
- README refreshed with a hero animation, an agents-first quickstart
  block, the live demo GIF, and a tmux-popup recipe (`prefix + s`
  launches `tend watch`).
- Demo tape reordered to `status → switch → status-line` and runs the
  last two scenes inside a real tmux so `status-right` glyphs are
  legible.
- MSRV bumped to 1.88 (transitive `time-0.3.47` requirement).

### Fixed

- Friendlier client error when the daemon socket isn't reachable —
  no more raw `os error 111` (connection refused) leaking to users.
- `tend watch` jump-to-pane: 3-command tmux sequence resolves `pane_id`
  to `session:window.pane` before switching, so attach is robust across
  sessions and bare shells.
- `tend status` table alignment with ANSI color: restored
  `comfy-table` default features (`custom_styling`) so escapes are
  treated as zero-width.
- Hook ingest is best-effort — adapter or daemon hiccups never block
  the agent CLI's actual command from running.

[Unreleased]: https://github.com/Open330/tend/compare/v0.9.2...HEAD
[0.9.2]: https://github.com/Open330/tend/compare/v0.9.1...v0.9.2
[0.9.1]: https://github.com/Open330/tend/compare/v0.9.0...v0.9.1
[0.9.0]: https://github.com/Open330/tend/compare/v0.8.58...v0.9.0
[0.8.58]: https://github.com/Open330/tend/compare/v0.8.57...v0.8.58
[0.8.57]: https://github.com/Open330/tend/compare/v0.8.56...v0.8.57
[0.8.56]: https://github.com/Open330/tend/compare/v0.8.55...v0.8.56
[0.8.55]: https://github.com/Open330/tend/compare/v0.8.54...v0.8.55
[0.8.54]: https://github.com/Open330/tend/compare/v0.8.53...v0.8.54
[0.8.53]: https://github.com/Open330/tend/compare/v0.8.52...v0.8.53
[0.8.52]: https://github.com/Open330/tend/compare/v0.8.51...v0.8.52
[0.8.51]: https://github.com/Open330/tend/compare/v0.8.50...v0.8.51
[0.8.50]: https://github.com/Open330/tend/compare/v0.8.49...v0.8.50
[0.8.49]: https://github.com/Open330/tend/compare/v0.8.48...v0.8.49
[0.8.48]: https://github.com/Open330/tend/compare/v0.8.47...v0.8.48
[0.8.47]: https://github.com/Open330/tend/compare/v0.8.46...v0.8.47
[0.8.46]: https://github.com/Open330/tend/compare/v0.8.45...v0.8.46
[0.8.45]: https://github.com/Open330/tend/compare/v0.8.44...v0.8.45
[0.8.44]: https://github.com/Open330/tend/compare/v0.8.43...v0.8.44
[0.8.43]: https://github.com/Open330/tend/compare/v0.8.42...v0.8.43
[0.8.42]: https://github.com/Open330/tend/compare/v0.8.41...v0.8.42
[0.8.41]: https://github.com/Open330/tend/compare/v0.8.40...v0.8.41
[0.8.26]: https://github.com/Open330/tend/compare/v0.8.25...v0.8.26
[0.8.25]: https://github.com/Open330/tend/compare/v0.8.24...v0.8.25
[0.8.24]: https://github.com/Open330/tend/compare/v0.8.23...v0.8.24
[0.8.23]: https://github.com/Open330/tend/releases/tag/v0.8.23
[0.8.22]: https://github.com/Open330/tend/releases/tag/v0.8.22
[0.8.21]: https://github.com/Open330/tend/releases/tag/v0.8.21
[0.8.15]: https://github.com/Open330/tend/compare/v0.8.14...v0.8.15
[0.8.14]: https://github.com/Open330/tend/compare/v0.8.13...v0.8.14
[0.8.13]: https://github.com/Open330/tend/compare/v0.8.12...v0.8.13
[0.8.12]: https://github.com/Open330/tend/compare/v0.8.11...v0.8.12
[0.8.7]: https://github.com/Open330/tend/compare/v0.8.6...v0.8.7
[0.8.6]: https://github.com/Open330/tend/compare/v0.8.5...v0.8.6
[0.8.5]: https://github.com/Open330/tend/compare/v0.8.4...v0.8.5
[0.8.4]: https://github.com/Open330/tend/compare/v0.8.3...v0.8.4
[0.8.3]: https://github.com/Open330/tend/compare/v0.8.2...v0.8.3
[0.8.2]: https://github.com/Open330/tend/compare/v0.8.1...v0.8.2
[0.8.1]: https://github.com/Open330/tend/compare/v0.8.0...v0.8.1
[0.8.0]: https://github.com/Open330/tend/releases/tag/v0.8.0
[0.7.0]: https://github.com/Open330/tend/releases/tag/v0.7.0
[0.6.0]: https://github.com/Open330/tend/releases/tag/v0.6.0
[0.5.0]: https://github.com/Open330/tend/releases/tag/v0.5.0
[0.4.5]: https://github.com/Open330/tend/releases/tag/v0.4.5
[0.4.4]: https://github.com/Open330/tend/releases/tag/v0.4.4
[0.4.3]: https://github.com/Open330/tend/releases/tag/v0.4.3
[0.4.2]: https://github.com/Open330/tend/releases/tag/v0.4.2
[0.4.1]: https://github.com/Open330/tend/releases/tag/v0.4.1
[0.4.0]: https://github.com/Open330/tend/releases/tag/v0.4.0
[0.3.2]: https://github.com/Open330/tend/releases/tag/v0.3.2
[0.3.1]: https://github.com/Open330/tend/releases/tag/v0.3.1
[0.3.0]: https://github.com/Open330/tend/releases/tag/v0.3.0
[0.2.0]: https://github.com/Open330/tend/releases/tag/v0.2.0
[0.1.0]: https://github.com/Open330/tend/releases/tag/v0.1.0
