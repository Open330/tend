// Decisions kept across a reload (C3-C): saved before sending, scoped to
// the identity and origin, cleared on sign-out or another identity, and
// read back by key — a check never resends.
import test from "node:test";
import assert from "node:assert/strict";
import {
  PENDING_KEY,
  PENDING_MAX_AGE_MS,
  checkBody,
  clearPending,
  identityOf,
  loadPending,
  pendingEntry,
  reconcile,
  savePending,
  withEntry,
  withoutCard,
} from "../src/dashboard/web/pending-decisions.mjs";

function memory() {
  const items = new Map();
  return {
    getItem: (k) => (items.has(k) ? items.get(k) : null),
    setItem: (k, v) => items.set(k, String(v)),
    removeItem: (k) => items.delete(k),
    items,
  };
}

const ORIGIN = "https://tend.example";
const OPERATOR = { mode: "operator", write_authorized: true, login: { signed_in: true, email: "me@example.com" } };
const KEY = "7a1c2b3a-0000-4000-8000-000000000001";

function answer(now = Date.now()) {
  return pendingEntry({
    card: '["mini","decision","question","req_1"]',
    path: "/api/decisions/requests/req_1",
    sent: { answer: "eu-west", host: "mini", generation: 2, submission: KEY },
    title: "Which region?",
    draft: { key: "card#answer", mode: "answer", option: null, text: "eu-west" },
    now,
  });
}

test("a decision about to be sent is kept with its key, generation and draft", () => {
  const entry = answer();
  assert.equal(entry.kind, "request");
  assert.equal(entry.id, "req_1");
  assert.equal(entry.host, "mini");
  assert.equal(entry.generation, 2);
  assert.equal(entry.submission, KEY);
  assert.equal(entry.draft.text, "eu-west");
  assert.deepEqual(checkBody(entry), { kind: "request", id: "req_1", submission: KEY, host: "mini", generation: 2 });
  const review = pendingEntry({ card: "c", path: "/api/decisions/reviews/rv%201", sent: { disposition: "accepted", submission: KEY } });
  assert.equal(review.kind, "review");
  assert.equal(review.id, "rv 1");
  assert.deepEqual(checkBody(review), { kind: "review", id: "rv 1", submission: KEY });
  // Unkeyed, or not a decision: nothing to keep.
  assert.equal(pendingEntry({ card: "c", path: "/api/decisions/keep", sent: { submission: KEY } }), null);
  assert.equal(pendingEntry({ card: "c", path: "/api/decisions/requests/x", sent: { answer: "a" } }), null);
});

test("killed mid-submit: what was saved before sending is read back after reopening", () => {
  const storage = memory();
  const me = identityOf(OPERATOR, null, ORIGIN);
  assert.ok(savePending(storage, me, withEntry([], answer())));
  // The tab is gone; a new page reads it back.
  const kept = loadPending(storage, identityOf(OPERATOR, null, ORIGIN), 2000);
  assert.equal(kept.length, 1);
  assert.equal(kept[0].submission, KEY);
});

test("one kept decision per card; settling forgets it and an empty list removes the record", () => {
  const storage = memory();
  const me = identityOf(OPERATOR, null, ORIGIN);
  let entries = withEntry([], answer(1));
  entries = withEntry(entries, answer(2));
  assert.equal(entries.length, 1);
  assert.equal(entries[0].at, 2);
  savePending(storage, me, entries);
  entries = withoutCard(entries, entries[0].card);
  savePending(storage, me, entries);
  assert.equal(storage.items.has(PENDING_KEY), false);
});

test("another identity or origin on this browser never sees what was kept, and it is cleared", () => {
  const storage = memory();
  savePending(storage, identityOf(OPERATOR, null, ORIGIN), [answer()]);
  const someoneElse = { ...OPERATOR, login: { signed_in: true, email: "other@example.com" } };
  assert.deepEqual(loadPending(storage, identityOf(someoneElse, null, ORIGIN)), []);
  assert.equal(storage.items.has(PENDING_KEY), false, "dropped, not left for later");
  savePending(storage, identityOf(OPERATOR, null, ORIGIN), [answer()]);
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
  savePending(storage, one, [answer()]);
  assert.deepEqual(loadPending(storage, null), []);
  assert.equal(loadPending(storage, one).length, 1);
  assert.deepEqual(loadPending(storage, two), []);
});

test("sign-out clears what was kept", () => {
  const storage = memory();
  const me = identityOf(OPERATOR, null, ORIGIN);
  savePending(storage, me, [answer()]);
  clearPending(storage);
  assert.deepEqual(loadPending(storage, me), []);
});

test("stale, malformed or unreadable records are dropped", () => {
  const storage = memory();
  const me = identityOf(OPERATOR, null, ORIGIN);
  savePending(storage, me, [answer(0)]);
  assert.deepEqual(loadPending(storage, me, PENDING_MAX_AGE_MS + 1), []);
  storage.setItem(PENDING_KEY, "{not json");
  assert.deepEqual(loadPending(storage, me), []);
  assert.equal(storage.items.has(PENDING_KEY), false);
  const blocked = { getItem() { throw new Error("blocked"); }, setItem() { throw new Error("blocked"); }, removeItem() {} };
  assert.deepEqual(loadPending(blocked, me), []);
  assert.equal(savePending(blocked, me, [answer()]), false);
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
