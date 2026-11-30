// Decisions kept across a reload (C3-C): saved before sending, one storage
// key per submission, scoped to the identity and origin, cleared on
// sign-out or another identity, safe against two tabs writing at once, and
// read back by key — a check never resends.
import test from "node:test";
import assert from "node:assert/strict";
import {
  PENDING_MAX_AGE_MS,
  PENDING_PREFIX,
  checkBody,
  clearPending,
  dropPending,
  identityOf,
  loadPending,
  newer,
  pendingEntry,
  putPending,
  reconcile,
} from "../src/dashboard/web/pending-decisions.mjs";

/// localStorage as a browser has it: one shared map, enumerable.
function memory() {
  const items = new Map();
  return {
    getItem: (k) => (items.has(k) ? items.get(k) : null),
    setItem: (k, v) => items.set(k, String(v)),
    removeItem: (k) => items.delete(k),
    key: (i) => [...items.keys()][i] ?? null,
    get length() { return items.size; },
    items,
  };
}

const kept = (storage) => [...storage.items.keys()].filter((k) => k.startsWith(PENDING_PREFIX));

const ORIGIN = "https://tend.example";
const OPERATOR = { mode: "operator", write_authorized: true, login: { signed_in: true, email: "me@example.com" } };
const ME = identityOf(OPERATOR, null, ORIGIN);
const K1 = "7a1c2b3a-0000-4000-8000-000000000001";
const K2 = "7a1c2b3a-0000-4000-8000-000000000002";

function answer({ card = "req_1", key = K1, text = "eu-west", now = Date.now() } = {}) {
  return pendingEntry({
    card: JSON.stringify(["mini", "decision", "question", card]),
    path: `/api/decisions/requests/${card}`,
    sent: { answer: text, host: "mini", generation: 2, submission: key },
    title: "Which region?",
    draft: { key: "card#answer", mode: "answer", option: null, text },
    now,
  });
}

test("a decision about to be sent is kept with its key, generation and draft", () => {
  const entry = answer();
  assert.equal(entry.kind, "request");
  assert.equal(entry.id, "req_1");
  assert.equal(entry.host, "mini");
  assert.equal(entry.generation, 2);
  assert.equal(entry.submission, K1);
  assert.equal(entry.draft.text, "eu-west");
  assert.deepEqual(checkBody(entry), { kind: "request", id: "req_1", submission: K1, host: "mini", generation: 2 });
  const review = pendingEntry({ card: "c", path: "/api/decisions/reviews/rv%201", sent: { disposition: "accepted", submission: K1 } });
  assert.equal(review.kind, "review");
  assert.equal(review.id, "rv 1");
  assert.deepEqual(checkBody(review), { kind: "review", id: "rv 1", submission: K1 });
  // Unkeyed, or not a decision: nothing to keep.
  assert.equal(pendingEntry({ card: "c", path: "/api/decisions/keep", sent: { submission: K1 } }), null);
  assert.equal(pendingEntry({ card: "c", path: "/api/decisions/requests/x", sent: { answer: "a" } }), null);
});

test("killed mid-submit: what was saved before sending is read back after reopening", () => {
  const storage = memory();
  assert.ok(putPending(storage, ME, answer()));
  const back = loadPending(storage, identityOf(OPERATOR, null, ORIGIN));
  assert.equal(back.length, 1);
  assert.equal(back[0].submission, K1);
  assert.ok(!kept(storage)[0].includes("me@example.com"), "keys carry tags, not the identity");
});

test("two tabs that both read before either writes keep both decisions", () => {
  const storage = memory();
  // A reads, B reads, A writes, B writes.
  const seenByA = loadPending(storage, ME);
  const seenByB = loadPending(storage, ME);
  assert.deepEqual([seenByA, seenByB], [[], []]);
  putPending(storage, ME, answer({ card: "req_7", key: K1 }));
  putPending(storage, ME, answer({ card: "req_8", key: K2 }));
  assert.deepEqual(loadPending(storage, ME).map((e) => e.id).sort(), ["req_7", "req_8"]);
});

test("forgetting one submission never removes another tab's newer decision on the card", () => {
  const storage = memory();
  putPending(storage, ME, answer({ key: K1, now: Date.now() - 10 }));
  // Tab A read K1; tab B decided the card again (K2) before A settled K1.
  const seenByA = loadPending(storage, ME);
  putPending(storage, ME, answer({ key: K2, text: "edited" }));
  dropPending(storage, ME, seenByA[0].card, seenByA[0].submission);
  const now = loadPending(storage, ME);
  assert.deepEqual(now.map((e) => e.submission), [K2]);
  assert.equal(now[0].draft.text, "edited");
});

test("one per card: a newer submission supersedes an older one, never the reverse", () => {
  const storage = memory();
  const t = Date.now();
  putPending(storage, ME, answer({ key: K2, now: t }));
  // An older write landing late (another tab) does not displace the newer.
  putPending(storage, ME, answer({ key: K1, now: t - 1000 }));
  assert.deepEqual(loadPending(storage, ME).map((e) => e.submission), [K2]);
  assert.equal(kept(storage).length, 1, "the superseded key is removed");
  dropPending(storage, ME, answer().card, K2);
  assert.deepEqual(kept(storage), []);
});

test("same card, same millisecond, interleaved: one strict order keeps exactly one", () => {
  const at = Date.now();
  const a = answer({ key: K1, text: "from A", now: at });
  const b = answer({ key: K2, text: "from B", now: at });
  assert.ok(newer(b, a) !== newer(a, b), "a strict total order");
  // A writes its key, B writes and sweeps, then A resumes its sweep: the
  // storage double interleaves A's write and sweep around all of B's.
  const storage = memory();
  const setItem = storage.setItem;
  let pendingSweep = null;
  storage.setItem = (k, v) => {
    setItem(k, v);
    if (pendingSweep === null && JSON.parse(v).entry.submission === K1) {
      pendingSweep = true;
      storage.setItem = setItem;
      putPending(storage, ME, b);
    }
  };
  putPending(storage, ME, a);
  const left = loadPending(storage, ME);
  assert.equal(left.length, 1, "never both lost");
  assert.equal(left[0].submission, newer(a, b) ? K1 : K2);
  // Either order of the two whole writes leaves the same one.
  for (const order of [[a, b], [b, a]]) {
    const s2 = memory();
    for (const entry of order) putPending(s2, ME, entry);
    assert.deepEqual(loadPending(s2, ME).map((e) => e.submission), [newer(a, b) ? K1 : K2]);
  }
});

test("another identity or origin on this browser never sees what was kept, and it is cleared", () => {
  const storage = memory();
  putPending(storage, ME, answer());
  const someoneElse = { ...OPERATOR, login: { signed_in: true, email: "other@example.com" } };
  assert.deepEqual(loadPending(storage, identityOf(someoneElse, null, ORIGIN)), []);
  assert.deepEqual(kept(storage), [], "dropped, not left for later");
  putPending(storage, ME, answer());
  assert.deepEqual(loadPending(storage, identityOf(OPERATOR, null, "https://other.example")), []);
});

test("changed access: a different token is another identity; no access reads nothing", () => {
  const token = { mode: "operator", write_authorized: true, login: { signed_in: false } };
  const one = identityOf(token, "token-one", ORIGIN);
  const two = identityOf(token, "token-two", ORIGIN);
  assert.notEqual(one, two);
  assert.ok(!one.includes("token-one"), "the token itself is never stored");
  assert.equal(identityOf(null, "token-one", ORIGIN), null);
  const storage = memory();
  putPending(storage, one, answer());
  assert.deepEqual(loadPending(storage, null), []);
  assert.equal(loadPending(storage, one).length, 1);
  assert.deepEqual(loadPending(storage, two), []);
});

test("sign-out clears what was kept, an earlier build's shared record included", () => {
  const storage = memory();
  putPending(storage, ME, answer());
  storage.setItem("tend.pendingDecisions.v1", "{}");
  clearPending(storage);
  assert.deepEqual(kept(storage), []);
  assert.equal(storage.items.has("tend.pendingDecisions.v1"), false);
});

test("stale, malformed or unreadable records are dropped", () => {
  const storage = memory();
  putPending(storage, ME, answer({ now: 0 }));
  assert.deepEqual(loadPending(storage, ME, PENDING_MAX_AGE_MS + 1), []);
  assert.deepEqual(kept(storage), []);
  storage.setItem(`${PENDING_PREFIX}x.y.z`, "{not json");
  assert.deepEqual(loadPending(storage, ME), []);
  assert.deepEqual(kept(storage), []);
  const blocked = { getItem() { throw new Error("blocked"); }, setItem() { throw new Error("blocked"); }, removeItem() {}, key() { throw new Error("blocked"); }, length: 1 };
  assert.deepEqual(loadPending(blocked, ME), []);
  assert.equal(putPending(blocked, ME, answer()), false);
});

test("a receipt read on reopen: recorded clears; pending keeps and offers Send again; changed needs a new read", () => {
  assert.deepEqual(reconcile({ state: "recorded" }), { notice: "recorded", keep: false, resend: false, draft: false });
  assert.equal(reconcile({ state: "recorded_earlier" }).notice, "recorded");
  assert.deepEqual(reconcile({ state: "pending", generation: 2 }), { notice: "pending", keep: true, resend: true, draft: true });
  // Generation conflict: never the same submission again; the draft returns.
  assert.deepEqual(reconcile({ state: "changed", generation: 3 }), { notice: "changed", keep: false, resend: false, draft: true });
  assert.equal(reconcile({ state: "answered_elsewhere" }).keep, false);
  assert.equal(reconcile({ state: "gone" }).keep, false);
  // Could not tell: kept, and only the person's press sends it again.
  assert.deepEqual(reconcile(null), { notice: "unknown", keep: true, resend: true, draft: true });
});
