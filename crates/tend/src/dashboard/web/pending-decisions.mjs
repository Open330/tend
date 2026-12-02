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

/// Every kept submission is its own key under this prefix:
/// `<prefix><identity tag>.<card tag>.<submission>`. Writing one never reads
/// or rewrites another, so two tabs cannot lose each other's decisions,
/// and forgetting one removes exactly its key.
export const PENDING_PREFIX = "tend.pendingDecisions.v2.";
/// The single shared record an earlier build kept; removed on sight.
const LEGACY_KEY = "tend.pendingDecisions.v1";
/// Older than this, a kept decision is dropped unread.
export const PENDING_MAX_AGE_MS = 14 * 24 * 60 * 60 * 1000;

/// A short, non-reversible tag (FNV-1a, 32-bit): a key names which
/// credential or card it belongs to without holding either.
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

/// One strict total order on kept decisions for a card: later `at`, then
/// the greater key. Two tabs writing in the same millisecond agree which
/// one stays, so neither removes the other's survivor.
export function newer(a, b) {
  return a.at > b.at || (a.at === b.at && a.submission > b.submission);
}

function keyOf(identity, card, submission) {
  return `${PENDING_PREFIX}${tag(identity)}.${tag(card)}.${submission}`;
}

/// Every kept key in storage, read before any is removed.
function keptKeys(storage) {
  const keys = [];
  try {
    for (let i = 0; i < (storage?.length || 0); i += 1) {
      const key = storage.key(i);
      if (key?.startsWith(PENDING_PREFIX)) keys.push(key);
    }
  } catch {
    // Storage blocked: nothing is kept.
  }
  return keys;
}

function remove(storage, key) {
  try {
    storage?.removeItem(key);
  } catch {
    // ignore
  }
}

/// What is kept for `identity`, one per card (the newest). Anyone else's
/// records, and stale, malformed or superseded ones, are removed rather
/// than shown.
export function loadPending(storage, identity, now = Date.now()) {
  if (!identity) return [];
  remove(storage, LEGACY_KEY);
  const mine = `${PENDING_PREFIX}${tag(identity)}.`;
  const newest = new Map();
  for (const key of keptKeys(storage)) {
    let kept = null;
    try {
      kept = JSON.parse(storage.getItem(key));
    } catch {
      kept = null;
    }
    const entry = kept?.entry;
    if (!key.startsWith(mine) || kept?.identity !== identity || !valid(entry)
        || key !== keyOf(identity, entry.card, entry.submission) || now - entry.at >= PENDING_MAX_AGE_MS) {
      remove(storage, key);
      continue;
    }
    const held = newest.get(entry.card);
    if (held && !newer(entry, held.entry)) {
      remove(storage, key);
    } else {
      if (held) remove(storage, held.key);
      newest.set(entry.card, { key, entry });
    }
  }
  return [...newest.values()].map((held) => held.entry);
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

/// Keep one decision under its own key. Older decisions kept for the same
/// card are superseded and removed; a newer one (another tab's) stays.
export function putPending(storage, identity, entry) {
  if (!storage || !identity || !valid(entry)) return false;
  try {
    storage.setItem(keyOf(identity, entry.card, entry.submission), JSON.stringify({ identity, entry }));
  } catch {
    // Storage full or blocked: the decision is still sent; it is only not
    // kept across a reload.
    return false;
  }
  const own = keyOf(identity, entry.card, entry.submission);
  const card = `${PENDING_PREFIX}${tag(identity)}.${tag(entry.card)}.`;
  for (const key of keptKeys(storage)) {
    if (key === own || !key.startsWith(card)) continue;
    let other = null;
    try {
      other = JSON.parse(storage.getItem(key))?.entry;
    } catch {
      other = null;
    }
    // Only one strictly older (or unreadable) goes; a newer one stays.
    if (!valid(other) || newer(entry, other)) remove(storage, key);
  }
  return true;
}

/// Forget exactly `submission` kept for `card` (every one for the card
/// when null). Nothing else is read or written.
export function dropPending(storage, identity, card, submission = null) {
  if (!identity) return;
  if (submission != null) return remove(storage, keyOf(identity, card, submission));
  const prefix = `${PENDING_PREFIX}${tag(identity)}.${tag(card)}.`;
  for (const key of keptKeys(storage)) if (key.startsWith(prefix)) remove(storage, key);
}

/// Sign-out: everything kept on this browser, by anyone, goes.
export function clearPending(storage) {
  remove(storage, LEGACY_KEY);
  for (const key of keptKeys(storage)) remove(storage, key);
}

/// The kept form of one decision about to be sent. `sent` is the body as
/// sent (host, generation and submission included); `draft` is the
/// composer's {key, text, mode, option}, if it had one.
export function pendingEntry({ card, path, sent, title, draft = null, startRecovery = false, hostNode = null, now = Date.now() }) {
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
    ...(sent.host && hostNode ? { hostNode } : {}),
    ...(startRecovery ? { startRecovery: true } : {}),
    generation: Number.isInteger(sent.generation) ? sent.generation : null,
    title: String(title || "").slice(0, 200),
    draft: draft && typeof draft.text === "string" && draft.text ? draft : null,
    at: now,
  };
}

/// The body of `POST /api/decisions/submissions` for a kept decision.
export function checkBody(entry) {
  const body = { kind: entry.kind, id: entry.id, submission: entry.submission };
  if (entry.host) body.host = entry.host;
  if (entry.hostNode) body.host_node = entry.hostNode;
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
