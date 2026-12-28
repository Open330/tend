// Operator-only "access" dialog: who is using the dashboard right now,
// accounts enrolled as operators with the token (see /auth/enroll), viewer
// rules for read-only sign-in, and paired devices (a phone that decides,
// and, if granted, sees hosts and starts work; see docs/DASHBOARD.md
// "Paired devices"), and external participants (Muse, Dots: agents outside
// the Fleet over remote MCP; see docs/EXTERNAL.md). Removing an operator, a
// rule or a device, or revoking a participant, ends what it allowed
// immediately.
import { languageOf, stringsFor } from "./home-strings.mjs";

const VIA = {
  group: "operator group",
  enrollment: "registered account",
  token: "access token",
  viewer_group: "viewer group",
  viewer_rule: "viewer rule",
};

// "ann@example.com" -> email:ann@example.com, "*@example.com" ->
// email:*@example.com; explicit email:/sub: rules pass through.
function toRule(input) {
  const text = input.trim();
  if (/^(email|sub):/.test(text)) return text;
  if (text.includes("@")) return `email:${text}`;
  return text;
}

function describeRule(rule) {
  if (rule.startsWith("email:*@")) return `anyone @${rule.slice("email:*@".length)}`;
  if (rule.startsWith("email:")) return rule.slice("email:".length);
  if (rule.startsWith("sub:")) return `subject ${rule.slice("sub:".length)}`;
  return rule;
}

/// Lookup, then approve that exact request. The code approved is the one
/// looked up, held here: never re-read from an input that may have changed
/// while the lookup was in flight. A newer lookup or a cancel makes an older
/// lookup's late answer void.
export function devicePairing(request) {
  let pending = null;
  let attempt = 0;
  return {
    /// The request behind `code` (name, platform, scope, age), or null when
    /// a newer lookup or a cancel replaced this one.
    async lookup(code) {
      const mine = ++attempt;
      pending = null;
      const data = await request("/api/devices/lookup", {
        method: "POST",
        body: JSON.stringify({ user_code: code }),
      });
      if (mine !== attempt) return null;
      pending = code;
      return data.request;
    },
    /// Approve the looked-up request. A bare scope string (`approve("operate")`)
    /// — the existing device-pairing signature — approves it as a device with
    /// that scope. An options object `{ external, name, kind }` approves it as
    /// an external participant (the OAuth flow's external path); `{ scope }`
    /// still approves as a device. The server refuses an external approval for
    /// a request that is not external-eligible, so the UI can never turn a
    /// phone pairing into an external participant.
    async approve(options = {}) {
      const opts = typeof options === "string" ? { scope: options } : options;
      const { scope, external = false, name = "", kind = "agent" } = opts;
      if (pending === null) throw new Error("Look the code up first.");
      const code = pending;
      pending = null;
      attempt += 1;
      const body = external
        ? { user_code: code, external: true, external_name: name, external_kind: kind }
        : { user_code: code, scope };
      return request("/api/devices/approve", {
        method: "POST",
        body: JSON.stringify(body),
      });
    },
    cancel() {
      pending = null;
      attempt += 1;
    },
  };
}

/// The External participants list as the access dialog shows it, from the
/// owner-only `GET /api/external/participants` and `/api/external/engagements`
/// and the paired devices: live ones first, then those whose linked device was
/// removed, then revoked ones (the audit trail); newest first within each.
/// Each carries only its open engagements (not revoked, not expired), or
/// `null` when the engagements could not be read (`engagements` is null): "no
/// open engagements" is said only when that is known. Every field here is
/// shown as text, never as HTML.
export function externalParticipantRows(participants = [], engagements = [], devices = [], now = Date.now() / 1000) {
  const deviceNames = new Map(devices.map((device) => [device.id, device.name]));
  const rank = { live: 0, device_removed: 1, revoked: 2 };
  return participants
    .map((participant) => {
      const state = participant.revoked_at
        ? "revoked"
        : participant.device && participant.device_paired === false ? "device_removed" : "live";
      const open = state === "revoked" ? [] : engagements === null ? null : engagements
        .filter((e) => e.participant_id === participant.id && !e.revoked_at && e.expires_at > now)
        .sort((a, b) => a.expires_at - b.expires_at)
        .map((e) => ({ id: e.id, workspace: e.workspace_id, work: e.work_id, actions: e.actions || [], inputLevel: e.input_level, expiresAt: e.expires_at }));
      return {
        id: participant.id,
        name: participant.name,
        kind: participant.kind,
        state,
        revokedAt: participant.revoked_at ?? null,
        createdAt: participant.created_at,
        device: participant.device ? deviceNames.get(participant.device) ?? participant.device : null,
        engagements: open,
        standingText: participant.standing_text ?? null,
      };
    })
    .sort((a, b) => rank[a.state] - rank[b.state] || b.createdAt - a.createdAt);
}

/// The lines under one participant: each open engagement, or why there is
/// none — "no open engagements" only when the engagements were read, else
/// "couldn't load engagements". Plain strings, set as text.
export function engagementLines(participant, words, when) {
  if (participant.engagements === null) return [words.externalEngagementsUnavailable];
  if (!participant.engagements.length) return [words.externalNoEngagements];
  return participant.engagements.map((engagement) => {
    const actions = engagement.actions.map((a) => words.externalActions[a] || a).join(", ") || words.externalNoActions;
    return words.externalEngagement(`${engagement.workspace}/${engagement.work}`, actions, when(engagement.expiresAt));
  });
}

/// Where a new engagement points when no Work is picked: an advisor to ask
/// about anything, tied to no task on this host.
export const GENERAL_WORK = "advisor/general";

/// The Works an engagement can be opened on, from `GET /api/works`: every
/// one that is not done, as `WORKSPACE/WORK` with its title.
export function openableWorks(works = []) {
  return works
    .filter((work) => work.stage !== "done")
    .map((work) => ({ value: `${work.identity.workspace_id}/${work.identity.work_id}`, title: work.title || work.identity.work_id }))
    .sort((a, b) => a.value.localeCompare(b.value));
}

/// `WORKSPACE/WORK` as its two ids, or `null` when either is missing. Only
/// the first slash separates, as in `tend external engage`.
export function parseWork(text) {
  const at = text.indexOf("/");
  const workspace = text.slice(0, at).trim(), work = text.slice(at + 1).trim();
  return at > 0 && workspace && work ? { workspace, work } : null;
}

/// The inputs of an assignment: a repository address, and files of the Work
/// (one per line, `path` or `path:10-40`). Only the path is sent; the
/// server reads the text from the Work's checkout.
export function assignmentInputs(repo = "", files = "") {
  const inputs = repo.trim() ? [{ kind: "repo", url: repo.trim() }] : [];
  for (const line of files.split("\n").map((l) => l.trim()).filter(Boolean)) {
    const range = /^(.+):(\d+(?:-\d+)?)$/.exec(line);
    inputs.push(range
      ? { kind: "excerpt", path: range[1], lines: range[2], text: "" }
      : { kind: "excerpt", path: line, text: "" });
  }
  return inputs;
}

/// Where a request stands, for a row of `GET /api/external/outbound` or the
/// answer to a new one. "Sent" needs the mailbox request it became, and
/// "waiting for you" the card you can answer; without them the relay still
/// has work to do and nothing went out. A blank id is a missing one.
export function sendStatus({ state, request_id: sent, approval_request_id: card } = {}) {
  const present = (id) => typeof id === "string" && id.trim() !== "";
  if (state === "sent") return present(sent) ? "sent" : "queued";
  if (state === "awaiting_approval") return present(card) ? "awaiting_approval" : "queued";
  return ["declined", "expired", "refused"].includes(state) ? state : "queued";
}

/// One engagement's assignments from `GET /api/external/outbound`, newest
/// first and at most `limit`, as lines of plain text. `null` rows (a failed
/// read) give no lines.
export function assignmentLines(rows, engagementId, words, limit = 3) {
  return (rows || [])
    .filter((row) => row.engagement_id === engagementId && row.payload?.type === "assignment")
    .sort((a, b) => b.created_at - a.created_at)
    .slice(0, limit)
    .map((row) => {
      const status = sendStatus(row);
      if (status === "sent") {
        // Delivery, the participant's progress and the sender reading a
        // reply are separate events. Older hosts only report delivery.
        const stages = [row.unasked ? words.externalUnasked : words.externalSendStates.sent];
        if (Object.hasOwn(words.externalMailbox, row.mailbox_status)) stages.push(words.externalMailbox[row.mailbox_status]);
        if (row.reply_received === true) {
          stages.push(words.externalReplyReceived);
          if (row.reply_read === true) stages.push(words.externalReplyRead);
          if (row.reply_read === false) stages.push(words.externalReplyUnread);
        }
        return words.externalAssignment(row.payload.objective, stages.join(" · "));
      }
      // A refused or closed request says why, in the server's words.
      const why = status === "awaiting_approval" ? askReason(row.ask_findings, words)
        : ["refused", "expired"].includes(status) ? row.note : null;
      const state = words.externalSendStates[status];
      return words.externalAssignment(row.payload.objective, why ? words.externalAsksBecause(state, why) : state);
    });
}

/// The newest assignments of every engagement, open or not, from
/// `GET /api/external/outbound`: what was asked (cut short), of whom, and
/// where it stands. `null` when the rows could not be read.
export function traceRows(rows, words, limit = 10) {
  if (!rows) return null;
  return rows
    .filter((row) => row.id && row.payload?.type === "assignment")
    .sort((a, b) => b.created_at - a.created_at)
    .slice(0, limit)
    .map((row) => {
      const what = [...String(row.payload.objective ?? "")];
      const short = what.length > 80 ? `${what.slice(0, 80).join("")}…` : what.join("");
      const state = words.externalAssignment(short, words.externalSendStates[sendStatus(row)]);
      return { id: row.id, createdAt: row.created_at, text: row.participant_name ? `${row.participant_name} · ${state}` : state };
    });
}

/// The answer of `GET /api/external/outbound/{id}/status` as lines of plain
/// text: approval, delivery and reply apart, each with its time when known,
/// then what to do about a request that ended. Only known states and times
/// are shown; anything else is "unknown", and an answer that is not about
/// `id` (or a failed read, `null`) says nothing about the request.
export function traceLines(status, id, words, when) {
  const said = words.externalTrace;
  if (!status || status.id !== id) return [said.failed];
  const known = (value, labels) => (typeof value === "string" && Object.hasOwn(labels, value) ? value : "unknown");
  const time = (at) => (Number.isFinite(at) && at > 0 ? when(at) : null);
  const join = (...parts) => parts.filter(Boolean).join(" · ");
  const approval = known(status.approval, said.approvals);
  const delivery = known(status.delivery, said.deliveries);
  const reached = ["delivered", "claimed", "replied", "closed"].includes(delivery) ? time(status.delivered_at) : null;
  const plain = reached && ["delivered", "replied"].includes(delivery);
  const reply = delivery === "replied" ? "yes" : delivery === "unknown" ? "unknown" : "none";
  // Once revoked, an engagement's expiry no longer matters.
  const revoked = time(status.revoked_at);
  const expires = revoked || delivery === "replied" ? null : time(status.expires_at);
  // "Nothing was sent" only when the delivery agrees.
  const unsent = delivery === "not_sent";
  // Renewed: the new request is the one to follow, and it may have gone out.
  const advice = typeof status.renewed_as === "string" ? said.renewed(status.renewed_as) : revoked
    ? (delivery === "replied" || status.state === "declined" ? null : unsent ? said.revokedUnsent : said.revokedUncertain)
    : unsent && ["expired", "refused"].includes(status.state) ? said[status.state]
      : delivery === "closed" ? said.closed : null;
  return [
    said.approval(join(said.approvals[approval], approval === "approved" && time(status.approved_at))),
    said.delivery(join(!plain && said.deliveries[delivery], reached && said.deliveredAt(reached))),
    said.reply(join(said.replies[reply], reply === "yes" && time(status.replied_at))),
    revoked && said.revoked(revoked),
    expires && said.expires(expires),
    advice,
  ].filter(Boolean);
}

/// Why the text check sent a question to the owner, from `ask_findings`: the
/// kinds it found, never the text. `null` when it did not.
export function askReason(findings, words) {
  if (!findings?.length) return null;
  if (findings.includes("check_failed")) return words.externalCheckFailed;
  const kinds = findings.map((kind) => (Object.hasOwn(words.externalFindingKinds, kind) ? words.externalFindingKinds[kind] : words.externalFindingOther));
  return words.externalFindings([...new Set(kinds)]);
}

/// The most the owner may pick for a participant's standing text setting; the
/// server refuses more (`external_work/store/standing.rs`).
export const STANDING_MAX = { days: 30, limit: 25 };

/// What a participant's row says about text-only questions going out without
/// asking, from `standing_text` in `GET /api/external/participants`, and what
/// can be done there. `enabled` already counts the end date by the host's
/// clock, which decides what goes out; this browser's clock may differ, so it
/// is not asked. Off and unreadable are told apart, and an unreadable one can
/// still be turned off. Turning it on is for a live
/// participant and the owner's own sign-in (`canEnable`).
export function standingTextState(participant, { unavailable = false, canEnable = false } = {}, words, when) {
  const said = words.externalStanding;
  const setting = participant.standingText;
  if (unavailable) return { text: said.unavailable, on: false, canEnd: true, canSet: false };
  const on = setting?.enabled === true;
  const text = on
    ? said.on(when(Date.parse(setting.expires_at) / 1000), setting.used_24h, setting.daily_limit)
    : said.off;
  return { text, on, canEnd: on, canSet: participant.state === "live" && canEnable };
}

/// Paired devices the owner can still link: none already linked to a
/// participant that is not revoked (the server refuses those too).
export function linkableDevices(devices = [], participants = []) {
  const taken = new Set(participants.filter((p) => !p.revoked_at && p.device).map((p) => p.device));
  return devices.filter((device) => !taken.has(device.id));
}

/// Remembers "Not now" on the suggestion to turn remote MCP on.
export const ASSISTANT_DISMISS_KEY = "tend.access.remoteMcpSuggestion";
const GUIDE = "https://github.com/Open330/tend/blob/main/docs/";

/// What the "Connect ChatGPT or Claude" card shows, from the operator-only
/// `remote_mcp` field of `GET /api/devices`: how to connect when remote MCP
/// is on, a dismissible suggestion when this dashboard could turn it on,
/// and nothing otherwise (loopback only, no token, no https address).
export function assistantCard(remoteMcp, { lang = "en", dismissed = false } = {}) {
  const guide = `${GUIDE}${lang === "ko" ? "REMOTE_MCP.ko.md" : "REMOTE_MCP.md"}`;
  if (remoteMcp?.enabled && remoteMcp.url) return { kind: "on", url: remoteMcp.url, guide };
  if (remoteMcp?.eligible && !dismissed) {
    return { kind: "suggest", snippet: "remote_mcp = true", guide };
  }
  return null;
}

/// Remembers dismissing Home's tip that points to Access.
export const ASSISTANT_TIP_KEY = "tend.home.remoteMcpTip";

/// Home's one tip: remote MCP is on and no ChatGPT or Claude (platform
/// `mcp`) is paired yet, and it was not dismissed.
export function assistantTipShown(devicesData, { dismissed = false } = {}) {
  if (dismissed || !devicesData?.remote_mcp?.enabled) return false;
  return !(devicesData.devices || []).some((device) => device.platform === "mcp");
}

/// Keeps Home's tip current: while the page may show it, re-reads pairing at
/// most once per `every` ms (so pairing a client hides it), and an answer
/// that arrives after access was lost, or after a newer read, is dropped.
export function assistantTipController({ load, show, isDismissed, now = () => Date.now(), every = 60_000 }) {
  let generation = 0;
  let checkedAt = -Infinity;
  return {
    update(allowed) {
      if (!allowed || isDismissed()) {
        generation += 1;
        checkedAt = -Infinity;
        show(false);
        return Promise.resolve();
      }
      if (now() - checkedAt < every) return Promise.resolve();
      checkedAt = now();
      const mine = ++generation;
      return load().then(
        (data) => { if (mine === generation) show(assistantTipShown(data, { dismissed: isDismissed() })); },
        () => { if (mine === generation) show(false); },
      );
    },
  };
}

export function remembered(key) {
  try { return globalThis.localStorage?.getItem(key) === "dismissed"; } catch { return false; }
}

export function openAccessManager(request, { login = true, devices: pairing = false, workStart = false, showConnection = false } = {}) {
  const lang = languageOf(navigator.languages || [navigator.language]);
  const words = stringsFor(lang);
  const dialog = document.createElement("dialog");
  dialog.className = "share-dialog";
  dialog.innerHTML = `<h2>${showConnection ? words.pairPhone : words.pairAccess}</h2>
    <p class="access-current"></p>
    <p class="share-message" role="status"></p>
    <section class="access-devices-section" hidden>
    <h3>${words.pairDevices}</h3>
    <button type="button" class="access-show-qr">${words.pairQr}</button>
    <div class="access-connect" hidden>
      <p class="access-connect-message" role="status"></p>
      <canvas class="access-qr" role="img" aria-label="${words.pairQr}" hidden></canvas>
      <p class="access-address"></p>
    </div>
    <p>${words.pairSafety}</p>
    <form class="access-pair-device"><label>${words.pairCode}<input name="code" autocomplete="off" autocapitalize="characters" maxlength="16" placeholder="BCDF-GHJK" required></label><button type="submit">${words.pairLookUp}</button></form>
    <form class="access-approve-device" hidden>
      <p class="access-approve-what"></p>
      <p>${words.pairCheckName}</p>
      <fieldset class="access-approve-principal" hidden>
        <legend>${words.pairPrincipalLegend}</legend>
        <label><input type="radio" name="principal" value="external" checked> ${words.pairPrincipalExternal}</label>
        <label><input type="radio" name="principal" value="device"> ${words.pairPrincipalDevice}</label>
        <label class="access-approve-extname">${words.pairExternalName}<input name="external_name" autocomplete="off" maxlength="64" placeholder="dots"></label>
      </fieldset>
      <label class="access-approve-operate" hidden><input type="checkbox" name="operate"> ${words.pairOperateGrant}</label>
      <p class="access-approve-launch" hidden>${workStart ? `${words.pairStartGrant} ${words.pairStartWarning}` : words.pairStartOff}</p>
      <div class="access-approve-buttons"><button type="submit">${words.pairApprove}</button> <button type="button" class="access-approve-cancel">${words.pairCancel}</button></div>
    </form>
    <div class="access-assistant" hidden></div>
    <p>${words.pairDeviceLifetime}</p>
    <div class="access-devices"></div>
    </section>
    <section class="access-external-section" hidden>
    <div class="share-row">
      <h3>${words.externalTitle}</h3>
      <button type="button" class="access-external-refresh">${words.refresh}</button>
    </div>
    <p>${words.externalHelp}</p>
    <div class="access-external"></div>
    <form class="access-open-engagement" hidden>
      <h4>${words.externalOpenTitle}</h4>
      <p>${words.externalOpenHelp}</p>
      <label>${words.externalLinkName}<select name="participant" required></select></label>
      <label>${words.externalOpenWork}<input name="work" list="access-open-works" autocomplete="off" maxlength="300" value="${GENERAL_WORK}" required></label>
      <datalist id="access-open-works"></datalist>
      <label>${words.externalOpenFor}<select name="days"><option value="1">${words.externalDays(1)}</option><option value="7" selected>${words.externalDays(7)}</option><option value="30">${words.externalDays(30)}</option></select></label>
      <label>${words.externalOpenInput}<select name="level"><option value="repo">${words.externalLevelRepo}</option><option value="excerpts">${words.externalLevelExcerpts}</option></select></label>
      <button type="submit" class="primary">${words.externalOpenSubmit}</button>
    </form>
    <form class="access-assign-external" hidden>
      <h4 class="access-assign-to"></h4>
      <p>${words.externalAskHelp}</p>
      <label>${words.externalAskObjective}<textarea name="objective" rows="3" maxlength="4000" required></textarea></label>
      <label>${words.externalAskCriterion}<input name="criterion" autocomplete="off" maxlength="500" required></label>
      <label>${words.externalAskRepo}<input name="repo" type="url" autocomplete="off" maxlength="500" placeholder="https://github.com/example/repo"></label>
      <label class="access-assign-files">${words.externalAskFiles}<textarea name="files" rows="2" placeholder="src/parser.rs:120-180"></textarea></label>
      <div class="access-approve-buttons"><button type="submit" class="primary">${words.externalAskSubmit}</button> <button type="button" class="access-assign-cancel">${words.pairCancel}</button></div>
    </form>
    <form class="access-standing-text" hidden>
      <h4 class="access-standing-to"></h4>
      <p>${words.externalStanding.scope}</p>
      <p>${words.externalStanding.covers}</p>
      <p>${words.externalStanding.check}</p>
      <p>${words.externalStanding.limits}</p>
      <label>${words.externalStanding.days(STANDING_MAX.days)}<input name="days" type="number" min="1" max="${STANDING_MAX.days}" step="1" value="7" required></label>
      <label>${words.externalStanding.limit(STANDING_MAX.limit)}<input name="limit" type="number" min="1" max="${STANDING_MAX.limit}" step="1" value="10" required></label>
      <p>${words.externalStanding.record}</p>
      <div class="access-approve-buttons"><button type="submit" class="primary">${words.externalStanding.submit}</button> <button type="button" class="access-standing-cancel">${words.pairCancel}</button></div>
    </form>
    <form class="access-link-external" hidden>
      <p>${words.externalLinkTitle}</p>
      <label>${words.externalLinkDevice}<select name="device" required></select></label>
      <label>${words.externalLinkName}<input name="name" autocomplete="off" maxlength="64" placeholder="muse" required></label>
      <label>${words.externalLinkKind}<select name="kind"><option value="agent">${words.externalKindAgent}</option><option value="human">${words.externalKindHuman}</option></select></label>
      <button type="submit">${words.externalLinkSubmit}</button>
    </form>
    </section>
    <section class="access-login-section">
    <h3>Operators</h3>
    <p>Operators have full control. Members of the identity provider's operator group are allowed automatically and aren't listed. Other accounts become operators by entering the access token once.</p>
    <div class="access-operators"></div>
    <h3>Viewers</h3>
    <p>Viewers can see the dashboard but not change anything. Add an email address, or <code>*@domain</code> for everyone at that domain; the provider must have verified the address.</p>
    <form class="access-add-viewer"><label>Add viewer<input name="rule" autocomplete="off" maxlength="300" placeholder="ann@example.com or *@example.com" required></label><button type="submit">Add viewer</button></form>
    <div class="access-viewers"></div>
    </section>
    <button type="button" class="share-close">${words.pairClose}</button>`;
  const current = dialog.querySelector(".access-current");
  const message = dialog.querySelector(".share-message");
  const operators = dialog.querySelector(".access-operators");
  const viewers = dialog.querySelector(".access-viewers");
  const form = dialog.querySelector(".access-add-viewer");
  const deviceSection = dialog.querySelector(".access-devices-section");
  const deviceList = dialog.querySelector(".access-devices");
  const assistant = dialog.querySelector(".access-assistant");
  const pairForm = dialog.querySelector(".access-pair-device");
  const approveForm = dialog.querySelector(".access-approve-device");
  const approveWhat = approveForm.querySelector(".access-approve-what");
  const approveOperate = approveForm.querySelector(".access-approve-operate");
  const approvePrincipal = approveForm.querySelector(".access-approve-principal");
  const approveExtName = approveForm.querySelector(".access-approve-extname");
  const pairingFlow = devicePairing(request);
  // `read`: a remote MCP client that may only read decisions.
  const scopeLabel = (scope) => (scope === "operate" ? words.pairOperate : scope === "read" ? words.pairRead : words.pairDecide);
  const showQr = dialog.querySelector(".access-show-qr");
  showQr.addEventListener("click", async () => {
    const connect = dialog.querySelector(".access-connect");
    const status = dialog.querySelector(".access-connect-message");
    const canvas = dialog.querySelector(".access-qr");
    connect.hidden = false;
    if (window.location.protocol !== "https:") {
      status.textContent = words.pairQrUnavailable;
      return;
    }
    showQr.disabled = true;
    try {
      const { address, width, modules } = await request("/api/devices/pairing-qr", {
        method: "POST",
        body: JSON.stringify({ origin: window.location.origin }),
      });
      const size = 4, quiet = 4;
      canvas.width = canvas.height = (width + 2 * quiet) * size;
      const context = canvas.getContext("2d");
      context.fillStyle = "#fff";
      context.fillRect(0, 0, canvas.width, canvas.height);
      context.fillStyle = "#000";
      modules.forEach((dark, index) => {
        if (dark) context.fillRect((index % width + quiet) * size, (Math.floor(index / width) + quiet) * size, size, size);
      });
      canvas.hidden = false;
      showQr.hidden = true;
      dialog.querySelector(".access-address").textContent = address;
      status.textContent = words.pairQrHelp;
    } catch (error) {
      status.textContent = error.status === 400 ? words.pairQrUnavailable : words.pairQrFailed;
      showQr.disabled = false;
    }
  });
  deviceSection.hidden = !pairing;
  // External participants: owner-only routes, listed in the full access
  // dialog (not the phone pairing one).
  const externals = pairing && !showConnection;
  const externalSection = dialog.querySelector(".access-external-section");
  const externalList = dialog.querySelector(".access-external");
  const refreshExternal = dialog.querySelector(".access-external-refresh");
  refreshExternal.addEventListener("click", async () => {
    refreshExternal.disabled = true;
    message.textContent = "";
    try {
      await refresh();
    } catch (error) {
      message.textContent = error.message;
    } finally {
      refreshExternal.disabled = false;
    }
  });
  const linkForm = dialog.querySelector(".access-link-external");
  const openForm = dialog.querySelector(".access-open-engagement");
  const askForm = dialog.querySelector(".access-assign-external");
  const standingForm = dialog.querySelector(".access-standing-text");
  // The engagement the open question form is for, and the participant the
  // open standing text form is for.
  let asking = null;
  let setting = null;
  // Turned off here with texts left over: the button stays, to press again.
  const unsettled = new Set();
  externalSection.hidden = !externals;
  dialog.querySelector(".access-login-section").hidden = !login;
  const when = (seconds) => new Date(seconds * 1000).toLocaleString();
  const note = (text) => {
    const p = document.createElement("p");
    p.textContent = text;
    return p;
  };

  function row(text, title, onRemove) {
    const item = document.createElement("div");
    item.className = "share-row";
    const label = document.createElement("p");
    label.textContent = text;
    if (title) label.title = title;
    item.append(label);
    if (onRemove) {
      const remove = document.createElement("button");
      remove.type = "button";
      remove.textContent = words.pairRemove;
      remove.addEventListener("click", async () => {
        remove.disabled = true;
        try {
          await onRemove();
        } catch (error) {
          message.textContent = error.message;
          remove.disabled = false;
        }
      });
      item.append(remove);
    }
    return item;
  }

  function renderOperators(data) {
    const account = data.account || { role: "operator", via: "token" };
    current.textContent = account.via === "token"
      ? words.pairTokenOperator
      : `Signed in as ${account.email || `subject ${account.subject}`} · ${account.role} · ${VIA[account.via] || account.via}`;
    operators.replaceChildren();
    if (!data.enrollment) {
      operators.append(note("Registering accounts is turned off (dashboard.login.enrollment = false); only the operator group can operate."));
    }
    if (!data.operators.length) operators.append(note("No registered accounts yet."));
    for (const operator of data.operators) {
      const who = operator.email || `subject ${operator.subject}`;
      const flags = [
        operator.current ? "you" : null,
        operator.active ? null : "other issuer, not honored",
      ].filter(Boolean);
      operators.append(row(
        `${who}${flags.length ? ` (${flags.join(", ")})` : ""} · registered ${when(operator.created_at)} · last sign-in ${when(operator.last_seen_at)}`,
        `issuer ${operator.issuer} · subject ${operator.subject}`,
        async () => {
          if (operator.current && !window.confirm("Remove your own account? This browser will be signed out.")) {
            throw new Error("");
          }
          await request(`/api/operators/${encodeURIComponent(operator.id)}/remove`, { method: "POST" });
          if (operator.current) { window.location.reload(); return; }
          await refresh();
          message.textContent = "Operator removed and signed out.";
        },
      ));
    }
  }

  function renderViewers(data) {
    viewers.replaceChildren();
    if (data.viewer_group) {
      viewers.append(note(`Members of the provider group "${data.viewer_group}" are viewers (set in the configuration).`));
    }
    if (!data.rules.length) viewers.append(note("No viewer rules yet."));
    for (const rule of data.rules) {
      const flags = [
        rule.source === "config" ? "from configuration" : null,
        rule.active ? null : "other issuer, not honored",
      ].filter(Boolean);
      const added = rule.created_at ? ` · added ${when(rule.created_at)}` : "";
      viewers.append(row(
        `${describeRule(rule.rule)}${flags.length ? ` (${flags.join(", ")})` : ""}${added}`,
        rule.rule,
        rule.source === "config" ? null : async () => {
          await request(`/api/viewers/${encodeURIComponent(rule.id)}/remove`, { method: "POST" });
          await refresh();
          message.textContent = "Viewer rule removed; its sessions ended.";
        },
      ));
    }
  }

  function renderAssistant(remoteMcp) {
    // The phone dialog stays about the phone.
    const card = showConnection ? null : assistantCard(remoteMcp, { lang, dismissed: remembered(ASSISTANT_DISMISS_KEY) });
    assistant.hidden = !card;
    if (!card) {
      assistant.replaceChildren();
      return;
    }
    const heading = document.createElement("h3");
    const guide = document.createElement("a");
    guide.href = card.guide;
    guide.target = "_blank";
    guide.rel = "noopener";
    guide.textContent = words.assistantGuide;
    if (card.kind === "on") {
      heading.textContent = words.assistantTitle;
      const url = document.createElement("p");
      url.className = "access-assistant-url";
      const code = document.createElement("code");
      code.textContent = card.url;
      const copy = document.createElement("button");
      copy.type = "button";
      copy.textContent = words.assistantCopy;
      copy.addEventListener("click", async () => {
        try {
          await navigator.clipboard.writeText(card.url);
          copy.textContent = words.assistantCopied;
        } catch {
          message.textContent = words.clipboardUnavailable;
        }
      });
      url.append(`${words.assistantUrl} `, code, " ", copy);
      const steps = document.createElement("ol");
      for (const step of words.assistantSteps) {
        const item = document.createElement("li");
        item.textContent = step;
        steps.append(item);
      }
      const notes = note(`${words.assistantNoToken} `);
      notes.append(guide);
      assistant.replaceChildren(heading, note(words.assistantOnLead), url, steps, notes);
      return;
    }
    heading.textContent = words.assistantSuggestTitle;
    const snippet = document.createElement("pre");
    snippet.textContent = card.snippet;
    const actions = document.createElement("p");
    const dismiss = document.createElement("button");
    dismiss.type = "button";
    dismiss.textContent = words.assistantDismiss;
    dismiss.addEventListener("click", () => {
      try { globalThis.localStorage?.setItem(ASSISTANT_DISMISS_KEY, "dismissed"); } catch { /* not remembered */ }
      assistant.hidden = true;
    });
    actions.append(guide, " ", dismiss);
    assistant.replaceChildren(heading, note(words.assistantSuggestLead), snippet, actions);
  }

  function renderDevices(data) {
    renderAssistant(data.remote_mcp);
    deviceList.replaceChildren();
    const push = data.push;
    if (push?.enabled) {
      deviceList.append(note(words.pairNotificationsOn(push.environments.join(", "))));
      if (push.content_allowed) deviceList.append(note(words.pairNotificationsContent));
      if (push.refused_environments?.length) {
        deviceList.append(note(words.pairNotificationsRefused(push.refused_environments.join(", "))));
      }
    } else if (push?.reason) {
      deviceList.append(note(`${words.pairNotificationsOff} · ${push.reason}`));
    }
    if (!data.devices.length) {
      deviceList.append(note(words.pairNoDevices));
      return;
    }
    for (const device of data.devices) {
      const by = device.approved_by?.email || (device.approved_by?.credential === "token" ? words.pairAccessToken : words.pairOperator);
      const operates = device.scope === "operate";
      const item = row(
        `${device.name} (${device.platform}) · ${scopeLabel(device.scope)} · ${words.pairDeviceDetails(by, when(device.created_at), when(device.last_seen_at))}`,
        device.id,
        async () => {
          await request(`/api/devices/${encodeURIComponent(device.id)}/remove`, { method: "POST" });
          await refresh();
          message.textContent = words.pairRemoved;
        },
      );
      if (operates) {
        const limit = document.createElement("button");
        limit.type = "button";
        limit.textContent = words.pairLimit;
        limit.addEventListener("click", async () => {
          limit.disabled = true;
          try {
            await request(`/api/devices/${encodeURIComponent(device.id)}/limit`, { method: "POST" });
            await refresh();
            message.textContent = words.pairLimited;
          } catch (error) {
            message.textContent = error.message;
            limit.disabled = false;
          }
        });
        item.append(limit);
      }
      deviceList.append(item);
    }
    const all = document.createElement("button");
    all.type = "button";
    all.textContent = words.pairRemoveAll;
    all.addEventListener("click", async () => {
      all.disabled = true;
      try {
        await request("/api/devices/remove-all", { method: "POST" });
        await refresh();
        message.textContent = words.pairRemovedAll;
      } catch (error) {
        message.textContent = error.message;
        all.disabled = false;
      }
    });
    deviceList.append(all);
  }

  const kindLabel = (kind) => (kind === "human" ? words.externalKindHuman : words.externalKindAgent);
  const stateLabel = (row) => (row.state === "revoked"
    ? words.externalRevoked(when(row.revokedAt))
    : row.state === "device_removed" ? words.externalDeviceRemoved : words.externalLive);

  function closeAsk() {
    asking = null;
    askForm.hidden = true;
    askForm.reset();
  }

  // Ask and Close beside one open engagement.
  function engagementButtons(participant, engagement, line) {
    const ask = document.createElement("button");
    ask.type = "button";
    ask.textContent = words.externalAsk;
    ask.addEventListener("click", () => {
      if (asking?.id !== engagement.id) askForm.reset();
      asking = engagement;
      askForm.querySelector(".access-assign-to").textContent = words.externalAskTitle(participant.name, `${engagement.workspace}/${engagement.work}`);
      askForm.querySelector(".access-assign-files").hidden = engagement.inputLevel === "repo";
      line.append(askForm);
      askForm.hidden = false;
      askForm.elements.objective.focus();
    });
    const close = document.createElement("button");
    close.type = "button";
    close.textContent = words.externalClose;
    close.addEventListener("click", async () => {
      if (!window.confirm(words.externalCloseConfirm(participant.name, `${engagement.workspace}/${engagement.work}`))) return;
      close.disabled = true;
      try {
        await request(`/api/external/engagements/${encodeURIComponent(engagement.id)}/revoke`, { method: "POST" });
        await refresh();
        message.textContent = words.externalClosed;
      } catch (error) {
        message.textContent = error.message;
        close.disabled = false;
      }
    });
    const buttons = document.createElement("span");
    buttons.className = "line-buttons";
    buttons.append(ask, close);
    return buttons;
  }

  function closeStanding() {
    setting = null;
    standingForm.hidden = true;
    standingForm.reset();
  }

  // Whether text-only questions to this participant go out without asking:
  // turning it off is one press, turning it on opens the form that says what
  // it means.
  function standingRow(participant, { standing_text_unavailable: unavailable, can_enable_standing_text: canEnable }) {
    const said = words.externalStanding;
    const state = standingTextState(participant, { unavailable: unavailable === true, canEnable: canEnable === true }, words, when);
    const box = document.createElement("div");
    box.className = "access-standing";
    const line = row(state.text, null, null);
    if (state.canSet) {
      const set = document.createElement("button");
      set.type = "button";
      set.textContent = state.on ? said.change : said.turnOn;
      set.addEventListener("click", () => {
        standingForm.reset();
        setting = participant.id;
        standingForm.querySelector(".access-standing-to").textContent = said.title(participant.name);
        standingForm.querySelector("button").textContent = state.on ? said.save : said.submit;
        if (state.on) standingForm.elements.limit.value = String(participant.standingText.daily_limit);
        box.append(standingForm);
        standingForm.hidden = false;
        standingForm.elements.days.focus();
      });
      line.append(set);
    }
    if (state.canEnd || unsettled.has(participant.id)) {
      const end = document.createElement("button");
      end.type = "button";
      end.textContent = said.turnOff;
      end.addEventListener("click", async () => {
        end.disabled = true;
        try {
          const ended = await request(`/api/external/participants/${encodeURIComponent(participant.id)}/end-standing-text`, { method: "POST" });
          const left = ended?.unsent_left ?? null;
          if (left === 0) unsettled.delete(participant.id);
          else unsettled.add(participant.id);
          if (setting === participant.id) closeStanding();
          await refresh();
          message.textContent = left === 0 ? said.turnedOff : said.unsentLeft(left);
        } catch (error) {
          message.textContent = error.message;
          end.disabled = false;
        }
      });
      line.append(end);
    }
    box.append(line);
    if (state.on) {
      const { daily_limit, used_24h } = participant.standingText;
      const remaining = daily_limit - used_24h;
      if (remaining > 0) box.append(note(said.remaining(remaining)));
      box.append(note(said.scope));
    }
    if (setting === participant.id) box.append(standingForm);
    return box;
  }

  // Keeps what the person already picked when the lists are read again.
  function renderOpenForm(rows, works) {
    const live = rows.filter((row) => row.state === "live");
    const select = openForm.elements.participant;
    const first = !select.options.length;
    const picked = select.value;
    select.replaceChildren(...live.map((row) => new Option(row.device ? `${row.name} (${row.device})` : row.name, row.id)));
    // A picked participant that is gone leaves nothing picked, not another
    // one, and stays so when the list is read again.
    if (!first) select.value = picked;
    dialog.querySelector("#access-open-works").replaceChildren(...openableWorks(works || []).map((work) => new Option(work.title, work.value)));
    openForm.hidden = !live.length;
  }

  // One element for the dialog's life, so it stays open when the lists are
  // read again. A request's delivery is read only when its button is pressed.
  const traces = document.createElement("details");
  function renderTraces(outbound) {
    const said = words.externalTrace;
    const rows = traceRows(outbound, words);
    // A failed read is said once, above the participants.
    if (!rows?.length) return [];
    const summary = document.createElement("summary");
    summary.textContent = said.title(rows.length);
    traces.replaceChildren(summary, ...rows.map((sent) => {
      const box = document.createElement("div");
      const line = row(`${sent.text} · ${when(sent.createdAt)}`, sent.id, null);
      const detail = document.createElement("div");
      detail.ariaLive = "polite";
      const show = document.createElement("button");
      show.type = "button";
      show.textContent = said.show;
      show.ariaLabel = `${said.show}: ${sent.text}`;
      show.addEventListener("click", async () => {
        show.disabled = true;
        const status = await request(`/api/external/outbound/${encodeURIComponent(sent.id)}/status`, { method: "GET" }).catch(() => null);
        detail.replaceChildren(...traceLines(status, sent.id, words, when).map(note));
        show.disabled = false;
      });
      line.append(show);
      box.append(line, detail);
      return box;
    }));
    return [traces];
  }

  // Expired engagements are absent from the open list. Only the host can
  // decide whether an unsent assignment can be proposed again.
  function renewalRow(participant, assignment) {
    const task = `${assignment.workspace_id}/${assignment.work_id}`;
    const objective = assignment.payload.objective;
    const line = document.createElement("li");
    line.className = "access-renewal";
    line.append(note(words.externalRenewal(task, objective)));
    const renew = document.createElement("button");
    renew.type = "button";
    renew.textContent = words.externalRenew;
    renew.addEventListener("click", async () => {
      if (!window.confirm(words.externalRenewConfirm(participant.name, task, objective))) return;
      renew.disabled = true;
      try {
        const receipt = await request(`/api/external/outbound/${encodeURIComponent(assignment.id)}/renew`, { method: "POST" });
        await refresh();
        message.textContent = words.externalAskResults[sendStatus(receipt)];
      } catch (error) {
        message.textContent = error.message;
        renew.disabled = false;
      }
    });
    line.append(renew);
    return line;
  }

  function renderExternal(participantData, engagementData, devices, outbound, works) {
    const participants = participantData?.participants;
    externalList.replaceChildren();
    if (!participants) {
      externalList.append(note(words.externalUnavailable));
      linkForm.hidden = true;
      openForm.hidden = true;
      closeAsk();
      closeStanding();
      return;
    }
    const rows = externalParticipantRows(participants, engagementData?.engagements ?? null, devices);
    if (!rows.length) externalList.append(note(words.externalNone));
    else if (!outbound) externalList.append(note(words.externalOutboundUnavailable));
    for (const participant of rows) {
      const details = [
        participant.name,
        kindLabel(participant.kind),
        stateLabel(participant),
        participant.device ? words.externalLinkedTo(participant.device) : null,
        words.externalAdded(when(participant.createdAt)),
      ].filter(Boolean).join(" · ");
      const item = row(details, participant.id, null);
      if (participant.state !== "revoked") {
        const revoke = document.createElement("button");
        revoke.type = "button";
        revoke.textContent = words.externalRevoke;
        revoke.addEventListener("click", async () => {
          if (!window.confirm(words.externalRevokeConfirm(participant.name))) return;
          revoke.disabled = true;
          try {
            await request(`/api/external/participants/${encodeURIComponent(participant.id)}/revoke`, { method: "POST" });
            await refresh();
            message.textContent = words.externalRevokedDone;
          } catch (error) {
            message.textContent = error.message;
            revoke.disabled = false;
          }
        });
        item.append(revoke);
      }
      externalList.append(item);
      if (participant.state === "revoked") continue;
      externalList.append(standingRow(participant, participantData));
      const list = document.createElement("ul");
      list.className = "access-external-engagements";
      engagementLines(participant, words, when).forEach((text, index) => {
        const line = document.createElement("li");
        line.textContent = text;
        const engagement = participant.engagements?.[index];
        if (engagement) {
          line.title = `${engagement.workspace} / ${engagement.work} · ${engagement.id}`;
          if (participant.state === "live") line.append(engagementButtons(participant, engagement, line));
          for (const sent of assignmentLines(outbound, engagement.id, words)) line.append(note(sent));
          if (asking?.id === engagement.id) line.append(askForm);
        }
        list.append(line);
      });
      if (participant.state === "live") {
        for (const assignment of outbound || []) {
          if (assignment.participant_id === participant.id && assignment.payload?.type === "assignment" && assignment.renewable === true) {
            list.append(renewalRow(participant, assignment));
          }
        }
      }
      externalList.append(list);
    }
    externalList.append(...renderTraces(outbound));
    // Said once, not on every row.
    if (participantData.can_enable_standing_text !== true && rows.some((row) => row.state === "live")) externalList.append(note(words.externalStanding.signIn));
    if (asking && !rows.some((row) => row.state === "live" && row.engagements?.some((e) => e.id === asking.id))) closeAsk();
    if (setting && !(participantData.can_enable_standing_text === true && rows.some((row) => row.state === "live" && row.id === setting))) closeStanding();
    renderOpenForm(rows, works);
    const free = linkableDevices(devices, participants);
    const select = linkForm.elements.device;
    select.replaceChildren();
    for (const device of free) {
      const option = document.createElement("option");
      option.value = device.id;
      option.textContent = `${device.name} (${device.platform})`;
      select.append(option);
    }
    linkForm.hidden = false;
    linkForm.querySelector("button").disabled = !free.length;
    if (!free.length) {
      const option = document.createElement("option");
      option.value = "";
      option.textContent = words.externalLinkNoDevices;
      select.append(option);
    }
  }

  async function refresh() {
    // An external read that fails says so in its own section; it never
    // hides the devices or operators.
    const external = (path, key) => (externals
      ? request(path, { method: "GET" }).then((data) => (key ? data?.[key] : data) ?? null, () => null)
      : null);
    const [operatorData, viewerData, deviceData, participants, engagementData, outbound, works] = await Promise.all([
      login ? request("/api/operators", { method: "GET" }) : null,
      login ? request("/api/viewers", { method: "GET" }) : null,
      pairing ? request("/api/devices", { method: "GET" }) : null,
      external("/api/external/participants"),
      external("/api/external/engagements"),
      external("/api/external/outbound", "outbound"),
      external("/api/works", "works"),
    ]);
    if (operatorData) renderOperators(operatorData);
    else current.textContent = words.pairTokenOperator;
    if (viewerData) renderViewers(viewerData);
    if (deviceData) renderDevices(deviceData);
    if (externals) renderExternal(participants, engagementData, deviceData?.devices || [], outbound, works);
  }

  openForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    const button = openForm.querySelector("button");
    const { participant, work, days, level } = openForm.elements;
    const target = parseWork(work.value);
    if (!target) {
      message.textContent = words.externalOpenWorkInvalid;
      return;
    }
    button.disabled = true;
    try {
      await request("/api/external/engagements", {
        method: "POST",
        body: JSON.stringify({
          participant: participant.value,
          workspace: target.workspace,
          work: target.work,
          expires_at: Math.floor(Date.now() / 1000) + Number(days.value) * 86400,
          actions: ["converse", "text_result"],
          input_level: level.value,
        }),
      });
      await refresh();
      message.textContent = words.externalOpened;
    } catch (error) {
      message.textContent = error.message;
    } finally {
      button.disabled = false;
    }
  });

  standingForm.querySelector(".access-standing-cancel").addEventListener("click", closeStanding);
  standingForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (!setting) return;
    const button = standingForm.querySelector("button");
    const { days, limit } = standingForm.elements;
    button.disabled = true;
    try {
      await request(`/api/external/participants/${encodeURIComponent(setting)}/standing-text`, {
        method: "POST",
        body: JSON.stringify({ days: Number(days.value), daily_limit: Number(limit.value) }),
      });
      closeStanding();
      await refresh();
      message.textContent = words.externalStanding.turnedOn;
    } catch (error) {
      message.textContent = error.message;
    } finally {
      button.disabled = false;
    }
  });

  askForm.querySelector(".access-assign-cancel").addEventListener("click", closeAsk);
  askForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (!asking) return;
    const button = askForm.querySelector("button");
    const { objective, criterion, repo, files } = askForm.elements;
    button.disabled = true;
    try {
      const receipt = await request("/api/external/assignments", {
        method: "POST",
        body: JSON.stringify({
          engagement: asking.id,
          objective: objective.value.trim(),
          acceptance_criteria: [criterion.value.trim()],
          inputs: assignmentInputs(repo.value, asking.inputLevel === "repo" ? "" : files.value),
        }),
      });
      closeAsk();
      await refresh();
      message.textContent = words.externalAskResults[sendStatus(receipt)];
    } catch (error) {
      message.textContent = error.message;
    } finally {
      button.disabled = false;
    }
  });

  linkForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    const button = linkForm.querySelector("button");
    const device = linkForm.elements.device.value;
    const name = linkForm.elements.name.value.trim();
    if (!device) return;
    if (!name) {
      message.textContent = words.pairExternalNameMissing;
      return;
    }
    button.disabled = true;
    try {
      await request("/api/external/participants/link", {
        method: "POST",
        body: JSON.stringify({ device, name, kind: linkForm.elements.kind.value }),
      });
      linkForm.elements.name.value = "";
      await refresh();
      message.textContent = words.externalLinked;
    } catch (error) {
      message.textContent = error.message;
      button.disabled = false;
    }
  });

  // Look the code up first (grants nothing), show what asked and for
  // what, then approve that exact request.
  pairForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    const input = pairForm.elements.code;
    const button = pairForm.querySelector("button");
    // The code approved later is exactly the one looked up now, never what
    // the field holds when the answer arrives.
    const code = input.value;
    button.disabled = true;
    input.disabled = true;
    try {
      const asked = await pairingFlow.lookup(code);
      if (!asked) return;
      approveWhat.textContent = `${asked.name} (${asked.platform}) · ${scopeLabel(asked.scope)}`;
      // A remote MCP authorization may become an external participant. Offer
      // the choice and default to external — so following the browser flow
      // for a client meant to be external never silently grants Fleet-wide
      // device access. A plain phone pairing shows no choice (device only).
      const external = Boolean(asked.external_eligible);
      approvePrincipal.hidden = !external;
      if (external) {
        approveForm.elements.principal.value = "external";
        approveForm.elements.external_name.value = asked.name || "";
      }
      const asDevice = !external;
      approveOperate.hidden = asDevice ? asked.scope !== "operate" : true;
      approveForm.querySelector(".access-approve-launch").hidden = approveOperate.hidden;
      approveForm.elements.operate.checked = false;
      approveExtName.hidden = !external;
      approveForm.hidden = false;
      pairForm.hidden = true;
      message.textContent = "";
    } catch (error) {
      message.textContent = error.message;
    } finally {
      button.disabled = false;
      input.disabled = false;
    }
  });

  // When the operator flips device↔external on an eligible request, show the
  // device scope controls only for a device approval and the name only for an
  // external one.
  approvePrincipal.addEventListener("change", () => {
    const asExternal = approveForm.elements.principal.value === "external";
    approveExtName.hidden = !asExternal;
    approveOperate.hidden = asExternal;
    approveForm.querySelector(".access-approve-launch").hidden = asExternal;
  });

  function closeApproval() {
    pairingFlow.cancel();
    approveForm.hidden = true;
    approvePrincipal.hidden = true;
    pairForm.hidden = false;
    pairForm.elements.code.value = "";
  }

  approveForm.querySelector(".access-approve-cancel").addEventListener("click", closeApproval);

  approveForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    const button = approveForm.querySelector("button[type=submit]");
    button.disabled = true;
    try {
      // External only when the request is eligible AND the operator chose it.
      const asExternal =
        !approvePrincipal.hidden && approveForm.elements.principal.value === "external";
      if (asExternal) {
        const name = approveForm.elements.external_name.value.trim();
        if (!name) throw new Error(words.pairExternalNameMissing);
        await pairingFlow.approve({ external: true, name });
      } else {
        const scope =
          !approveOperate.hidden && approveForm.elements.operate.checked ? "operate" : "decide";
        await pairingFlow.approve({ scope });
      }
      closeApproval();
      await refresh();
      message.textContent = words.pairPaired;
    } catch (error) {
      message.textContent = error.message;
    } finally {
      button.disabled = false;
    }
  });

  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const input = form.elements.rule;
    const button = form.querySelector("button");
    button.disabled = true;
    try {
      await request("/api/viewers", {
        method: "POST",
        body: JSON.stringify({ rule: toRule(input.value) }),
      });
      input.value = "";
      await refresh();
      message.textContent = "Viewer added.";
    } catch (error) {
      message.textContent = error.message;
    } finally {
      button.disabled = false;
    }
  });
  dialog.querySelector(".share-close").addEventListener("click", () => dialog.close());
  dialog.addEventListener("close", () => dialog.remove());
  document.body.append(dialog);
  dialog.showModal();
  if (showConnection) showQr.click();
  refresh().catch((error) => { message.textContent = error.message; });
}
