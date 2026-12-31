// Approvals about to expire, on Home: the stages and their boundaries, the
// order, and on the page one notice per approval, announced once per stage,
// for an operator only.
import test from "node:test";
import assert from "node:assert/strict";
import { approvalExpiryStage, expiringApprovals, unannouncedExpiries } from "../src/dashboard/web/home-board.mjs";
import { stringsFor } from "../src/dashboard/web/home-strings.mjs";

const NOW = 1_800_000_000_000;
const inSeconds = (seconds) => NOW / 1000 + seconds;

test("each stage starts exactly at its threshold", () => {
  for (const [seconds, stage] of [
    [86401, null], [86400, "day"], [10801, "day"], [10800, "soon"], [1801, "soon"],
    [1800, "urgent"], [1, "urgent"], [0, "expired"], [-1, "expired"],
  ]) assert.equal(approvalExpiryStage(inSeconds(seconds), NOW), stage, String(seconds));
  for (const unknown of [undefined, null, 0, NaN, "1800000000"]) assert.equal(approvalExpiryStage(unknown, NOW), null, String(unknown));
});

test("the soonest comes first, each approval once, with the time left rounded up", () => {
  const row = (approval_request_id, seconds) => ({ id: `xo_${approval_request_id}`, approval_request_id, recipient: "dots", summary: "s", expires_at: inSeconds(seconds) });
  const rows = expiringApprovals({ pending: [row("a", 8100), row("b", 30), row("a", 8100), row("far", 90000), row("gone", -5), { id: "none" }] }, NOW);
  assert.deepEqual(rows.map((r) => [r.key, r.stage, r.hours, r.minutes]), [["gone", "expired", 0, 0], ["b", "urgent", 0, 1], ["a", "soon", 2, 15]]);
  assert.deepEqual(expiringApprovals(undefined, NOW), []);
});

test("a stage is announced once per approval", () => {
  const announced = new Set();
  const fresh = (...rows) => unannouncedExpiries(rows.map(([key, stage]) => ({ key, stage })), announced).length;
  assert.equal(fresh(["a", "day"]), 1);
  assert.equal(fresh(["a", "day"]), 0);
  assert.equal(fresh(["a", "soon"], ["b", "soon"]), 2);
  assert.equal(fresh(), 0);
  assert.equal(fresh(["a", "soon"], ["b", "soon"]), 0);
});

test("an expired approval says how to renew, never to approve", () => {
  assert.match(stringsFor("en").approvalRenew("dots"), /new engagement for @dots/);
  assert.match(stringsFor("ko").approvalRenew("dots"), /@dots의 참여를 새로/);
  assert.doesNotMatch(stringsFor("en").approvalRenew("dots"), /approve/i);
  assert.doesNotMatch(stringsFor("ko").approvalRenew("dots"), /승인/);
  for (const lang of ["en", "ko"]) assert.doesNotMatch(stringsFor(lang).approvalExpiresIn("day", 24, 0), /\b0/);
});

// ---- The page, under a small fake DOM -----------------------------------

class Node {
  constructor(tag) {
    Object.assign(this, { tag, children: [], dataset: {}, attributes: {}, listeners: {}, hidden: false, textContent: "", className: "", value: "" });
    this.classList = { toggle() {}, add() {}, remove() {}, contains: () => false };
  }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  addEventListener(type, fn) { (this.listeners[type] ||= []).push(fn); }
  setAttribute(name, value) { this.attributes[name] = value; }
  getAttribute(name) { return this.attributes[name]; }
  removeAttribute(name) { delete this.attributes[name]; }
  contains() { return false; }
  close() {}
  focus() {}
  scrollIntoView() {}
  get text() { return [this.textContent, ...this.children.map((c) => (typeof c === "string" ? c : c.text))].join(" "); }
}
const all = (node, pred) => [...(pred(node) ? [node] : []), ...node.children.filter((c) => typeof c !== "string").flatMap((c) => all(c, pred))];

test("Home warns once for a carded approval, across refreshes, and only an operator", async (t) => {
  const nodes = new Map();
  const bar = new Node("div");
  const ticks = [];
  const stored = new Map([["tend.home.cardLayout", "emphasis"]]);
  const document = {
    hidden: false, activeElement: null, documentElement: new Node("html"), title: "",
    getElementById: (id) => nodes.get(id) || nodes.set(id, new Node("div")).get(id),
    createElement: (tag) => new Node(tag),
    querySelector: (selector) => (selector === ".statusbar" ? bar : null),
    querySelectorAll: () => [],
    addEventListener() {},
  };
  let now = NOW;
  t.mock.method(Date, "now", () => now);
  const values = {
    document,
    window: { location: { hash: "", pathname: "/home", search: "", origin: "http://localhost" } },
    history: { replaceState() {}, pushState() {} },
    localStorage: { getItem: (k) => stored.get(k) ?? null, setItem: (k, v) => stored.set(k, v), removeItem: (k) => stored.delete(k), key: (i) => [...stored.keys()][i] ?? null, get length() { return stored.size; } },
    CSS: { escape: (s) => s },
    navigator: { languages: ["en-US"] },
    setInterval: (fn, ms) => { ticks.push({ fn, ms }); return 1; },
  };
  const before = Object.fromEntries(Object.keys(values).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)]));
  for (const [key, value] of Object.entries(values)) Object.defineProperty(globalThis, key, { value, configurable: true, writable: true });
  t.after(() => {
    for (const [key, own] of Object.entries(before)) {
      if (own) Object.defineProperty(globalThis, key, own);
      else delete globalThis[key];
    }
  });

  const pending = [{ id: "xo_1", kind: "assignment", approval_request_id: "req_ext", recipient: "dots", summary: "Summarize the parser", expires_at: inSeconds(1801) }];
  const created_at = new Date(NOW - 60_000).toISOString();
  const board = {
    hosts: [{ alias: "mba", local: true, state: "online" }],
    decision_hosts: [{ alias: "mba", local: true, control: true }],
    lanes: { needs_you: { groups: [{ items: [{ type: "decision", id: "human:mba:req_ext", host: "mba", local: true, actionable: true,
      entry: { kind: "human_request", request_id: "req_ext", action: "approval", body: "Send this?", created_at } }] }] } },
    external: { pending },
  };
  const access = { mode: "token", write_authorized: true, login: { role: "operator" } };
  let refused = false;
  const methods = [];
  t.mock.method(globalThis, "fetch", async (path, init = {}) => {
    methods.push(init.method || "GET");
    if (refused) return { ok: false, status: 403, json: async () => null };
    const body = path === "/api/home" ? board : path === "/api/access" ? access : { hosts: [] };
    return { ok: true, status: 200, json: async () => body };
  });

  const settle = () => new Promise((resolve) => setTimeout(resolve, 150));
  const home = await import("../src/dashboard/web/home.mjs");
  await settle();
  const lanes = document.getElementById("lanes");
  const rows = () => all(lanes, (n) => n.className.startsWith("approval-expiry-row"));
  const live = () => all(document.getElementById("board"), (n) => n.className === "approval-expiry-live")[0];

  assert.equal(rows().length, 1);
  assert.match(rows()[0].text, /Expires soon: 31 min left/);
  assert.match(rows()[0].text, /@dots: Summarize the parser/);
  assert.equal(all(rows()[0], (n) => n.tag === "time")[0].dateTime, new Date(inSeconds(1801) * 1000).toISOString());
  assert.equal(all(rows()[0], (n) => n.tag === "button" || n.tag === "a").length, 0, "the card keeps the only actions");
  assert.equal(all(lanes, (n) => n.dataset.id === "req_ext").length, 1, "one card");
  assert.match(live().textContent, /@dots.*Expires soon/);

  // Refreshes at the same stage: the same live region, nothing said again.
  const region = live();
  region.textContent = "";
  await home.refresh();
  await settle();
  assert.equal(live(), region);
  assert.equal(region.textContent, "");

  // The next threshold passes between reads: the timer alone says so, even
  // while a draft is being typed.
  document.activeElement = { value: "a note", closest: (selector) => (selector === ".composer" ? {} : null) };
  const tick = ticks.find(({ ms }) => ms !== home.REFRESH_MS).fn;
  now += 1000;
  tick();
  await settle();
  assert.match(rows()[0].text, /Urgent: expires in 30 min/);
  assert.match(region.textContent, /Urgent/);
  now += 1_800_000;
  tick();
  await settle();
  assert.match(rows()[0].text, /Expired .*Open a new engagement for @dots/);
  assert.doesNotMatch(rows()[0].text, /approve/i);

  // Another operator, while that draft is still being typed: the last one's
  // notice goes at once, and this one is told the same stage anew.
  access.login = { role: "operator", signed_in: true, email: "b@example.com" };
  await home.refresh();
  assert.equal(rows().length, 0);
  assert.equal(region.textContent, "");
  document.activeElement = null; // The field left the page.
  await settle();
  assert.equal(rows().length, 1);
  assert.match(region.textContent, /@dots.*Expired/);
  region.textContent = "";
  await home.refresh();
  await settle();
  assert.equal(region.textContent, "", "once for this operator too");

  // Not an operator: the notice and what was announced both go.
  access.write_authorized = false;
  await home.refresh();
  assert.equal(rows().length, 0);
  assert.equal(region.textContent, "");
  access.write_authorized = true;
  await home.refresh();
  assert.equal(rows().length, 1);
  refused = true;
  await home.refresh();
  assert.equal(rows().length, 0, "nothing after a lost sign-in");
  assert.equal(region.textContent, "");
  assert.ok(methods.every((method) => method === "GET"), "nothing is written");
});
