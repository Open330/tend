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
