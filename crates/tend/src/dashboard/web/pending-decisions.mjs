// Decisions kept across a reload or a closed tab until their receipt is
// read (`decision_submission_check_v1`, docs in decision_check.rs).
//
// Before a keyed answer or review decision is sent, Home saves
// {card, path, sent body, submission key, generation, draft} here, under
// the signed-in identity of this origin. A receipt removes it. When the
// page opens with one still kept, Home asks POST /api/decisions/submissions
// what became of it — never sending it again on its own — and says
// "Recorded earlier" or "Still pending — send again". Sign-out, lost access
// or another identity on this browser clears what was kept. No DOM here.

export const PENDING_KEY = "tend.pendingDecisions.v1";
/// Older than this, a kept decision is dropped unread.
export const PENDING_MAX_AGE_MS = 14 * 24 * 60 * 60 * 1000;
const MAX_ENTRIES = 50;

/// A short, non-reversible tag for a token, so a stored record names which
/// credential kept it without holding it (FNV-1a, 32-bit).
function tag(text) {
  let hash = 0x811c9dc5;
  for (let i = 0; i < text.length; i += 1) {
    hash ^= text.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash.toString(16).padStart(8, "0");
}

/// Who this page decides as, for scoping what is kept: the signed-in
/// account, else the stored token, else this browser's session. `null`
/// until /api/access has answered with an operator, so nothing is read or
/// kept for a visitor.
export function identityOf(access, token, origin) {
  if (!access) return null;
  const login = access.login || {};
  const who = login.signed_in && login.email
    ? `account:${login.email}`
    : token
      ? `token:${tag(token)}`
      : "session";
  return `${origin || ""}\n${who}`;
}

/// What is kept for `identity`. A record kept by anyone else, or that no
/// longer parses, is removed rather than shown.
export function loadPending(storage, identity, now = Date.now()) {
  if (!identity) return [];
  let raw = null;
  try {
    raw = storage?.getItem(PENDING_KEY);
  } catch {
    return [];
  }
  if (!raw) return [];
  let kept;
  try {
    kept = JSON.parse(raw);
  } catch {
    clearPending(storage);
    return [];
  }
  if (!kept || kept.identity !== identity || !Array.isArray(kept.entries)) {
    clearPending(storage);
    return [];
  }
  return kept.entries.filter((entry) => valid(entry) && now - entry.at < PENDING_MAX_AGE_MS);
}

function valid(entry) {
  return Boolean(
    entry && typeof entry.card === "string" && typeof entry.path === "string"
      && entry.sent && typeof entry.sent === "object"
      && typeof entry.submission === "string"
      && (entry.kind === "request" || entry.kind === "review")
      && typeof entry.id === "string" && Number.isFinite(entry.at),
  );
}

/// Replace what is kept for `identity`; an empty list removes the record.
export function savePending(storage, identity, entries) {
  if (!identity) return false;
  try {
    if (!entries.length) storage?.removeItem(PENDING_KEY);
    else storage?.setItem(PENDING_KEY, JSON.stringify({ identity, entries: entries.slice(-MAX_ENTRIES) }));
    return true;
  } catch {
    // Storage full or blocked: the decision is still sent; it is only not
    // kept across a reload.
    return false;
  }
}

export function clearPending(storage) {
  try {
    storage?.removeItem(PENDING_KEY);
  } catch {
    // ignore
  }
}

/// The kept form of one decision about to be sent. `sent` is the body as
/// sent (host, generation and submission included); `draft` is the
/// composer's {key, text, mode, option}, if it had one.
export function pendingEntry({ card, path, sent, title, draft = null, now = Date.now() }) {
  const match = /^\/api\/decisions\/(requests|reviews)\/([^/]+)$/.exec(path);
  if (!match || !sent?.submission) return null;
  return {
    card,
    path,
    sent,
    submission: sent.submission,
    kind: match[1] === "requests" ? "request" : "review",
    id: decodeURIComponent(match[2]),
    host: sent.host || null,
    generation: Number.isInteger(sent.generation) ? sent.generation : null,
    title: String(title || "").slice(0, 200),
    draft: draft && typeof draft.text === "string" && draft.text ? draft : null,
    at: now,
  };
}

/// One kept decision per card: a newer one replaces it.
export function withEntry(entries, entry) {
  return [...entries.filter((e) => e.card !== entry.card), entry];
}

export function withoutCard(entries, card) {
  return entries.filter((e) => e.card !== card);
}

/// Forget the card's decision only when it is still `submission` (any, when
/// null): a newer decision kept for the card meanwhile stays.
export function withoutSubmission(entries, card, submission = null) {
  return entries.filter((e) => e.card !== card || (submission != null && e.submission !== submission));
}

/// The body of `POST /api/decisions/submissions` for a kept decision.
export function checkBody(entry) {
  const body = { kind: entry.kind, id: entry.id, submission: entry.submission };
  if (entry.host) body.host = entry.host;
  if (Number.isInteger(entry.generation)) body.generation = entry.generation;
  return body;
}

/// What a check's receipt means for a kept decision:
/// - `notice`: what the page says (recorded, pending, changed, elsewhere,
///   gone, unknown);
/// - `keep`: whether it stays kept (not yet settled);
/// - `resend`: whether "Send again" may send this same submission (only
///   the person's press, never on its own);
/// - `draft`: whether the draft goes back into the card's composer.
export function reconcile(receipt) {
  switch (receipt?.state) {
    case "recorded":
    case "recorded_earlier":
      return { notice: "recorded", keep: false, resend: false, draft: false };
    case "answered_elsewhere":
      return { notice: "elsewhere", keep: false, resend: false, draft: false };
    case "pending":
      return { notice: "pending", keep: true, resend: true, draft: true };
    case "changed":
      // Read it again first: a new decision, under a new key.
      return { notice: "changed", keep: false, resend: false, draft: true };
    case "gone":
      return { notice: "gone", keep: false, resend: false, draft: false };
    default:
      // A host that could not say: kept, and the person may send it again
      // (the same key is recorded at most once).
      return { notice: "unknown", keep: true, resend: true, draft: true };
  }
}
