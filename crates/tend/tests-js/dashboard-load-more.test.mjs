// Home's larger board read under a minimal fake DOM: only a press raises
// GET /api/home's limit, refreshes keep it, a failed raise falls back to the
// read that worked, another identity starts over, and nothing here ever says
// a cut or unread queue is whole.
import test, { beforeEach } from "node:test";
import assert from "node:assert/strict";
import { fromServerBoard } from "../src/dashboard/web/home-board.mjs";

class Node {
  constructor(tag) {
    Object.assign(this, { tag, children: [], listeners: {}, dataset: {}, attributes: {}, hidden: false, textContent: "", className: "", value: "", disabled: false });
    this.classList = {
      add: (c) => this.classList.toggle(c, true),
      contains: (c) => this.className.split(" ").includes(c),
      toggle: (c, on) => {
        const set = new Set(this.className.split(" ").filter(Boolean));
        if (on ?? !set.has(c)) set.add(c);
        else set.delete(c);
        this.className = [...set].join(" ");
      },
    };
  }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  addEventListener(type, fn) { (this.listeners[type] ||= []).push(fn); }
  setAttribute(name, value) { this.attributes[name] = value; }
  getAttribute(name) { return this.attributes[name]; }
  contains() { return false; }
  closest() { return null; }
  close() {}
  focus() {}
  scrollIntoView() {}
  /// The handler, whether or not a browser would let the press through.
  press() { for (const fn of this.listeners.click || []) fn({ stopPropagation() {}, preventDefault() {} }); }
  get text() { return [this.textContent, ...this.children.map((c) => (typeof c === "string" ? c : c.text))].join(" "); }
}

function findAll(node, pred, hits = []) {
  if (pred(node)) hits.push(node);
  for (const child of node.children || []) if (typeof child !== "string") findAll(child, pred, hits);
  return hits;
}

const nodes = new Map();
const statusbar = new Node("footer");
/// The field being typed in: as in a browser, focus goes with it when it
/// leaves the page.
let focused = null;
globalThis.document = {
  hidden: false,
  get activeElement() { return focused && findAll(this.getElementById("lanes"), (n) => n === focused).length ? focused : null; },
  documentElement: new Node("html"),
  title: "",
  getElementById(id) {
    if (!nodes.has(id)) nodes.set(id, new Node("div"));
    return nodes.get(id);
  },
  createElement: (tag) => new Node(tag),
  querySelector: (selector) => (selector === ".statusbar" ? statusbar : null),
  querySelectorAll: () => [],
  addEventListener() {},
};
globalThis.window = { location: { hash: "", pathname: "/home", search: "", origin: "http://dash", replace() {} } };
globalThis.history = { replaceState() {}, pushState() {} };
// These read the board's lanes: the Board layout, chosen as a browser keeps it.
const stored = new Map([["tend.home.cardLayout", "emphasis"]]);
globalThis.localStorage = {
  getItem: (k) => stored.get(k) ?? null, setItem: (k, v) => stored.set(k, v), removeItem: (k) => stored.delete(k),
  key: (i) => [...stored.keys()][i] ?? null, get length() { return stored.size; },
};
globalThis.setInterval = () => 0;
globalThis.CSS = { escape: (s) => s };
const speak = (language) => Object.defineProperty(globalThis, "navigator", { value: { languages: [language] }, configurable: true });
speak("en-US");

const recent = new Date(Date.now() - 60_000).toISOString();
/// How many questions wait on mba, what mini could not read, who is signed
/// in, what the board read answers by limit, and a gate holding it.
let waiting;
let unavailable;
/// What the operator's board says of mba's external cards, by limit.
let external;
let email;
let homeStatus;
let queueStatus;
let gate;
let reads = [];
const posts = [];

function board(limit) {
  const items = Array.from({ length: Math.min(waiting, limit) }, (_, n) => ({
    type: "decision", id: `human:mba:req_${n}`, host: "mba", local: true, actionable: true, since: recent,
    entry: { kind: "human_request", request_id: `req_${n}`, body: `Question ${n}?`, created_at: recent },
  }));
  const truncated = waiting > limit;
  const outside = external(limit);
  const partial = truncated || unavailable.length || outside.external_truncated || outside.external_unavailable?.length;
  return {
    hosts: [{ alias: "mba", local: true, state: "online" }, { alias: "mini", local: false, state: "online" }],
    decision_hosts: [
      { alias: "mba", local: true, control: true, truncated, unavailable: [], ...outside },
      { alias: "mini", local: false, control: true, truncated: false, unavailable },
    ],
    lanes: { needs_you: { groups: items.length ? [{ project: null, items }] : [] }, running: { groups: [] }, finished: { groups: [] } },
    counts: { your_turn: items.length, coverage: partial ? "partial" : "complete" },
  };
}

globalThis.fetch = async (path, init = {}) => {
  if (init.method === "POST") {
    posts.push(path);
    return { ok: true, status: 200, json: async () => ({}) };
  }
  reads.push(path);
  const answer = (status, body) => ({ ok: status === 200, status, json: async () => body });
  if (path.startsWith("/api/home")) {
    const limit = Number(new URLSearchParams(path.split("?")[1]).get("limit") || 100);
    if (gate) await gate;
    return answer(homeStatus(limit), board(limit));
  }
  if (path.startsWith("/api/decisions/history")) return answer(200, { hosts: [] });
  if (path.startsWith("/api/decisions")) {
    return answer(queueStatus, { hosts: [{ alias: "mba", local: true, control: true, queue: { items: [], truncated: true } }] });
  }
  if (path.startsWith("/api/fleet")) return answer(200, { hosts: [] });
  return answer(200, { mode: "token", write_authorized: true, login: { role: "operator", signed_in: true, email } });
};

const settle = () => new Promise((resolve) => setTimeout(resolve, 20));
const homeReads = () => reads.filter((path) => path.startsWith("/api/home"));
const yourTurn = () => document.getElementById("lanes").children.find((n) => n.className.includes("needsYou"));
const row = () => findAll(yourTurn(), (n) => n.className.includes("load-more"))[0];
const control = (label) => row() && findAll(row(), (n) => n.tag === "button" && n.text.includes(label))[0];
const cards = () => findAll(yourTurn(), (n) => n.tag === "article").length;
const field = () => findAll(document.getElementById("lanes"), (n) => n.tag === "textarea")[0];
const press = (label) => findAll(yourTurn(), (n) => n.tag === "button" && n.text.trim() === label)[0].press();

/// Open the first card's answer and type in it, with the focus there.
function compose(text) {
  press("Answer…");
  const area = field();
  area.closest = (selector) => (selector === ".composer" ? {} : null);
  area.value = text;
  for (const fn of area.listeners.input) fn({});
  focused = area;
  return area;
}

function defaults() {
  focused = null;
  waiting = 120;
  unavailable = [];
  external = () => ({});
  email = "a@example.com";
  homeStatus = () => 200;
  queueStatus = 200;
  gate = null;
}
defaults();
let home = await import("../src/dashboard/web/home.mjs");
await settle();

/// Every test starts signed in afresh, which also starts the limit over.
beforeEach(async () => {
  defaults();
  homeStatus = () => 401;
  queueStatus = 401;
  await home.refresh();
  defaults();
  await home.refresh();
  reads = [];
});

test("a cut queue offers more; only a press reads it, and refreshes keep it", async () => {
  await home.refresh();
  assert.deepEqual(homeReads(), ["/api/home"], "the default read, unasked");
  assert.equal(cards(), 100);
  assert.match(yourTurn().text, /mba: …/, "the cut is still noted");
  reads = [];
  control("Show up to 200 per host").press();
  await settle();
  assert.deepEqual(homeReads(), ["/api/home?limit=200"]);
  assert.equal(cards(), 120, "the rows past the default show");
  assert.doesNotMatch(yourTurn().text, /mba: …/);
  assert.equal(control("Show up to"), undefined, "nothing more is cut");

  // Longer than the limit again: kept as it is, never raised by itself.
  waiting = 900;
  reads = [];
  await home.refresh();
  await home.refresh();
  assert.deepEqual(homeReads(), ["/api/home?limit=200", "/api/home?limit=200"]);
  assert.equal(cards(), 200);
  assert.ok(control("Show up to 400 per host"));

  reads = [];
  control("Back to 100 per host").press();
  await settle();
  await home.refresh();
  assert.deepEqual(homeReads(), ["/api/home", "/api/home"], "back to the default");
  assert.equal(cards(), 100);
});

test("a whole queue offers nothing", async () => {
  waiting = 3;
  await home.refresh();
  assert.equal(row(), undefined);
});

test("reads stop at 500 per host, and what is still cut is said", async () => {
  waiting = 900;
  await home.refresh();
  reads = [];
  for (const next of [200, 400, 500]) {
    control(`Show up to ${next} per host`).press();
    await settle();
  }
  assert.deepEqual(homeReads(), ["/api/home?limit=200", "/api/home?limit=400", "/api/home?limit=500"]);
  assert.equal(control("Show up to"), undefined);
  assert.match(row().text, /the most Home can\. Some items are still not listed/);
  assert.match(yourTurn().text, /mba: …/);
  assert.match(yourTurn().text, /500\+/);
});

test("pressed twice during a refresh: that refresh ends, then one larger read", async () => {
  let release;
  gate = new Promise((resolve) => { release = resolve; });
  const refreshing = home.refresh();
  const more = control("Show up to 200 per host");
  more.press();
  more.press();
  assert.match(row().text, /Loading…/);
  assert.equal(control("Show up to 200 per host").disabled, true);
  control("Show up to 200 per host").press();
  await settle();
  assert.deepEqual(homeReads(), ["/api/home"], "one poll at a time");
  gate = null;
  release();
  await refreshing;
  await settle();
  assert.deepEqual(homeReads(), ["/api/home", "/api/home?limit=200"]);
  assert.equal(cards(), 120);
  assert.doesNotMatch(row().text, /Loading…/);
});

test("a larger read that fails keeps the board, says so and is not repeated", async () => {
  homeStatus = (limit) => (limit > 100 ? 503 : 200);
  control("Show up to 200 per host").press();
  await settle();
  assert.deepEqual(homeReads(), ["/api/home?limit=200", "/api/home"]);
  assert.ok(!reads.includes("/api/decisions"), "the board, not the fallback queue");
  assert.equal(cards(), 100);
  assert.match(row().text, /Couldn't read more\. Still reading up to 100 per host/);
  await home.refresh();
  assert.equal(homeReads().at(-1), "/api/home", "not asked again by itself");
  homeStatus = () => 200;
  control("Show up to 200 per host").press();
  await settle();
  assert.equal(cards(), 120);
  assert.doesNotMatch(row().text, /Couldn't read more/);
});

test("a larger read that worked and later times out gives way to the default, once", async () => {
  waiting = 900;
  await home.refresh();
  for (const next of [200, 400, 500]) {
    control(`Show up to ${next} per host`).press();
    await settle();
  }
  assert.equal(cards(), 500);
  homeStatus = (limit) => {
    if (limit > 100) throw new DOMException("timed out", "TimeoutError");
    return 200;
  };
  reads = [];
  await home.refresh();
  assert.deepEqual(homeReads(), ["/api/home?limit=500", "/api/home"]);
  assert.equal(cards(), 100);
  assert.match(row().text, /Couldn't read more\. Still reading up to 100 per host/);
  await home.refresh();
  await home.refresh();
  assert.deepEqual(homeReads().slice(2), ["/api/home", "/api/home"], "no poll asks for the large read again");
});

test("a host that could not be read stays said after a larger read", async () => {
  unavailable = ["host is offline"];
  await home.refresh();
  control("Show up to 200 per host").press();
  await settle();
  assert.match(yourTurn().text, /mini: Unavailable: host is offline/);
  assert.match(yourTurn().text, /120\+/, "the count stays partial");
  waiting = 0;
  await home.refresh();
  assert.doesNotMatch(yourTurn().text, /Nothing needs you/);
});

test("only external cards cut: a larger read is offered until they are whole", async () => {
  waiting = 3;
  external = (limit) => (limit < 200 ? { external_truncated: true } : {});
  await home.refresh();
  assert.match(yourTurn().text, /mba: …/);
  reads = [];
  control("Show up to 200 per host").press();
  await settle();
  assert.deepEqual(homeReads(), ["/api/home?limit=200"]);
  assert.doesNotMatch(yourTurn().text, /mba: …/);
  assert.equal(control("Show up to"), undefined);
});

test("external cards that could not be read are said, with no larger read to offer", async () => {
  waiting = 0;
  external = () => ({ external_unavailable: ["external cards could not be read"] });
  await home.refresh();
  assert.match(yourTurn().text, /mba: Unavailable: external cards could not be read/);
  assert.doesNotMatch(yourTurn().text, /Nothing needs you/);
  assert.equal(row(), undefined);
});

test("ordinary and external gaps are noted once per host, and are partial without a coverage", () => {
  const read = (section) => fromServerBoard({ decision_hosts: [{ alias: "mba", local: true, ...section }] });
  const both = read({ truncated: true, external_truncated: true, unavailable: ["offline"], external_unavailable: ["offline", "timed out"] });
  assert.deepEqual(both.lanes.needsYou.notes, [
    { key: "more", host: "mba" },
    { key: "unavailable", host: "mba", what: "offline" },
    { key: "unavailable", host: "mba", what: "timed out" },
  ]);
  assert.equal(read({ external_truncated: true }).partial, true);
  assert.equal(read({ external_unavailable: ["offline"] }).partial, true);
  assert.equal(read({ truncated: false, unavailable: [] }).partial, false);
});

test("without the daemon's board there is no larger read to offer", async () => {
  homeStatus = () => 404;
  await home.refresh();
  assert.match(yourTurn().text, /mba: …/);
  assert.equal(row(), undefined);
});

test("another account, or a lost sign-in, starts over at the default", async () => {
  control("Show up to 200 per host").press();
  await settle();
  email = "b@example.com";
  reads = [];
  await home.refresh();
  await settle();
  assert.deepEqual(homeReads(), ["/api/home?limit=200", "/api/home"], "read again at once for the new account");
  assert.equal(cards(), 100);

  control("Show up to 200 per host").press();
  await settle();
  homeStatus = () => 401;
  queueStatus = 401;
  await home.refresh();
  assert.equal(document.getElementById("lanes").children.length, 0);
  homeStatus = () => 200;
  queueStatus = 200;
  reads = [];
  await home.refresh();
  assert.deepEqual(homeReads(), ["/api/home"]);
});

test("a press still waiting when the account changes is not the new account's", async () => {
  let release;
  gate = new Promise((resolve) => { release = resolve; });
  email = "b@example.com";
  const refreshing = home.refresh();
  control("Show up to 200 per host").press();
  gate = null;
  release();
  await refreshing;
  await settle();
  assert.deepEqual(homeReads(), ["/api/home", "/api/home"]);
  assert.equal(cards(), 100);
  assert.equal(control("Show up to 200 per host").disabled, false);
});

test("another account while composing: cards, composer, draft and limit all go", async () => {
  control("Show up to 200 per host").press();
  await settle();
  const area = compose("a's words");
  await home.refresh();
  assert.equal(field(), area, "the same person's typing holds the board");

  email = "b@example.com";
  waiting = 1;
  reads = [];
  await home.refresh();
  assert.equal(document.getElementById("lanes").children.length, 0, "nothing of the last person's while the board is read again");
  await settle();
  assert.deepEqual(homeReads(), ["/api/home?limit=200", "/api/home"]);
  assert.equal(cards(), 1);
  assert.equal(field(), undefined, "no composer left open");
  press("Answer…");
  assert.equal(field().value, "", "no draft left behind");
});

test("a decision still being retried is never sent as the next account", async () => {
  compose("a's words");
  press("Send");
  await settle();
  const decisions = () => posts.filter((path) => path.startsWith("/api/decisions/requests/")).length;
  assert.equal(decisions(), 1, "sent once, not confirmed");
  email = "b@example.com";
  await home.refresh();
  await new Promise((resolve) => setTimeout(resolve, 600));
  assert.equal(decisions(), 1, "the retry is not made with the new credential");
  assert.deepEqual(posts.splice(0), ["/api/decisions/requests/req_0"]);
  assert.equal(findAll(yourTurn(), (n) => n.className.startsWith("result")).length, 0, "nor its outcome shown");
});

test("in Korean, the same controls and words", async () => {
  speak("ko-KR");
  waiting = 900;
  home = await import("../src/dashboard/web/home.mjs?lang=ko");
  await settle();
  for (const next of [200, 400, 500]) {
    control(`호스트당 최대 ${next}개까지 보기`).press();
    await settle();
  }
  assert.match(row().text, /아직 목록에 없는 항목이 있습니다/);
  assert.ok(control("호스트당 100개로 되돌리기"));
});

test("nothing else wrote anything", () => {
  assert.deepEqual(posts, []);
});
