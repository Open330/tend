# Tend Chat

Status: prototype (`apps/tend-chat`). One conversation for the whole fleet,
for people who never open a terminal. References reviewed on 2026-12-10:
ChatGPT Dots (one primary agent plus specialist dots), Meta Muse (lives in
chats people already use, read/write permissions, watch the agent's
browser), Pickle (one chat, approval cards, status line, access log).

## Mental model

| The person sees | Underneath |
| --- | --- |
| **Tend**: the one you talk to; the main chat | the dashboard (device API) |
| **Computers** by name (`mini`, `mbp`) | Fleet hosts |
| **Helpers**: a blob with a handle (`@cache-warm`), a colour and a mood | one agent session (host + session id) |
| A helper's **thread** (sub chat) | follow-ups to, and output of, that session |
| **Screens** in a thread | pane capture; a browser still (see below) |

Rules of the one composer:

1. **Reply** on a helper's message (or open its thread) → that helper only.
2. **@handle** → the helpers named. **@everyone** → every helper that is
   free and not asking something (a bulk instruction must not become a
   waiting helper's answer).
3. Anything else → a **new task**: Tend asks *where* with one chip per
   online computer, then starts it.

The composer always shows who a message goes to before it is sent.
@handles are removed from the text the helper gets.

Moods (placeholder avatar, `TendBlob`): calm, working (livelier wobble,
eyes glance), needs you (hops, `!` badge), done (`^ ^`), sleeping, offline
(grey). The helper's colour comes from a stable hash of its id.

## What the prototype does

- Pairs like Tend for iPhone (`/auth/devices/*`, asks for `operate`); runs
  a demo fleet until paired (Restart Demo / Connect in the ✨ menu).
- Reads `GET /api/device/fleet` every 4 s; `FleetFeed` turns each change
  into messages: a helper finished (its last response, in the main chat),
  asks (orange question bubble, options as chips when the question lists
  them), started, lost its computer, left.
- Replies go out with `POST /api/device/followup` and show their delivery
  (sending → waiting until it's free → delivered / not sent + reason).
  Needs `[dashboard] allow_session_followup = true`; without it the chat
  says so on the message.
- New tasks: `GET /api/device/work-options` + `POST /api/device/work`
  (first approved project and pipeline for now; needs `allow_work_start`).
- Links in any message become cards: pull requests, artifacts
  (claude.ai/public, claudeusercontent, gists, PDFs), pictures, other pages
  (title and picture from LinkPresentation). A tap opens an in-app preview
  (WKWebView, nothing persisted) with "Open in Browser".
- A thread shows the helper's terminal now (`POST /api/device/capture`).

Build, test and snapshots: [apps/tend-chat/README.md](../../apps/tend-chat/README.md).

## Browser screens: what it takes

The fleet's agents drive browsers mostly through Playwright (scripts, the
Playwright MCP) and Chrome DevTools MCP, headless, on the agent's host. tend
has nothing that sees those browsers today: no screenshot in any route, no
CDP client. Options:

| | How | For | Against |
| --- | --- | --- | --- |
| **A. Agent posts a still** | a Tend MCP tool (`tend_share_screen {png_path, url, title}`) or CLI (`tend screen post`) stores the latest few stills per session in tendd's state dir; a device route `GET /api/device/screens?host&session_id` serves them | explicit; works with any browser tool; no new access to the browser | only when the agent remembers (prompt/skill) |
| **B. A hook posts it** | a PostToolUse hook on the screenshot tools (`browser_take_screenshot`, Playwright `screenshot`) forwards the file to A | automatic for the common tools; same storage and route as A | per-provider hook wiring; misses scripts that save elsewhere |
| **C. tendd pulls over CDP** | find a DevTools endpoint in the agent's process tree, `Page.captureScreenshot` / `Page.startScreencast` | live view, no agent cooperation | Playwright uses a pipe, not a port, by default; a CDP connection is full control of the browser (cookies, input): too much power for a viewer |

**Recommendation: A, then B.** Same storage and route; C stays out.
Guard rails, since a page can show secrets: off by default per host
(`[dashboard] share_screens`), only `operate` devices, PNG/JPEG only, size
cap (2 MB) and the last 5 per session, deleted with the session or after
24 h, an audit line per read. The chat already has the slot (`BrowserCard`:
address bar, age, the still); until then a paired device sees "Browser
stills aren't sent by tend yet."

## Artifacts and shared work: gaps

- Public artifact and gist links preview in place; **private** claude.ai
  artifacts show a sign-in page (the preview keeps no session, on purpose).
- Files an agent wrote on its computer (an HTML report, a PNG) have no
  device route. A read-only `GET /api/device/files?host&session_id&path`
  limited to the session's working directory, with the same guard rails as
  screens, would let a message's file paths become cards too.

## Next

1. Korean strings (String Catalog) and the design pass on the blob.
2. Questions with a request id answered through `/api/decisions/requests`
   (exact options), approval cards for provider permissions.
3. Screens A + B (tendd + MCP tool + device route), then files.
4. Push: "@storage-migration needs you" from the dashboard's push channel.
5. Keep the conversation across launches (a local store per dashboard).

## Scenarios walked (0.3.0)

| Scenario | Gap found | Change |
| --- | --- | --- |
| Open the app in the morning | The chat started over on every launch; a dozen reports arrived at once | The conversation is kept per dashboard (Application Support, last 400 messages, helpers as last seen). On reopening, only what changed meanwhile arrives, under a "While you were away" line. |
| First look at a busy fleet | Every finished helper's report landed in the main chat | Results stay in their threads; Tend lists who finished in one card. Questions still come one by one. Three or more results in one look are gathered the same way. |
| A long report | One report could fill the screen | The main chat shows its first six lines with "Show more"; the thread shows it all. |
| Start a new task | The first approved project was used without asking | After the computer, Tend asks which project when there are several. |
| A reply fails | A red line and nothing to do | "Try Again" sends it again to the helpers it missed; replies cut off by closing the app are marked failed, not left "Sending…". |
| A notification | Tapping it only opened the app | It opens that helper's thread. |
| Korean titles and nicknames | Handles came out "claude", "claude-2" | Handles keep letters of any script ("스토리지-이전"); @mentions match them; letter avatars use the first consonant (ㅅ). |
| Korean speakers | English only | String catalog with Korean; Settings → Language (System, English, 한국어); the demo fleet speaks Korean too. |

Still open: stopping a helper and starting one with a chosen pipeline (needs device routes), finding a helper that has left (search over kept threads), and pushes while the app is closed.

## Performance (0.3.0)

`Tend Chat --bench-chat` keeps the main chat in a window for six seconds and reports avatar frames painted a second and the app's CPU. Before: 480 frames/s, 46 % CPU while nothing happened; after: 80 frames/s, about 10 %. What changed: avatars in messages, cards, Settings and the composer are still pictures (only the header, the open row, a thread's profile and typing ones move); avatars under 56 pt draw gradients instead of blurs and update at 20 fps; the "needs you" ring pulses only on big live avatars (a forever-running ring made the text around it redraw); markdown is parsed once per text; a look at the fleet that changed nothing no longer replaces the helper list.

## Rooms side by side (0.4.0)

The chat is a row of rooms you swipe through (⌘[ / ⌘] on the Mac):
Tend's room first, then one room per helper, the ones that need you
first on the first look and later ones appended so rooms do not jump.
The header floats over the room: no bar, a fade (white plus a thin blur
that thins to nothing) behind Tend's or the helper's face, name, line of
facts and a row of room faces; the current one shows its name, one that
needs you carries an orange dot.

- **A message keeps its room.** Written in Tend's room to `@handle` (or
  a reply, or `@everyone`), it shows there as your bubble until it is on
  its way (about a second), then slides off to the right and a receipt
  stays (`changelog entry → @cache-warm ✓`, tap to go there). The bubble
  is in the helper's room from the start; that helper's face hops in the
  row. Written in a helper's room, it goes only there.
- **Helpers' news in Tend's room** is a card in the helper's colour
  (questions keep their answer chips; tap opens the room); small news
  is one line.
- **Colour.** The page is white. A helper's room has a wash of its
  colour from the top, its bubbles are tinted, and your bubbles there
  take its colour.
- **Summary.** A card pinned at the top of each room: title, maker ·
  computer · project · since, and tend's `recap` for the session (the
  device API's `WireAgent.recap`, which tendd keeps from the agent's
  own summaries). Without one it shows the question, the last result or
  the last request. Tap for the question, last request and last result.
- **Language.** Tend's own lines are stored as what they mean
  (`TendLine`) and worded when shown, so switching the language rewords
  the whole conversation; the demo restarts in the new language.

Avatar texture follows 2026 "soft toy" references: a soft tinted shadow
instead of a hard one, a slightly feathered edge instead of a 1 px rim,
light coming through the body (a core glow), a soft fresnel edge, and
glass eyes with two catchlights. Two finishes in Settings → Helpers →
Texture: soft matte (default, clay-like) and glossy jelly.

`--bench-chat` after the change: 20 avatar frames/s, 5.9 % CPU (only
the header face and the current room's tab move).

## One glass bar, Back, + menu (0.5.0)

Reviewed with a Codex peer (Tend) before building; a second opinion from
Gemini (cxweb) stalled and is not reflected.

- **Header**: one floating glass bar (thin material, a bright top edge, a
  soft shadow) with the room's face, name and one line. The row of room
  faces opens under it only when asked (the faces button, ⌘⇧R), or
  always (Settings → Chat). Liquid Glass (`glassEffect`) blanks off-screen
  renders, so it waits until it can be checked on a device.
- **Top cards tuck in**: Tend's overview (who needs you, working,
  finished, computers) and a helper's summary are the first thing in
  their room; once one scrolls up under the bar, the bar shows it in one
  line; tap the line to scroll back to the card.
- **Tend is not a blob**: Tend speaks with its mark (the four rooms, the
  white one a speech bubble with eyes), helpers with blobs. The same mark
  is the new app icon (a Mac-shaped tile on the Mac).
- **Back**: jumps (a face, a news card, a receipt, a notification, ⌘K)
  are remembered; swipes are not. A back button with the previous room's
  face sits at the start of the bar; ⌘[ does the same.
- **Shortcuts** (Go menu; iPad ⌘ overlay): ⌘[ back, ⌘⌥←/→ previous/next
  room, ⌘1 Tend, ⌘2–⌘9 helpers, ⌘K find a room, ⌘⇧R rooms row, ⌘R look
  at the screen again, ⌘↩ send.
- **+ menu**: quick actions (saved messages, editable in Settings), attach
  a text file (sent inline in a fenced block, up to 48 KB, since helpers
  take text), message everyone, ask for status, look at the screen
  again. Pictures and binary files wait for an upload path in the device
  API.
- **Drafts**: each room keeps its unsent text and files.
- **Avatars**: shading cut to a two-tone gradient, one broad light and a
  gentle underside; no rim, glow, glint or body blur; one catchlight on
  big eyes; a neutral contact shadow only from 30 pt.

`--bench-chat`: 0 avatar frames/s and ~0 % CPU when idle in Tend's room
(the bar's face is Tend's still mark).

## One room per tmux session (0.6.0)

- **Rooms are sessions.** One room per tmux session on a computer (the
  device fleet's `tmux_session`; key `host#session`); its helpers, one per
  window, share it. A session with one helper is that helper's room.
  Same-named sessions on two tmux servers of one computer share a room
  (the device API names sessions, not servers); each helper is still
  addressed on its own.
- **A character in pieces.** A room with several helpers is one round
  character cut into slices in their colours. When you pick who a message
  goes to, the slices come apart into each helper's blob (CrewFace).
- **Who a message goes to.** The helper picked, kept in the room's draft
  and fixed when you start writing; otherwise the room's lead (one that
  needs you, else the most recently active). If that helper leaves, the
  draft waits for a new pick. Going to a helper from elsewhere picks it
  only when nothing is written in its room.
- **History stays put.** A line gets its room when it is said, so a helper
  leaving or moving to another session does not move its past. Older lines
  belong to the room their helper was first seen in.
- **Finding and computers.** The rooms panel searches rooms, helpers and
  computers and filters by computer. Every computer, the full status and a
  helper's screen open in a side panel: a plain column on the Mac (the
  system inspector draws it vibrant), the inspector on iPad, a sheet on
  iPhone. Screens are no longer captured when a room opens: ⌘R or the
  header's screen button.
- **Less in the way.** The status card shows four rows and opens the rest
  beside the chat; no hint line under an empty field; suggestions only
  before the first message.
- **Performance.** A large-fleet bench (`--prepare-chat-bench`,
  `--bench-chat-large`; see apps/tend-chat/PERFORMANCE.md): cached main and
  helper projections, per-helper observation, typing paused off screen.
  With 48 helpers in 12 sessions and 400 messages: idle CPU 0.01%,
  vertical scroll main-loop p95 about 20–25 ms.

## The list and a room, two levels (0.7.0)

With a dozen sessions the swipe-between-rooms pager stopped working: the
row of rooms hid behind a button and closed on every move, small pie faces
looked alike, "work-2" existed on several computers, and Back kept a jump
history that grew deeper than anyone could follow. Tend's room repeated
every helper's result as a card, so its conversation was buried.

What other apps do: messaging apps keep the depth at one, a list of
conversations and one conversation, and Back always means the list
(Messages, Telegram, Slack on a phone); on wide screens the list stays
beside the conversation (Slack, Mail; SwiftUI's `NavigationSplitView`).
Unread is a per-conversation count and a "new" line where reading should
start. Busy sources are summarised one entry per thread, updated in
place (GitHub notifications, Slack's Catch up), instead of one card per
event.

- **Two levels.** `ChatHome` is a `NavigationSplitView`: the list (search,
  computer filter, Tend pinned on top, then "Needs You" and "Sessions",
  the latest news first) and one room. Mac and iPad keep the list beside
  the room (⌘⇧R hides it); iPhone opens on the list and Back returns to
  it. No pager, no jump history. ⌘1 Tend, ⌘2–9 by list order, ⌘⌥↑/↓
  previous/next, ⌘K search, ⌘[ back to the list on iPhone.
- **Each row says which and what's new:** face, name (with the computer
  when the session name is used on another one), computer · windows ·
  state, the last line said, how long ago and the unread count.
- **Read marks.** Every message gets an arrival number (`seq`); each room
  remembers the last one read (kept with the conversation; a 0.6 archive
  starts all read). Opening a room marks it read and draws "New since you
  looked" where unread began; what arrives while you look is read.
- **Tend's room is the conversation with Tend:** what you asked, Tend's
  answers, helpers' questions. Results and small news stay in their rooms.
  At the top, "Session News" has one line per session (last news, time,
  unread), updated in place; the order holds while you look.
- **Rooms read more calmly:** terminals and browser screens are one-line
  chips that open in the side panel; very long reports fold.
- **Small faces** (under 28 pt) show the room's lead helper with the count
  instead of slices too thin to tell apart.
- **Cost:** opening a room is one view, not a pager page (Release,
  48 helpers in 12 sessions, 400 messages: main-loop p95 about 24–26 ms,
  against about 101 ms for a 12-page jump in 0.6). A helper's recap change
  no longer redraws message rows (rows compare their message). A working
  helper's typing dots step three times a second instead of animating at
  60 fps: idle in a busy room 14 % → 0.7 % of a core.
