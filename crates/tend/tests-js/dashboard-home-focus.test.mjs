// Waiting first (the Mac's Home): the list's order and what follows an
// answer, a result's choice told to the agent that asked through the gated
// route, and the page staying put while the person types.
import test from "node:test";
import assert from "node:assert/strict";
import { askerReach, currentReach, focusItems, followingFocus, nextFocus, tellMessage } from "../src/dashboard/web/home-board.mjs";

class Node {
  constructor(tag) {
    Object.assign(this, { tag, children: [], listeners: {}, dataset: {}, attributes: {}, hidden: false, textContent: "", className: "", value: "", disabled: false });
    this.classList = {
      add: (c) => (this.className = `${this.className} ${c}`.trim()),
      toggle: (c, on) => {
        const set = new Set(this.className.split(" ").filter(Boolean));
        if (on ?? !set.has(c)) set.add(c);
        else set.delete(c);
        this.className = [...set].join(" ");
      },
      contains: (c) => this.className.split(" ").includes(c),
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
  click() { for (const fn of this.listeners.click || []) fn({ stopPropagation() {}, preventDefault() {} }); }
  get text() { return [this.textContent, ...this.children.map((c) => (typeof c === "string" ? c : c.text))].join(" "); }
}

const all = (node, pred, out = []) => {
  if (pred(node)) out.push(node);
  for (const child of node.children || []) all(child, pred, out);
  return out;
};

const nodes = new Map();
const byId = (id) => {
  if (!nodes.has(id)) nodes.set(id, new Node("div"));
  return nodes.get(id);
};
globalThis.document = {
  hidden: false, activeElement: null, documentElement: new Node("html"), title: "",
  getElementById: byId,
  createElement: (tag) => new Node(tag),
  querySelector: (selector) => (selector === ".statusbar" ? byId("statusbar") : null),
  querySelectorAll: () => [],
  addEventListener() {},
};
globalThis.window = { location: { hash: "#token=t", pathname: "/home", search: "" } };
globalThis.history = { replaceState() {} };
const stored = new Map();
globalThis.localStorage = {
  getItem: (k) => stored.get(k) ?? null, setItem: (k, v) => stored.set(k, v), removeItem: (k) => stored.delete(k),
  key: (i) => [...stored.keys()][i] ?? null, get length() { return stored.size; },
};
globalThis.setInterval = () => 0;
globalThis.CSS = { escape: (s) => s };
Object.defineProperty(globalThis, "navigator", { value: { languages: ["en-US"] }, configurable: true });

const ago = (minutes) => new Date(Date.now() - minutes * 60_000).toISOString();
const review = (id, minutes) => ({
  type: "decision", id, host: "mba", local: true,
  entry: { kind: "review", id, summary: `Result ${id}`, requested_at: ago(minutes), target: { kind: "session", session_id: "s1" }, decision: { options: ["Ship A", "Ship B"] } },
});
const agent = { session_id: "s1", kind: "claude_code", state: "idle", local: true, pane: "%1", host: "mba", state_entered_at: ago(9) };
let waiting = [review("rv_new", 1), review("rv_old", 30)];
const board = () => ({
  hosts: [{ alias: "mba", local: true }],
  decision_hosts: [{ alias: "mba", local: true, control: true, decides_reviews: true }],
  lanes: {
    needs_you: { groups: [{ items: waiting }] },
    running: { groups: [{ items: [{ type: "work", lane: "running", id: "w1", title: "port it", headline: { text: "porting" }, agents: [agent], stages: [] }] }] },
    finished: { groups: [] },
  },
});
const posts = [];
let tellAnswer = { status: 200, body: { ok: true, submitted: true } };
globalThis.fetch = async (path, init = {}) => {
  if (init.method === "POST") {
    posts.push({ path, body: JSON.parse(init.body) });
    if (path === "/api/home/tell") return { ok: tellAnswer.status === 200, status: tellAnswer.status, json: async () => tellAnswer.body };
    if (path.startsWith("/api/decisions/reviews/")) waiting = waiting.filter((item) => !path.endsWith(item.id));
    const receipt = { state: "recorded", submission: JSON.parse(init.body).submission };
    return { ok: true, status: 200, json: async () => ({ receipt }) };
  }
  const body = path.startsWith("/api/home") ? board() : path === "/api/access" ? { write_authorized: true } : { hosts: [] };
  return { ok: true, status: 200, json: async () => body };
};

const settle = async () => {
  for (let i = 0; i < 20; i++) await new Promise((resolve) => setImmediate(resolve));
};
const rows = () => all(byId("lanes"), (n) => n.className.startsWith("focus-row"));
const shown = () => rows().find((n) => n.className.includes("selected"));
const press = (label) => {
  const hit = all(byId("inspector"), (n) => n.tag === "button" && n.text.trim() === label)[0];
  assert.ok(hit, `button ${label} in ${byId("inspector").text}`);
  hit.click();
};
const pressOption = (label) => all(byId("inspector"), (n) => n.tag === "button" && n.className === "option" && n.text.includes(label))[0].click();

const home = await import("../src/dashboard/web/home.mjs");

test("the list holds what waits, longest first, and an answer moves to the next", () => {
  const units = (list) => ({ lanes: { needsYou: { groups: [{ units: list }] } } });
  assert.deepEqual(focusItems(units([{ id: "b", since: ago(1) }, { id: "c" }, { id: "a", since: ago(5) }])).map((u) => u.id), ["a", "b", "c"]);
  assert.equal(nextFocus(null, [], ["a", "b"]), "a");
  assert.equal(nextFocus("b", ["a", "b", "c"], ["a", "b", "c"]), "b");
  assert.equal(nextFocus("b", ["a", "b", "c"], ["a", "c"]), "c");
  assert.equal(nextFocus("c", ["a", "b", "c"], ["a"]), "a");
  assert.equal(nextFocus("running", ["a"], ["a"]), "running", "picked from Working stays");
  assert.equal(followingFocus("b", ["a", "b"]), "a");
  assert.equal(followingFocus("a", ["a"]), null);
});

test("what the agent is told, and when it is not", () => {
  assert.equal(tellMessage("Retry", { disposition: "accepted" }), null, "a plain accept says nothing");
  assert.equal(tellMessage("Retry", { disposition: "withdrawn", note: "x" }), null);
  assert.equal(tellMessage("Retry", { disposition: "accepted", option: "Ship A" }), 'About your result "Retry": the person chose "Ship A". Carry on with that.');
  assert.equal(tellMessage('the "x"\nfix', { disposition: "returned", note: "add a test" }), 'The person returned your result “the "x" fix” for changes: add a test');
  const work = { type: "work", agents: [{ session: "s1", pane: "%1", kind: "claude_code", state: "working" }] };
  const lane = { groups: [{ units: [work] }] };
  const one = { lanes: { needsYou: { groups: [] }, running: lane, finished: { groups: [] } } };
  assert.equal(askerReach(one, { askerSession: "s1" }).why, "working");
  assert.equal(askerReach(one, { askerSession: "s2" }).why, "unseen");
  assert.equal(askerReach(one, { remote: true }).why, "host");
  work.agents[0].state = "idle";
  const opened = askerReach(one, { askerSession: "s1" });
  assert.equal(opened.ready, true);
  work.agents[0].since = "later";
  assert.equal(currentReach(opened, askerReach(one, { askerSession: "s1" })).why, "moved");
});

test("a result shows first what to decide, then tells the agent and moves on", async () => {
  await settle();
  await home.refresh();
  await settle();
  assert.equal(rows().length, 2);
  assert.match(shown().text, /Result rv_old/);
  assert.match(byId("inspector").text, /gets your choice as its next instruction\. Tend itself merges nothing\./);
  pressOption("Ship A");
  press("Accept result");
  await settle();
  await home.refresh();
  await settle();
  const tell = posts.find((p) => p.path === "/api/home/tell");
  assert.deepEqual(tell.body, { pane: "%1", session_id: "s1", text: 'About your result "Result rv_old": the person chose "Ship A". Carry on with that.' });
  assert.ok(posts.indexOf(tell) > posts.findIndex((p) => p.path === "/api/decisions/reviews/rv_old"), "recorded first");
  assert.match(byId("outcomes").text, /Recorded and sent to claude\./);
  assert.match(shown().text, /Result rv_new/);
  assert.equal(byId("inspector").inert, true, "a replaced item takes no press for a moment");
});

test("a refused send is said, and the list folds working agents away", async () => {
  tellAnswer = { status: 409, body: { error: "target_not_idle: shows a choice or a permission request" } };
  posts.length = 0;
  pressOption("Ship B");
  press("Accept result");
  await settle();
  await home.refresh();
  await settle();
  assert.equal(posts.filter((p) => p.path === "/api/home/tell").length, 1);
  assert.match(byId("outcomes").text, /Recorded, but not sent to claude: It waits on a choice or a permission of its own\./);
  assert.match(byId("inspector").text, /Nobody is waiting for you/);
  assert.equal(rows().length, 0);
  all(byId("lanes"), (n) => n.tag === "button" && n.text.includes("1 working"))[0].click();
  assert.match(rows()[0].text, /porting/);
});

test("the page stays put while the person is in a field", async () => {
  waiting = [review("rv_a", 5)];
  await home.refresh();
  await settle();
  const before = byId("lanes").children[0];
  document.activeElement = { closest: () => ({}), value: "" };
  waiting = [];
  await home.refresh();
  await settle();
  assert.equal(byId("lanes").children[0], before);
  document.activeElement = null;
  await home.refresh();
  await settle();
  assert.notEqual(byId("lanes").children[0], before);
});
