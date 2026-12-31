// Home: Tend for Mac's Home in the browser (and in the Windows app's
// WebView2). Lanes, cards, inspector and words follow FleetHomeView.swift;
// the board itself is home-board.mjs. Reads with the operator's credential:
// the dashboard token (kept in localStorage, or added by a proxy such as the
// Windows app, in which case the page never sees it) or the OIDC operator
// session cookie. Everything an agent wrote is set with textContent only.

import { askerReach, blockerHandoff, blockerTarget, boardAttention, buildBoard, byProject, currentReach, digest, expiringApprovals, focusElsewhere, focusItems, followingFocus, fromServerBoard, historyComplete, hostHue, keepPayload, LANES, nextFocus, productOf, tellMessage, replyTarget, reviewQueue, sameTarget, seenPayload, TEND_PROJECT, turnCategory, unannouncedExpiries, withLater } from "./home-board.mjs";
import { languageOf, relativeTime, stringsFor, textOf } from "./home-strings.mjs";
import { itemHash, linkedHostOf, linkedItemOf, reviewReturnTarget, safeHref } from "./needs-model.mjs";
import { mountExplore } from "./explore.mjs";
import { MESSAGES_PATH, messagesReturnPath } from "./messages-model.mjs";
import { legacyLink } from "./legacy-link.mjs";
import { ASSISTANT_TIP_KEY, assistantTipController, openAccessManager, remembered } from "./operators-admin.mjs";
import { openShareManager } from "./sharing-admin.mjs";
import { normalizeLogin, signInHref, signOut, TOKEN_KEY } from "./sign-in.mjs";
import { checkBody, clearPending, dropPending, identityOf, loadPending, pendingEntry, putPending, reconcile } from "./pending-decisions.mjs";
/// The card layout, a per-browser preference like the Mac's
/// `tend.home.cardLayout`: "focus" (waiting first, the default), or the
/// board's "emphasis" and "compact".
const LAYOUT_KEY = "tend.home.cardLayout";
export const REFRESH_MS = 5000;
const LANG = languageOf(globalThis.navigator?.languages || [globalThis.navigator?.language || "en"]);
const S = stringsFor(LANG);
const $ = (id) => document.getElementById(id);
const tx = (value) => textOf(S, value);
/// Each read gives up after this long, so one slow host cannot hold the
/// board (the next poll starts only when this one ended).
const READ_TIMEOUT_MS = 8000;
/// Queue items per host in the board read: tendd's default, and the most it
/// serves (`MAX_QUEUE_LIMIT`).
const HOME_LIMIT = 100;
const HOME_LIMIT_MAX = 500;

const state = {
  data: { decisions: null, history: null, fleet: null, access: null, server: null },
  errors: { decisions: null, fleet: null, history: null },
  connection: "connecting",
  generation: 0,
  /// Items per host the board read asks for (`limit`, raised only by the
  /// person) and the last one it settled at (`shown`): they differ exactly
  /// while a change is being read. `failed`: the last raise was not read.
  more: { limit: HOME_LIMIT, shown: HOME_LIMIT, failed: false },
  lost: false,
  /// May read but not operate (`public_read`, auth off, a signed-in
  /// viewer): Explore and Messages read-only, Home's operator notice.
  readOnly: false,
  selected: null,
  lane: "needsYou",
  turnFilter: "all",
  allTurns: false,
  olderBatch: null,
  /// Dismiss seen on the Older fold: { busy } | { outcome } | { error }.
  dismissSeen: null,
  turnBatch: null,
  collapsedTurn: new Set(),
  olderSuggestion: null,
  layout: "emphasis",
  /// Which page of the shell is showing: home, explore or settings.
  route: "home",
  explore: null,
  /// Whether the last poll asked for the Fleet (Explore's): until then a
  /// link naming a host cannot be told apart from this host.
  fleetSettled: false,
  filter: { host: "", project: "" },
  showOlder: false,
  /// Per lane, which of the Mac's folds are open (helpers, empty,
  /// reviewed); `showOlder` is the older fold.
  folds: { needsYou: {}, running: {}, finished: {}, reviewed: false },
  /// Can't be answered: Close all asked for its one confirmation.
  confirmCloseAll: false,
  /// Create PR and Clean up on an accepted task, by decided card id:
  /// `{ kind, preview, busy, result, error }` (C2-C).
  finish: new Map(),
  reviewScope: "day",
  /// The review sheet's own state: the mode, what was put off with Later
  /// while it is open, the selection, and whether Send Back is open.
  review: { mode: "digest", later: [], selectedId: null, inboxId: null, cardId: null, sendingBack: false, expanded: null, checked: new Set(), confirmAll: false },
  /// The one open composer, as on the Mac: {key, mode, option}.
  composer: null,
  drafts: new Map(),
  /// Inspector replies by unit: { text, target } (see replyTarget).
  replyDrafts: new Map(),
  busy: new Set(),
  /// FYIs marked Seen here: gone from the page before the next read
  /// confirms it (card keys).
  seen: new Set(),
  results: new Map(),
  // A card's decision in flight or unconfirmed: the body sent and its
  // submission key, reused for every retry of that same body
  // (`decision_submission_v1`, docs in decision_submit.rs).
  submissions: new Map(),
  /// Keyed decisions kept across a reload until their receipt is read
  /// (pending-decisions.mjs): for whom, and what. `notices` are what the
  /// check on reopen said, shown atop Your turn until dismissed.
  kept: { identity: null },
  notices: [],
  /// A result's changes by `host\nreview id` (GET …/evidence): {loading},
  /// {data}, or {error}; `open` shows the files and the patch.
  evidence: new Map(),
  /// Bumped whenever access may have changed: an evidence read started
  /// before never lands after.
  accessEpoch: 0,
  revealed: null,
  /// Waiting first: the list's ids at the last draw, its open folds, what
  /// became of telling askers, and the shown agent's screen.
  focusOld: [],
  focusOpen: { running: false, finished: false },
  outcomes: [],
  screen: null,
  timer: null,
  board: null,
};

// ---- Credentials -------------------------------------------------------

/// A link's credential (`#token=…`, or the old `?token=…`) moves into
/// storage and out of the address bar before anything else reads it, and a
/// link the old workbench made becomes the address it now opens
/// (legacy-link.mjs): the credential is never carried into it.
export function bootstrapToken() {
  const { pathname, search, hash } = window.location;
  const { token, href } = legacyLink(pathname, search, hash);
  if (token) {
    try {
      localStorage.setItem(TOKEN_KEY, token);
    } catch {
      // Storage blocked: the session cookie or a proxy may still authorize.
    }
  }
  if (href !== `${pathname}${search || ""}${hash || ""}`) history.replaceState(null, "", href);
}

function authHeaders() {
  let token = null;
  try {
    token = localStorage.getItem(TOKEN_KEY);
  } catch {
    // ignore
  }
  return token ? { Authorization: `Bearer ${token}` } : {};
}

class ApiError extends Error {
  constructor(message, status, auth = false, payload = null) {
    super(message);
    this.status = status;
    this.auth = auth;
    this.payload = payload;
  }
}

async function read(path) {
  let resp;
  try {
    resp = await fetch(path, { credentials: "same-origin", headers: authHeaders(), signal: AbortSignal.timeout?.(READ_TIMEOUT_MS) });
  } catch (error) {
    throw new ApiError(error.message || "network", 0);
  }
  if (resp.status === 401) throw new ApiError("sign in to see what needs you", 401, true);
  if (resp.status === 403) throw new ApiError("signed in without operator access", 403, true);
  if (!resp.ok) throw new ApiError(`${path} → ${resp.status}`, resp.status);
  return resp.json();
}

/// A state change: the credential plus the header the server requires
/// before a session cookie may change anything.
async function write(path, body) {
  let resp;
  try {
    resp = await fetch(path, {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json", "X-Tend-Operator": "1", ...authHeaders() },
      body: JSON.stringify(body),
    });
  } catch (error) {
    // No answer at all: the write may or may not have happened.
    throw new ApiError(error.message || "network", 0);
  }
  const payload = await resp.json().catch(() => null);
  // The auth gate answers with a bare status; a handler's own refusal
  // ("not addressed to you") carries a JSON error and keeps the page.
  if (resp.status === 401 || (resp.status === 403 && !payload?.error)) throw new ApiError("signed in without operator access", resp.status, true);
  if (!resp.ok) throw new ApiError(payload?.error || `${resp.status}`, resp.status, false, payload);
  return payload;
}

function storage() {
  try {
    return globalThis.localStorage;
  } catch {
    return null;
  }
}

const inMemoryPending = new WeakSet();

/// Keep a card's decision across a reload, or (with `null`) forget the
/// one under `submission`. Each submission is its own storage key: another
/// tab's records are never read back and rewritten, and a newer decision
/// on the same card is never forgotten for an older one.
function keep(card, entry, submission = null) {
  const { identity } = state.kept;
  if (entry) {
    if (!putPending(storage(), identity, entry)) inMemoryPending.add(entry);
  } else {
    dropPending(storage(), identity, card, submission);
  }
}

/// The card's in-memory key, dropped only when it is this submission's.
function dropSubmission(card, submission) {
  if (state.submissions.get(card)?.key === submission) state.submissions.delete(card);
}

/// Whom the reads just answered, or `null` when they do not say.
function identityNow(access, queueAuthorized) {
  let token = null;
  try {
    token = storage()?.getItem(TOKEN_KEY) || null;
  } catch {
    // ignore
  }
  // A paired device can read its decision queue even when /api/access
  // refuses its token. Scope its receipts to that accepted credential.
  return identityOf(access || (queueAuthorized && token ? {} : null), token, window.location.origin);
}

/// The page opened (or the identity changed) with decisions still kept:
/// load this identity's — anyone else's are dropped — and ask what became
/// of each. Asking never sends a decision again.
function openKept(identity) {
  if (!identity || identity === state.kept.identity) return;
  state.kept = { identity };
  state.notices = [];
  for (const entry of loadPending(storage(), identity)) {
    if (entry.startRecovery) settleKept(entry, null);
    checkKept(entry);
  }
}

/// Whether `entry` is still what is kept for its card (here or by another
/// tab): a newer decision, or one already settled, supersedes it.
function stillKept(entry) {
  if (inMemoryPending.has(entry)) return state.submissions.get(entry.card)?.key === entry.submission;
  return loadPending(storage(), state.kept.identity).some((e) => e.card === entry.card && e.submission === entry.submission);
}

async function checkKept(entry) {
  const epoch = state.accessEpoch;
  let receipt = null;
  try {
    receipt = (await write("/api/decisions/submissions", checkBody(entry)))?.receipt || null;
  } catch (error) {
    if (error.auth) return;
    receipt = null;
  }
  if (epoch !== state.accessEpoch || state.busy.has(entry.card) || !stillKept(entry)) return;
  settleKept(entry, receipt);
  render();
}

/// What a check (or a press of Send again) found for a kept decision.
function settleKept(entry, receipt) {
  const plan = reconcile(receipt);
  if (!plan.keep) keep(entry.card, null, entry.submission);
  if (plan.draft && entry.draft && !state.drafts.has(entry.draft.key)) {
    state.drafts.set(entry.draft.key, entry.draft.text);
    if (!state.composer) state.composer = { key: entry.card, mode: entry.draft.mode, option: entry.draft.option, surface: "board" };
  }
  const held = state.submissions.get(entry.card);
  if (plan.resend && (!held || held.key === entry.submission)) {
    // The card's own button sends this same submission again.
    const { submission, ...unsent } = entry.sent;
    state.submissions.set(entry.card, { sent: `${entry.path}\u0000${JSON.stringify(unsent)}`, key: submission });
  } else if (!plan.resend) {
    dropSubmission(entry.card, entry.submission);
  }
  const words = {
    recorded: S.keptRecorded,
    pending: S.keptPending,
    changed: S.keptChanged,
    gone: S.keptGone,
    unknown: S.keptUnknown,
  };
  const recheck = entry.startRecovery === true && plan.notice === "unknown";
  const earlierRecovery = entry.startRecovery === true && receipt?.state === "recorded_earlier";
  const text = recheck ? S.startUnconfirmed(entry.host)
    : earlierRecovery ? receiptText(receipt, S.recorded)
    : entry.startRecovery && receipt?.host && plan.notice === "recorded" ? S.startRecorded(receipt.host)
    : plan.notice === "elsewhere" ? receiptText(receipt, S.answeredElsewhere("")) : words[plan.notice];
  const notice = { card: entry.card, entry, text, ok: plan.notice === "recorded" && !earlierRecovery, resend: plan.resend && !recheck, recheck, earlierRecovery };
  state.notices = [...state.notices.filter((n) => n.card !== entry.card), notice];
}

/// Send again, pressed: the same submission, as kept. It shares the
/// card's busy state, and a decision made on the card meanwhile retires
/// this notice: then only this submission's own record is touched.
async function sendKept(notice) {
  const { card, entry } = notice;
  if (state.busy.has(card)) return;
  // Another tab may have decided this card since the notice was shown:
  // then this submission is no longer the one kept, and nothing is sent.
  if (!stillKept(entry)) {
    state.notices = state.notices.filter((n) => n !== notice);
    dropSubmission(card, entry.submission);
    render();
    return;
  }
  state.busy.add(card);
  render();
  const epoch = state.accessEpoch;
  const current = () => state.notices.includes(notice);
  try {
    const response = await submit(entry.path, entry.sent, !entry.startRecovery);
    if (epoch !== state.accessEpoch) return;
    keep(card, null, entry.submission);
    dropSubmission(card, entry.submission);
    if (current()) Object.assign(notice, { text: entry.startRecovery ? S.startRecorded(response.receipt.host || entry.host) : S.recorded, ok: true, resend: false });
    setTimeout(refresh, 400);
  } catch (error) {
    if (epoch !== state.accessEpoch) return;
    if (error.auth) return lostAccess(error);
    const receipt = error.payload?.receipt;
    if (receipt && current() && !(entry.startRecovery && error.status >= 500)) {
      settleKept(entry, receipt);
    } else if (receipt && !current()) {
      if (!reconcile(receipt).keep) keep(card, null, entry.submission);
    } else if (current()) {
      if (entry.startRecovery && (error.status === 0 || error.status >= 500)) {
        settleKept(entry, null);
      } else {
        notice.text = error.status === 0 || error.status >= 500 ? S.stillPending : error.message;
      }
    }
  } finally {
    state.busy.delete(card);
    render();
  }
}

/// What the check on reopen said, atop Your turn.
function keptNotices() {
  if (!state.notices.length) return null;
  const box = el("div", "kept-notices");
  for (const notice of state.notices) {
    const row = el("div", `kept-notice ${notice.ok ? "ok" : notice.resend ? "pending" : "settled"}`);
    row.setAttribute("role", "status");
    const words = el("span", "kept-words");
    words.append(el("strong", null, notice.text));
    if (notice.entry.title) words.append(el("span", "kept-title", notice.entry.title));
    row.append(icon(notice.ok ? "check" : "exclaim"), words);
    const actions = el("span", "kept-actions");
    if (notice.recheck) {
      actions.append(button(S.checkStatus, () => checkKept(notice.entry), "btn small"));
      row.append(actions);
      box.append(row);
      continue;
    }
    if (notice.resend) {
      const busy = state.busy.has(notice.card);
      const again = button(busy ? S.sending : S.sendAgain, () => sendKept(notice), "btn small");
      again.disabled = busy || (notice.entry.startRecovery ? !canOperate() : !canWrite());
      actions.append(again);
    }
    const dismiss = button(notice.resend ? S.keptDiscard : S.dismissReport, () => {
      state.notices = state.notices.filter((n) => n !== notice);
      if (notice.resend) {
        keep(notice.card, null, notice.entry.submission);
        dropSubmission(notice.card, notice.entry.submission);
      }
      render();
    }, "btn ghost small");
    dismiss.disabled = state.busy.has(notice.card);
    actions.append(dismiss);
    row.append(actions);
    box.append(row);
  }
  return box;
}

/// A v4 UUID. `crypto.randomUUID` needs a secure context, which a
/// dashboard on a LAN address over plain HTTP is not.
function uuid() {
  if (globalThis.crypto?.randomUUID) {
    try { return globalThis.crypto.randomUUID(); } catch { /* insecure context */ }
  }
  const bytes = new Uint8Array(16);
  globalThis.crypto.getRandomValues(bytes);
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  const hex = [...bytes].map((b) => b.toString(16).padStart(2, "0")).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

/// The key for this card's decision: the one already used for exactly
/// this body, else a new one. An edited answer is a new submission.
function submissionKey(card, path, body) {
  const sent = `${path}\u0000${JSON.stringify(body)}`;
  const held = state.submissions.get(card);
  if (held?.sent === sent) return held.key;
  const key = uuid();
  state.submissions.set(card, { sent, key });
  return key;
}

const RETRY_DELAYS_MS = [400, 1500];

/// Send a decision; on no answer, a 5xx, or a 2xx that does not say this
/// submission is recorded (a keyed decision needs that receipt), send the
/// same submission again a few times, never under a credential other than
/// the one it was pressed with. A settled refusal ends it. Throws the last
/// failure; status 0 means not confirmed.
async function submit(path, body, retry = true) {
  const epoch = state.accessEpoch;
  let failure;
  for (let attempt = 0; attempt <= (retry ? RETRY_DELAYS_MS.length : 0); attempt += 1) {
    if (attempt) await new Promise((resolve) => setTimeout(resolve, RETRY_DELAYS_MS[attempt - 1]));
    if (epoch !== state.accessEpoch) break;
    try {
      const payload = await write(path, body);
      if (!body.submission) return payload;
      const receipt = payload?.receipt;
      if (receipt?.state === "recorded" && receipt.submission === body.submission) return payload;
      failure = new ApiError(S.stillPending, 0);
    } catch (error) {
      if (error.auth || (error.status >= 400 && error.status < 500)) throw error;
      failure = error;
    }
  }
  throw failure;
}

// ---- DOM helpers -------------------------------------------------------

// Fetch only on demand. Keep the full reply out of the board, persisted
// UI state and Markdown rendering. Shell teardown closes share dialogs.
async function showExternalResult(item) {
  if (!canWrite()) return;
  const dialog = el("dialog", "share-dialog");
  dialog.id = "external-result";
  dialog.setAttribute("aria-label", S.externalFullResult);
  const text = el("p", "d-update", S.loading);
  text.setAttribute("aria-live", "polite");
  dialog.append(
    el("h3", null, `@${item.recipient} · ${item.status}`),
    el("p", "external-untrusted", S.externalUntrusted),
    text,
    button(S.close, () => dialog.close()),
  );
  dialog.addEventListener("close", () => dialog.remove());
  document.body.append(dialog);
  dialog.showModal();
  try {
    const result = await read(`/api/external/outbound/${encodeURIComponent(item.row_id)}/result`);
    if (!dialog.open || !canWrite()) return;
    text.textContent = result?.untrusted === true && result.request_id === item.id && typeof result.body === "string"
      ? result.body : S.externalResultUnavailable;
  } catch {
    if (dialog.open) text.textContent = S.externalResultUnavailable;
  }
}

// Home's External group: what waits for the owner's approval before it
// leaves the Fleet, questions from external participants, and their
// results. A participant's text is shown as text, under an untrusted label.
function externalSection(external) {
  const box = el("div", "external-group");
  const rows = [
    [S.externalPending, external.pending, (item) => `${item.kind} → @${item.recipient}: ${item.summary || ""}`],
    [S.externalQuestions, external.questions, (item) => `@${item.recipient}: ${item.body || ""}`],
    [S.externalResults, external.results, (item) => `@${item.recipient} · ${item.status}: ${item.summary || ""}`],
  ];
  for (const [title, items, line] of rows) {
    if (!items?.length) continue;
    box.append(el("div", "project", title));
    for (const item of items) {
      const row = el("div", "external-row", line(item));
      if (item.untrusted) row.append(el("span", "external-untrusted", ` ${S.externalUntrusted}`));
      if (items === external.results && item.untrusted && item.row_id && item.id && canWrite()) {
        row.append(button(S.externalFullResult, () => showExternalResult(item)));
      }
      box.append(row);
    }
  }
  return box;
}

/// Approvals about to expire, atop Your turn: a notice only, the card itself
/// decides. The box and its live region outlive each render, and a timer
/// keeps the time left right while a composer holds the board still.
const approvalExpiry = { box: null, live: null, ticker: null, speak: null, announced: new Set() };
const EXPIRY_TICK_MS = 15_000;

function approvalExpiryBox() {
  const own = approvalExpiry;
  if (!own.box) {
    own.box = el("div", "approval-expiry");
    own.box.setAttribute("role", "group");
    own.box.setAttribute("aria-label", S.approvalExpiryTitle);
    own.live = el("p", "approval-expiry-live");
    own.live.setAttribute("role", "status");
    own.live.setAttribute("aria-live", "polite");
    $("board").append(own.live);
    own.ticker = setInterval(updateApprovalExpiry, EXPIRY_TICK_MS);
  }
  updateApprovalExpiry();
  return own.box;
}

function updateApprovalExpiry() {
  const own = approvalExpiry;
  // Only an operator's own board lists these; a paired device never has one.
  const operator = !state.lost && !state.readOnly && Boolean(state.data.server) && canMarkReviewed();
  const rows = operator ? expiringApprovals(state.data.server.external, Date.now()) : [];
  if (!rows.length) return clearApprovalExpiry();
  const said = (row) => (row.stage === "expired" ? S.approvalExpired : S.approvalExpiresIn(row.stage, row.hours, row.minutes));
  const at = (row) => new Date(row.at).toLocaleString(LANG, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit", timeZoneName: "short" });
  own.box.hidden = false;
  own.box.replaceChildren(el("div", "project", S.approvalExpiryTitle), ...rows.map((row) => {
    const line = el("div", `approval-expiry-row ${row.stage}`);
    const head = el("div", "approval-expiry-when");
    const time = el("time", null, at(row));
    time.dateTime = new Date(row.at).toISOString();
    head.append(el("strong", null, said(row)), time);
    line.append(head, el("div", null, `@${row.recipient}: ${row.summary}`));
    if (row.stage === "expired") line.append(el("div", "approval-expiry-renew", S.approvalRenew(row.recipient)));
    return line;
  }));
  // Announced only where it can be heard: Home, in a visible tab.
  if (state.route !== "home" || document.hidden) return;
  const fresh = unannouncedExpiries(rows, own.announced);
  if (!fresh.length) return;
  const [first] = fresh;
  const words = [S.approvalExpiryAnnounce(first.recipient, said(first), at(first)),
    first.stage === "expired" ? S.approvalRenew(first.recipient) : "",
    fresh.length > 1 ? S.approvalExpiryMore(fresh.length - 1) : ""].filter(Boolean).join(" ");
  // A live region is read when it changes, not when it is added.
  clearTimeout(own.speak);
  own.speak = setTimeout(() => { own.live.textContent = words; }, 100);
}

function clearApprovalExpiry() {
  const own = approvalExpiry;
  clearTimeout(own.speak);
  if (!own.box) return;
  own.box.hidden = true;
  own.box.replaceChildren();
  own.live.textContent = "";
}

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text != null) node.textContent = text;
  return node;
}

function icon(name, extra = "") {
  const node = el("span", `icon i-${name}${extra ? ` ${extra}` : ""}`);
  node.setAttribute("aria-hidden", "true");
  return node;
}

function button(label, onClick, className = "btn", iconName = null) {
  const node = el("button", className);
  node.type = "button";
  if (iconName) node.append(icon(iconName));
  node.append(el("span", null, label));
  node.addEventListener("click", (event) => {
    event.stopPropagation();
    onClick(event);
  });
  return node;
}

/// A row that opens and closes what is under it: a chevron says so.
function foldButton(label, open, onClick) {
  const node = button(label, onClick, `btn ghost small fold${open ? "" : " closed"}`, "chevron");
  node.setAttribute("aria-expanded", String(Boolean(open)));
  return node;
}

/// The same row for a `<details>`, which keeps its own state.
function foldSummary(label) {
  const node = el("summary", "btn ghost small fold");
  node.append(icon("chevron"), el("span", null, label));
  return node;
}

function logo(product) {
  if (product === "claude") {
    const img = el("img", "logo");
    img.src = "/static/icons/logo-claude.svg";
    img.alt = "";
    return img;
  }
  if (product === "openai") return el("span", "logo openai");
  return null;
}

function hostBadge(alias, local) {
  const box = el("span", "hostbadge");
  // A task with nobody on it has no host to name.
  if (!alias) { box.hidden = true; return box; }
  const disc = el("span", `disc hue-${hostHue(alias)}`);
  disc.append(icon(local ? "laptop" : "server"));
  box.append(disc, el("span", null, alias));
  return box;
}

/// A lane's number as the header says it (apps/shared/Design/COUNTS.md):
/// "N of M" under a filter, and Your turn's with "+" when a host's queue
/// was cut or unread.
function laneCountText(lane, data, board = state.board) {
  const text = data.total === undefined ? String(data.count) : S.countOf(data.count, data.total);
  return lane === "needsYou" && board?.partial ? `${text}+` : text;
}

/// Who asked, in the page's language when tendd does not name them.
function askerOf(unit) {
  return unit.asker || (unit.askerMissing ? S.anAgent : "");
}

function when(iso) {
  return relativeTime(iso, Date.now(), LANG);
}

/// A pane's deep link in Explore: pane ids repeat across tmux servers, so
/// the socket picks the right one.
export function paneLink(unit) {
  const params = new URLSearchParams({ pane: unit.pane });
  if (unit.socket) params.set("socket", unit.socket);
  return `/explore#${params}`;
}

function localHost(alias) {
  return Boolean(state.board?.hosts.find((h) => h.alias === alias)?.local) || !state.board?.hosts.length;
}

/// Whether an `/api/access` answer is an operator's.
function operatorAccess(access) {
  return Boolean(access && access.write_authorized !== false && access.mode !== "read_only");
}

function canWrite() {
  return operatorAccess(state.data.access);
}

// Mark reviewed marks a finished unit of the daemon's board. Where /api/access
// answers, it takes write authority; where it is not forwarded (the Windows
// app's proxy forwards the board and this mark, nothing else of the
// operator's), the board read itself is the proof: tendd serves it only to
// an operator credential (a paired device gets 401). Send back, Start Work
// and everything else keep canWrite().
function canMarkReviewed() {
  return state.data.access ? canWrite() : Boolean(state.data.server);
}

/// Tend for Windows' window. Its proxy refuses finishing a task, allowing a
/// permission request and typing into an agent (tend-app `proxy.rs`), so none
/// is offered there.
function inWindowsApp() {
  return window.location.origin === "http://tend.localhost";
}

// ---- Cards -------------------------------------------------------------

function cardKey(unit) {
  return JSON.stringify([unit.host, unit.type, unit.decision || "", unit.id]);
}

function resultLine(key) {
  const result = state.results.get(key);
  if (!result) return null;
  const line = el("p", `result ${result.ok ? "ok" : "error"}`);
  line.setAttribute("role", "status");
  line.append(icon(result.ok ? "check" : "exclaim"), el("span", null, result.text));
  return line;
}

async function decide(unit, path, body, done) {
  const key = cardKey(unit);
  // One decision in flight per card, a recovered Send again included.
  if (state.busy.has(key)) return;
  state.busy.add(key);
  state.results.delete(key);
  render();
  const sent = unit.remote ? { ...body, host: unit.host } : { ...body };
  // Answers and review decisions only (`decision_submission_v1`); Keep
  // takes neither field.
  const keyed = /^\/api\/decisions\/(requests|reviews)\//.test(path);
  if (keyed && Number.isInteger(unit.generation)) sent.generation = unit.generation;
  if (keyed) sent.submission = submissionKey(key, path, sent);
  // A decision made on the card supersedes what a reopen recovered for it.
  state.notices = state.notices.filter((n) => n.card !== key);
  // Saved before it is sent: a reload or a killed tab reads it back.
  const startRecovery = unit.remote && unit.startRecovery && keyed;
  let entry = null;
  if (keyed) {
    const text = typeof body.answer === "string" ? body.answer : typeof body.note === "string" ? body.note : "";
    const open = state.composer?.key === key ? state.composer : null;
    const draft = open && text ? { key: draftKey(key, open.mode, open.option), mode: open.mode, option: open.option || null, text } : null;
    entry = pendingEntry({ card: key, path, sent, title: unit.title, draft, startRecovery, hostNode: unit.hostNode });
    keep(key, entry);
  }
  // The asker hears a result's choice after tendd records it, as it was
  // when the card was opened.
  const message = path.includes("/reviews/") && !inWindowsApp() ? tellMessage(unit.detail || unit.title, body) : null;
  const opened = !message ? null
    : (state.composer?.key === key && state.composer.reach) || askerReach(currentBoard({ filtered: false }), unit);
  // What comes back after access changed is not the next person's to see.
  const epoch = state.accessEpoch;
  try {
    const response = await submit(path, sent, !startRecovery);
    if (epoch !== state.accessEpoch) return;
    // Every composer's draft for this card: the decision is made.
    for (const draft of [...state.drafts.keys()]) if (draft === key || draft.startsWith(`${key}#`)) state.drafts.delete(draft);
    if (state.composer?.key === key) state.composer = null;
    state.submissions.delete(key);
    if (keyed) keep(key, null, sent.submission);
    if (startRecovery && entry) settleKept(entry, response.receipt);
    else state.results.set(key, { ok: true, text: `${done} · ${S.recorded}` });
    if (message) await tellAsker(unit, message, opened);
    setTimeout(refresh, 400);
  } catch (error) {
    if (epoch !== state.accessEpoch) return;
    if (error.auth) return lostAccess(error);
    const receipt = error.payload?.receipt;
    if (startRecovery && (error.status === 0 || error.status >= 500)) {
      if (entry) settleKept(entry, null);
    } else if (receipt && receipt.state !== "pending") {
      // Settled without this decision: a new one gets a new key.
      state.submissions.delete(key);
      if (keyed) keep(key, null, sent.submission);
      state.results.set(key, { ok: false, text: receiptText(receipt, error.message) });
      setTimeout(refresh, 400);
    } else if (receipt || error.status === 0 || error.status >= 500) {
      // Not known to be recorded: the draft and the key stay, and the same
      // button sends this submission again.
      state.results.set(key, { ok: false, text: S.stillPending });
    } else {
      state.submissions.delete(key);
      if (keyed) keep(key, null, sent.submission);
      state.results.set(key, { ok: false, text: error.message });
    }
  } finally {
    state.busy.delete(key);
    render();
  }
}

function reachWords(reach, unit) {
  const words = { unseen: S.reachUnseen, host: S.reachHost(unit.host), terminal: S.reachTerminal, choice: S.reachChoice,
    working: S.reachWorking, prompt: S.reachPrompt, moved: S.reachMoved };
  return words[reach.why] || S.reachPrompt;
}

/// What pressing does, before it is pressed (FleetDecisionDelivery.caption).
function tellNote(unit, returning, reach) {
  if (inWindowsApp()) return el("p", "tell-note", S.tellInBrowser);
  const name = reach?.name || S.theAgent;
  const words = returning
    ? (reach?.ready ? S.tellReturnReady : S.tellReturnAway)
    : (reach?.ready ? S.tellReady : S.tellAway);
  const closes = !returning && unit.work ? ` ${S.tellClosesTask}` : "";
  return el("p", "tell-note", `${words(name)}${closes}`);
}

/// Types the recorded choice into the agent that asked, through the gated
/// `/api/home/tell`: that session, at its prompt, with no dialog on screen.
/// A failure is said and never retried: the text may already be there.
async function tellAsker(unit, text, opened) {
  const epoch = state.accessEpoch;
  const reach = currentReach(opened, askerReach(currentBoard({ filtered: false }), unit));
  let problem = null;
  if (!reach.ready) {
    problem = reachWords(reach, unit);
  } else {
    try {
      const body = { pane: reach.pane, session_id: reach.session, text };
      if (reach.socket) body.socket = reach.socket;
      const sent = await write("/api/home/tell", body);
      if (sent?.submitted === false) problem = S.reachUnsubmitted;
    } catch (error) {
      const said = String(error.message || "");
      if (error.status === 0 || said.includes("may have been typed")) problem = S.reachUnknown;
      else if ([401, 403, 404].includes(error.status)) problem = S.reachRefused;
      else if (said.startsWith("session mismatch")) problem = S.reachMoved;
      else if (said.startsWith("target_not_idle")) problem = said.includes("choice or a permission") ? S.reachChoice : S.reachPrompt;
      else problem = said;
    }
  }
  if (epoch !== state.accessEpoch) return;
  const name = reach.name || opened.name || S.theAgent;
  // One the agent got says nothing more once there is a newer one.
  state.outcomes = [{ id: cardKey(unit), title: unit.title, name, problem },
    ...state.outcomes.filter((item) => item.problem && item.id !== cardKey(unit)).slice(0, 4)];
  renderOutcomes();
}

function renderOutcomes() {
  const box = $("outcomes");
  box.hidden = !state.outcomes.length;
  box.replaceChildren(...state.outcomes.map((item) => {
    const row = el("div", `outcome-row${item.problem ? " failed" : ""}`);
    const dismiss = button("", () => {
      state.outcomes = state.outcomes.filter((other) => other !== item);
      renderOutcomes();
    }, "btn ghost icon-only", "xmark");
    dismiss.setAttribute("aria-label", S.close);
    row.append(icon(item.problem ? "exclaim" : "check"),
      el("span", null, `${item.problem ? S.notTold(item.name, item.problem) : S.told(item.name)} · ${item.title}`), dismiss);
    return row;
  }));
}

/// The task's path under `/api/tasks/`.
function taskPath(task, what) {
  return `/api/tasks/${encodeURIComponent(task.workspace)}/${encodeURIComponent(task.work)}/${what}`;
}

/// Preview (`{dry_run: true}`) or, with the preview's token, do Create PR
/// ("pr") or Clean up ("cleanup") on an accepted task.
async function finishStep(unit, kind, token = null) {
  const entry = { ...(state.finish.get(unit.id) || {}), kind, busy: true, error: null };
  if (!token) {
    entry.preview = null;
    entry.result = null;
    entry.committed = null;
  }
  state.finish.set(unit.id, entry);
  render();
  const epoch = state.accessEpoch;
  try {
    const body = token ? { token } : { dry_run: true };
    if (unit.remote) body.host = unit.host;
    const answer = await write(taskPath(unit.task, kind), body);
    if (token) {
      entry.preview = null;
      entry.result = answer;
    } else {
      entry.preview = answer;
    }
  } catch (error) {
    if (epoch !== state.accessEpoch) return;
    if (error.auth) return lostAccess(error);
    const receipt = error.payload?.receipt;
    if (token && receipt?.state !== "pending") entry.preview = null;
    entry.error = token && error.status === 0 ? S.finishUnconfirmed(unit.host) : error.message;
  } finally {
    entry.busy = false;
    render();
  }
}

/// "Commit them as <title>": exactly the files Create PR's preview listed,
/// on the task's branch; then Create PR is previewed again.
async function commitStep(unit, token) {
  const entry = state.finish.get(unit.id) || {};
  entry.busy = true;
  entry.error = null;
  render();
  const epoch = state.accessEpoch;
  try {
    const body = { token };
    if (unit.remote) body.host = unit.host;
    const answer = await write(taskPath(unit.task, "commit"), body);
    if (epoch !== state.accessEpoch) return;
    await finishStep(unit, "pr");
    const after = state.finish.get(unit.id);
    if (after) after.committed = answer;
    render();
  } catch (error) {
    if (epoch !== state.accessEpoch) return;
    if (error.auth) return lostAccess(error);
    if (error.payload?.receipt?.state !== "pending") entry.preview = null;
    entry.error = error.status === 0 ? S.finishUnconfirmed(unit.host) : error.message;
    entry.busy = false;
    render();
  }
}

/// The commit Create PR offers first, line by line.
function commitLines(offer) {
  const lines = [];
  if (offer.files?.length) {
    lines.push(S.commitAs(offer.message || ""));
    for (const file of offer.files) lines.push(S.commitFile(file.change, file.path));
  }
  for (const left of offer.left_out || []) lines.push(S.commitLeftOut(left.path, left.reason));
  return lines;
}

/// What the preview says, line by line.
function finishLines(kind, preview) {
  if (kind === "pr") {
    const offer = preview.commit ? commitLines(preview.commit) : [];
    if (preview.reason) return [String(preview.reason), ...offer];
    if (preview.existing_url) return [S.prAlreadyOpen];
    const lines = [S.prPushes(preview.branch || "?", preview.remote || "?", preview.remote_url || "?", preview.repo || "?", preview.base || "?", preview.commits || 0)];
    if (preview.uncommitted) lines.push(S.prUncommitted);
    return [...lines, ...offer];
  }
  if (preview.reason) return [String(preview.reason)];
  const lines = (preview.close || []).map((p) => S.cleanCloses(p.pane, p.agent));
  for (const pane of preview.keep_panes || []) lines.push(S.cleanKeepsPane(pane));
  const tree = preview.worktree;
  if (tree) lines.push(tree.remove ? S.cleanRemovesTree(tree.path, tree.branch || "?") : S.cleanKeepsTree(tree.path, tree.reason || ""));
  if (preview.nothing) lines.push(S.cleanNothing);
  return lines;
}

/// What was done, in words, with the PR's link when one was opened.
function finishResult(kind, result) {
  const box = el("div", "finish-result");
  if (kind === "pr") {
    box.append(el("span", null, result.created ? S.prOpened : S.prAlreadyOpen));
    const href = safeHref(result.url);
    if (href) {
      const link = el("a", "btn ghost", S.openPr);
      link.href = href;
      link.target = "_blank";
      link.rel = "noopener";
      box.append(link);
    }
    return box;
  }
  const parts = [];
  if (result.closed?.length) parts.push(S.cleanClosed(result.closed.join(", ")));
  if (result.removed_worktree) parts.push(S.cleanRemoved(result.removed_worktree));
  if (result.worktree_kept) parts.push(S.cleanKept(result.worktree_kept));
  for (const [pane, why] of result.skipped || []) parts.push(S.cleanLeft(pane, why));
  box.append(el("span", null, parts.length ? parts.join(" ") : S.cleanNothing));
  return box;
}

function finishActions(unit) {
  const entry = state.finish.get(unit.id) || {};
  const box = el("div", "finish");
  box.append(el("div", "task-done", S.taskDone));
  const row = el("div", "row");
  const pr = button(S.createPr, () => finishStep(unit, "pr"), "btn");
  const clean = button(S.cleanUp, () => finishStep(unit, "cleanup"), "btn ghost");
  pr.disabled = clean.disabled = !!entry.busy;
  row.append(pr, clean);
  box.append(row);
  if (entry.preview) {
    const panel = el("div", "finish-preview");
    panel.append(el("div", null, S.finishOn(unit.host)));
    for (const line of finishLines(entry.kind, entry.preview)) panel.append(el("div", null, line));
    const actions = el("div", "row end");
    actions.append(button(S.cancel, () => {
      entry.preview = null;
      render();
    }, "btn ghost"));
    const href = entry.kind === "pr" ? safeHref(entry.preview.existing_url) : null;
    const offer = entry.kind === "pr" && !href ? entry.preview.commit : null;
    if (offer?.token && offer.files?.length) {
      const commit = button(S.commitThem, () => commitStep(unit, offer.token), entry.preview.enabled ? "btn" : "btn primary");
      commit.disabled = !!entry.busy;
      actions.append(commit);
    }
    if (href) {
      const link = el("a", "btn primary", S.openPr);
      link.href = href;
      link.target = "_blank";
      link.rel = "noopener";
      actions.append(link);
    } else if (entry.kind === "pr" ? entry.preview.enabled : !entry.preview.nothing) {
      const go = button(entry.kind === "pr" ? S.createPrNow : S.cleanUpNow, () => finishStep(unit, entry.kind, entry.preview.token), "btn primary");
      go.disabled = !!entry.busy;
      actions.append(go);
    }
    panel.append(actions);
    box.append(panel);
  }
  if (entry.committed) {
    const said = S.committed(entry.committed.files || 0, entry.committed.branch || "?");
    box.append(el("p", "finish-result", [said, entry.committed.index_warning].filter(Boolean).join(" ")));
  }
  if (entry.result) box.append(finishResult(entry.kind, entry.result));
  if (entry.error) box.append(el("p", "result error", entry.error));
  return box;
}

/// What a refused decision's receipt says, in the person's words.
function receiptText(receipt, fallback) {
  const said = receipt.answer || receipt.note || receipt.detail || "";
  const by = receipt.by ? ` (${receipt.by})` : "";
  if (receipt.state === "changed") return S.changedSince;
  if (receipt.state === "recorded_earlier") return S.recordedEarlier(said);
  if (receipt.state === "answered_elsewhere") return S.answeredElsewhere(`${said}${by}`.trim());
  return fallback;
}

/// A composer's draft is its own: an answer never becomes a decline's
/// reason, nor a Return note an Accept's.
function draftKey(key, mode, option) {
  return `${key}#${mode}${option ? `#${option}` : ""}`;
}

function openComposer(unit, mode, prefill = null, option = null, surface = "board") {
  const key = cardKey(unit);
  // One composer, on the copy of the card it was opened from: a task's
  // page shows its decisions again beside the board.
  state.composer = { key, mode, option, surface };
  if (unit.decision === "review") state.composer.reach = askerReach(currentBoard({ filtered: false }), unit);
  if (prefill != null) state.drafts.set(draftKey(key, mode, option), prefill);
  render();
  const area = document.querySelector?.(`textarea[data-key="${CSS.escape(key)}"][data-surface="${surface}"]`);
  area?.focus?.();
}

function composer(unit) {
  const key = cardKey(unit);
  const { mode, option } = state.composer;
  const box = el("div", "composer");
  const area = el("textarea", "field");
  area.rows = 2;
  area.dataset.key = key;
  area.dataset.surface = state.composer.surface || "board";
  area.maxLength = unit.decision === "question" ? 16384 : 1024;
  const sharedApproval = unit.action === "approval" && (!unit.remote || approvesHere(unit));
  area.placeholder = mode === "decline" ? S.reasonOptional : mode === "approve" ? S.noteOptional : unit.decision === "question" ? S.yourAnswer : S.noteOptional;
  const drafted = draftKey(key, mode, option);
  area.value = state.drafts.get(drafted) || "";
  if (option && unit.decision !== "question") box.append(el("div", "chosen", S.acceptWith(option)));
  const row = el("div", "row end");
  const cancel = button(S.cancel, () => {
    state.composer = null;
    render();
  }, "btn ghost");
  const questionPath = `/api/decisions/requests/${encodeURIComponent(unit.id)}`;
  const reviewPath = `/api/decisions/reviews/${encodeURIComponent(unit.id)}`;
  let primary;
  if (unit.decision === "question" && mode === "decline") {
    primary = button(S.decline, () => decide(unit, questionPath, { answer: area.value, declined: true, ...(sharedApproval ? { approval: "declined" } : {}) }, S.declined), "btn primary");
    row.append(cancel, primary);
  } else if (mode === "approve") {
    primary = button(S.approve, () => decide(unit, questionPath, { answer: area.value, approval: "approved" }, S.approved), "btn primary");
    row.append(cancel, primary);
  } else if (unit.decision === "question") {
    primary = button(S.send, () => decide(unit, questionPath, { answer: area.value }, S.answered), "btn primary");
    row.append(cancel, primary);
  } else if (option || mode === "accept") {
    // An option chosen: accept with it (docs: apps/shared/Design/CARDS.md).
    if (unit.patchIncomplete) box.append(el("div", "sub", unit.patchIncomplete));
    primary = button(unit.patchIncomplete ? S.acceptIncomplete : S.accept, () => {
      const body = { disposition: unit.patchIncomplete ? "accept_without_complete_patch" : "accepted", option };
      if (area.value.trim()) body.note = area.value;
      decide(unit, reviewPath, body, S.accepted);
    }, "btn primary");
    row.append(cancel, primary);
  } else {
    // Return: the note is optional.
    primary = button(S.returnForChanges, () => {
      const body = { disposition: "returned" };
      if (area.value.trim()) body.note = area.value;
      decide(unit, reviewPath, body, S.returned);
    }, "btn primary");
    row.append(cancel, primary);
  }
  // Only an answer needs text: a reason or a note is optional.
  const needsText = unit.decision === "question" && mode === "answer";
  const sync = () => {
    primary.disabled = needsText && !area.value.trim();
  };
  area.addEventListener("input", () => {
    if (area.value) state.drafts.set(drafted, area.value);
    else state.drafts.delete(drafted);
    sync();
  });
  area.addEventListener("keydown", (event) => {
    if (event.key === "Enter" && (event.metaKey || event.ctrlKey) && !primary.disabled) {
      event.preventDefault();
      primary.click();
    } else if (event.key === "Escape") {
      state.composer = null;
      render();
    }
  });
  sync();
  if (unit.decision === "review") box.append(tellNote(unit, mode === "return", state.composer.reach));
  box.append(area, row);
  return box;
}

function overflowMenu(items) {
  const menu = el("details", "menu overflow-menu more");
  const summary = el("summary", "btn icon-only");
  summary.setAttribute("aria-label", S.more);
  summary.append(icon("ellipsis"));
  const pop = el("div", "popover");
  for (const [label, action, cls] of items) {
    pop.append(button(label, () => {
      menu.open = false;
      action();
    }, `btn ghost small ${cls || ""}`));
  }
  menu.append(summary, pop);
  menu.addEventListener("click", (event) => event.stopPropagation());
  return menu;
}

const LANE_STATUS = {
  needsYou: ["statusYourTurn", "hand"],
  running: ["statusWorking", "working"],
  finished: ["statusFinished", "done"],
};

/// The state, who, where and when on one subdued line (the emphasis
/// layout's meta line).
function metaLine(lane, parts) {
  const row = el("div", "meta");
  if (lane) {
    const [word, glyph] = LANE_STATUS[lane];
    const status = el("span", `state ${lane}`);
    status.append(icon(glyph), el("span", null, S[word]));
    row.append(status);
  }
  row.append(...parts.filter(Boolean));
  return row;
}

function checksBox(checks) {
  const box = el("div", `checks ${checks.passed ? "pass" : "fail"}`);
  const top = el("div", "head");
  const ran = checks.ranAt ? when(checks.ranAt) : "";
  top.append(icon(checks.passed ? "seal-pass" : "seal-fail"), el("span", null, `${S.checksRan(checks.passedCount, checks.total)}${ran ? ` · ${ran}` : ""}`));
  box.append(top);
  for (const line of checks.lines) {
    const row = el("div", `line ${line.cls}`);
    const how = !line.how ? "" : line.how.timedOut ? S.checkTimedOut : line.how.exit !== undefined ? S.checkExit(line.how.exit) : S.checkKilled;
    row.append(icon(line.cls === "pass" ? "check" : "xmark"), el("span", null, S.checkLine(line.ok, line.label, how)));
    box.append(row);
    if (line.tail) box.append(el("pre", null, line.tail));
  }
  return box;
}

/// The asker's account: the summary, the recommendation, the evidence.
function account(unit) {
  const nodes = [];
  if (unit.detail) nodes.push(el("div", "d-detail", unit.detail));
  // What the asker added since asking: an answer is checked against it.
  if (unit.updates?.length) {
    const list = el("div", "d-updates");
    list.append(el("div", "d-updates-head", S.addedSince));
    for (const update of unit.updates) list.append(el("div", "d-update", String(update.body || "")));
    nodes.push(list);
  }
  if (unit.recommendation) {
    const rec = el("div", "d-rec");
    rec.append(icon("bulb"), el("span", null, unit.recommendation));
    nodes.push(rec);
  }
  if (unit.evidence.length) {
    const chips = el("div", "chips");
    for (const chip of unit.evidence) {
      const node = chip.href ? el("a", "chip-e") : el("span", `chip-e ${chip.tone || ""}`);
      if (chip.href) {
        node.href = chip.href;
        node.target = "_blank";
        node.rel = "noopener noreferrer";
        node.title = chip.href;
      }
      node.append(icon(chip.icon), el("span", null, chip.text));
      chips.append(node);
    }
    nodes.push(chips);
  }
  return nodes;
}

/// Options, then Answer… / Other… or Accept / Return…, or the composer.
function answering(unit, surface = "board") {
  const key = cardKey(unit);
  const open = (...args) => openComposer(...args, surface);
  const nodes = [];
  if (unit.remote && unit.action === "approval" && !approvesHere(unit)) {
    const dashboard = unit.approvalDashboard;
    // Why not here: only a paired device with operate access approves on
    // another host (signed by this dashboard as its Fleet hub, verified
    // there); an operator session decides on the host's own dashboard.
    // A host that cannot take it (an older tend, observe-only) is said as such.
    const why = el("div", "sub", unit.ownerApprovals ? S.approvalElsewhere(unit.host) : S.approvalHostOnly(unit.host));
    if (dashboard && canDecide()) {
      try {
        const url = new URL(dashboard);
        if (url.protocol === "https:" && !url.username && !url.password) {
          url.hash = itemHash(unit.id);
          const link = el("a", "btn", S.openApproval(unit.host));
          link.href = url.href;
          link.target = "_blank";
          link.rel = "noopener noreferrer";
          return [link, why];
        }
      } catch {
        // An unusable dashboard link falls back to the exact request ID.
      }
    }
    return [el("div", "flag", S.approvalOn(unit.host, unit.id)), why];
  }
  if (unit.actionable === false) {
    nodes.push(el("div", "flag", S.decideOn(unit.host)));
    return nodes;
  }
  if (!canDecide()) return nodes;
  // An FYI owes no answer: no answer box, only Seen. Opening it marks
  // nothing; only this button does.
  if (unit.fyi) {
    const row = el("div", "row");
    const seen = button(S.seen, () => markSeen(unit), "btn ghost small");
    seen.title = S.seenHelp;
    seen.disabled = state.busy.has(key);
    row.append(seen);
    return [row];
  }
  if (unit.remote && unit.startRecovery) {
    if (!canOperate()) return [el("div", "flag", S.needsOperator)];
    if (state.notices.some((notice) => notice.card === key && (notice.recheck || notice.ok || notice.earlierRecovery))) return nodes;
    const path = `/api/decisions/requests/${encodeURIComponent(unit.id)}`;
    const row = el("div", "row");
    row.append(
      button(S.retryRecovery, () => decide(unit, path, { answer: "Retry" }, S.recorded), "btn"),
      button(S.discardRecovery, () => decide(unit, path, { answer: "Discard" }, S.recorded), "btn ghost"),
    );
    return [row];
  }
  const sharedApproval = unit.action === "approval" && (!unit.remote || approvesHere(unit));
  if (unit.options.length) {
    const list = el("div", "options");
    unit.options.forEach((option, index) => {
      const row = el(sharedApproval ? "div" : "button", "option");
      row.append(el("span", "n", String(index + 1)), el("span", "t", option));
      if (!sharedApproval) {
        row.type = "button";
        row.title = S.optionHelp;
        row.addEventListener("click", () => (unit.decision === "question" ? open(unit, "answer", option, null) : open(unit, "accept", null, option)));
      }
      list.append(row);
    });
    nodes.push(list);
    if (unit.decision === "review" && state.composer?.key !== key) {
      nodes.push(tellNote(unit, false, askerReach(currentBoard({ filtered: false }), unit)));
    }
  }
  if (state.composer?.key === key && (state.composer.surface || "board") === surface) {
    nodes.push(composer(unit));
  } else if (unit.decision === "question") {
    const row = el("div", "row");
    row.append(
      sharedApproval
        ? button(`${S.approve}…`, () => open(unit, "approve", null, null), "btn")
        : unit.options.length
        ? button(S.other, () => open(unit, "answer", null, null), "btn ghost")
        : button(S.answer, () => open(unit, "answer", null, null), "btn"),
      button(`${S.decline}…`, () => open(unit, "decline", null, null), "btn ghost"),
    );
    nodes.push(row);
  } else {
    const row = el("div", "row");
    row.append(
      button(S.accept, () => unit.patchIncomplete ? open(unit, "accept", null, null) : decide(unit, `/api/decisions/reviews/${encodeURIComponent(unit.id)}`, { disposition: "accepted" }, S.accepted), "btn"),
      button(S.returnForChanges, () => open(unit, "return", null, null), "btn ghost"),
    );
    nodes.push(row);
  }
  return nodes;
}

/// Whether this reader approves `unit`, an approval card on another host,
/// right here: a paired device with operate access (`remote_approvals`)
/// on a host that takes the owner's verified decision (`owner_approvals`).
function approvesHere(unit) {
  return unit.remote && unit.ownerApprovals === true && state.data.decisions?.remote_approvals === true && canDecide();
}

/// "Verified: owner via <device> (hub <node>)" for a decision or request the
/// owner's paired device made, as its host verified it.
function verifiedChip(verified) {
  if (!verified) return null;
  const chip = el("span", "who verified", S.verifiedOwner(verified.device, verified.hub));
  chip.title = verified.hubNode ? S.verifiedOwnerHelp(verified.hubNode) : "";
  return chip;
}

function decisionMenu(unit) {
  if (unit.fyi || unit.actionable === false || !canDecide()) return null;
  // Decline is on the card itself; Withdraw (a review) stays in ⋯.
  return unit.decision === "question"
    ? null
    : overflowMenu([[S.withdraw, () => decide(unit, `/api/decisions/reviews/${encodeURIComponent(unit.id)}`, { disposition: "withdrawn" }, S.withdrawn), "danger"]]);
}

/// A question or a result to review. `emphasis`: the status-emphasis card
/// (FleetDecisionCard.emphasisBody); otherwise the plain card the details
/// panel shows.
function decisionCard(unit, emphasis = state.layout === "emphasis", surface = "board", autoLoadChanges = false) {
  const key = cardKey(unit);
  const busy = state.busy.has(key);
  const card = el("article", `card decision${emphasis ? " emphasis needsYou" : ""}${busy ? " busy" : ""}`);
  card.dataset.id = unit.id;
  card.dataset.host = unit.host;
  const question = unit.decision === "question";
  const changes = unit.decision === "review" ? resultChanges(unit, autoLoadChanges) : null;
  if (emphasis) {
    const head = el("div", "e-kind");
    head.append(icon(question ? "question-fill" : "checklist"), el("span", "kind", kindWord(unit)));
    if (busy) head.append(el("span", "when", S.sending));
    const menu = decisionMenu(unit);
    if (menu) head.append(menu);
    card.append(head, el("div", "e-title", tx(unit.title)));
    const inset = el("div", "inset");
    if (unit.checks) inset.append(checksBox(unit.checks));
    inset.append(...account(unit));
    if (changes) inset.append(changes);
    inset.append(...answering(unit, surface));
    card.append(inset);
    const result = resultLine(key);
    if (result) card.append(result);
    card.append(metaLine(null, [
      askerOf(unit) ? el("span", "who", askerOf(unit)) : null,
      el("span", null, unit.host),
      unit.project && unit.project !== TEND_PROJECT ? el("span", "repo", `· ${unit.project}`) : null,
      el("span", "when", when(unit.since)),
    ]));
    return card;
  }
  const head = el("div", "d-head");
  head.append(icon(question ? "question" : "checklist", "kind-icon"), el("span", "kind", kindWord(unit)));
  if (askerOf(unit)) head.append(el("span", "who", askerOf(unit)));
  if (unit.remote) head.append(el("span", "who", unit.host));
  head.append(el("span", "when", busy ? S.sending : when(unit.since)));
  const menu = decisionMenu(unit);
  if (menu) head.append(menu);
  card.append(head);
  if (unit.checks) card.append(checksBox(unit.checks));
  card.append(el("div", "d-title", tx(unit.title)), ...account(unit));
  if (changes) card.append(changes);
  card.append(...answering(unit, surface));
  const result = resultLine(key);
  if (result) card.append(result);
  return card;
}

/// A card's kind in words: an FYI, a question or a result to review.
function kindWord(unit) {
  return unit.fyi ? S.fyi : unit.decision === "question" ? S.question : S.review;
}

function canDecide() {
  // A paired device or a proxy may not read /api/access; the queue read
  // itself already proved the credential may decide.
  return state.data.access ? canWrite() || state.data.access.login?.role === "operator" : true;
}

function stageBar(unit) {
  const bar = el("div", "stagebar");
  for (const stage of unit.stages) bar.append(el("span", stage.state));
  return bar;
}

function headlineText(unit) {
  if (typeof unit.headline === "string") return unit.headline;
  if (unit.headline?.key === "state") return S.stateLabels[unit.headline.state] || unit.headline.state || "";
  if (unit.headline?.key) return tx(unit.headline);
  if (unit.headline?.text) return unit.headline.text;
  return "";
}

function workCard(unit) {
  const card = el("button", `card work emphasis ${unit.lane}${state.selected === unit.id ? " selected" : ""}`);
  card.type = "button";
  card.dataset.id = unit.id;
  card.setAttribute("aria-expanded", String(state.selected === unit.id));
  card.addEventListener("click", () => select(state.selected === unit.id ? null : unit.id));
  const titleRow = el("div", "title-row");
  if (unit.orphanHelper) titleRow.append(el("span", "pill", S.helperPill));
  titleRow.append(el("div", "e-title", tx(unit.title)));
  card.append(titleRow);
  const single = unit.stages.length === 1;
  if (!(unit.lane === "finished" && single)) {
    card.append(stageBar(unit));
    const line = el("div", "stage-line");
    line.append(el("span", "name", unit.stages.find((s) => s.state !== "done")?.name || unit.stages[0].name));
    if (!single) line.append(el("span", "n", `${unit.stages.filter((s) => s.state === "done").length}/${unit.stages.length}`));
    card.append(line);
  }
  const inset = el("div", "inset");
  const text = headlineText(unit);
  if (text) inset.append(el("div", "headline", text));
  if (unit.handledLimit) {
    const flag = el("div", "flag");
    flag.append(icon("hourglass"), el("span", null, S.limitHandled));
    inset.append(flag);
  }
  if (unit.inBackground) {
    const flag = el("div", "flag");
    flag.title = S.backgroundHelp;
    flag.append(icon("hourglass"), el("span", null, S.inBackground));
    inset.append(flag);
  }
  if (inset.children.length) card.append(inset);
  const marks = (unit.products?.length ? unit.products : [unit.product]).slice(0, 3).map(logo).filter(Boolean);
  card.append(metaLine(unit.lane, [
    ...marks,
    hostBadge(unit.host, !unit.remote),
    unit.project && unit.project !== TEND_PROJECT ? el("span", "repo", `· ${unit.project}`) : null,
    el("span", "when", when(unit.since)),
  ]));
  return card;
}

/// One row of the compact list: a status dot, the title, the host and how
/// long ago (FleetCompactRow). Selecting it opens its details.
function compactRow(unit) {
  const lane = unit.type === "decision" ? "needsYou" : unit.lane;
  const key = selectionKey(unit);
  const row = el("button", `row-c ${lane}${state.selected === key ? " selected" : ""}`);
  row.type = "button";
  row.dataset.id = unit.id;
  if (unit.type === "decision") row.dataset.host = unit.host;
  row.setAttribute("aria-expanded", String(state.selected === key));
  row.addEventListener("click", () => select(state.selected === key ? null : key));
  row.append(el("span", "dot-c"));
  if (unit.type === "decision") row.append(icon("question", "kind-icon"));
  row.append(el("span", "title", tx(unit.title)), el("span", "host", unit.host), el("span", "when", when(unit.since)));
  return row;
}

/// The outcome in words: what was decided, and for a closure why.
function outcomeText(unit) {
  if (unit.outcome === "closedByTend" && unit.subjectGone) return `${S.closedByTend}: ${S.subjectGoneReason(S.causes[unit.subjectGone] || S.causes.other)}`;
  if (unit.outcome === "closedByTend") return `${S.closedByTend}: ${S.closeReasons[unit.reason] || unit.reasonText}`;
  if (unit.closure) return (unit.closure.by === "tend" ? S.closedByTendAskerGone : S.closedAskerGone)(S.causes[unit.closure.cause] || S.causes.other);
  const word = S[unit.outcome] || unit.outcome;
  return unit.note ? `${word}: ${unit.note}` : word;
}

/// What was decided, in Finished: the decision, the outcome in the inset,
/// who decided it on the meta line.
function decidedCard(unit) {
  const card = el("article", `card decided emphasis finished ${unit.outcome}`);
  card.dataset.id = unit.id;
  card.append(el("div", "e-title", tx(unit.title)));
  const inset = el("div", "inset");
  const outcome = el("div", "outcome");
  const positive = ["accepted", "answered", "reviewed"].includes(unit.outcome);
  outcome.append(icon(positive ? "check" : "turn"), el("span", null, outcomeText(unit)));
  inset.append(outcome);
  if (unit.taskLeftOpen) inset.append(el("div", "task-note", S.taskLeftOpen(unit.taskLeftOpen)));
  card.append(inset);
  if (unit.task) {
    card.append(unit.canFinishTask && !state.readOnly && !inWindowsApp()
      ? finishActions(unit)
      : el("p", "task-note", unit.canFinishTask && inWindowsApp() ? S.finishInBrowser : S.askFinishOperator(unit.host)));
  }
  card.append(metaLine("finished", [
    icon(unit.decision === "question" ? "question" : "checklist"),
    unit.by ? el("span", "who", S.by(unit.by)) : null,
    verifiedChip(unit.verified),
    hostBadge(unit.host, !unit.remote),
    el("span", "when", when(unit.since)),
  ]));
  return card;
}

function canOperate() {
  return canDecide() && (canWrite() || state.data.decisions?.can_allow_provider_permissions === true);
}

function permissionCards(unit) {
  return (unit.providerApprovals || []).map((permission) => {
    const key = `provider-permission:${permission.id}`;
    const card = el("section", "card decision");
    card.append(el("div", "e-title", `${S.permissionRequest} · ${permission.tool}`));
    const details = el("details", "inset");
    details.append(el("summary", null, S.permissionDetails), el("pre", "permission-detail", permission.detail));
    card.append(details);
    const actions = el("div", "row");
    const submit = async (choice) => {
      if (state.busy.has(key)) return;
      state.busy.add(key);
      render();
      try {
        await write(`/api/decisions/provider-permissions/${encodeURIComponent(permission.id)}`, {
          session_id: permission.session_id, choice,
        });
        state.results.set(key, { ok: true, text: S.sentToAgent });
      } catch (error) {
        if (error.auth && error.status === 401) return lostAccess(error);
        state.results.set(key, { ok: false, text: error.status === 409 ? S.openAgentToAnswer : error.message });
      } finally {
        state.busy.delete(key);
        void refresh();
      }
    };
    if (!state.results.get(key)?.ok && canDecide()) {
      if (canOperate() && !inWindowsApp()) {
        actions.append(button(S.allowOnce, () => submit("allow_once"), "btn primary"));
      }
      actions.append(button(S.denyPermission, () => submit("deny"), "btn"));
      for (const control of actions.children) control.disabled = state.busy.has(key);
      card.append(actions);
      if (inWindowsApp()) card.append(el("p", "sub", S.allowInBrowser));
    }
    const result = resultLine(key);
    if (result) card.append(result);
    return card;
  });
}

function laterMenu(unit) {
  if (!unit.laterRevision || !canDecide()) return null;
  const key = `later:${cardKey(unit)}`;
  const put = async (choice) => {
    state.results.delete(key);
    try {
      const now = new Date();
      const tomorrow = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1, 9);
      await write("/api/decisions/later", {
        id: unit.laterID,
        revision: unit.laterRevision,
        choice,
        tomorrow: tomorrow.toISOString(),
      });
      await refresh();
    } catch (error) {
      if (error.auth) return lostAccess(error);
      state.results.set(key, { text: error.message });
      render();
    }
  };
  const menu = el("div", "row");
  if (unit.deferred) {
    menu.append(button(S.returnNow, () => put(null), "btn ghost small"));
  } else {
    const options = el("details");
    options.append(foldSummary(S.later));
    for (const [choice, label] of [["hour", S.oneHour], ["tomorrow", S.tomorrow], ["until_change", S.untilChange]]) {
      options.append(button(label, () => put(choice), "btn ghost small"));
    }
    menu.append(options);
  }
  if (state.results.has(key)) menu.append(el("span", "flag", state.results.get(key).text));
  return menu;
}

function outsideMenu(unit) {
  const recheckLabel = unit.waitingOutside && unit.recheckAt
    ? el("span", "meta", S.recheck + " · " + new Date(unit.recheckAt).toLocaleString()) : null;
  if (!unit.canWaitOutside || unit.deferred || !canDecide()) return recheckLabel;
  const box = el("div", "row");
  const problem = el("span", "flag");
  const save = async (control, waiting) => {
    control.disabled = true;
    try {
      await write("/api/decisions/outside", { authority: unit.laterID, generation: unit.generation, waiting });
      box.querySelector("details")?.removeAttribute("open");
      await refresh();
    } catch (error) {
      if (error.auth) return lostAccess(error);
      problem.textContent = error.message;
    } finally { control.disabled = false; }
  };
  if (unit.waitingOutside) {
    if (recheckLabel) box.append(recheckLabel);
    box.append(button(S.returnNow, (event) => save(event.currentTarget, null), "btn small"));
  } else {
    const menu = el("details");
    const form = el("form", "composer");
    const date = el("input");
    date.type = "datetime-local";
    date.required = true;
    const note = el("input");
    note.maxLength = 1024;
    const dateLabel = el("label", null, S.recheck);
    dateLabel.append(date);
    const noteLabel = el("label", null, S.outsideNote);
    noteLabel.append(note);
    const submit = el("button", "btn small", S.save);
    submit.type = "submit";
    form.append(dateLabel, noteLabel, submit);
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      save(submit, { recheck_at: new Date(date.value).toISOString(), note: note.value.trim() || null });
    });
    menu.append(foldSummary(S.outside), form);
    box.append(menu);
  }
  box.append(problem);
  return box;
}

function unitCard(unit) {
  const permissions = permissionCards(unit);
  const card = state.layout === "compact" ? compactRow(unit)
    : unit.type === "decision" ? decisionCard(unit)
    : unit.type === "decided" ? decidedCard(unit)
    : workCard(unit);
  const later = unit.waitingOutside ? null : laterMenu(unit);
  const outside = outsideMenu(unit);
  const wake = S.snoozeWake[unit.snoozeWake];
  if (!later && !outside && !permissions.length && !wake) return card;
  const group = el("div", "permission-cards");
  group.append(card, ...permissions);
  if (wake) group.append(el("div", "meta", wake));
  if (outside) group.append(outside);
  if (later) group.append(later);
  return group;
}

// ---- Lanes -------------------------------------------------------------

const LANE_WORDS = {
  needsYou: ["yourTurn", "yourTurnSub", "yourTurnEmpty"],
  running: ["inProgress", "inProgressSub", "inProgressEmpty"],
  finished: ["finished", "finishedSub", "finishedEmpty"],
};

function noteText(note) {
  if (note.key === "observeOnly") return `${note.host}: ${S.observeOnly}`;
  if (note.key === "unavailable") return `${note.host}: ${S.unavailable(note.what)}`;
  if (note.key === "hostState") return `${note.host}: ${S.hostState(note.state)}${note.error ? ` · ${note.error}` : ""}`;
  if (note.key === "more") return `${note.host}: …`;
  return String(note.text || "");
}

/// Read up to `limit` items per host from now on. One change at a time: a
/// press while one is being read does nothing.
function readUpTo(limit) {
  const { more } = state;
  if (more.limit !== more.shown || limit === more.limit) return;
  more.limit = limit;
  more.failed = false;
  render();
  refresh();
}

/// Under Your turn's notes when a host's queue was cut: read more of it, up
/// to what tendd serves, and back. It never says the list is whole; the
/// notes and the count's "+" say what is missing. Only the daemon's board
/// takes a limit, so the fallback queue offers no larger read.
function readMoreRow(notes) {
  const { limit, shown, failed } = state.more;
  const served = Boolean(state.data.server);
  const cut = served && notes.some((note) => note.key === "more");
  const reading = limit !== shown;
  if (!cut && !reading && shown === HOME_LIMIT) return null;
  const row = el("div", "row load-more");
  const words = reading ? S.loading
    : cut && failed ? S.moreFailed(shown)
    : cut && shown >= HOME_LIMIT_MAX ? S.moreCapped(shown)
    : served && shown > HOME_LIMIT ? S.moreShown(shown) : null;
  if (words) {
    const line = el("span", "lane-note quiet", words);
    line.setAttribute("role", "status");
    row.append(line);
  }
  const offer = (label, to) => {
    const control = button(label, () => readUpTo(to), "btn ghost small");
    control.disabled = reading;
    row.append(control);
  };
  if (cut && shown < HOME_LIMIT_MAX) {
    const next = Math.min(shown * 2, HOME_LIMIT_MAX);
    offer(S.showMore(next), next);
  }
  if (shown > HOME_LIMIT) offer(S.showFewer(HOME_LIMIT), HOME_LIMIT);
  return row;
}

function turnFilterControls() {
  const controls = el("div", "seg turn-filters");
  controls.setAttribute("role", "group");
  controls.setAttribute("aria-label", S.yourTurn);
  for (const [filter, label] of [
    ["all", S.scopeAll], ["questions", S.questions], ["approvals", S.approvals], ["results", S.results],
  ]) {
    const option = button(label, () => {
      if (state.turnFilter !== filter) clearOlderPreview();
      state.turnFilter = filter;
      const selected = findSelected(state.selected);
      if (selected?.lane === "needsYou" && filter !== "all" && turnCategory(selected) !== filter) state.selected = null;
      render();
      document.querySelector(`.turn-filters [data-turn-filter="${filter}"]`)?.focus({ preventScroll: true });
    });
    option.dataset.turnFilter = filter;
    option.setAttribute("aria-pressed", String(state.turnFilter === filter));
    controls.append(option);
  }
  return controls;
}

function filterTurnLane(data) {
  const matching = (units) => units?.filter((unit) => turnCategory(unit) === state.turnFilter);
  return {
    ...data,
    approvals: matching(data.approvals),
    groups: data.groups.map((group) => ({ ...group, units: matching(group.units) })).filter((group) => group.units.length),
    older: matching(data.older),
    overdue: matching(data.overdue),
    deferred: matching(data.deferred),
    account: matching(data.account),
    waiting: matching(data.waiting),
    cantAnswer: null,
    fyi: null,
  };
}

function openTurnBatch(units, label, stale = false) {
  const cards = units.filter(u => u.triage).map(u => ({
    target: u.triage, title: tx(u.title), waiting: u.canWaitOutside, canClose: u.staleClose,
  }));
  state.turnBatch = { cards, label, stale, selected: new Set(cards.map(c => c.target.authority)),
    recheck: "", busy: false, receipts: new Map() };
  render();
}

async function submitTurnBatch(batch, action) {
  const cards = batch.cards.filter(c => batch.selected.has(c.target.authority) &&
    (!batch.stale || (action === "snooze_project" ? c.target.project_revision : c.waiting)));
  batch.busy = true;
  render();
  try {
    for (let i = 0; i < cards.length; i += 8) {
      const receipts = await write("/api/decisions/triage", { cards: cards.slice(i, i + 8).map(c => c.target), action });
      if (state.turnBatch !== batch) return;
      for (const receipt of receipts) batch.receipts.set(receipt.authority, receipt.error || S.triageSaved);
    }
  } catch (error) {
    if (error.auth) return lostAccess(error);
    batch.error = error.message;
  } finally {
    batch.busy = false;
    if (state.turnBatch === batch) { await refresh(); render(); }
  }
}

function turnBatchPanel(batch) {
  const box = el("section", "composer");
  box.append(el("strong", null, batch.label));
  if (batch.receipts.size || batch.error) {
    for (const card of batch.cards) {
      const receipt = batch.receipts.get(card.target.authority);
      if (receipt) box.append(el("div", "meta", card.title + " · " + receipt));
    }
    if (batch.error) box.append(el("div", "flag", batch.error));
  } else {
    const selectAll = batch.selected.size !== batch.cards.length;
    box.append(button(selectAll ? S.selectAllCards : S.clearCards, () => {
      batch.selected = new Set(selectAll ? batch.cards.map(c => c.target.authority) : []);
      render();
    }, "btn ghost small"));
    for (const card of batch.cards) {
      const label = el("label", "row");
      const check = el("input");
      check.type = "checkbox";
      check.checked = batch.selected.has(card.target.authority);
      check.onchange = () => {
        if (check.checked) batch.selected.add(card.target.authority);
        else batch.selected.delete(card.target.authority);
        render();
      };
      label.append(check, el("span", null, card.title));
      box.append(label);
    }
    const date = el("input");
    date.type = "datetime-local";
    date.value = batch.recheck;
    date.oninput = () => { batch.recheck = date.value; };
    const label = el("label", null, S.recheck);
    label.append(date);
    const picked = batch.cards.filter(c => batch.selected.has(c.target.authority));
    const wait = button(S.outside, () => submitTurnBatch(batch, { waiting: {
      recheck_at: (batch.recheck ? new Date(batch.recheck) : new Date(Date.now() + 30 * 86400000)).toISOString(),
    } }), "btn small");
    wait.disabled = !picked.some(c => c.waiting);
    const snooze = button(S.snoozeProject, () => submitTurnBatch(batch, "snooze_project"), "btn small");
    snooze.disabled = !picked.some(c => c.target.project_revision);
    box.append(label, wait, snooze, el("small", null, S.projectReturns));
    if (batch.stale) {
      const close = button(S.staleClose, () => {
        state.turnBatch = null;
        loadOlder({ action: "preview_stale", cards: picked.filter(c => c.canClose).map(c => c.target) }, 0, true);
      }, "btn small");
      close.disabled = !picked.some(c => c.canClose) || Boolean(state.olderBatch);
      box.append(close);
    }
  }
  box.append(button(S.pairClose, () => { state.turnBatch = null; render(); }, "btn ghost small"));
  if (batch.busy) for (const control of box.querySelectorAll("input,button")) control.disabled = true;
  return box;
}

function renderTurnGroup(body, group) {
  const project = group.project === TEND_PROJECT ? S.fromTend : group.project || S.noProject;
  const hosts = new Map();
  for (const unit of group.units) {
    if (!hosts.has(unit.host)) hosts.set(unit.host, []);
    hosts.get(unit.host).push(unit);
  }
  for (const [host, units] of hosts) {
    const key = JSON.stringify([group.projectID ?? group.project, host]);
    const label = [project, host].filter(Boolean).join(" · ");
    const closed = state.collapsedTurn.has(key);
    const header = el("div", "project");
    const toggle = foldButton(label + " (" + units.length + ")", !closed, () => {
      if (closed) state.collapsedTurn.delete(key); else state.collapsedTurn.add(key);
      render();
    });
    header.append(toggle);
    if (units.some(u => u.triage) && canDecide()) {
      const triage = button(S.triage, () => openTurnBatch(units, label), "btn ghost small");
      triage.disabled = Boolean(state.turnBatch?.busy);
      header.append(triage);
    }
    body.append(header);
    if (!closed) for (const unit of units) body.append(unitCard(unit));
  }
}

function renderLane(lane, data) {
  const [title, sub, empty] = LANE_WORDS[lane];
  // Anything to show, folded or not: Finished's count is its main list
  // only, so a lane of folded units is not empty.
  const folded = [data.older, data.olderDecided, ...Object.values(data.folds || {})].some((list) => list?.length);
  const any = Boolean(data.count || data.groups.length || folded || data.deferred?.length || data.account?.length || data.waiting?.length);
  const section = el("section", `lane ${lane}${any ? " has-items" : ""} ${state.layout}`);
  section.setAttribute("aria-label", S[title]);
  const head = el("header", "lane-head");
  const count = laneCountText(lane, data);
  head.append(el("h2", null, S[title]), el("span", "count", count), el("span", "sub", S[sub]));
  const filtered = lane === "needsYou" && state.turnFilter !== "all";
  if (filtered) data = filterTurnLane(data);
  const body = el("div", "lane-body");
  const error = state.errors[lane === "needsYou" ? "decisions" : lane === "running" ? "fleet" : "history"];
  if (error) {
    const line = el("div", "lane-note");
    line.append(icon("exclaim"), el("span", null, error));
    body.append(line);
  }
  if (lane === "needsYou") {
    body.append(approvalExpiryBox());
    if (state.board?.turnTargeting) body.append(turnScope());
    const kept = keptNotices();
    if (kept) body.append(kept);
  }
  for (const note of data.notes) {
    const line = el("div", "lane-note quiet");
    line.append(el("span", null, noteText(note)));
    body.append(line);
  }
  const readMore = lane === "needsYou" ? readMoreRow(data.notes) : null;
  if (readMore) body.append(readMore);
  if (filtered&& !data.groups.length && ![data.approvals, data.older, data.overdue, data.deferred, data.account, data.waiting].some((units) => units?.length)) {
    body.append(el("div", "lane-empty", S.noMatchingDecisions));
  }
  // External participants come first: what waits for the owner before it
  // leaves the Fleet as its own cards, then their questions and results.
  if (lane === "needsYou" && data.approvals?.length) {
    const header = el("div", "project external-approvals");
    header.append(icon("people"), el("span", null, S.externalPending), el("span", "n", String(data.approvals.length)));
    body.append(header, ...data.approvals.map(unitCard));
  }
  if (lane === "needsYou" && data.external?.count) {
    const folds = state.folds[lane];
    body.append(foldButton(folds.external ? S.hideExternal : S.externalCount(data.external.count), folds.external, () => {
      folds.external = !folds.external;
      render();
    }));
    if (folds.external) body.append(externalSection(data.external));
  }
  if (lane === "needsYou" && state.turnBatch && canDecide()) body.append(turnBatchPanel(state.turnBatch));
  const several = data.groups.length > 1;
  if (lane === "needsYou" && canDecide() && !state.turnBatch) {
    const shown = [...(data.approvals || []), ...data.groups.flatMap(g => g.units), ...(data.older || []).filter(u => !u.fyi)];
    const stale = [...new Map([...shown, ...(data.overdue || [])]
      .filter(u => u.stale && u.triage).map(u => [u.triage.authority, u])).values()];
    const tools = el("div", "row lane-tools");
    if (state.olderBatch?.stale) body.append(olderBatch([]));
    else if (stale.length) {
      tools.append(button(S.stalePrompt(stale.length), () => openTurnBatch(stale, S.staleTriage, true), "btn small"));
    }
    if (shown.filter(u => u.triage).length > 1) {
      tools.append(button(S.selectCards, () => openTurnBatch(shown, S.yourTurn), "btn small"));
    }
    if (tools.children.length) body.append(tools);
  }
  for (const group of data.groups) {
    if (lane === "needsYou") { renderTurnGroup(body, group); continue; }
    if (several) {
      const header = el("div", "project");
      const system = group.project === TEND_PROJECT;
      header.append(icon(system ? "server" : "folder"), el("span", null, system ? S.fromTend : group.project || S.noProject), el("span", "n", String(group.units.length)));
      body.append(header);
    }
    for (const unit of group.units) body.append(unitCard(unit));
  }
  // "Nothing needs you" only when every queue was read whole.
  if (!filtered && !any && !error && !(lane === "needsYou" && state.board?.partial)) body.append(el("div", "lane-empty", S[empty]));
  // The group, or only what the last Close all did once it emptied the
  // group: that report stays until the person dismisses it.
  if (data.cantAnswer?.count) body.append(cantAnswerSection(data.cantAnswer));
  else if (lane === "needsYou" && !filtered && state.results.has(CANT_ANSWER_KEY)) body.append(cantAnswerReport());
  const fyi = lane === "needsYou" ? fyiSection(data.fyi) : null;
  if (fyi) body.append(fyi);
  const fold = (list, open, show, hide, toggle, count = list?.length) => {
    if (!list?.length) return;
    body.append(foldButton(open ? hide : show(count), open, () => {
      toggle();
      render();
    }));
    if (open) for (const unit of list) body.append(unitCard(unit));
  };
  // Each lane opens its own folds (FleetLaneColumn's own toggles).
  const open = state.folds[lane];
  fold(data.folds?.helpers, open.helpers, S.foldHelpers, S.hideHelpers, () => (open.helpers = !open.helpers));
  fold(data.folds?.empty, open.empty, S.foldEmpty, S.hideEmpty, () => (open.empty = !open.empty));
  // One "Earlier" row: everything idle over a day, folded, never closed.
  if (lane === "needsYou") {
    if (state.board?.olderSuggestions && canDecide() && state.route === "home") {
      const offer = olderSuggestion(data.older || []);
      if (offer) body.append(offer);
    }
    fold(data.older, open.older, S.olderCount, S.hideOlder, () => (open.older = !open.older));
    if (state.board?.bulkOlder && !state.olderBatch?.stale && ((open.older && data.older?.length && canDecide()) || state.olderBatch)) {
      body.append(olderBatch(data.older || []));
    }
    if (state.board?.dismissSeen && canDecide() && state.route === "home") {
      const row = dismissSeenRow(data.older || []);
      if (row) body.append(row);
    }
    const deferred = data.deferred || [];
    const overdue = data.overdue || [];
    if (deferred.length || overdue.length) {
      body.append(foldButton(open.deferred ? S.hideDeferred : S.deferredCount(deferred.length + overdue.length), open.deferred, () => {
        open.deferred = !open.deferred;
        render();
      }));
      if (open.deferred) {
        for (const [word, cards] of [[S.overdue, overdue], [S.later, deferred]]) {
          if (cards.length) {
            body.append(el("div", "project", word));
            for (const card of cards) body.append(unitCard(card));
          }
        }
      }
    }
    fold(data.waiting, open.waiting, S.waitingCount, S.hideWaiting, () => (open.waiting = !open.waiting));
    fold(data.account, open.account, S.accountCount, S.hideAccount, () => (open.account = !open.account));
  } else {
    fold(data.older, open.older, S.earlierCount, S.hideEarlier, () => (open.older = !open.older), data.earlier ?? data.older?.length);
  }
  // Decided history, apart from the work units' rows.
  fold(data.folds?.olderDecided || data.olderDecided, open.olderDecided, S.olderDecidedCount, S.hideOlderDecided, () => (open.olderDecided = !open.olderDecided));
  if (lane === "finished" && data.folds?.reviewed?.length) {
    body.append(button(S.showReviewed(data.folds.reviewed.length), () => {
      state.folds.reviewed = true;
      render();
    }, "btn ghost small fold"));
  } else if (lane === "finished" && state.folds.reviewed && state.board?.server) {
    body.append(button(S.hideReviewed, () => {
      state.folds.reviewed = false;
      render();
    }, "btn ghost small fold"));
  }
  section.append(head);
  if (lane === "needsYou") section.append(turnFilterControls());
  section.append(body);
  return section;
}

// ---- FYI (C1-A) ------------------------------------------------------------

/// What the person is told, not asked: below Your turn's decisions, outside
/// its number. Each row reads like a question but has only Seen.
function fyiSection(group) {
  const units = (group?.units || []).filter((unit) => !state.seen.has(cardKey(unit)));
  const hidden = (group?.units?.length || 0) - units.length;
  const count = Math.max(units.length, (group?.count || 0) - hidden);
  if (!count) return null;
  const box = el("div", "fyi-group");
  box.setAttribute("aria-label", S.fyi);
  const head = el("div", "project fyi-head");
  head.append(el("span", null, S.fyi), el("span", "n", String(count)), el("span", "sub", S.fyiNote));
  box.append(head);
  for (const unit of units) box.append(unitCard(unit));
  if (count > units.length) box.append(el("div", "lane-note quiet", S.fyiMore(count - units.length)));
  return box;
}

/// Seen: tendd records who saw it and completes it, on its own host. The
/// row leaves at once; a refusal is said on the row, in the server's words.
async function markSeen(unit) {
  const key = cardKey(unit);
  state.busy.add(key);
  state.results.delete(key);
  render();
  const epoch = state.accessEpoch;
  try {
    await write("/api/decisions/seen", seenPayload(unit));
    if (epoch !== state.accessEpoch) return;
    state.seen.add(key);
    if (state.selected === selectionKey(unit)) state.selected = null;
    setTimeout(refresh, 400);
  } catch (error) {
    if (epoch !== state.accessEpoch) return;
    if (error.auth) return lostAccess(error);
    state.results.set(key, { ok: false, text: error.message });
  } finally {
    state.busy.delete(key);
    render();
  }
}

// ---- Can't be answered (docs/proposals/STALE_QUESTIONS.md) ---------------

const CANT_ANSWER_KEY = "cant-answer";

/// Your turn's folded group: questions whose asker is gone, collapsed by
/// default, each with why and since when; Keep puts one back in Your turn,
/// Close all (where the host allows it) declines exactly the listed ones
/// after one confirmation.
function cantAnswerSection(group) {
  const open = Boolean(state.folds.needsYou.cantAnswer);
  const box = el("div", `cant-answer${open ? " open" : ""}`);
  const toggle = button(S.cantAnswer(group.count), () => {
    state.folds.needsYou.cantAnswer = !open;
    if (open) state.confirmCloseAll = false;
    render();
  }, "btn ghost small fold cant-answer-toggle", "chevron");
  toggle.setAttribute("aria-expanded", String(open));
  toggle.title = S.cantAnswerHelp;
  box.append(toggle);
  if (!open) return box;
  box.append(el("p", "cant-answer-help", S.cantAnswerHelp));
  // One Close all per host: each host closes its own, under its own rules.
  const named = group.closeAll.length > 1 || group.closeAll.some((entry) => entry.remote);
  for (const entry of canDecide() ? group.closeAll : []) {
    const host = named ? entry.host : null;
    if (state.confirmCloseAll === entry.host) {
      const confirm = el("div", "confirm-close");
      confirm.setAttribute("role", "alertdialog");
      // What happens, then, on its own line, that it is final.
      confirm.append(el("p", null, S.closeAllConfirm(entry.count, host)), el("p", "undo", S.closeAllUndo));
      const row = el("div", "row end");
      row.append(
        button(S.cancel, () => {
          state.confirmCloseAll = false;
          render();
        }, "btn ghost"),
        button(S.closeN(entry.count), () => closeAll(entry), "btn primary danger"),
      );
      confirm.append(row);
      box.append(confirm);
    } else {
      const row = el("div", "row");
      row.append(button(host ? S.closeAllOn(host) : S.closeAll, () => {
        state.confirmCloseAll = entry.host;
        render();
      }, "btn ghost small"));
      box.append(row);
    }
  }
  const report = cantAnswerReport();
  if (report) box.append(report);
  for (const unit of group.units) box.append(cantAnswerRow(unit));
  if (group.count > group.units.length) box.append(el("div", "lane-note quiet", S.cantAnswerMore(group.count - group.units.length)));
  for (const note of group.notes) box.append(el("div", "lane-note quiet", S.cantAnswerReasons[note.reason](note.host)));
  return box;
}

/// What the last Close all closed and skipped, with Dismiss. Kept apart
/// from the group's count: the refresh after a close may empty it.
function cantAnswerReport() {
  const result = resultLine(CANT_ANSWER_KEY);
  if (!result) return null;
  const box = el("div", "cant-answer-report");
  box.append(result, button(S.dismissReport, () => {
    state.results.delete(CANT_ANSWER_KEY);
    render();
  }, "btn ghost small"));
  return box;
}

/// "Dismiss seen": fold the Older cards shown until they change, with a
/// receipt per card and Undo. Nothing is answered or closed.
function dismissSeenRow(older) {
  const current = state.dismissSeen;
  const targets = older
    .filter((unit) => unit.laterID && unit.laterRevision)
    .map((unit) => ({ kind: "card", id: unit.laterID, revision: unit.laterRevision }));
  if (!targets.length && !current) return null;
  const box = el("div", "dismiss-seen");
  if (current?.outcome) {
    const outcome = current.outcome;
    const line = el("p", "result ok");
    line.setAttribute("role", "status");
    line.append(icon("check"), el("span", null, outcome.restored
      ? S.dismissRestored(outcome.restored)
      : S.dismissedSeen(outcome.dismissed, outcome.kept)));
    box.append(line);
    const list = el("ul", "dismiss-receipts");
    for (const item of outcome.items || []) {
      const word = { dismissed: S.receiptDismissed, kept: S.receiptKept, restored: S.receiptRestored }[item.status] || item.status;
      list.append(el("li", null, `${word} · ${item.title || item.id}${item.reason ? ` — ${item.reason}` : ""}`));
    }
    box.append(list);
    if (outcome.batch) box.append(button(S.undo, () => runDismissSeen({ action: "undo", batch: outcome.batch }), "btn small ghost"));
  }
  if (current?.error) box.append(el("p", "result error", current.error));
  if (targets.length) {
    const action = button(current?.busy ? S.sending : S.dismissSeen(targets.length),
      () => runDismissSeen({ action: "dismiss", targets }), "btn small ghost");
    action.disabled = current?.busy === true;
    box.append(action);
  }
  return box;
}

async function runDismissSeen(request) {
  if (state.dismissSeen?.busy) return;
  state.dismissSeen = { busy: true };
  render();
  const epoch = state.accessEpoch;
  try {
    const outcome = await write("/api/home/dismiss-seen", request);
    if (epoch !== state.accessEpoch) return;
    state.dismissSeen = { outcome };
  } catch (error) {
    if (epoch !== state.accessEpoch) return;
    if (error.auth) return lostAccess(error);
    state.dismissSeen = { error: error.message };
  }
  render();
  refresh();
}

function clearOlderPreview() {
  if (!state.turnBatch?.busy) state.turnBatch = null;
  if (state.olderBatch && state.olderBatch.request.action !== "confirm") state.olderBatch = null;
}

function olderSuggestion(older) {
  if (older.length < 5) { state.olderSuggestion = null; return null; }
  const selection = older.map(({ host, id }) => ({ host, id }));
  const key = JSON.stringify([new Date().toDateString(), selection, older.map((unit) => unit.generation)]);
  if (state.olderSuggestion?.key !== key) {
    const offer = { key, selection };
    state.olderSuggestion = offer;
    write("/api/decisions/older", { action: "suggest", selection }).then((outcome) => {
      if (state.olderSuggestion !== offer || !canDecide()) return;
      const count = (outcome.hosts || []).flatMap((host) => host.items).filter((item) => item.status === "eligible").length;
      if (count >= 5) {
        Object.assign(offer, { count, outcome });
        if (!composing()) render();
      }
    }).catch((error) => { if (error.auth) lostAccess(error); });
  }
  const offer = state.olderSuggestion;
  if (!offer.count || state.olderBatch) return null;
  return button(S.safeOlder(offer.count), () => {
    state.olderBatch = { request: { action: "preview", selection }, outcome: offer.outcome, excluded: 0 };
    offer.count = 0;
    render();
  }, "btn ghost small");
}

function olderBatch(older) {
  const box = el("div", "older-batch");
  const selection = older.map(({ host, id }) => ({ host, id }));
  const batch = state.olderBatch;
  if (!batch) {
    box.append(button(S.olderPreview(older.length), () => loadOlder({ action: "preview", selection }), "btn ghost small"));
    return box;
  }
  if (batch.busy) {
    box.append(el("p", "lane-note", S.loading));
    return box;
  }
  const outcome = batch.outcome;
  if (batch.stale) box.append(el("strong", null, S.staleReview));
  const isPreview = batch.request.action !== "confirm";
  if (batch.error) box.append(el("p", "lane-note", batch.error));
  const items = [];
  for (const host of outcome?.hosts || []) {
    const shown = isPreview && !batch.stale ? host.items.filter((item) => item.status === "eligible") : host.items;
    if (!shown.length) continue;
    const counts = Object.keys(S.olderKinds).flatMap((kind) => {
      const n = shown.filter((item) => item.kind === kind).length;
      return n ? [`${S.olderKinds[kind]} (${n})`] : [];
    });
    box.append(el("strong", "project", `${host.host} · ${counts.join(" · ")}`));
    const rows = el("ul", "older-receipts");
    for (const item of shown) {
      if (isPreview && item.status === "eligible") {
        items.push({ host: host.host, node_id: host.node_id, item: { id: item.id, kind: item.kind, generation: item.generation } });
      }
      const receipt = [item.title || item.id, item.title ? item.id : null,
        isPreview && !batch.stale ? null : S.olderStatuses[item.status], item.reason].filter(Boolean);
      rows.append(el("li", null, receipt.join(" · ")));
    }
    box.append(rows);
  }
  if (outcome) {
    const summary = isPreview ? S.olderExcluded(outcome.kept) : S.olderReport(outcome.removed, outcome.kept + batch.excluded, outcome.unconfirmed);
    box.append(el("p", "lane-note", summary));
  }
  const actions = el("div", "row");
  if (isPreview && items.length && outcome?.confirmation && canDecide()) {
    actions.append(button(S.olderApply(items.length), () => loadOlder({
      action: "confirm", items, confirmation: outcome.confirmation,
    }, outcome.kept, batch.stale), "btn small"));
  }
  if (!isPreview && (batch.error || outcome?.unconfirmed > 0) && canDecide()) {
    actions.append(button(S.retry, () => loadOlder(batch.request, batch.excluded, batch.stale), "btn small"));
  }
  actions.append(button(isPreview ? S.cancel : S.dismissReport, () => {
    state.olderBatch = null;
    render();
  }, "btn ghost small"));
  box.append(actions);
  return box;
}

async function loadOlder(request, excluded = 0, stale = false) {
  if (!canDecide()) return;
  const batch = { request, excluded, stale, busy: true };
  state.olderBatch = batch;
  render();
  try {
    const outcome = await write("/api/decisions/older", request);
    if (state.olderBatch !== batch) return;
    batch.outcome = outcome;
    if (request.action === "confirm") setTimeout(refresh, 400);
  } catch (error) {
    if (state.olderBatch !== batch) return;
    if (error.auth) return lostAccess(error);
    batch.error = request.action === "confirm" && !error.status ? S.olderLost : error.message;
  } finally {
    batch.busy = false;
    render();
  }
}

function cantAnswerRow(unit) {
  const key = cardKey(unit);
  const busy = state.busy.has(key);
  const card = el("article", `card cant-answer-item${busy ? " busy" : ""}`);
  card.dataset.id = unit.id;
  card.dataset.host = unit.host;
  card.append(el("div", "d-title", tx(unit.title)));
  const why = el("div", "why");
  const cause = S.causes[unit.unanswerable.cause] || S.causes.other;
  why.append(icon("exclaim"), el("span", null, unit.unanswerable.since ? `${cause} · ${S.since(when(unit.unanswerable.since))}` : cause));
  card.append(why);
  const meta = [askerOf(unit) ? el("span", "who", askerOf(unit)) : null, el("span", null, unit.host), el("span", "when", when(unit.since))];
  const row = metaLine(null, meta);
  if (unit.keepable && unit.actionable !== false && canDecide()) {
    const keep = button(S.keep, () => decide(unit, "/api/decisions/keep", keepPayload(unit), S.kept), "btn ghost small");
    keep.title = S.keepHelp;
    keep.disabled = busy;
    row.append(keep);
  }
  card.append(row);
  const result = resultLine(key);
  if (result) card.append(result);
  return card;
}

/// Close all on one host: exactly its listed pairs; what was skipped is
/// said, with the host when it is another one.
async function closeAll({ host, remote, payload }) {
  state.confirmCloseAll = false;
  state.busy.add(CANT_ANSWER_KEY);
  state.results.delete(CANT_ANSWER_KEY);
  render();
  const epoch = state.accessEpoch;
  try {
    const outcome = await write("/api/decisions/close-unanswerable", payload);
    if (epoch !== state.accessEpoch) return;
    const closed = Array.isArray(outcome?.closed) ? outcome.closed.length : 0;
    const skipped = Array.isArray(outcome?.skipped) ? outcome.skipped : [];
    const text = skipped.length
      ? `${S.closedCount(closed)} ${S.skippedCount(skipped.length)}: ${skipped.map((s) => `${s.request_id} (${s.reason})`).join("; ")}`
      : S.closedCount(closed);
    state.results.set(CANT_ANSWER_KEY, { ok: !skipped.length, text: remote ? `${host}: ${text}` : text });
    setTimeout(refresh, 400);
  } catch (error) {
    if (epoch !== state.accessEpoch) return;
    if (error.auth) return lostAccess(error);
    state.results.set(CANT_ANSWER_KEY, { ok: false, text: remote ? `${host}: ${error.message}` : error.message });
  } finally {
    state.busy.delete(CANT_ANSWER_KEY);
    render();
  }
}

// ---- Backlog (FleetBacklog.swift) -----------------------------------------

function renderBacklog(records) {
  const section = el("section", `lane backlog ${state.layout}`);
  section.setAttribute("aria-label", S.backlog);
  const head = el("header", "lane-head");
  head.append(el("h2", null, S.backlog), el("span", "count", String(records.length)), el("span", "sub", S.backlogSub));
  const body = el("div", "lane-body");
  for (const record of records) {
    const card = el("article", "card backlog-card");
    const key = `backlog:${record.workspace}/${record.work}`;
    card.dataset.id = `backlog:${record.workspace ?? ""}/${record.work}`;
    const top = el("div", "title-row");
    top.append(el("div", "e-title", record.title || record.work));
    if (record.priority != null) top.append(el("span", "pill", `P${record.priority}`));
    card.append(top);
    if (record.line) card.append(el("div", "headline", record.line));
    const project = record.workspace ? `${S.projectLabel} · ${record.workspace}` : null;
    card.append(el("div", "meta", [project, record.pipeline, record.external].filter(Boolean).join(" · ")));
    if (canWrite() && state.data.access?.capabilities?.work_start) {
      const row = el("div", "row");
      const start = button(S.start, async () => {
        state.busy.add(key);
        render();
        try {
          const body = { work: record.work };
          if (record.workspace) body.workspace = record.workspace;
          if (record.external) body.external = record.external;
          await write("/api/work-control/up", body);
          state.results.delete(key);
          setTimeout(refresh, 600);
        } catch (error) {
          state.results.set(key, { ok: false, text: error.message });
        } finally {
          state.busy.delete(key);
          render();
        }
      }, "btn small", "play");
      start.disabled = state.busy.has(key);
      row.append(start);
      card.append(row);
    }
    const line = resultLine(key);
    if (line) card.append(line);
    body.append(card);
  }
  section.append(head, body);
  return section;
}

function renderScheduled(records) {
  const section = el("section", `lane scheduled ${state.layout}`);
  section.setAttribute("aria-label", S.scheduled);
  const head = el("header", "lane-head");
  head.append(el("h2", null, S.scheduled), el("span", "count", String(records.length)),
    el("span", "sub", S.scheduledSub));
  const body = el("div", "lane-body");
  for (const record of records) {
    const card = el("article", "card");
    const detail = record.state === "waiting"
      ? S.scheduleWait[record.wait] || S.scheduleState.waiting
      : S.scheduleState[record.state] || S.scheduleState.waiting;
    card.append(el("div", "e-title", record.title || record.id), el("div", "meta", detail));
    body.append(card);
  }
  section.append(head, body);
  return section;
}

// ---- Review (FleetReviewView.swift) -------------------------------------

const SCOPES = [["today", "scopeToday"], ["day", "scopeDay"], ["week", "scopeWeek"], ["all", "scopeAll"]];
/// Three ways through the same results (FleetReviewMode); the Mac's
/// default is the digest.
const REVIEW_MODES = [["digest", "rvModeDigest", "list"], ["cards", "rvModeCards", "stack"], ["inbox", "rvModeList", "tray"]];
const REVIEW_MODE_KEY = "tend.home.review.mode";

/// Review counts every finished result, whatever Home's host and project
/// filters show (FleetHomeView passes the unfiltered units).
function reviewBoard() {
  if (!state.data.server) return null;
  return fromServerBoard(state.data.server, { history: null, filter: {}, now: Date.now(), showReviewed: false });
}

/// What is left to review, the results put off with Later last.
function reviewList() {
  const all = reviewBoard();
  return all ? withLater(reviewQueue(all, state.reviewScope), state.review.later) : [];
}

function renderReviewButton(board) {
  const buttonNode = $("review-button");
  if (!buttonNode) return;
  const queue = reviewList();
  buttonNode.hidden = !board.server;
  const badge = $("review-count");
  badge.hidden = !queue.length;
  badge.textContent = queue.length > 99 ? "99+" : String(queue.length);
  if ($("review-dialog")?.open) renderReviewSheet();
}

/// The review's actions, shared by every mode (FleetReviewActions).
const reviewActions = {
  looksGood(unit) {
    state.review.later = state.review.later.filter((id) => id !== unit.id);
    state.review.sendingBack = false;
    markReviewed(unit, `reviewed:${unit.id}`);
  },
  later(unit) {
    state.review.later = [...state.review.later.filter((id) => id !== unit.id), unit.id];
    state.review.sendingBack = false;
    renderReviewSheet();
  },
  open(unit) {
    if (!unit.pane || unit.remote || !state.data.access) return false;
    $("review-dialog").close?.();
    window.location.assign(paneLink(unit));
    return true;
  },
};

function renderReviewSheet() {
  const list = $("review-list");
  const queue = reviewList();
  const mode = state.review.mode;
  $("review-total").textContent = String(queue.length);
  for (const option of document.querySelectorAll("#review-scope button")) {
    option.setAttribute("aria-checked", String(option.dataset.scope === state.reviewScope));
    option.tabIndex = option.dataset.scope === state.reviewScope ? 0 : -1;
  }
  for (const option of document.querySelectorAll("#review-mode button")) {
    option.setAttribute("aria-checked", String(option.dataset.mode === mode));
    option.tabIndex = option.dataset.mode === mode ? 0 : -1;
  }
  list.className = `review-list mode-${mode}`;
  state.review.checked = new Set([...state.review.checked].filter((id) => queue.some((u) => u.id === id)));
  if (!queue.length) {
    const empty = el("div", "review-empty");
    empty.append(icon("test-pass", "big"), el("h3", null, S.reviewEmpty), el("p", null, state.reviewScope === "all" ? S.rvEmptyAll : S.rvEmptyRange));
    list.replaceChildren(empty);
    return;
  }
  if (mode === "cards") list.replaceChildren(...reviewCards(queue));
  else if (mode === "inbox") list.replaceChildren(...reviewInbox(queue));
  else list.replaceChildren(...reviewDigest(queue));
}

/// One result: where it ran, what was asked, what came back
/// (FleetReviewDetail).
function reviewDetail(unit) {
  const box = el("div", "rv-detail");
  box.append(el("h3", "rv-title", tx(unit.title)));
  const owner = unit.focus?.owner || unit.focus?.name || "";
  const meta = el("div", "rv-meta");
  const marks = (unit.products?.length ? unit.products : [unit.product]).slice(0, 3).map(logo).filter(Boolean);
  meta.append(...marks, hostBadge(unit.host, !unit.remote));
  if (unit.project) meta.append(el("span", null, `· ${unit.project}`));
  if (owner) meta.append(el("span", null, `· ${owner}`));
  if (unit.helpers?.length) {
    const helpers = el("span", "helpers");
    helpers.append(icon("people"), el("span", null, String(unit.helpers.length)));
    meta.append(helpers);
  }
  if (unit.since) meta.append(el("span", "when", `· ${when(unit.since)}`));
  box.append(meta);
  const asked = unit.review?.asked;
  if (asked) box.append(reviewBlock(S.rvAsked, el("p", "rv-asked", asked)));
  const report = el("div", "rv-report");
  report.append(...markdown(unit.review?.result || headlineText(unit)));
  const reportBox = [report];
  if (unit.review?.resultCut) reportBox.push(el("p", "rv-cut", S.rvReportCut));
  box.append(reviewBlock(S.rvReport, ...reportBox));
  return box;
}

/// The agent's report as the Mac draws it (MarkdownContent): headings,
/// lists, code blocks, paragraphs, inline code and bold. Built as nodes, so
/// nothing in the text is ever read as markup.
export function markdown(source) {
  const blocks = [];
  const lines = String(source || "").split(/\r?\n/);
  let paragraph = [];
  let list = null;
  let listTag = null;
  const flush = () => {
    if (paragraph.length) blocks.push(inline(el("p"), paragraph.join(" ")));
    paragraph = [];
    list = null;
  };
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    const trimmed = line.trim();
    if (trimmed.startsWith("```")) {
      flush();
      const code = [];
      for (i += 1; i < lines.length && !lines[i].trim().startsWith("```"); i += 1) code.push(lines[i]);
      const pre = el("pre");
      pre.append(el("code", null, code.join("\n")));
      blocks.push(pre);
      continue;
    }
    if (!trimmed) {
      flush();
      continue;
    }
    const heading = /^(#{1,6})\s+(.*)$/.exec(trimmed);
    if (heading) {
      flush();
      blocks.push(inline(el(`h${Math.min(heading[1].length + 1, 4)}`), heading[2]));
      continue;
    }
    const item = /^([-*+]|\d+[.)])\s+(.*)$/.exec(trimmed);
    if (item) {
      if (paragraph.length) flush();
      const tag = /\d/.test(item[1]) ? "ol" : "ul";
      if (!list || listTag !== tag) {
        list = el(tag);
        listTag = tag;
        blocks.push(list);
      }
      list.append(inline(el("li"), item[2]));
      continue;
    }
    if (list && /^\s+/.test(line) && list.lastChild) {
      list.lastChild.append(" ", ...inlineNodes(trimmed));
      continue;
    }
    list = null;
    paragraph.push(trimmed);
  }
  flush();
  return blocks;
}

function inline(node, text) {
  node.append(...inlineNodes(text));
  return node;
}

/// `code` and **bold**; everything else is text.
function inlineNodes(text) {
  const nodes = [];
  const pattern = /`([^`]+)`|\*\*([^*]+)\*\*/g;
  let at = 0;
  for (let match = pattern.exec(text); match; match = pattern.exec(text)) {
    if (match.index > at) nodes.push(text.slice(at, match.index));
    nodes.push(match[1] != null ? el("code", null, match[1]) : el("strong", null, match[2]));
    at = match.index + match[0].length;
  }
  if (at < text.length) nodes.push(text.slice(at));
  return nodes;
}

function reviewBlock(title, ...content) {
  const block = el("section", "rv-block");
  block.append(el("h4", null, title), ...content);
  return block;
}

/// Mark reviewed, Later, Send Back and Open, with their keys
/// (FleetReviewButtons), and the reply when Send Back is open.
function reviewButtons(unit) {
  const key = `reviewed:${unit.id}`;
  const nodes = [];
  const row = el("div", "rv-buttons");
  const hint = (node, letter) => {
    node.append(el("kbd", null, letter));
    return node;
  };
  row.append(hint(button(S.rvLater, () => reviewActions.later(unit), "btn", "clock"), "H"));
  if (canWrite()) {
    const back = hint(button(S.sendFeedback, () => {
      state.review.sendingBack = !state.review.sendingBack;
      renderReviewSheet();
    }, "btn", "uturn"), "R");
    back.setAttribute("aria-expanded", String(state.review.sendingBack));
    row.append(back);
  }
  if (unit.pane && !unit.remote && state.data.access) {
    const open = el("a", "btn");
    open.href = paneLink(unit);
    open.append(icon("arrow-up-right"), el("span", null, S.open), el("kbd", null, "O"));
    row.append(open);
  }
  row.append(el("span", "spacer"));
  if (canMarkReviewed()) {
    const good = hint(button(S.markReviewed, () => reviewActions.looksGood(unit), "btn primary", "check"), "E");
    good.disabled = state.busy.has(key);
    row.append(good);
  }
  nodes.push(row);
  if (state.review.sendingBack && canWrite()) {
    const replyKey = `reply:${unit.id}`;
    const reply = replyComposer(unit, replyKey, replyTarget(unit));
    nodes.push(reply || el("p", "rv-note", S.rvNotAtPrompt));
    const result = resultLine(replyKey);
    if (result) nodes.push(result);
  }
  const line = resultLine(key);
  if (line) nodes.push(line);
  return nodes;
}

// Cards: one at a time (FleetReviewCards).
function reviewCards(queue) {
  const unit = queue[0];
  if (state.review.cardId !== unit.id) {
    state.review.cardId = unit.id;
    state.review.sendingBack = false;
  }
  const top = el("div", "rv-cards-top");
  top.append(el("span", "rv-count", S.rvOneOf(queue.length)), el("span", "rv-keys", S.rvKeysCards));
  const stack = el("div", `rv-stack${queue.length > 1 ? " more" : ""}`);
  const card = el("article", "rv-card");
  card.append(reviewDetail(unit));
  stack.append(card);
  const wrap = el("div", "rv-cards");
  wrap.append(top, stack, ...reviewButtons(unit));
  return [wrap];
}

// Inbox: a list and the selected result (FleetReviewInbox).
function inboxSelected(queue) {
  return queue.find((u) => u.id === state.review.selectedId) || queue[0];
}

function reviewInbox(queue) {
  const selected = inboxSelected(queue);
  if (state.review.inboxId !== selected.id) {
    state.review.inboxId = selected.id;
    state.review.sendingBack = false;
  }
  const side = el("div", "rv-inbox-list");
  const rows = el("div", "rv-rows");
  rows.setAttribute("role", "listbox");
  rows.setAttribute("aria-label", S.reviewTitle);
  for (const unit of queue) {
    const row = el("button", "rv-row");
    row.type = "button";
    row.setAttribute("role", "option");
    row.setAttribute("aria-selected", String(unit.id === selected.id));
    const head = el("div", "rv-row-head");
    head.append(el("span", "rv-row-title", tx(unit.title)), el("span", "when", when(unit.since)));
    row.append(head, el("span", "rv-row-text", digest(unit.review?.result, 120) || headlineText(unit)));
    if (unit.project) row.append(el("span", "rv-row-repo", unit.project));
    row.addEventListener("click", () => {
      state.review.selectedId = unit.id;
      renderReviewSheet();
    });
    rows.append(row);
  }
  const foot = el("div", "rv-inbox-foot");
  if (canMarkReviewed()) {
    if (state.review.confirmAll) {
      foot.append(
        el("span", null, S.rvMarkAllConfirm(queue.length)),
        button(S.rvMarkAll, () => {
          state.review.confirmAll = false;
          for (const unit of queue) reviewActions.looksGood(unit);
        }, "btn small"),
        button(S.cancel, () => {
          state.review.confirmAll = false;
          renderReviewSheet();
        }, "btn small"),
      );
    } else {
      foot.append(button(S.rvMarkAllAsk, () => {
        state.review.confirmAll = true;
        renderReviewSheet();
      }, "btn ghost small"));
    }
  }
  foot.append(el("span", "spacer"), el("span", "rv-keys", S.rvKeysInbox));
  side.append(rows, foot);
  const main = el("div", "rv-inbox-detail");
  const scroll = el("div", "rv-scroll");
  scroll.append(reviewDetail(selected));
  main.append(scroll, ...reviewButtons(selected));
  const wrap = el("div", "rv-inbox");
  wrap.append(side, main);
  return [wrap];
}

function inboxMove(queue, step) {
  if (state.review.sendingBack) return;
  const current = inboxSelected(queue);
  const index = queue.findIndex((u) => u.id === current.id);
  const next = queue[Math.min(Math.max(index + step, 0), queue.length - 1)];
  state.review.selectedId = next.id;
  renderReviewSheet();
  document.querySelector(".rv-row[aria-selected='true']")?.scrollIntoView({ block: "nearest" });
}

// Digest: everything at a glance, by project (FleetReviewDigest).
function reviewDigest(queue) {
  const nodes = [];
  for (const group of byProject(queue)) {
    const section = el("section", "rv-group");
    const head = el("div", "rv-group-head");
    const name = el("span", "rv-group-name");
    name.append(icon("folder"), el("span", null, group.project || S.noProject));
    head.append(name, el("span", "count", String(group.units.length)), el("span", "spacer"));
    if (canMarkReviewed()) head.append(button(S.rvMarkProject, () => group.units.forEach(reviewActions.looksGood), "btn ghost small"));
    section.append(head);
    for (const unit of group.units) section.append(digestRow(unit));
    nodes.push(section);
  }
  const checked = queue.filter((u) => state.review.checked.has(u.id));
  if (checked.length && canMarkReviewed()) {
    const bar = el("div", "rv-selection");
    bar.append(
      el("span", null, S.rvSelected(checked.length)),
      button(S.rvClear, () => {
        state.review.checked = new Set();
        renderReviewSheet();
      }, "btn ghost small"),
      el("span", "spacer"),
      button(S.markReviewed, () => {
        state.review.checked = new Set();
        checked.forEach(reviewActions.looksGood);
      }, "btn primary small"),
    );
    nodes.push(bar);
  }
  return nodes;
}

function digestRow(unit) {
  const key = `reviewed:${unit.id}`;
  const expanded = state.review.expanded === unit.id;
  const row = el("article", "rv-digest-row");
  const line = el("div", "rv-digest-line");
  if (canMarkReviewed()) {
    const box = el("input", "rv-check");
    box.type = "checkbox";
    box.checked = state.review.checked.has(unit.id);
    box.title = S.rvSelect;
    box.setAttribute("aria-label", `${S.rvSelect}: ${tx(unit.title)}`);
    box.addEventListener("change", () => {
      if (box.checked) state.review.checked.add(unit.id);
      else state.review.checked.delete(unit.id);
      renderReviewSheet();
    });
    line.append(box);
  }
  const text = el("div", "rv-digest-text");
  text.append(el("span", "rv-row-title", tx(unit.title)), el("span", `rv-row-text${expanded ? " open" : ""}`, digest(unit.review?.result, 160) || headlineText(unit)));
  line.append(text, el("span", "when", when(unit.since)));
  if (canMarkReviewed()) {
    const good = button("", () => reviewActions.looksGood(unit), "btn ghost icon-only", "check");
    good.title = S.markReviewed;
    good.setAttribute("aria-label", `${S.markReviewed}: ${tx(unit.title)}`);
    good.disabled = state.busy.has(key);
    line.append(good);
  }
  const more = button("", () => {
    state.review.expanded = expanded ? null : unit.id;
    state.review.sendingBack = false;
    renderReviewSheet();
  }, "btn ghost icon-only rv-expand", "chevron");
  more.title = S.rvExpand;
  more.setAttribute("aria-label", S.rvExpand);
  more.setAttribute("aria-expanded", String(expanded));
  line.append(more);
  row.append(line);
  if (expanded) {
    const detail = el("div", "rv-digest-detail");
    detail.append(reviewDetail(unit), ...reviewButtons(unit));
    row.append(detail);
  } else {
    const result = resultLine(key);
    if (result) row.append(result);
  }
  return row;
}

/// The review keys (FleetReviewKey): E or L Mark reviewed, H Later, J/K next
/// and previous, R Send Back, O or Return Open; the arrows and Space do the
/// same. Typing in a field and modified keys are left alone.
function reviewKey(event) {
  if (event.metaKey || event.ctrlKey || event.altKey) return null;
  const target = event.target;
  const tag = target?.tagName;
  if (tag === "TEXTAREA" || tag === "SELECT" || (tag === "INPUT" && target.type !== "checkbox") || target?.isContentEditable) return null;
  // A radio (the mode and range switches) owns its keys.
  if (target?.getAttribute?.("role") === "radio") return null;
  // A button or link owns the arrows, Space and Return.
  const control = tag === "BUTTON" || tag === "A" || tag === "INPUT";
  switch (event.key) {
    case "ArrowRight": return control ? null : "looksGood";
    case "ArrowLeft": return control ? null : "later";
    case "ArrowDown": return control ? null : "next";
    case "ArrowUp": return control ? null : "previous";
    case " ": case "Enter": return control ? null : "open";
    default: break;
  }
  return { e: "looksGood", l: "looksGood", h: "later", r: "sendBack", o: "open", j: "next", k: "previous" }[String(event.key || "").toLowerCase()] || null;
}

function onReviewKey(event) {
  const action = reviewKey(event);
  if (!action) return;
  const queue = reviewList();
  const mode = state.review.mode;
  if (!queue.length || mode === "digest") return;
  const unit = mode === "inbox" ? inboxSelected(queue) : queue[0];
  let used = true;
  switch (action) {
    case "looksGood": if (canMarkReviewed()) reviewActions.looksGood(unit); else used = false; break;
    case "later": reviewActions.later(unit); break;
    case "next": if (mode === "inbox") inboxMove(queue, 1); else reviewActions.later(unit); break;
    case "previous": if (mode === "inbox") inboxMove(queue, -1); else used = false; break;
    case "sendBack":
      if (!canWrite()) { used = false; break; }
      state.review.sendingBack = !state.review.sendingBack;
      renderReviewSheet();
      if (state.review.sendingBack) document.querySelector("#review-list textarea")?.focus();
      break;
    case "open": used = reviewActions.open(unit); break;
    default: used = false;
  }
  if (used) event.preventDefault();
}

/// A segmented switch is a radio group: the arrows move the choice and the
/// focus, as the platform's do.
function wireRadios(selector) {
  const options = [...document.querySelectorAll(selector)];
  options.forEach((option, index) => {
    option.addEventListener("keydown", (event) => {
      const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key];
      if (!step) return;
      event.preventDefault();
      const next = options[(index + step + options.length) % options.length];
      next.click();
      next.focus?.();
    });
  });
}

function wireReview() {
  const dialog = $("review-dialog");
  wireRadios("#review-mode button");
  wireRadios("#review-scope button");
  $("review-button")?.addEventListener("click", () => {
    renderReviewSheet();
    dialog.showModal?.();
  });
  $("review-done")?.addEventListener("click", () => dialog.close?.());
  dialog?.addEventListener("keydown", onReviewKey);
  // Later lasts while the sheet is open, as on the Mac.
  dialog?.addEventListener("close", () => {
    state.review.later = [];
    state.review.sendingBack = false;
    state.review.confirmAll = false;
  });
  for (const option of document.querySelectorAll("#review-scope button")) {
    option.addEventListener("click", () => {
      state.reviewScope = option.dataset.scope;
      try {
        localStorage.setItem("tend.home.reviewScope", state.reviewScope);
      } catch {
        // A preference only.
      }
      render();
      renderReviewSheet();
    });
  }
  for (const option of document.querySelectorAll("#review-mode button")) {
    option.addEventListener("click", () => {
      state.review.mode = option.dataset.mode;
      state.review.sendingBack = false;
      try {
        localStorage.setItem(REVIEW_MODE_KEY, state.review.mode);
      } catch {
        // A preference only.
      }
      renderReviewSheet();
    });
  }
}

// ---- Inspector ---------------------------------------------------------

function findUnit(id, host = null) {
  return findIn(state.board, id, host);
}

/// What selects a unit on the page: its id, and for a decision its kind and
/// host too. A request or review id is per host, so two hosts can hold the
/// same one; the API calls still take the plain id and the unit's host.
export function selectionKey(unit) {
  return unit.type === "decision" ? `${unit.decision}\n${unit.host}\n${unit.id}` : unit.id;
}

/// The unit `state.selected` names.
function findSelected(key) {
  return key ? findWhere(state.board, (unit) => selectionKey(unit) === key) : null;
}

/// The unit with `id`; with `host`, only that host's.
function findIn(board, id, host = null) {
  if (!id) return null;
  return findWhere(board, (unit) => unit.id === id && (!host || unit.host === host));
}

function findWhere(board, match) {
  if (!board) return null;
  for (const lane of LANES) {
    const data = board.lanes[lane];
    for (const unit of data.approvals || []) if (match(unit)) return unit;
    for (const group of data.groups) for (const unit of group.units) if (match(unit)) return unit;
    for (const unit of data.older) if (match(unit)) return unit;
    for (const unit of data.olderDecided || []) if (match(unit)) return unit;
    for (const list of Object.values(data.folds || {})) for (const unit of list) if (match(unit)) return unit;
    for (const unit of data.cantAnswer?.units || []) if (match(unit)) return unit;
    for (const unit of data.fyi?.units || []) if (match(unit)) return unit;
    for (const unit of [...(data.deferred || []), ...(data.account || []), ...(data.waiting || [])]) if (match(unit)) return unit;
  }
  return null;
}

/// The words went to the agent; tendd records them as the decision the Mac
/// records (FleetDecisionRecord.recordInstruction): an answer, or a result
/// sent back. Best effort: the message already went.
function recordInstruction(unit, target, text) {
  if (!state.data.server || !target.session) return;
  write("/api/home/instruction", {
    id: unit.id,
    session_id: target.session,
    state_entered_at: target.since,
    kind: target.kind === "answer" ? "answer" : "send_back",
    text,
    question: headlineText(unit) || null,
  }).catch(() => {
    // The send stands; only its record is missing.
  });
}

/// Send a draft to the agent it was written for, and only to that one:
/// checked against the latest board just before sending (the Mac checks
/// `target.matches(current.agent)` the same way), so a replacement session
/// in the same pane, or the same agent's next question, never receives it.
async function sendToPane(target, text, key, unitId) {
  // Every unit, whatever Home's filters show: Review lists results from
  // every host and project.
  const latest = findIn(currentBoard({ filtered: false }), unitId);
  if (!sameTarget(target, latest ? replyTarget(latest) : null)) {
    state.results.set(key, { ok: false, text: S.staleDraft(target.owner || "") });
    render();
    return;
  }
  state.busy.add(key);
  state.results.delete(key);
  render();
  const epoch = state.accessEpoch;
  try {
    const body = { text, submit: true };
    if (target.socket) body.socket = target.socket;
    await write(`/api/panes/${encodeURIComponent(target.pane)}/prompt`, body);
    if (epoch !== state.accessEpoch) return;
    recordInstruction(latest, target, text);
    // Clear only what was sent: the draft is frozen while sending, but a
    // retarget or a newer text must survive a late answer.
    const now = state.replyDrafts.get(key);
    if (now && now.text === text && sameTarget(now.target, target)) state.replyDrafts.delete(key);
    state.results.set(key, { ok: true, text: S.sent });
    setTimeout(refresh, 600);
  } catch (error) {
    if (epoch !== state.accessEpoch) return;
    if (error.auth && error.status === 401) return lostAccess(error);
    state.results.set(key, { ok: false, text: error.message });
  } finally {
    state.busy.delete(key);
    render();
  }
}

/// The reply to a unit's agent, shared by the inspector and Review (both
/// edit the same draft, as the Mac's `draft(work.id)` does): a composer when
/// its agent is at the prompt, a stale-draft notice when the draft was
/// written for another question, else nothing.
function replyComposer(unit, key, target) {
  // A draft keeps the agent and the question it was written for
  // (FleetReplyDraft): text for one question never goes to another agent,
  // a replacement session or the same agent's next question unasked.
  const draft = state.replyDrafts.get(key);
  if (draft?.text && !sameTarget(draft.target, target)) {
    const stale = el("div", "stale");
    stale.append(icon("exclaim"), el("span", null, S.staleDraft(draft.target?.owner || "")));
    const row = el("div", "row");
    if (target) {
      row.append(button(S.useFor(target.owner), () => {
        state.replyDrafts.set(key, { text: draft.text, target });
        render();
      }, "btn small"));
    }
    row.append(button(S.discard, () => {
      state.replyDrafts.delete(key);
      render();
    }, "btn ghost small danger"));
    stale.append(row);
    return stale;
  }
  if (target) {
    const area = el("textarea", "field");
    area.rows = 2;
    area.dataset.key = key;
    area.maxLength = 16384;
    area.placeholder = target.kind === "answer" ? S.yourAnswer : S.nextInstruction;
    area.value = draft?.text || "";
    const send = button(target.kind === "answer" ? S.answerVerb : S.sendFeedback, () => sendToPane(target, area.value, key, unit.id), "btn primary");
    // A draft being sent is frozen (FleetReplyDraft.pending).
    area.disabled = state.busy.has(key);
    const sync = () => (send.disabled = !area.value.trim() || state.busy.has(key));
    area.addEventListener("input", () => {
      if (area.value) state.replyDrafts.set(key, { text: area.value, target });
      else state.replyDrafts.delete(key);
      sync();
    });
    area.addEventListener("keydown", (event) => {
      if (event.key === "Enter" && (event.metaKey || event.ctrlKey) && !send.disabled) {
        event.preventDefault();
        send.click();
      }
    });
    sync();
    const composerBox = el("div", "composer reply");
    const row = el("div", "row end");
    row.append(send);
    composerBox.append(area, row);
    return composerBox;
  }
  return null;
}

/// The Work a unit's source names, as tendd's Work control takes it.
function workIdentity(unit) {
  const source = unit.type === "work" ? unit.source : null;
  return source?.kind === "work" && source.workspace && source.work ? { workspace_id: String(source.workspace), work_id: String(source.work) } : null;
}

/// Steer this Work (the Mac's WorkPromptComposer, WorkConsoleViews.swift):
/// the next instruction to every live agent of a Work at once, through
/// `POST /api/work-control/prompt`. Operator-only. The route reaches this
/// host's agents; as on the Mac, nothing is sent while one of the Work's
/// hosts is registered in observe mode.
function steerComposer(unit) {
  const identity = workIdentity(unit);
  if (!identity || !canWrite()) return null;
  const key = `steer:${unit.id}`;
  const agents = unit.agents || [];
  const here = agents.filter((agent) => !agent.remote);
  const observe = agents.some((agent) => agent.remote && state.board?.observeHosts?.includes(agent.host));
  const elsewhere = agents.length - here.length;
  const box = el("section", "steer");
  box.append(el("div", "section-label", S.steerWork));
  const composerBox = el("div", "composer steer-composer");
  const area = el("textarea", "field");
  area.rows = 2;
  area.dataset.key = key;
  area.maxLength = 16384;
  area.placeholder = S.steerPlaceholder;
  area.value = state.drafts.get(key) || "";
  // Frozen while sending, so nothing typed now is lost when it clears.
  area.disabled = state.busy.has(key);
  // The Mac's `canSend`: words, not already sending, an agent this host's
  // Work control reaches, and no host of the Work in observe mode.
  const canSend = () => Boolean(area.value.trim()) && !state.busy.has(key) && here.length > 0 && !observe;
  const send = button(S.sendToCount(here.length), () => {
    if (canSend()) steerWork(identity, area.value, key);
  }, "btn primary");
  const sync = () => (send.disabled = !canSend());
  area.addEventListener("input", () => {
    if (area.value) state.drafts.set(key, area.value);
    else state.drafts.delete(key);
    sync();
  });
  area.addEventListener("keydown", (event) => {
    if (event.key === "Enter" && (event.metaKey || event.ctrlKey) && !send.disabled) {
      event.preventDefault();
      send.click();
    }
  });
  sync();
  const row = el("div", "row end");
  row.append(send);
  composerBox.append(area, row);
  box.append(composerBox);
  if (observe) box.append(el("p", "flag warn", S.steerObserveHost));
  else if (elsewhere) box.append(el("p", "help", S.steerThisHost(elsewhere)));
  const result = resultLine(key);
  if (result) box.append(result);
  return box;
}

async function steerWork(identity, text, key) {
  if (!text.trim() || state.busy.has(key)) return;
  state.busy.add(key);
  state.results.delete(key);
  render();
  const epoch = state.accessEpoch;
  try {
    const answer = await write("/api/work-control/prompt", { identity, text: text.trim(), submit: true });
    if (epoch !== state.accessEpoch) return;
    // Clear only what was sent: a newer text typed since stays.
    if (state.drafts.get(key) === text) state.drafts.delete(key);
    const sent = Number(answer?.succeeded) || 0;
    const tried = Number(answer?.attempted) || sent;
    state.results.set(key, sent < tried ? { ok: false, text: S.steerPartial(sent, tried) } : { ok: true, text: S.steerSent(sent) });
    setTimeout(refresh, 600);
  } catch (error) {
    if (epoch !== state.accessEpoch) return;
    if (error.auth && error.status === 401) return lostAccess(error);
    state.results.set(key, { ok: false, text: error.message });
  } finally {
    state.busy.delete(key);
    render();
  }
}

// ---- A result's changes (APPROACHABLE P3) ------------------------------

/// The decisions that belong to a task (the Mac's TaskResult.decisions): one
/// naming a Work belongs to that Work only, on one of its hosts (this host
/// for a Work with no agents left), in its workspace when it names one and
/// otherwise only when one of its agents asked; one naming none belongs to
/// the task whose agent asked it.
export function taskDecisions(unit, decisions) {
  const people = [...(unit.agents || []), ...(unit.helpers || [])];
  const sessions = new Set(people.filter((a) => a.session).map((a) => `${a.host}\n${a.session}`));
  const hosts = new Set(unit.hosts?.length ? unit.hosts : people.map((a) => a.host).filter(Boolean));
  const source = unit.source?.kind === "work" ? unit.source : null;
  return decisions.filter((d) => {
    if (d.type !== "decision" || d.unanswerable) return false;
    const mine = Boolean(d.askerSession) && sessions.has(`${d.host}\n${d.askerSession}`);
    if (!d.work?.work) return mine;
    if (!source || String(source.work) !== d.work.work) return false;
    if (!(hosts.size ? hosts.has(d.host) : !d.remote)) return false;
    return d.work.workspace ? d.work.workspace === String(source.workspace || "") : mine;
  });
}

/// Every decision, whatever Home's host and project filters hide: a task
/// on screen keeps its own. Built once per read.
let unfiltered = { key: null, decisions: [] };
function allDecisions() {
  const key = state.data.server || state.data.decisions;
  if (unfiltered.key !== key || unfiltered.generation !== state.generation) {
    const found = [];
    findWhere(currentBoard({ filtered: false }), (unit) => {
      if (unit.type === "decision") found.push(unit);
      return false;
    });
    unfiltered = { key, generation: state.generation, decisions: found };
  }
  return unfiltered.decisions;
}

/// Reasons a second read can fix.
const TRANSIENT = new Set(["busy", "timed_out", "host_unreachable"]);

function evidenceKey(unit) {
  return `${unit.host}\n${unit.id}`;
}

/// Another host's diff is read only while this page may control it.
function evidenceAllowed(unit) {
  return !unit.remote || unit.control !== false;
}

/// The boxes on screen showing a review's changes, refilled in place when
/// its read lands: never a whole render under a composer being typed in.
const evidenceBoxes = new Map();

function refillEvidence(key) {
  for (const [box, { unit, autoLoad }] of evidenceBoxes.get(key) || []) fillChanges(box, unit, autoLoad);
}

async function loadEvidence(unit, openIn = null) {
  const key = evidenceKey(unit);
  const entry = state.evidence.get(key);
  if (entry?.loading || entry?.data) return;
  const epoch = state.accessEpoch;
  const token = {};
  state.evidence.set(key, { loading: true, token, openIn: openIn ?? entry?.openIn ?? null });
  refillEvidence(key);
  const host = unit.remote ? `?host=${encodeURIComponent(unit.host)}` : "";
  let next;
  try {
    const data = await read(`/api/decisions/reviews/${encodeURIComponent(unit.id)}/evidence${host}`);
    next = { data };
  } catch (error) {
    // A superseded read is nobody's answer, a refusal included.
    if (epoch !== state.accessEpoch || state.evidence.get(key)?.token !== token) return;
    if (error.auth && error.status === 401) return lostAccess(error);
    next = { error: error.message };
  }
  // Access changed, the read was replaced or the host left control while
  // it was read: what came back is not shown.
  if (epoch !== state.accessEpoch || state.evidence.get(key)?.token !== token) return;
  const current = allDecisions().find((d) => evidenceKey(d) === key);
  if (!current || !evidenceAllowed(current)) {
    state.evidence.delete(key);
    return refillEvidence(key);
  }
  state.evidence.set(key, { ...next, openIn: state.evidence.get(key)?.openIn ?? null });
  refillEvidence(key);
}

/// Keep only the diffs of reviews still listed and still readable here:
/// another host that left control mode takes its diffs with it, shown or not.
function pruneEvidence() {
  if (!state.evidence.size) return;
  const keep = new Set(allDecisions().filter(evidenceAllowed).map(evidenceKey));
  for (const key of [...state.evidence.keys()]) {
    if (keep.has(key)) continue;
    state.evidence.delete(key);
    refillEvidence(key);
  }
}

function retryEvidence(unit) {
  state.evidence.delete(evidenceKey(unit));
  loadEvidence(unit);
}

/// What a reported result changed, from the host that holds it: a summary
/// line with where it was read, then on request the files and the patch.
/// Paths and the patch are text, never markup.
export function resultChanges(unit, autoLoad = true) {
  const box = el("div", "result-changes");
  const key = evidenceKey(unit);
  if (!evidenceBoxes.has(key)) evidenceBoxes.set(key, new Map());
  evidenceBoxes.get(key).set(box, { unit, autoLoad });
  fillChanges(box, unit, autoLoad);
  if (autoLoad && !state.evidence.has(key) && evidenceAllowed(unit)) queueMicrotask(() => loadEvidence(unit));
  return box;
}

function fillChanges(box, unit, autoLoad) {
  const key = evidenceKey(unit);
  if (!evidenceAllowed(unit)) {
    state.evidence.delete(key);
    box.replaceChildren(el("div", "sub", S.changesObserveOnly));
    return;
  }
  const entry = state.evidence.get(key);
  const surface = autoLoad ? "detail" : "board";
  const retry = () => button(S.tryAgain, () => retryEvidence(unit), "btn small ghost");
  if (!entry && !autoLoad) {
    box.replaceChildren(button(S.reviewChanges, () => loadEvidence(unit, surface), "btn small", "diff"));
    return;
  }
  if (!entry || entry.loading) {
    box.replaceChildren(el("div", "sub", S.readingChanges));
    return;
  }
  if (entry.error) {
    const row = el("div", "row");
    row.append(el("span", "sub", S.changesFailed(entry.error)), retry());
    box.replaceChildren(row);
    return;
  }
  const data = entry.data || {};
  if (data.status !== "available") {
    const row = el("div", "row");
    row.append(el("span", "sub", String(data.message || data.reason || "")));
    if (TRANSIENT.has(data.reason)) row.append(retry());
    box.replaceChildren(row);
    return;
  }
  const nodes = [];
  const summary = data.summary || {};
  const line = el("div", "row");
  line.append(icon("diff"), el("span", "summary", S.changesSummary(summary.files || 0, summary.added || 0, summary.deleted || 0)));
  if (summary.binary) line.append(el("span", "sub", S.changesBinary(summary.binary)));
  const open = entry.openIn === surface;
  line.append(button(open ? S.hideChanges : S.reviewChanges, () => {
    entry.openIn = open ? null : surface;
    refillEvidence(key);
  }, "btn small"));
  const host = String(data.host || unit.host);
  const source = data.patch_digest ? S.filedPatch(host, String(data.patch_digest).slice(0, 12))
    : `${S.noBoundPatch} · ${S.changesSource(host, String(data.revision || "").slice(0, 12))}`;
  nodes.push(line, el("div", "sub", source));
  if (data.checkout_name) nodes.push(el("div", "sub", S.reviewCheckout(String(data.checkout_name))));
  if (data.private_paths_omitted) nodes.push(el("div", "sub", S.changesPrivateOmitted(data.private_paths_omitted)));
  if (open) {
    const files = el("ul", "change-files");
    for (const file of data.files || []) {
      const row = el("li");
      const name = file.old_path ? `${file.old_path} → ${file.path}` : String(file.path || "");
      row.append(el("span", "st", String(file.status || "")), el("span", "path", name));
      const counts = el("span", "counts");
      if (file.added != null || file.deleted != null) counts.textContent = `+${file.added ?? 0} −${file.deleted ?? 0}`;
      row.append(counts);
      files.append(row);
    }
    nodes.push(files);
    if (data.files_omitted) nodes.push(el("div", "sub", S.changesFilesOmitted(data.files_omitted)));
    nodes.push(el("pre", "patch", String(data.diff || "")));
    if (data.truncated) nodes.push(el("div", "sub", S.changesTruncated));
  }
  box.replaceChildren(...nodes);
}

function blockerAction(unit, agent, { note, permission } = {}) {
  const action = blockerHandoff(agent, { note, permission });
  const box = el("div", "blocker-handoff");
  box.append(el("p", "sub", S[action]));
  const canOpenPane = agent?.pane && !agent.remote && canWrite();
  if (canOpenPane) {
    const open = el("a", "btn primary", S.openPane);
    open.href = paneLink(agent);
    box.append(open);
  }
  // Explore can show local output and send text. Terminal menus and
  // provider-owned prompts still need a client that can operate them.
  if (!canOpenPane || (action !== "answerAgentQuestion" && action !== "inspectBlockedAgent")) {
    const address = agent
      ? blockerTarget(agent.host, agent.session, agent.targetSocket, agent.targetPane)
      : blockerTarget(unit.host, unit.source?.workspace, unit.source?.work);
    if (address) {
      box.append(el("p", "sub", S.useTargetHost));
      const input = el("input", "blocker-target");
      input.value = address;
      input.readOnly = true;
      input.spellcheck = false;
      input.setAttribute("aria-label", S.copyTarget);
      const status = el("span", "sub");
      status.setAttribute("role", "status");
      const copy = button(S.copyTarget, async () => {
        try {
          await navigator.clipboard.writeText(address);
          status.textContent = S.targetCopied;
        } catch {
          input.focus();
          input.select();
          status.textContent = S.selectAndCopyTarget;
        }
      }, "btn small");
      const row = el("div", "row");
      row.append(input, copy, status);
      box.append(row);
    }
  }
  return box;
}

/// The shown waiting agent's own screen, read-only, as Waiting first shows
/// it on the Mac. Typing into it is the pane's own page.
let screenReading = false;
let screenNode = null;
function terminalSection(unit) {
  const agent = unit.focus || unit.agents?.[0];
  if (state.layout !== "focus" || unit.lane !== "needsYou" || !canWrite() || !agent?.pane || agent.remote) return null;
  const key = JSON.stringify([agent.pane, agent.socket]);
  const section = el("section");
  screenNode = el("pre", "screen", state.screen?.key === key ? state.screen.text : "");
  screenNode.dataset.key = key;
  section.append(el("div", "section-label", S.itsTerminal), screenNode);
  void readScreen(agent, key);
  return section;
}

async function readScreen(agent, key) {
  if (screenReading) return;
  screenReading = true;
  const epoch = state.accessEpoch;
  try {
    const params = new URLSearchParams({ lines: "60" });
    if (agent.socket) params.set("socket", agent.socket);
    const data = await read(`/api/panes/${encodeURIComponent(agent.pane)}/output?${params}`);
    if (epoch !== state.accessEpoch) return;
    state.screen = { key, text: data.text || "" };
  } catch (error) {
    if (epoch !== state.accessEpoch) return;
    if (error.auth || error.status === 404) state.screen = null;
  } finally {
    screenReading = false;
  }
  if (screenNode?.dataset.key === key) screenNode.textContent = state.screen?.key === key ? state.screen.text : "";
}

// ---- Waiting first (FleetHomeFocus.swift) --------------------------------

function focusRow(unit) {
  const key = selectionKey(unit);
  const row = el("button", `focus-row${state.selected === key ? " selected" : ""}`);
  row.type = "button";
  row.dataset.id = unit.id;
  if (unit.type === "decision") row.dataset.host = unit.host;
  if (state.selected === key) row.setAttribute("aria-current", "true");
  row.addEventListener("click", () => select(key));
  const project = unit.project && unit.project !== TEND_PROJECT ? unit.project : "";
  const owner = unit.type === "decision" ? askerOf(unit) : unit.focus?.owner || unit.agents?.[0]?.owner || unit.host;
  const who = el("span", "who");
  who.append(el("span", null, [project, owner].filter(Boolean).join(" · ")), el("span", "when", when(unit.since)));
  const ask = unit.type === "decision" ? unit.title : headlineText(unit) || tx(unit.title);
  const about = unit.type === "decision" ? unit.detail : tx(unit.title);
  row.append(who, el("span", "ask", ask));
  if (about && about !== ask) row.append(el("span", "about", about));
  return row;
}

function turnScope() {
  const scope = el("div", "turn-filters");
  for (const [label, all] of [[S.mine, false], [S.allTurns(state.board.allTurn), true]]) {
    const control = button(label, () => {
      if (state.allTurns !== all) clearOlderPreview();
      state.allTurns = all;
      render();
    }, "btn ghost small");
    control.setAttribute("aria-pressed", String(state.allTurns === all));
    scope.append(control);
  }
  return scope;
}

function showBoard(lane = "needsYou") {
  state.lane = lane;
  setLayout("emphasis");
}

function focusList(board, items) {
  const section = el("section", "lane needsYou focus-list");
  section.setAttribute("aria-label", S.yourTurn);
  const data = board.lanes.needsYou;
  section.append(approvalExpiryBox());
  if (state.errors.decisions) section.append(el("div", "lane-note", state.errors.decisions));
  if (board.turnTargeting) section.append(turnScope());
  const kept = keptNotices();
  if (kept) section.append(kept);
  for (const note of data.notes) section.append(el("div", "lane-note quiet", noteText(note)));
  const more = readMoreRow(data.notes);
  if (more) section.append(more);
  section.append(...items.map(focusRow));
  for (const [lane, word] of [["running", S.nWorking], ["finished", S.nFinished]]) {
    const units = board.lanes[lane].groups.flatMap((group) => group.units);
    const open = state.focusOpen[lane];
    const fold = foldButton(word(board.lanes[lane].count), open, () => {
      state.focusOpen[lane] = !open;
      render();
    });
    fold.disabled = !units.length;
    section.append(fold);
    if (open) section.append(...units.map(focusRow));
  }
  const elsewhere = focusElsewhere(board);
  section.append(button(elsewhere ? S.focusElsewhere(elsewhere) : S.focusBoard, () => showBoard(), "btn ghost small fold"));
  return section;
}

/// Picks what the right side shows: the same item while it waits, else the
/// next one. A replaced item takes no press for a moment.
let settleTimer = null;
function advanceFocus(ids) {
  let next = nextFocus(state.selected, state.focusOld, ids);
  if (next && !findSelected(next)) next = ids[0] ?? null;
  const replaced = state.selected && next !== state.selected;
  state.selected = next;
  state.focusOld = ids;
  if (!replaced) return;
  const box = $("inspector");
  box.inert = true;
  clearTimeout(settleTimer);
  settleTimer = setTimeout(() => (box.inert = false), 700);
}

function nextButton(ids) {
  const next = followingFocus(state.selected, ids);
  if (!next || next === state.selected) return null;
  const control = button(S.nextItem, () => select(next), "btn");
  control.title = S.nextItemHelp;
  return control;
}

/// The right side of Waiting first.
function renderFocusDetail(board, ids) {
  renderInspector();
  const box = $("inspector");
  const unit = findSelected(state.selected);
  if (!unit) {
    box.hidden = false;
    const nobody = el("div", "focus-nobody");
    nobody.append(el("h2", null, board.partial || state.errors.decisions ? S.mayBeMore : S.nobodyWaiting));
    box.replaceChildren(nobody);
    return;
  }
  const next = nextButton(ids);
  if (next) box.children[0]?.append(next);
  if (unit.type === "decision") {
    for (const extra of [laterMenu(unit), outsideMenu(unit)]) if (extra) box.children[1]?.append(extra);
  }
}

function renderInspector() {
  evidenceBoxes.clear();
  const box = $("inspector");
  const unit = findSelected(state.selected);
  if (!unit) {
    state.selected = null;
    box.hidden = true;
    box.replaceChildren();
    return;
  }
  box.hidden = false;
  if (unit.type === "decision") return renderDecisionDetail(box, unit);
  if (unit.type === "decided") return renderDecidedDetail(box, unit);
  const head = el("div", "ins-head");
  const titles = el("div", "titles");
  if (unit.source?.kind === "work") {
    titles.append(el("div", "sub", `${S.projectLabel} · ${unit.source.workspace}`),
      el("h2", null, tx(unit.title)));
  } else {
    titles.append(el("h2", null, tx(unit.title)), el("div", "sub", [unit.project, unit.host].filter(Boolean).join(" · ")));
  }
  if (unit.lane === "finished") {
    titles.append(el("div", "sub", [S.statusFinished, unit.reviewed ? S.reviewed : null].filter(Boolean).join(" · ")));
  }
  const close = button("", () => select(null), "btn icon-only close", "xmark");
  close.setAttribute("aria-label", S.close);
  head.append(titles, close);

  const body = el("div", "ins-body");
  // A result waiting for the person's decision is shown before the task.
  const mine = taskDecisions(unit, allDecisions());
  const pendingResults = mine.filter((decision) => decision.decision === "review");
  if (pendingResults.length) {
    const waiting = el("section", "result-first");
    waiting.append(el("div", "section-label", S.resultWaits));
    for (const decision of pendingResults) waiting.append(decisionCard(decision, false, "task", true));
    body.append(waiting);
  }
  const now = el("section", `nowbox ${unit.lane}`);
  now.append(el("div", "label", unit.lane === "needsYou" ? S.needsDecision : unit.lane === "running" ? S.now : S.lastResult));
  const text = headlineText(unit);
  if (text) now.append(el("div", "text", text));
  const key = `reply:${unit.id}`;
  const focus = "focus" in unit ? unit.focus : unit.agents?.[0];
  const identity = workIdentity(unit);
  if (state.board?.turnTargeting && identity && !unit.remote && canWrite()) {
    const assignKey = `assign:${unit.id}`;
    const assign = button(S.assignMe, async () => {
      if (state.busy.has(assignKey)) return;
      state.busy.add(assignKey);
      render();
      try {
        await write("/api/home/assign-self", identity);
        state.results.set(assignKey, { ok: true, text: S.assignedMe });
        refresh();
      } catch (error) {
        state.results.set(assignKey, { ok: false, text: error.message });
      } finally {
        state.busy.delete(assignKey);
        render();
      }
    }, "btn small");
    assign.disabled = state.busy.has(assignKey);
    if (!state.results.get(assignKey)?.ok) now.append(assign);
    const feedback = resultLine(assignKey);
    if (feedback) now.append(feedback);
  }
  const permission = Boolean(unit.providerApprovals?.length);
  const action = blockerHandoff(focus, { note: text || "", permission });
  const providerWait = action === "reviewAgentPermission" || action === "respondInAgent";
  const target = canWrite() && !providerWait ? replyTarget(unit) : null;
  now.append(...permissionCards(unit));
  const paneLinks = Boolean(state.data.access);
  const reply = replyComposer(unit, key, target);
  if (reply) now.append(reply);
  const result = resultLine(key);
  if (result) now.append(result);
  const inlinePermission = permission && canOperate()
    && unit.providerApprovals.every((item) => state.results.get(`provider-permission:${item.id}`)?.ok !== false);
  if (unit.lane === "needsYou" && !target && !inlinePermission) {
    now.append(blockerAction(unit, focus, { note: text || "", permission }));
  } else if (unit.pane && !unit.remote && paneLinks) {
    const row = el("div", "row");
    const open = el("a", target ? "btn" : "btn primary", S.openPane);
    open.href = paneLink(unit);
    row.append(open);
    now.append(row);
  }
  // Mark reviewed: the review mark the Mac records, for a finished unit the
  // daemon's board knows.
  if (state.board?.server && unit.lane === "finished" && !unit.reviewed && canMarkReviewed()) {
    const row = el("div", "row end");
    const key = `reviewed:${unit.id}`;
    row.append(button(S.markReviewed, () => markReviewed(unit, key), "btn ghost", "check"));
    const line = resultLine(key);
    now.append(row);
    if (line) now.append(line);
  }
  body.append(now);
  const screen = terminalSection(unit);
  if (screen) body.append(screen);
  for (const run of unit.runs || []) {
    const section = el("section");
    const heading = run.generation == null ? S.runLabel : `${S.runLabel} · ${run.generation}`;
    section.append(el("div", "section-label", heading));
    const details = el("dl", "run-details");
    for (const [label, value] of [[S.hostLabel, run.host], [S.checkoutLabel, run.checkout],
      [S.branchLabel, run.branch], [S.terminalLabel, run.terminals?.join(", ")]]) {
      if (value) details.append(el("dt", null, label), el("dd", null, value));
    }
    section.append(details);
    body.append(section);
  }
  const steer = steerComposer(unit);
  if (steer) body.append(steer);

  // The task's own questions and reported results, each with what it
  // changed: the result next to the conversation.
  const others = mine.filter((decision) => !pendingResults.includes(decision));
  if (others.length) {
    const result = el("section");
    result.append(el("div", "section-label", S.result));
    for (const decision of others) {
      result.append(decisionCard(decision, false, "task", true));
    }
    body.append(result);
  }

  const stages = el("section");
  stages.append(el("div", "section-label", S.stages));
  const timeline = el("div", "timeline");
  for (const stage of unit.stages) {
    const row = el("div", `tl-row c-${stage.state}`);
    row.append(el("span", `ring${stage.state === "done" ? " filled" : ""}`));
    const mid = el("div");
    mid.append(el("div", "name", stage.name));
    const owner = el("div", "owner");
    const mark = logo(productOf(stage.kind) || unit.product);
    if (mark) owner.append(mark);
    owner.append(el("span", null, stage.owner || `${stage.name} · ${unit.host}`));
    mid.append(owner);
    row.append(mid, el("span", "st", stage.state === "needsYou" ? S.stageYourTurn : stage.state === "running" ? S.working : stage.state === "done" ? S.done : S.waiting));
    timeline.append(row);
  }
  stages.append(timeline);
  body.append(stages);

  for (const [label, list, help] of [[S.agents, unit.agents, null], [S.helpers, unit.helpers, S.helpersHelp]]) {
    if (!list?.length) continue;
    const agents = el("section");
    agents.append(el("div", "section-label", label));
    if (help) agents.append(el("p", "help", help));
    for (const agent of list) {
      const row = el("div", "agent-row");
      const tone = agent.state === "working" || agent.state === "starting" ? "connecting" : agent.state === "error" ? "bad" : agent.state?.startsWith("waiting") ? "warn" : "off";
      row.append(el("span", `dot ${tone}`));
      const mark = logo(agent.product);
      if (mark) row.append(mark);
      row.append(el("span", "owner", agent.owner || agent.name || agent.kind || "agent"), el("span", "st", agent.status ? tx(agent.status) : S.stateLabels[agent.state] || agent.state || ""));
      if (unit.lane === "needsYou" && agent.needsAttention
          && (agent.host !== focus?.host || agent.session !== focus?.session)) {
        agents.append(row, blockerAction(unit, agent));
        continue;
      } else if (agent.pane && !agent.remote && paneLinks) {
        const open = el("a", "btn small", S.open);
        open.href = paneLink(agent);
        row.append(open);
      }
      agents.append(row);
    }
    body.append(agents);
  }
  box.replaceChildren(head, body);
}

/// A decision's details beside the board in the compact layout
/// (FleetDecisionDetail): the whole card, and the asker to open.
function renderDecisionDetail(box, unit) {
  const head = el("div", "ins-head");
  const titles = el("div", "titles");
  const kind = el("div", "e-kind");
  kind.append(icon(unit.decision === "question" ? "question" : "checklist"), el("span", "kind", kindWord(unit)));
  titles.append(kind, el("div", "sub", [askerOf(unit), unit.host, unit.project !== TEND_PROJECT ? unit.project : ""].filter(Boolean).join(" · ")));
  head.append(titles);
  if (unit.pane && !unit.remote && state.data.access) {
    const open = el("a", "btn", S.openAgent);
    open.href = paneLink(unit);
    head.append(open);
  }
  const close = button("", () => select(null), "btn icon-only close", "xmark");
  close.setAttribute("aria-label", S.close);
  head.append(close);
  const body = el("div", "ins-body divided");
  body.append(decisionCard(unit, false, "board", true));
  box.replaceChildren(head, body);
}

function renderDecidedDetail(box, unit) {
  const head = el("div", "ins-head");
  const titles = el("div", "titles");
  titles.append(el("h2", null, tx(unit.title)), el("div", "sub", unit.host));
  const close = button("", () => select(null), "btn icon-only close", "xmark");
  close.setAttribute("aria-label", S.close);
  head.append(titles, close);
  const body = el("div", "ins-body");
  const now = el("section", "nowbox finished");
  now.append(el("div", "label", S.lastResult), el("div", "text", outcomeText(unit)));
  if (unit.by) now.append(el("div", "sub", S.by(unit.by)));
  if (unit.verified) now.append(el("div", "sub verified", S.verifiedOwner(unit.verified.device, unit.verified.hub)));
  body.append(now);
  box.replaceChildren(head, body);
}

async function markReviewed(unit, key) {
  state.busy.add(key);
  render();
  try {
    // The key of the result on screen: tendd refuses (409) a unit that
    // changed since, so a mark never accepts a newer result unseen.
    await write("/api/home/reviewed", { id: unit.id, review_key: unit.reviewKey });
    state.results.delete(key);
    if (state.selected === unit.id) state.selected = null;
    // Hidden at once; the next read confirms the mark.
    if (state.data.server) markLocally(unit.id, unit.reviewKey);
    setTimeout(refresh, 400);
  } catch (error) {
    if (error.auth && error.status === 401) return lostAccess(error);
    state.results.set(key, { ok: false, text: error.message });
    if (error.status === 409) setTimeout(refresh, 0);
  } finally {
    state.busy.delete(key);
    render();
  }
}

/// Mark a unit reviewed in the board on hand, until the next read.
function markLocally(id, key) {
  for (const group of state.data.server?.lanes?.finished?.groups || []) {
    for (const item of group.items || []) if (item.id === id && item.review_key === key) item.reviewed = true;
  }
}

const LAYOUTS = ["focus", "emphasis", "compact"];

function setLayout(layout) {
  const before = state.layout;
  state.layout = LAYOUTS.includes(layout) ? layout : "focus";
  if (before === "focus" && state.layout !== "focus") state.selected = null;
  try {
    localStorage.setItem(LAYOUT_KEY, state.layout);
  } catch {
    // A preference only.
  }
  // A decision opens beside the board only from the compact list.
  if (state.layout === "emphasis" && findSelected(state.selected)?.type !== "work") state.selected = null;
  state.focusOld = [];
  render();
}

function select(id) {
  state.selected = id;
  render();
}

// ---- Header, status, mark ----------------------------------------------

function renderHeader(board) {
  const hosts = board.hosts;
  const online = hosts.filter((h) => h.state === "online").length;
  $("hosts-label").textContent = S.hostsCount(online, hosts.length);
  $("hosts-dot").className = `dot${online === hosts.length ? "" : " warn"}`;
  const list = $("hosts-list");
  list.replaceChildren(
    ...(hosts.length
      ? hosts.map((host) => {
          const li = el("li");
          li.append(el("span", `dot${host.state === "online" ? "" : host.state === "auth_failed" ? " bad" : host.state === "connecting" ? " connecting" : host.state === "degraded" || host.state === "version_skew" ? " warn" : " off"}`));
          li.append(el("span", "name", host.alias), el("span", "state", S.hostState(host.state)));
          if (host.error) li.title = host.error;
          return li;
        })
      : [el("li", "state", S.noHosts)]),
  );
  fillSelect($("filter-host"), S.allHosts, hosts.map((h) => h.alias), state.filter.host);
  fillSelect($("filter-project"), S.allProjects, board.projects, state.filter.project);
  const active = [state.filter.project, state.filter.host].filter(Boolean);
  $("filter-label").textContent = active.length ? active.join(" · ") : S.filter;
  $("filter-button").classList.toggle("active", active.length > 0);
  $("filter-clear").hidden = !active.length;
  // Shown to whoever may write, like the Mac's; where this host turned
  // dashboard starts off, the sheet says so instead of starting.
  $("start-work").hidden = !canWrite();
}

function fillSelect(select, all, values, current) {
  const options = [["", all], ...values.map((v) => [v, v])];
  const signature = JSON.stringify(options);
  if (select.dataset.signature !== signature) {
    select.replaceChildren(...options.map(([value, label]) => {
      const option = el("option", null, label);
      option.value = value;
      return option;
    }));
    select.dataset.signature = signature;
  }
  select.value = current;
}

function renderStatus(board) {
  const bar = document.querySelector(".statusbar");
  bar.classList.toggle("connecting", state.connection === "connecting");
  bar.classList.toggle("failed", state.connection === "failed");
  $("conn-label").textContent = state.connection === "connected" ? S.connected : state.connection === "connecting" ? S.connecting : S.disconnected;
  $("stat-hosts").textContent = S.hostsStatus(board?.hosts.length || 0);
  $("stat-agents").textContent = S.agentsStatus(board?.agentCount || 0);
  const counts = board ? board.lanes : null;
  const badge = $("rail-badge");
  // The badge and the tab title: Your turn, unfiltered (COUNTS.md).
  const waiting = board?.yourTurn ?? counts?.needsYou.count ?? 0;
  const badgeCount = `${waiting}${board?.partial ? "+" : ""}`;
  badge.hidden = !waiting && !board?.partial;
  badge.textContent = badgeCount;
  for (const lane of LANES) $(`seg-${lane}`).textContent = counts ? laneCountText(lane, counts[lane], board) : "";
  // The four-room mark, rule A: a room lights when anything is in it.
  // The agents on the board (the daemon's or the Fleet snapshot's).
  const boardAgents = board
    ? LANES.flatMap((lane) => [...(board.lanes[lane].approvals || []), ...board.lanes[lane].groups.flatMap((g) => g.units), ...Object.values(board.lanes[lane].folds || {}).flat()])
        .flatMap((unit) => [...(unit.agents || []), ...(unit.helpers || [])])
    : [];
  const agents = [...(state.data.fleet?.hosts || []).flatMap((h) => h.remote?.agents || []), ...boardAgents];
  const lit = {
    waiting: waiting > 0,
    error: agents.some((a) => a.state === "error"),
    working: (counts?.running.count || 0) > 0,
    done: (counts?.finished.count || 0) > 0,
  };
  const disconnected = state.connection !== "connected";
  for (const [room, on] of Object.entries(lit)) {
    document.querySelector(`#mark .room-${room}`)?.classList.toggle("lit", on && !disconnected);
  }
  document.title = waiting || board?.partial ? `(${badgeCount}) ${S.home} · tend` : `${S.home} · tend`;
}

// ---- Render ------------------------------------------------------------

/// Typing in a composer: a re-render now would move the cursor, so the
/// page waits until the field loses focus.
export function composing() {
  const active = document.activeElement;
  // An open card menu would close under a re-render too.
  // Waiting first stays put while the person is in a text field.
  if (state.layout === "focus" && active?.closest?.(".composer")) return true;
  return Boolean((active?.closest?.(".composer") && active.value) || document.querySelector?.(".lane details[open]"));
}

function render() {
  if (state.lost) return;
  renderRoute();
  const readOnly = state.readOnly;
  for (const id of ["segments", "layout-toggle", "filter-menu"]) $(id).hidden = readOnly;
  $("operator-notice").hidden = !readOnly;
  if (readOnly) {
    $("linked-review-notice").hidden = true;
    return renderReadOnlyHome();
  }
  $("operator-notice").replaceChildren();
  delete $("operator-notice").dataset.signature;
  const board = currentBoard();
  state.board = board;
  if (state.pendingTask?.until <= Date.now()) state.pendingTask = null;
  if (state.pendingTask) {
    const unit = findIn(board, state.pendingTask.id);
    if (unit) {
      state.pendingTask = null;
      state.selected = selectionKey(unit);
      state.lane = unit.lane;
      $("board").dataset.lane = unit.lane;
      for (const tab of document.querySelectorAll("#segments button")) {
        tab.setAttribute("aria-selected", String(tab.dataset.lane === unit.lane));
      }
    }
  }
  renderHeader(board);
  renderStatus(board);
  const lanes = $("lanes");
  // "No tasks yet" only when every read answered and nothing is noted: an
  // empty board beside a failed Fleet read is not an empty fleet.
  const quiet = !Object.values(state.errors).some(Boolean) && LANES.every((lane) => !board.lanes[lane].notes.length);
  // Never all clear on a partial read: what could not be read may need you.
  // "No tasks yet" also promises a started agent shows up here: only
  // with an agent inventory read: the board or the Fleet snapshot (a
  // queue-only read keeps the plain lanes).
  const nothing = board.empty && !state.olderBatch && quiet && !board.partial && Boolean(state.data.decisions || state.data.server) && Boolean(state.data.server || state.data.fleet) && historyComplete(state.data.history, (state.data.server?.hosts || state.data.fleet?.hosts || []).map((host) => host.alias)) && !board.reviewedCount;
  $("empty-board").hidden = !nothing;
  $("empty-start-hint").hidden = canWrite() && Boolean(state.data.access?.capabilities?.work_start);
  lanes.hidden = nothing;
  const focused = state.layout === "focus";
  $("board").classList.toggle("focus", focused && !nothing);
  $("inspector").classList.toggle("focus", focused);
  let ids = [];
  if (focused) {
    const items = focusItems(board);
    ids = items.map(selectionKey);
    advanceFocus(ids);
    lanes.replaceChildren(focusList(board, items));
  } else {
    const columns = LANES.map((lane) => renderLane(lane, board.lanes[lane]));
    if (board.scheduled?.length) columns.unshift(renderScheduled(board.scheduled));
    if (board.backlog?.length) columns.unshift(renderBacklog(board.backlog));
    lanes.replaceChildren(...columns);
  }
  lanes.classList.toggle("with-backlog", !focused && Boolean(board.backlog?.length || board.scheduled?.length));
  // The phone reaches the backlog through its own segment.
  $("seg-backlog-tab").hidden = !board.backlog?.length;
  $("seg-backlog").textContent = board.backlog?.length ? String(board.backlog.length) : "";
  $("seg-scheduled-tab").hidden = !board.scheduled?.length;
  $("seg-scheduled").textContent = board.scheduled?.length ? String(board.scheduled.length) : "";
  if ((state.lane === "backlog" && !board.backlog?.length)
      || (state.lane === "scheduled" && !board.scheduled?.length)) state.lane = "needsYou";
  renderReviewButton(board);
  $("board").dataset.lane = state.lane;
  for (const option of document.querySelectorAll("#layout-toggle button")) {
    option.setAttribute("aria-checked", String(option.dataset.layout === state.layout));
  }
  for (const tab of document.querySelectorAll("#segments button")) tab.setAttribute("aria-selected", String(tab.dataset.lane === state.lane));
  // Explore and Settings read what only the full dashboard serves: hidden
  // where /api/access is not answered (a paired device, the Windows app's
  // scoped proxy).
  $("rail-explore").hidden = !state.data.access;
  $("rail-settings").hidden = !state.data.access;
  if (focused && !nothing) renderFocusDetail(board, ids);
  else renderInspector();
  renderOutcomes();
  revealLinkedItem();
}

// ---- Read-only: may read, may not operate --------------------------------

/// Home for someone who may read but not operate: no board (it is the
/// operator's), the hosts and the status bar from the Fleet snapshot, and
/// what would make this browser an operator.
function renderReadOnlyHome() {
  const board = buildBoard({ fleet: state.data.fleet, now: Date.now() });
  state.board = null;
  state.selected = null;
  renderHeader(board);
  renderStatus(board);
  $("review-button").hidden = true;
  $("empty-board").hidden = true;
  $("board").classList.toggle("focus", false);
  $("lanes").replaceChildren();
  $("lanes").hidden = true;
  $("inspector").replaceChildren();
  $("inspector").hidden = true;
  $("seg-backlog-tab").hidden = true;
  $("seg-scheduled-tab").hidden = true;
  $("rail-explore").hidden = !state.data.access;
  $("rail-settings").hidden = !state.data.access;
  renderOperatorNotice();
}

/// What this access may become, in words: auth off has no token to
/// upgrade with; a signed-in viewer enrolls its account; a browser without
/// an account keeps the token.
function readOnlyReason(access) {
  const login = access?.login || {};
  if (!access?.write_available) return S.roNoToken;
  if (login.signed_in) return login.enrollment ? S.roViewer(login.email || "—") : S.roViewerNoEnroll(login.email || "—");
  return S.roAnonymous;
}

/// Whether Upgrade with token can work here: a token to check, and for a
/// signed-in account, enrollment allowed (else `/auth/enroll` refuses it).
function canUpgrade(access) {
  const login = access?.login || {};
  return Boolean(access?.write_available && !operatorAccess(access) && (!login.signed_in || login.enrollment));
}

/// Changes only when what the notice says does, so a poll never redraws a
/// field someone is typing a token into.
function accessSignature(access) {
  const login = access?.login || {};
  return JSON.stringify([access?.mode, Boolean(access?.write_available), operatorAccess(access), Boolean(login.available), Boolean(login.signed_in), Boolean(login.enrollment), login.email || "", login.role || ""]);
}

function renderOperatorNotice() {
  const box = $("operator-notice");
  const access = state.data.access;
  const signature = accessSignature(access);
  if (box.dataset.signature === signature) return;
  box.dataset.signature = signature;
  box.replaceChildren(icon("hand", "big"), el("h2", null, S.roTitle), el("p", null, readOnlyReason(access)), ...accessActions(access));
}

/// Sign in, sign out and Upgrade with token, as this access allows: on
/// Home's operator notice and in Settings.
function accessActions(access) {
  const login = access?.login || {};
  const nodes = [];
  const row = el("div", "row");
  if (login.available && !login.signed_in) {
    // Already allowed to act (this browser's token): signing in is a choice.
    const link = el("a", operatorAccess(access) ? "btn" : "btn primary", S.signIn);
    link.href = signInHref(normalizeLogin(login), shellReturnPath(window.location.pathname, window.location.hash));
    row.append(link);
  }
  if (login.signed_in) row.append(button(S.signOut, () => { clearPending(storage()); signOut(); }, "btn"));
  // A token this browser keeps (a `#token=` link, Upgrade with token) can be
  // dropped here, as the workbench's "lock edit" did.
  if (storedToken()) row.append(button(S.forgetToken, () => forgetToken(), "btn"));
  if (row.children.length) nodes.push(row);
  if (canUpgrade(access)) nodes.push(upgradeForm(Boolean(login.signed_in)));
  return nodes;
}

function storedToken() {
  try {
    return Boolean(localStorage.getItem(TOKEN_KEY));
  } catch {
    return false;
  }
}

/// Drop the token this browser keeps, then start over without it.
export function forgetToken() {
  try {
    localStorage.removeItem(TOKEN_KEY);
  } catch {
    // Storage blocked: there was nothing to forget.
  }
  window.location.reload();
}

/// Upgrade with token, in the page.
function upgradeForm(signedIn) {
  const form = el("form", "upgrade");
  const label = el("label", "upgrade-label");
  const input = el("input", "field");
  input.type = "password";
  input.autocomplete = "off";
  input.maxLength = 1024;
  input.required = true;
  input.placeholder = S.upgradePlaceholder;
  label.append(el("span", null, S.upgradeLabel), input);
  const submit = el("button", "btn primary", S.upgrade);
  submit.type = "submit";
  const status = el("p", "upgrade-status");
  status.setAttribute("role", "status");
  status.setAttribute("aria-live", "polite");
  const fields = el("div", "row");
  fields.append(label, submit);
  form.append(fields, el("p", "set-help", signedIn ? S.upgradeHelpAccount : S.upgradeHelpBrowser), status);
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const token = input.value.trim();
    if (!token || submit.disabled) return;
    submit.disabled = true;
    status.className = "upgrade-status";
    status.textContent = S.upgradeChecking;
    const result = await upgradeWithToken(token, signedIn);
    input.value = "";
    submit.disabled = false;
    status.className = `upgrade-status ${result.ok ? "ok" : "error"}`;
    status.textContent = result.ok ? S.upgradeDone : result.error;
  });
  return form;
}

/// A signed-in viewer enrolls its own account with the token
/// (`POST /auth/enroll`): the server checks it once and replaces the
/// viewer session with an operator's; nothing is stored here. A browser
/// without an account keeps the token as its credential instead, and only
/// if it makes this browser an operator.
export async function upgradeWithToken(token, signedIn) {
  if (signedIn) {
    try {
      const resp = await fetch("/auth/enroll", {
        method: "POST",
        credentials: "same-origin",
        cache: "no-store",
        headers: { "Content-Type": "application/json", "X-Tend-Operator": "1" },
        body: JSON.stringify({ token }),
      });
      const payload = await resp.json().catch(() => null);
      if (resp.ok || payload?.restart) {
        window.location.reload();
        return { ok: true };
      }
      return { ok: false, error: payload?.error || S.upgradeFailed };
    } catch {
      return { ok: false, error: S.upgradeFailed };
    }
  }
  try {
    localStorage.setItem(TOKEN_KEY, token);
  } catch {
    return { ok: false, error: S.upgradeFailed };
  }
  let access = null;
  try {
    access = await read("/api/access");
  } catch {
    // Reported below.
  }
  if (operatorAccess(access)) {
    refresh();
    return { ok: true };
  }
  try {
    localStorage.removeItem(TOKEN_KEY);
  } catch {
    // ignore
  }
  return { ok: false, error: S.upgradeInvalid };
}

// ---- Shell routes: Home, Explore, Settings ------------------------------

/// Close Explore (stream, output, drafts), Settings and the admin dialogs,
/// and show Home.
function dropShellPages() {
  state.explore?.destroy();
  state.explore = null;
  $("view-explore").replaceChildren();
  $("view-settings").replaceChildren();
  delete $("view-settings").dataset.signature;
  $("operator-notice").replaceChildren();
  delete $("operator-notice").dataset.signature;
  for (const dialog of document.querySelectorAll("dialog.share-dialog")) {
    dialog.close?.();
    dialog.remove?.();
  }
  if (state.route !== "home") {
    state.route = "home";
    history.replaceState(null, "", "/home");
  }
}

const ROUTES = {
  "/": "home",
  "/home": "home",
  "/needs": "home",
  "/explore": "explore",
  [MESSAGES_PATH]: "explore",
  "/settings": "settings",
};

export { legacyLink };

function go(route, { push = true } = {}) {
  state.route = route;
  if (push) history.pushState(null, "", route === "home" ? "/home" : `/${route}`);
  render();
  if (route === "explore") refresh();
}

function renderRoute() {
  const route = state.route;
  $("view-home").hidden = route !== "home";
  $("view-explore").hidden = route !== "explore";
  $("view-settings").hidden = route !== "settings";
  for (const item of document.querySelectorAll(".rail-item[data-route]")) {
    const on = item.dataset.route === route;
    item.classList.toggle("active", on);
    if (on) item.setAttribute("aria-current", "page");
    else item.removeAttribute("aria-current");
  }
  $("tab-label").textContent = route === "explore" ? S.explore : route === "settings" ? S.settings : S.home;
  $("tab-icon").className = `icon ${route === "explore" ? "i-explore" : route === "settings" ? "i-gear" : "i-board"}`;
  if (route !== "explore") state.explore?.suspend();
  if (route === "explore") {
    state.explore ||= mountExplore($("view-explore"), {
      S, el, icon, button, logo, hostBadge, when, read, write, authHeaders, canWrite,
      access: () => state.data.access,
      fleetSettled: () => state.fleetSettled,
      share: (target) => openShareManager(target, adminFetch),
    });
    state.explore.update(state.data.fleet, boardAttention(state.data.server));
  }
  if (route === "settings") renderSettings();
}

function settingsRow(label, value) {
  const row = el("div", "set-row");
  row.append(el("span", "set-label", label), el("span", "set-value", value));
  return row;
}

/// Settings, the web's part of the Mac's Settings: who is signed in and
/// what this dashboard allows, sign-in, sign-out and Upgrade with token,
/// and access and sharing administration.
function renderSettings() {
  const box = $("view-settings");
  const access = state.data.access;
  // Redrawn only when what it says changes: a poll must not clear a token
  // being typed.
  const signature = JSON.stringify([accessSignature(access), Boolean(access?.capabilities?.work_start), Boolean(access?.capabilities?.pane_sharing), Boolean(access?.capabilities?.device_pairing)]);
  if (box.dataset.signature === signature && box.children.length) return;
  box.dataset.signature = signature;
  const page = el("div", "set-page");
  page.append(el("h1", null, S.settings));
  const general = el("section", "set-section");
  general.append(el("h2", null, S.settingsAccount));
  const login = access?.login || {};
  general.append(
    settingsRow(S.settingsSignedIn, login.signed_in ? `${login.email || "—"} (${login.role || "—"})` : operatorAccess(access) ? S.settingsToken : S.settingsNobody),
    settingsRow(S.settingsMode, access?.mode || "—"),
    settingsRow(S.settingsWrites, access?.write_authorized ? S.yes : S.no),
    settingsRow(S.settingsWorkStart, access?.capabilities?.work_start ? S.yes : S.no),
  );
  if (!operatorAccess(access)) general.append(el("p", "set-help", readOnlyReason(access)));
  general.append(...accessActions(access));
  page.append(general);
  if (canWrite()) {
    const admin = el("section", "set-section");
    admin.append(el("h2", null, S.settingsAccess));
    admin.append(el("p", "set-help", S.settingsAccessHelp));
    const row = el("div", "row");
    const devices = Boolean(access?.capabilities?.device_pairing);
    const workStart = Boolean(access?.capabilities?.work_start);
    row.append(button(S.settingsManageAccess, () => {
      openAccessManager(adminFetch, { login: Boolean(login.available), devices, workStart });
    }, "btn"));
    if (devices) row.append(button(S.pairPhone, () => {
      openAccessManager(adminFetch, { login: false, devices, workStart, showConnection: true });
    }, "btn"));
    if (access?.capabilities?.pane_sharing) row.append(button(S.settingsManageShares, () => openShareManager(null, adminFetch), "btn"));
    admin.append(row);
    page.append(admin);
  }
  box.replaceChildren(page);
}

/// Home's one tip: point an operator to Access when remote MCP is on and no
/// ChatGPT or Claude is paired yet. Operators only; re-read at most once a
/// minute, so pairing one hides it.
const assistantTip = assistantTipController({
  load: () => adminFetch("/api/devices", { method: "GET" }),
  show: (shown) => { $("assistant-tip").hidden = !shown; },
  isDismissed: () => remembered(ASSISTANT_TIP_KEY),
});
function checkAssistantTip(access) {
  assistantTip.update(operatorAccess(access) && Boolean(access?.capabilities?.device_pairing));
}

function dismissAssistantTip() {
  try { localStorage.setItem(ASSISTANT_TIP_KEY, "dismissed"); } catch { /* not remembered */ }
  $("assistant-tip").hidden = true;
}

/// The admin dialogs' request helper:
/// JSON in and out, the operator header on every call.
async function adminFetch(path, options = {}) {
  const resp = await fetch(path, {
    credentials: "same-origin",
    ...options,
    headers: { "Content-Type": "application/json", "X-Tend-Operator": "1", ...authHeaders(), ...(options.headers || {}) },
  });
  const payload = await resp.json().catch(() => null);
  if (!resp.ok) throw new ApiError(payload?.error || `${resp.status}`, resp.status, resp.status === 401);
  return payload;
}

/// Brings the card a link names (`#item=<id>`, with `&host=<alias>` from
/// Tend for Mac) into view once per link: on the phone's Your turn segment,
/// and opened beside the board in the compact list, whose rows answer
/// nothing in place.
function revealLinkedItem() {
  const id = linkedItemOf(window.location.hash);
  const host = linkedHostOf(window.location.hash);
  const link = itemHash(id || "", host);
  const notice = $("linked-review-notice");
  notice.hidden = true;
  if (state.route !== "home") return;
  const status = $("status");
  if (id?.startsWith("backlog:")) {
    const card = [...document.querySelectorAll(".backlog-card[data-id]")].find((node) => node.dataset.id === id);
    if (!card) {
      if (Array.isArray(state.data.server?.backlog) && !status.textContent) status.textContent = S.plannedLinkUnavailable;
      return;
    }
    if (status.textContent === S.plannedLinkUnavailable) status.textContent = "";
    card.classList.add("linked");
    if (state.revealed !== link) {
      state.revealed = link;
      state.lane = "backlog";
      $("board").dataset.lane = "backlog";
      for (const tab of document.querySelectorAll("#segments button")) tab.setAttribute("aria-selected", String(tab.dataset.lane === "backlog"));
      card.scrollIntoView?.({ block: "center" });
    }
    return;
  }
  if (status.textContent === S.plannedLinkUnavailable) status.textContent = "";
  if (!id || state.revealed === link || !state.board) return;
  const unit = findUnit(id, host);
  if (!unit || unit.lane !== "needsYou") {
    const other = findIn(currentBoard({ filtered: false }), id, host);
    if (other?.lane === "needsYou" && state.board.turnTargeting && !state.allTurns && !other.mine) {
      clearOlderPreview();
      state.allTurns = true;
      render();
      return;
    }
    const review = reviewReturnTarget(homeReturnPath(window.location.hash));
    if (!review || !(state.data.server || state.data.decisions)) return;
    if ((state.filter.host || state.filter.project)
        && findIn(currentBoard({ filtered: false }), id, host)?.lane === "needsYou") {
      clearOlderPreview();
      state.filter = { host: "", project: "" };
      render();
      return;
    }
    notice.hidden = false;
    $("linked-review-host").hidden = !host || !Array.from($("filter-host").children).some((option) => option.value === host);
    return;
  }
  state.revealed = link;
  const resetFilter = state.turnFilter !== "all";
  if (resetFilter) clearOlderPreview();
  state.turnFilter = "all";
  state.lane = "needsYou";
  $("board").dataset.lane = "needsYou";
  for (const tab of document.querySelectorAll("#segments button")) tab.setAttribute("aria-selected", String(tab.dataset.lane === "needsYou"));
  if (unit.older) state.folds.needsYou.older = true;
  if (unit.unanswerable) {
    // A question nobody can answer, linked from Tend for Mac to keep or
    // close it here: its folded group opens.
    state.folds.needsYou.cantAnswer = true;
    render();
  } else if (state.layout === "compact" || (state.layout === "focus" && state.selected !== selectionKey(unit))) {
    state.selected = selectionKey(unit);
    render();
  } else if (unit.older || resetFilter) {
    render();
  }
  const node = [...document.querySelectorAll(".lane.needsYou [data-id]")].find((n) => n.dataset.id === id && (!host || n.dataset.host === host));
  node?.classList.add("linked");
  node?.scrollIntoView?.({ block: "center" });
}

/// Where sign-in comes back to: Home and the linked card, or the
/// collaboration message a link opened.
export function homeReturnPath(hash, pathname = "/home") {
  if (pathname === MESSAGES_PATH) return messagesReturnPath(hash);
  const item = linkedItemOf(hash);
  return item ? `/home${itemHash(item, linkedHostOf(hash))}` : "/home";
}

/// Where sign-in from any page of the shell comes back to, rebuilt from
/// what the address names (so never with a credential): Home and its card,
/// Explore and its pane, Messages and its message, or Settings.
const EXPLORE_LINK_KEYS = new Set(["pane", "session", "window", "socket", "host", "workspace", "wsocket"]);

export function shellReturnPath(pathname, hash) {
  if (pathname === "/explore") {
    // The whole selection Explore reads (pane, session, window and the
    // workspace filter, with their sockets and host), in the link's order;
    // anything else, a token included, stays behind.
    const params = new URLSearchParams(String(hash || "").replace(/^#/, ""));
    const kept = new URLSearchParams([...params].filter(([key]) => EXPLORE_LINK_KEYS.has(key)));
    const rest = kept.toString();
    return rest ? `/explore#${rest}` : "/explore";
  }
  if (pathname === "/settings") return "/settings";
  return homeReturnPath(hash, pathname);
}

/// /welcome, for a visitor whose reads answer 401, keeping where they were.
export function welcomeHref(pathname, hash) {
  return `/welcome?return_to=${encodeURIComponent(shellReturnPath(pathname, hash))}`;
}

/// Asked to authenticate (the reads answer 401): nothing private stays,
/// and the visitor goes to /welcome, to come back here after sign-in.
function toWelcome(error) {
  const target = welcomeHref(window.location.pathname, window.location.hash);
  dropPrivate();
  $("status").textContent = error.message;
  window.location.replace(target);
}

/// May read, may not operate: the shell read-only. Coming down from an
/// operator's view, everything private goes first (as on a lost sign-in)
/// and Home shows; arriving read-only, the page asked for stays.
function showReadOnly(access, fleet) {
  const hadPrivate = !state.readOnly && Boolean(state.data.server || state.data.decisions || state.data.history || operatorAccess(state.data.access));
  if (hadPrivate) dropPrivate();
  state.lost = false;
  state.turnBatch = null;
  state.readOnly = true;
  state.data = { decisions: null, history: null, fleet: fleet?.status === "fulfilled" ? fleet.value : null, access, server: null };
  state.errors = { decisions: null, history: null, fleet: fleet?.status === "rejected" && !fleet.reason?.auth ? fleet.reason.message : null };
  state.fleetSettled = true;
  state.connection = "connected";
  $("login").hidden = true;
  $("status").textContent = "";
  render();
}

/// Signed out, expired or downgraded: nothing private stays on the page,
/// drafts, host names, filters and an open sheet included, and no older
/// read may bring it back.
function lostAccess(error) {
  // Before the shell pages go (and the address with them).
  const back = homeReturnPath(window.location.hash, window.location.pathname);
  dropPrivate();
  state.readOnly = false;
  $("status").textContent = error.message;
  const login = $("login");
  login.href = `/auth/login?return_to=${encodeURIComponent(back)}`;
  login.hidden = false;
  state.connection = "connected";
  renderStatus(null);
}

/// Another person's credential answers now: everything of the last one goes,
/// a composer being typed in included, and the board is read again, since
/// the reads just made may be theirs. Decisions kept for the new identity
/// (by another tab) stay; `openKept` drops anyone else's.
function changeIdentity() {
  dropPrivate({ forgetKept: false });
  $("status").textContent = "";
  renderStatus(null);
  // This runs inside a poll, so the refresh is the read right after it.
  refresh();
}

/// Everything private off the page and out of state; no older read may
/// bring it back (`state.lost` until a poll says otherwise).
function dropPrivate({ forgetKept = true } = {}) {
  state.generation += 1;
  state.accessEpoch += 1;
  clearApprovalExpiry();
  approvalExpiry.announced.clear();
  state.submissions.clear();
  state.finish.clear();
  state.seen.clear();
  state.dismissSeen = null;
  state.confirmCloseAll = false;
  Object.assign(state.review, { later: [], selectedId: null, inboxId: null, cardId: null, sendingBack: false, expanded: null, checked: new Set(), confirmAll: false });
  state.evidence.clear();
  evidenceBoxes.clear();
  unfiltered ={ key: null, generation: null, decisions: [] };
  state.turnBatch = null;
  state.more = { limit: HOME_LIMIT, shown: HOME_LIMIT, failed: false };
  state.lost = true;
  state.drafts.clear();
  state.replyDrafts.clear();
  state.results.clear();
  state.olderBatch = null;
  state.olderSuggestion = null;
  state.allTurns = false;
  // Signed out, expired or downgraded: what this browser kept goes too.
  if (forgetKept) clearPending(storage());
  state.kept = { identity: null };
  state.notices = [];
  $("review-dialog").close?.();
  $("review-list").replaceChildren();
  $("review-total").textContent = "";
  $("review-button").hidden = true;
  state.composer = null;
  state.selected = null;
  state.focusOld = [];
  state.outcomes = [];
  state.screen = null;
  $("outcomes").replaceChildren();
  $("outcomes").hidden = true;
  state.revealed = null;
  state.filter = { host: "", project: "" };
  state.data = { decisions: null, history: null, fleet: null, access: null, server: null };
  state.board = null;
  state.pendingTask = null;
  $("lanes").replaceChildren();
  $("inspector").replaceChildren();
  $("inspector").hidden = true;
  $("empty-board").hidden = true;
  $("hosts-list").replaceChildren();
  $("hosts-label").textContent = S.hosts;
  for (const id of ["filter-host", "filter-project"]) {
    $(id).replaceChildren();
    delete $(id).dataset.signature;
  }
  $("filter-label").textContent = S.filter;
  for (const menu of document.querySelectorAll("details.menu[open]")) menu.open = false;
  $("start-work").hidden = true;
  $("start-work-id").value = "";
  $("start-body").value = "";
  $("start-project").replaceChildren();
  $("start-agent").replaceChildren();
  $("start-placement").textContent = "";
  $("start-first-run").hidden = true;
  $("start-error").textContent = "";
  $("start-dialog").close?.();
  $("rail-explore").hidden = true;
  $("rail-settings").hidden = true;
  // Explore's output and drafts, Settings and its admin dialogs go too.
  dropShellPages();
  // The sign-in offer is on Home: show it whichever page was open.
  $("view-home").hidden = false;
  $("view-explore").hidden = true;
  $("view-settings").hidden = true;
  $("operator-notice").hidden = true;
  $("linked-review-notice").hidden = true;
}

/// One poll at a time: a slow host makes the next one wait rather than
/// overtake it (each read also gives up after READ_TIMEOUT_MS).
let inFlight = null;
let again = false;

export function refresh() {
  if (inFlight) {
    again = true;
    return inFlight;
  }
  inFlight = poll().finally(() => {
    inFlight = null;
    if (again) {
      again = false;
      refresh();
    }
  });
  return inFlight;
}

async function poll() {
  const generation = ++state.generation;
  const current = () => generation === state.generation;
  // Read-only, the operator's reads (board, queue, history) would only be
  // refused: ask what a reader may, and whether this browser became an
  // operator (a token entered here), which the full poll below then reads.
  if (state.readOnly && state.data.access && !operatorAccess(state.data.access)) {
    const [access, fleet] = await Promise.allSettled([read("/api/access"), read("/api/fleet")]);
    if (!current()) return;
    if (access.status === "fulfilled" && !operatorAccess(access.value)) return showReadOnly(access.value, fleet);
    if (access.status === "rejected") {
      if (access.reason.status === 401) return toWelcome(access.reason);
      if (access.reason.auth) return lostAccess(access.reason);
      // A blip: the page stays as it is.
      state.connection = access.reason.status > 0 ? "connected" : "failed";
      $("status").textContent = state.connection === "failed" ? S.disconnected : "";
      return;
    }
  }
  // The daemon's board (GET /api/home) when it has one; otherwise, or
  // where a proxy does not forward it (the Windows app) or a credential
  // may only decide (a paired device), the queue and the Fleet snapshot,
  // laid out here.
  // The limit as this poll began: a press meanwhile is the next poll's.
  let { limit } = state.more;
  const boardRead = () => read(limit === HOME_LIMIT ? "/api/home" : `/api/home?limit=${limit}`);
  let [home, history, access] = await Promise.allSettled([
    boardRead(),
    // tend's own closures too, with why (`decision_history_closures_v1`).
    read("/api/decisions/history?closures=true"),
    read("/api/access"),
  ]);
  if (!current()) return;
  // A larger read that failed (a slow host, say) gives way to the one that
  // worked, or to the default when it had worked itself before, and is not
  // asked for again until the person does.
  if (home.status === "rejected" && !home.reason.auth && limit > HOME_LIMIT) {
    limit = limit > state.more.shown ? state.more.shown : HOME_LIMIT;
    [home] = await Promise.allSettled([boardRead()]);
    if (!current()) return;
    state.more.limit = limit;
    state.more.failed = true;
  }
  state.more.shown = limit;
  let decisions;
  let fleet;
  if (home.status === "fulfilled") {
    decisions = { status: "fulfilled", value: null };
    // Explore lists every pane, which the board does not carry.
    [fleet] = state.route === "explore" ? await Promise.allSettled([read("/api/fleet")]) : [{ status: "fulfilled", value: null }];
    if (!current()) return;
  } else {
    [decisions, fleet] = await Promise.allSettled([read("/api/decisions"), read("/api/fleet")]);
    if (!current()) return;
  }
  // The queue is what Home is for: losing it (401/403) is losing access.
  // The other reads may be refused to a credential that may only decide (a
  // paired device gets 401 there, the Windows app's proxy 403) while the
  // queue still reads: that leaves those parts empty, not the page. A
  // session that ended fails the queue read too. Then /api/access tells
  // the rest: a reader who may not operate gets the shell read-only; a
  // visitor asked to authenticate (401) goes to /welcome; anything else
  // (a proxy's refusal) keeps the sign-in offer here.
  if (home.status === "rejected" && decisions.status === "rejected" && decisions.reason.auth) {
    if (access.status === "fulfilled" && !operatorAccess(access.value)) return showReadOnly(access.value, fleet);
    if (access.status === "rejected" && access.reason.status === 401) return toWelcome(decisions.reason);
    return lostAccess(decisions.reason);
  }
  const accessNow = access.status === "fulfilled" ? access.value : null;
  const queueAuthorized = access.status === "rejected" && access.reason.auth && decisions.status === "fulfilled" && Boolean(decisions.value);
  const identity = identityNow(accessNow, queueAuthorized);
  if (identity && state.kept.identity && identity !== state.kept.identity) return changeIdentity();
  state.lost = false;
  if (state.readOnly) {
    // Now an operator: Explore mounts again, with output and composer.
    state.readOnly = false;
    state.explore?.destroy();
    state.explore = null;
  }
  $("login").hidden = true;
  const reached = [home, decisions, fleet, history].some((r) => r.status === "fulfilled" || r.reason?.status > 0);
  state.connection = reached ? "connected" : "failed";
  let narrowed = false;
  const take = (name, result) => {
    if (result.status === "fulfilled") {
      state.data[name] = result.value;
      state.errors[name] = null;
    } else if (result.reason.auth || result.reason.status === 404) {
      narrowed ||= state.data[name] != null && result.reason.auth;
      state.data[name] = null;
      state.errors[name] = null;
    } else {
      state.errors[name] = result.reason.message;
    }
  };
  take("server", home);
  // Whenever the board read failed, what the page shows comes from the
  // reads it fell back to, never a board left over from before.
  if (home.status === "rejected") state.data.server = null;
  take("decisions", decisions);
  take("fleet", fleet);
  state.fleetSettled = state.route === "explore" || home.status === "rejected";
  take("history", history);
  narrowed ||= Boolean(state.data.access && (!accessNow || (state.data.access.write_authorized !== false && accessNow.write_authorized === false)));
  state.data.access = accessNow;
  if (!canWrite() || home.reason?.auth) $("external-result")?.close?.();
  checkAssistantTip(accessNow);
  if (operatorAccess(accessNow) || queueAuthorized) openKept(identity);
  $("status").textContent = state.connection === "failed" ? S.disconnected : "";
  // Before anything waits on a composer: a diff this page may no longer
  // read leaves now.
  pruneEvidence();
  // While someone types, the board waits, unless what this credential may
  // see or do just narrowed: then what it no longer may goes at once.
  if (composing() && !narrowed) {
    renderStatus(currentBoard());
    return;
  }
  if (narrowed && !canWrite()) {
    state.composer = null;
    state.olderBatch = null;
    state.olderSuggestion = null;
    $("start-dialog").close?.();
  }
  // Explore and Settings need the full dashboard (operator reads): where
  // they are no longer answered, what they showed goes and Home stays.
  // A blip (network, timeout) is not a refusal: only an auth answer drops them.
  const accessRefused = access.status === "rejected" && access.reason?.auth;
  if (accessRefused && (state.explore || state.route !== "home")) dropShellPages();
  render();
}

/// The board to draw: the daemon's when it served one, else built here.
function currentBoard({ filtered = true } = {}) {
  const now = Date.now();
  const filter = filtered ? state.filter : {};
  if (state.data.server) {
    return fromServerBoard(state.data.server, { history: state.data.history, filter: { ...filter, mine: filtered && !state.allTurns }, now, showReviewed: filtered ? state.folds.reviewed : true });
  }
  return buildBoard({ ...state.data, now, filter: { ...filter, mine: filtered && !state.allTurns } });
}

// ---- Start a task -------------------------------------------------------

function wireStartWork() {
  const dialog = $("start-dialog");
  const project = $("start-project");
  const find = $("start-project-search");
  const findStatus = $("start-find-status");
  const agent = $("start-agent");
  const checkout = $("start-checkout");
  const team = $("start-team");
  const shared = $("start-share");
  const unattended = $("start-unattended");
  const workId = $("start-work-id");
  const prompt = $("start-body");
  const submit = $("start-submit");
  const placement = $("start-placement");
  const errorLine = $("start-error");
  let opened = 0;
  let options;
  let pending = false;
  let retry;
  let previewTimer;
  let previewRevision = 0;
  let previewStarted = false;
  let checkoutInfo;
  let restorePreference;
  let choiceKey;
  let savedTask;
  let findTimer;
  let findRevision = 0;
  // A typed name not answered yet: the folder still shown is not the one meant.
  let finding = false;
  // The folder the person chose by hand; "": the form chose, or none is.
  let picked = "";

  function openTask(started) {
    if (!started?.task?.workspace_id || !started.work || !canWrite()) return;
    state.pendingTask = {
      id: `work:${started.task.workspace_id}/${started.work}`,
      until: Date.now() + 30000,
    };
    clearOlderPreview();
    state.filter = { host: "", project: "" };
  }

  function storageKey(source) {
    return `tend.task.checkoutMode.${options?.host}.${source || project.value}`;
  }

  function readPreference(key) {
    try { return localStorage.getItem(key) === "worktree" ? "worktree" : "checkout"; }
    catch { return "checkout"; }
  }

  function unattendedKey() {
    return `tend.task.runUnattended.${JSON.stringify([options?.host, project.value])}`;
  }

  function restoreUnattended() {
    try { unattended.checked = localStorage.getItem(unattendedKey()) === "true"; }
    catch { unattended.checked = false; }
  }

  function quickRequest() {
    return {
      project: project.value, agent: agent.value, request: prompt.value.trim(),
      worktree: checkout.value === "worktree", shared_checkout: shared.checked,
      bypass_permissions: unattended.checked || undefined,
      expect_head: checkoutInfo?.head_commit, preview_receipt: checkoutInfo?.preview_receipt,
    };
  }

  function update() {
    $("start-quick").hidden = team.checked;
    $("start-team-id").hidden = !team.checked;
    unattended.disabled = !project.value || pending;
    workId.required = team.checked;
    prompt.required = !team.checked;
    const shareRequired = !team.checked && checkout.value === "checkout" && checkoutInfo?.busy;
    $("start-share-checkout").hidden = !shareRequired;
    const quickReady = !finding && project.value && agent.value && prompt.value.trim() && checkoutInfo && !checkoutInfo.blocked
      && !(checkout.value === "worktree" && checkoutInfo.worktree_blocked) && (!shareRequired || shared.checked);
    submit.textContent = !team.checked && retry?.saved && retry.fingerprint === JSON.stringify(quickRequest())
      ? S.retryTask : S.start;
    submit.disabled = !canWrite() || !state.data.access?.capabilities?.work_start || pending
      || (team.checked ? !workId.value.trim() : !quickReady);
  }

  // "What you'll see next": the provider dialogs a first start may show,
  // each with its safe answer, in this page's words when the id is known.
  function showFirstRun(steps) {
    const box = $("start-first-run");
    const list = $("start-first-run-steps");
    const known = Array.isArray(steps) ? steps.filter((step) => step && typeof step.id === "string") : [];
    list.replaceChildren(...known.map((step) => {
      const [dialog, answer] = S.firstRunSteps?.[step.id] || [step.dialog, step.answer];
      return el("li", null, `${dialog}: ${answer}`);
    }));
    box.hidden = known.length === 0;
  }

  function fillSelect(select, entries) {
    select.replaceChildren(...entries.map(([value, label]) => {
      const item = el("option", null, label);
      item.value = value;
      return item;
    }));
  }

  // List these folders and choose one; "" leaves the choice to the person.
  function listProjects(paths, chosen) {
    const entries = paths.map((path) => [path, path]);
    if (!chosen && paths.length) entries.unshift(["", S.startChooseProject]);
    fillSelect(project, entries);
    project.value = chosen;
  }

  function projectChanged() {
    restorePreference = true;
    checkout.value = readPreference(storageKey());
    restoreUnattended();
    preview();
  }

  // The answer lists the first folders only; the rest are found by name.
  // Several matches choose none, the form's own first choice included: a
  // task never starts in a folder the person did not pick.
  function findProjects() {
    const ticket = ++findRevision;
    clearTimeout(findTimer);
    const query = find.value.trim();
    const before = project.value;
    findStatus.textContent = "";
    finding = Boolean(query);
    if (!query) {
      const first = options?.projects || [];
      listProjects(first.includes(before) || !before ? first : [before, ...first], before);
      update();
      return;
    }
    update();
    findTimer = setTimeout(async () => {
      try {
        const found = await read(`/api/work-control/task-options?q=${encodeURIComponent(query)}`);
        if (ticket !== findRevision || !dialog.open) return;
        finding = false;
        const paths = found.projects;
        const current = project.value;
        const chosen = paths.includes(picked) ? picked : paths.length === 1 ? paths[0] : "";
        if (chosen !== picked) picked = "";
        listProjects(paths, chosen);
        if (!paths.length) findStatus.textContent = S.startFoundNone;
        else if (paths.length > 1) findStatus.textContent = S.startFoundProjects(found.projects_matched ?? paths.length, paths.length);
        if (chosen !== current) projectChanged();
        else update();
      } catch (error) {
        if (ticket !== findRevision || !dialog.open) return;
        if (error.auth) return lostAccess(error);
        findStatus.textContent = error.message;
      }
    }, 250);
  }

  // What this host must set up before a task can start, once options load.
  function missingSetup() {
    return !options.projects.length ? S.startNoProjects : !options.agents.length ? S.startNoAgents : "";
  }

  function preview(debounce = false) {
    const ticket = ++previewRevision;
    clearTimeout(previewTimer);
    checkoutInfo = null;
    shared.checked = false;
    showFirstRun([]);
    update();
    // A notice about the folder checked before never outlives that check;
    // what the loaded options lack stays said.
    if (options) placement.textContent = missingSetup();
    if (!project.value || !agent.value || !prompt.value.trim() || team.checked) return;
    const load = async () => {
      try {
        const info = await write("/api/work-control/task-preview", {
          project: project.value, agent: agent.value, request: prompt.value.trim(), worktree: checkout.value === "worktree",
        });
        if (ticket !== previewRevision || !dialog.open) return;
        checkoutInfo = info;
        showFirstRun(info.first_run);
        choiceKey = storageKey(info.source);
        if (restorePreference) {
          restorePreference = false;
          checkout.value = readPreference(choiceKey);
        }
        if (info.blocked) placement.textContent = info.blocked.message || S.startBlocked;
        else if (checkout.value === "worktree" && info.worktree_blocked) placement.textContent = S.startUnavailableWorktree;
        else if (checkout.value === "worktree" && info.dirty) placement.textContent = S.startDirtyWorktree;
        else if (info.recommend_worktree) placement.textContent = S.startBusy(info.base);
        if (info.busy_titles?.length && info.busy) {
          placement.textContent = [placement.textContent, S.startBusyTasks(info.busy_titles.join(", "))].filter(Boolean).join(" ");
        }
        update();
      } catch (error) {
        if (ticket !== previewRevision || !dialog.open) return;
        if (error.auth) return lostAccess(error);
        placement.textContent = error.message;
      }
    };
    // Start checking as soon as there's a prompt. Buffer subsequent
    // keystrokes so a pause while typing does not hold up the first check.
    if (debounce && previewStarted) previewTimer = setTimeout(load, 150);
    else void load();
    previewStarted = true;
  }

  $("start-work").addEventListener("click", async () => {
    const generation = ++opened;
    const allowed = Boolean(state.data.access?.capabilities?.work_start);
    savedTask = null;
    $("start-open-task").hidden = true;
    options = null;
    checkoutInfo = null;
    previewStarted = false;
    restorePreference = true;
    shared.checked = false;
    team.checked = false;
    unattended.checked = false;
    $("start-advanced").open = false;
    fillSelect(project, []);
    fillSelect(agent, []);
    findRevision++;
    clearTimeout(findTimer);
    finding = false;
    picked = "";
    find.value = "";
    findStatus.textContent = "";
    $("start-find").hidden = true;
    checkout.value = "checkout";
    placement.textContent = allowed ? S.startLoading : "";
    errorLine.textContent = allowed ? "" : S.startNotAllowed;
    update();
    dialog.showModal?.();
    if (!allowed) return;
    try {
      const result = await read("/api/work-control/task-options");
      if (generation !== opened || !dialog.open || !canWrite()) return;
      options = result;
      listProjects(options.projects, options.projects[0] || "");
      // An older tendd neither says there are more nor finds them.
      $("start-find").hidden = options.projects_truncated !== true;
      const agents = options.agents.map((item) => [item.id, item.label]);
      if (!options.default_agent && agents.length > 1) agents.unshift(["", S.startChooseAgent]);
      fillSelect(agent, agents);
      if (options.default_agent) agent.value = options.default_agent;
      checkout.value = readPreference(storageKey());
      restoreUnattended();
      update();
      preview();
    } catch (error) {
      if (generation !== opened || !dialog.open) return;
      if (error.auth) return lostAccess(error);
      placement.textContent = error.message;
    }
  });
  dialog.addEventListener("close", () => {
    opened++;
    previewRevision++;
    findRevision++;
    clearTimeout(previewTimer);
    clearTimeout(findTimer);
    if (!canWrite()) {
      options = null;
      checkoutInfo = null;
      retry = null;
      savedTask = null;
    }
  });
  $("start-open-task").addEventListener("click", () => {
    openTask(savedTask);
    dialog.close?.();
    refresh();
  });
  $("start-cancel").addEventListener("click", () => dialog.close?.());
  workId.addEventListener("input", update);
  find.addEventListener("input", findProjects);
  // Enter searches; it does not start the task.
  find.addEventListener("keydown", (event) => { if (event.key === "Enter") event.preventDefault(); });
  shared.addEventListener("change", update);
  unattended.addEventListener("change", () => {
    if (!project.value) return;
    try { localStorage.setItem(unattendedKey(), String(unattended.checked)); }
    catch { /* The current choice is still usable. */ }
    update();
  });
  for (const element of [team, checkout, project, agent, prompt]) {
    element.addEventListener(element === prompt ? "input" : "change", () => {
      if (element === project) {
        // Their own pick ends a search still under way.
        findRevision++;
        clearTimeout(findTimer);
        finding = false;
        picked = project.value;
        return projectChanged();
      }
      if (element === checkout) restorePreference = false;
      preview(element === prompt);
    });
  }
  $("start-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    update();
    if (submit.disabled) return;
    pending = true;
    update();
    const generation = opened;
    const body = prompt.value.trim();
    const useTeam = team.checked;
    errorLine.textContent = "";
    try {
      if (useTeam) {
        const work = workId.value.trim();
        await write("/api/work-control/up", body ? { work, body } : { work });
      } else {
        const request = quickRequest();
        const chosenPreference = choiceKey;
        const fingerprint = JSON.stringify(request);
        if (retry?.fingerprint !== fingerprint) {
          // getRandomValues is also available on HTTP dashboards.
          const bytes = crypto.getRandomValues(new Uint8Array(16));
          bytes[6] = (bytes[6] & 0x0f) | 0x40;
          bytes[8] = (bytes[8] & 0x3f) | 0x80;
          const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
          retry = { fingerprint, key: `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}` };
        }
        const started = await write("/api/work-control/task-start", {
          task: request, idempotency_key: retry.key, retry: retry.saved === true,
        });
        if (started.state !== "started") {
          const refused = started.state === "failed" || started.state === "refused";
          if (started.state === "launch_failed") retry.saved = true;
          if (generation === opened) {
            if (started.state === "launch_failed") {
              errorLine.textContent = started.detail || S.startFailed;
            } else if (refused) {
              errorLine.textContent = started.detail || S.startFailed;
              preview();
            } else {
              errorLine.textContent = started.detail
                ? `${S.startUncertain} ${started.detail}` : S.startUncertain;
            }
            savedTask = started.task ? started : null;
            $("start-open-task").hidden = !savedTask;
          }
          if (refused) retry = null;
          setTimeout(refresh, 600);
          return;
        }
        if (chosenPreference) {
          try { localStorage.setItem(chosenPreference, request.worktree ? "worktree" : "checkout"); }
          catch { /* Preference storage is optional in private browsers. */ }
        }
        openTask(started);
        retry = null;
      }
      if (generation === opened) {
        workId.value = "";
        prompt.value = "";
        dialog.close?.();
      }
      setTimeout(refresh, 600);
    } catch (error) {
      if (error.auth && error.status === 401) return lostAccess(error);
      if (generation === opened) {
        errorLine.textContent = error.status === 501 ? S.startNotAllowed : error.message;
        if (!useTeam && error.status === 412) preview();
      }
    } finally {
      pending = false;
      update();
    }
  });
}

// ---- Boot ----------------------------------------------------------------

function translate() {
  document.documentElement.lang = LANG;
  for (const node of document.querySelectorAll("[data-t]")) {
    const value = S[node.dataset.t];
    if (typeof value === "string") node.textContent = value;
  }
  for (const node of document.querySelectorAll("[data-t-label]")) node.setAttribute("aria-label", S[node.dataset.tLabel]);
  for (const node of document.querySelectorAll("[data-t-title]")) node.title = S[node.dataset.tTitle];
}

export function start() {
  bootstrapToken();
  state.route = ROUTES[window.location.pathname] || "home";
  for (const item of document.querySelectorAll(".rail-item[data-route]")) {
    item.addEventListener("click", (event) => {
      if (event.metaKey || event.ctrlKey || event.shiftKey) return;
      event.preventDefault();
      go(item.dataset.route);
    });
  }
  window.addEventListener?.("popstate", () => {
    state.route = ROUTES[window.location.pathname] || "home";
    render();
  });
  translate();
  wireStartWork();
  wireReview();
  try {
    const scope = localStorage.getItem("tend.home.reviewScope");
    if (SCOPES.some(([value]) => value === scope)) state.reviewScope = scope;
    const mode = localStorage.getItem(REVIEW_MODE_KEY);
    if (REVIEW_MODES.some(([value]) => value === mode)) state.review.mode = mode;
  } catch {
    // ignore
  }
  $("assistant-tip-dismiss").addEventListener("click", dismissAssistantTip);
  $("assistant-tip-open").addEventListener("click", () => {
    dismissAssistantTip();
    const access = state.data.access;
    openAccessManager(adminFetch, { login: Boolean(access?.login?.available), devices: true, workStart: Boolean(access?.capabilities?.work_start) });
  });
  $("linked-review-host").addEventListener("click", () => {
    const host = linkedHostOf(window.location.hash);
    if (!host) return;
    history.replaceState(null, "", window.location.pathname + window.location.search);
    clearOlderPreview();
    state.filter = { host, project: "" };
    state.lane = "needsYou";
    render();
  });
  $("filter-host").addEventListener("change", (event) => {
    if (state.filter.host !== event.target.value) clearOlderPreview();
    state.filter.host = event.target.value;
    render();
  });
  $("filter-project").addEventListener("change", (event) => {
    if (state.filter.project !== event.target.value) clearOlderPreview();
    state.filter.project = event.target.value;
    render();
  });
  $("filter-clear").addEventListener("click", () => {
    if (state.filter.host || state.filter.project) clearOlderPreview();
    state.filter = { host: "", project: "" };
    $("filter-menu").open = false;
    render();
  });
  try {
    const stored = localStorage.getItem(LAYOUT_KEY);
    state.layout = LAYOUTS.includes(stored) ? stored : "focus";
  } catch {
    // ignore
  }
  for (const option of document.querySelectorAll("#layout-toggle button")) {
    option.addEventListener("click", () => setLayout(option.dataset.layout));
  }
  for (const tab of document.querySelectorAll("#segments button")) {
    tab.addEventListener("click", () => {
      state.lane = tab.dataset.lane;
      render();
    });
  }
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && state.selected && state.layout !== "focus" && !composing()) select(null);
    if (event.key === "ArrowDown" && (event.metaKey || event.ctrlKey) && state.layout === "focus" && state.route === "home" && !composing()) {
      const next = followingFocus(state.selected, state.focusOld);
      if (next) select(next);
    }
  });
  window.addEventListener?.("hashchange", () => {
    state.revealed = null;
    revealLinkedItem();
    // A pasted pane or message link in Explore opens what it names.
    if (state.route === "explore") state.explore?.update(state.data.fleet, boardAttention(state.data.server));
  });
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) refresh();
  });
  // Clicking outside an open menu closes it, as a popover does.
  document.addEventListener("click", (event) => {
    for (const menu of document.querySelectorAll("details.menu[open]")) {
      if (!menu.contains(event.target)) menu.open = false;
    }
  });
  state.timer = setInterval(() => {
    if (!document.hidden) refresh();
  }, REFRESH_MS);
  refresh();
}

if (!globalThis.__TEND_HOME_NO_START__) start();
