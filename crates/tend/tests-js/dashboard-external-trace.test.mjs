// The access dialog's delivery detail for recent external assignments: which
// requests are listed, what is said of each, and that a request's status is
// read only when its button is pressed.
import test from "node:test";
import assert from "node:assert/strict";
import { openAccessManager, traceLines, traceRows } from "../src/dashboard/web/operators-admin.mjs";
import { stringsFor } from "../src/dashboard/web/home-strings.mjs";

const en = stringsFor("en"), ko = stringsFor("ko");
const when = (seconds) => `t${seconds}`;
const sent = (id, created_at, state = "sent", more = {}) => ({
  id, engagement_id: "eng_closed", participant_name: "dots", created_at, state, request_id: "r", approval_request_id: "a",
  payload: { type: "assignment", objective: `job ${id}` }, ...more,
});
const lines = (status, words = en) => traceLines({ id: "xo_1", state: "sent", ...status }, "xo_1", words, when);

test("the newest assignments are listed whatever became of their engagement", () => {
  const rows = [sent("a", 1, "expired"), sent("b", 3, "refused"), sent("c", 2), sent("d", 4, "sent", { payload: { type: "message", text: "hi" } })];
  assert.deepEqual(traceRows(rows, en).map((r) => [r.id, r.text]), [
    ["b", "dots · job b — not sent"],
    ["c", "dots · job c — sent"],
    ["a", "dots · job a — approval closed, not sent"],
  ]);
  assert.deepEqual(traceRows(rows, en, 1).map((r) => r.id), ["b"]);
  assert.equal(traceRows(null, en), null, "a failed read is not an empty list");
  const long = traceRows([sent("e", 1, "sent", { payload: { type: "assignment", objective: "가".repeat(200) } })], ko)[0].text;
  assert.ok(long.includes(`${"가".repeat(80)}…`) && !long.includes("가".repeat(81)));
});

test("approval, delivery and reply are told apart, each with its time", () => {
  assert.deepEqual(lines({ approval: "approved", approved_at: 10, delivery: "queued", expires_at: 90 }), [
    "Your approval: approved · t10", "Delivery: queued, not delivered yet", "Reply: none recorded", "Expiry: t90",
  ]);
  assert.deepEqual(lines({ approval: "not_required", delivery: "claimed", delivered_at: 20, expires_at: null }), [
    "Your approval: not needed", "Delivery: picked up by the participant · delivered t20", "Reply: none recorded",
  ]);
  assert.deepEqual(lines({ approval: "approved", approved_at: 10, delivery: "replied", delivered_at: 20, replied_at: 30, expires_at: 90 }), [
    "Your approval: approved · t10", "Delivery: delivered t20", "Reply: received · t30",
  ]);
  assert.deepEqual(lines({ approval: "approved", delivery: "delivered" }, ko), ["내 승인: 승인함", "전달: 전달됨", "답변: 기록 없음"]);
});

test("a request that ended says what to do next, in both languages", () => {
  for (const words of [en, ko]) {
    const said = words.externalTrace;
    assert.equal(lines({ state: "expired", approval: "closed", delivery: "not_sent" }, words).at(-1), said.expired);
    assert.equal(lines({ state: "refused", approval: "approved", delivery: "not_sent" }, words).at(-1), said.refused);
    assert.equal(lines({ approval: "approved", delivery: "closed" }, words).at(-1), said.closed);
    // Not called unsent when the delivery is unknown.
    assert.ok(!lines({ state: "expired", approval: "closed", delivery: "unknown" }, words).includes(said.expired));
  }
  for (const labels of ["approvals", "deliveries", "replies"]) {
    assert.deepEqual(Object.keys(ko.externalTrace[labels]), Object.keys(en.externalTrace[labels]));
  }
});

test("a renewed request names the new one and never says to send it again", () => {
  for (const words of [en, ko]) {
    const said = words.externalTrace;
    for (const status of [{ state: "expired" }, { state: "refused" }, { state: "expired", revoked_at: 40 }]) {
      const shown = lines({ delivery: "not_sent", renewed_as: "xo_2", ...status }, words);
      assert.equal(shown.at(-1), said.renewed("xo_2"));
      for (const advice of [said.expired, said.refused, said.revokedUnsent]) assert.ok(!shown.includes(advice));
    }
  }
});

test("a revoked engagement is not shown as open until its expiry", () => {
  for (const words of [en, ko]) {
    const said = words.externalTrace;
    const revoked = (status) => lines({ approval: "approved", expires_at: 90, revoked_at: 40, ...status }, words).slice(3);
    // Nothing went out: approving is no way on, a new engagement is.
    for (const state of ["awaiting_approval", "refused", "expired"]) {
      assert.deepEqual(revoked({ state, delivery: "not_sent" }), [said.revoked("t40"), said.revokedUnsent]);
    }
    // It may have gone out: check first, whatever the row says.
    for (const delivery of ["queued", "delivered", "claimed", "closed", "unknown"]) {
      assert.deepEqual(revoked({ delivery }), [said.revoked("t40"), said.revokedUncertain]);
    }
    assert.deepEqual(revoked({ delivery: "replied" }), [said.revoked("t40")]);
    assert.deepEqual(revoked({ state: "declined", delivery: "not_sent" }), [said.revoked("t40")]);
    // Still live, or an older host that does not say.
    for (const revoked_at of [null, undefined]) {
      assert.deepEqual(revoked({ delivery: "delivered", revoked_at }), [said.expires("t90")]);
    }
  }
  for (const advice of ["closed", "revokedUncertain"]) assert.doesNotMatch(en.externalTrace[advice], /press Ask/);
});

test("missing or unfamiliar states are unknown,and nothing else in the answer is shown", () => {
  const unknown = ["Your approval: unknown", "Delivery: unknown", "Reply: unknown"];
  assert.deepEqual(lines({}), unknown);
  assert.deepEqual(lines({ approval: "constructor", delivery: "later", approved_at: 1, delivered_at: 2, replied_at: 3, expires_at: "soon" }), unknown);
  assert.doesNotMatch(lines({ approval: "approved", delivery: "replied", note: "SECRET", body: "SECRET" }).join(), /SECRET/);
  for (const bad of [null, undefined, "text", {}, { id: "other", approval: "approved", delivery: "replied" }]) {
    assert.deepEqual(traceLines(bad, "xo_1", en, when), [en.externalTrace.failed]);
  }
});

// A small stand-in for the DOM, as in dashboard-access-dialog.test.mjs.
class Element {
  constructor(tag) {
    this.tag = tag;
    this.children = [];
    this.found = new Map();
    this.listeners = {};
    this.elements = new Proxy({}, { get: (_, name) => this.querySelector(`[name=${name}]`) });
  }
  querySelector(selector) {
    if (!this.found.has(selector)) this.found.set(selector, new Element(selector));
    return this.found.get(selector);
  }
  get options() { return this.children; }
  get textContent() { return this.children.map((c) => (typeof c === "string" ? c : c.textContent)).join("\n"); }
  set textContent(text) { this.children = [String(text)]; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  addEventListener(name, listener) { this.listeners[name] = listener; }
  click() { return this.listeners.click(); }
  all(tag) { return this.children.flatMap((c) => (typeof c === "string" ? [] : [...(c.tag === tag ? [c] : []), ...c.all(tag)])); }
  reset() {}
  showModal() {}
}

async function open(t, outbound, status) {
  let dialog;
  const globals = {
    document: { createElement: (tag) => new Element(tag), body: { append: (node) => { dialog = node; } } },
    navigator: { languages: ["en"], language: "en" },
    window: { confirm: () => true },
    Option: class extends Element { constructor() { super("option"); } },
  };
  for (const [name, value] of Object.entries(globals)) {
    const before = Object.getOwnPropertyDescriptor(globalThis, name);
    Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
    t.after(() => {
      if (before) Object.defineProperty(globalThis, name, before);
      else delete globalThis[name];
    });
  }
  const calls = [];
  const answers = {
    "/api/devices": { devices: [] },
    "/api/works": { works: [] },
    "/api/external/participants": { participants: [{ id: "external_dots", name: "dots", kind: "agent", created_at: 1 }] },
    "/api/external/engagements": { engagements: [] },
    "/api/external/outbound": { outbound },
  };
  openAccessManager(async (path, { method }) => {
    calls.push(`${method} ${path}`);
    if (method === "POST") return {};
    return path.endsWith("/status") ? status() : answers[path];
  }, { login: false, devices: true });
  await new Promise((resolve) => { setTimeout(resolve, 0); });
  const list = dialog.querySelector(".access-external");
  return {
    calls,
    list,
    message: dialog.querySelector(".share-message"),
    button: (text) => list.all("button").find((b) => b.textContent === text),
    statusCalls: () => calls.filter((call) => call.endsWith("/status")),
  };
}

test("a status is read once per press, never on load or refresh", async (t) => {
  const page = await open(t, [sent("xo/1", 5, "expired")], () => ({ id: "xo/1", state: "expired", approval: "closed", delivery: "not_sent" }));
  assert.equal(page.message.textContent, "");
  assert.ok(page.list.textContent.includes("job xo/1"), "listed with no open engagement");
  assert.deepEqual(page.statusCalls(), []);
  await page.button(en.externalTrace.show).click();
  assert.deepEqual(page.statusCalls(), ["GET /api/external/outbound/xo%2F1/status"]);
  assert.ok(page.list.textContent.includes(en.externalTrace.expired));
  assert.equal(page.button(en.externalTrace.show).disabled, false);

  const [details] = page.list.all("details");
  await page.button(en.externalRevoke).click();
  assert.equal(page.calls.filter((call) => call === "GET /api/external/outbound").length, 2, "the lists were read again");
  assert.equal(page.statusCalls().length, 1);
  assert.equal(page.list.all("details")[0], details, "the section keeps its open state");
});

test("a host without the route says unknown, not the error, and can be asked again", async (t) => {
  const page = await open(t, [sent("xo_1", 5)], () => { throw new Error("404 PRIVATE"); });
  await page.button(en.externalTrace.show).click();
  assert.ok(page.list.textContent.includes(en.externalTrace.failed));
  assert.ok(!page.list.textContent.includes("PRIVATE"));
  assert.equal(page.message.textContent, "");
  assert.equal(page.button(en.externalTrace.show).disabled, false);
});

test("recent requests that cannot be read are said; none adds nothing", async (t) => {
  const failed = await open(t, null);
  assert.equal(failed.list.textContent.split(en.externalOutboundUnavailable).length, 2, "said once");
  const none = await open(t, []);
  assert.equal(none.list.all("details").length, 0);
  assert.ok(!none.list.textContent.includes(en.externalOutboundUnavailable));
});
