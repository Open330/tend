// Home's page module under a minimal fake DOM: it renders the lanes, keeps
// the token out of the address bar, keeps the page on a refused optional
// read, drops everything private on a lost sign-in, and answers through
// the audited decision route with the operator header.
import test from "node:test";
import assert from "node:assert/strict";

class Node {
  constructor(tag) {
    this.tag = tag;
    this.children = [];
    this.listeners = {};
    this.dataset = {};
    this.attributes = {};
    this.hidden = false;
    this.textContent = "";
    this.className = "";
    this.value = "";
    this.disabled = false;
    const node = this;
    this.classList = {
      add: (c) => (node.className = `${node.className} ${c}`.trim()),
      toggle: (c, on) => {
        const set = new Set(node.className.split(" ").filter(Boolean));
        if (on ?? !set.has(c)) set.add(c);
        else set.delete(c);
        node.className = [...set].join(" ");
      },
      contains: (c) => node.className.split(" ").includes(c),
    };
  }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  addEventListener(type, fn) { (this.listeners[type] ||= []).push(fn); }
  setAttribute(name, value) { this.attributes[name] = value; }
  getAttribute(name) { return this.attributes[name]; }
  contains() { return false; }
  closest() { return null; }
  showModal() { this.open = true; }
  close() { if (this.open) { this.open = false; this.fire("close"); } }
  focus() {}
  scrollIntoView() {}
  click() { for (const fn of this.listeners.click || []) fn({ stopPropagation() {}, preventDefault() {} }); }
  fire(type, event = {}) { for (const fn of this.listeners[type] || []) fn({ preventDefault() {}, stopPropagation() {}, ...event }); }
  get text() { return [this.textContent, ...this.children.map((c) => (typeof c === "string" ? c : c.text))].join(" "); }
}

function find(node, pred) {
  if (pred(node)) return node;
  for (const child of node.children || []) {
    const hit = find(child, pred);
    if (hit) return hit;
  }
  return null;
}

const nodes = new Map();
const modeButtons = ["digest", "cards", "inbox"].map((mode) => {
  const node = new Node("button");
  node.dataset.mode = mode;
  return node;
});
const layoutButtons = ["emphasis", "compact"].map((layout) => {
  const node = new Node("button");
  node.dataset.layout = layout;
  return node;
});
const dummy = new Node("div");
globalThis.document = {
  hidden: false,
  activeElement: null,
  documentElement: new Node("html"),
  title: "",
  getElementById(id) {
    if (!nodes.has(id)) nodes.set(id, new Node("div"));
    return nodes.get(id);
  },
  createElement: (tag) => new Node(tag),
  querySelector: (selector) => (selector === ".statusbar" ? dummy : null),
  // Review's mode switch, so a test can pick a mode the way a click does.
  querySelectorAll: (selector) => (selector === "#review-mode button" ? modeButtons : selector === "#layout-toggle button" ? layoutButtons : []),
  addEventListener() {},
};
let replaced = null;
globalThis.window = { location: { hash: "#token=t0ken&item=req_9", pathname: "/home", search: "" } };
globalThis.history = { replaceState: (_s, _t, url) => { replaced = url; window.location.hash = url.includes("#") ? url.slice(url.indexOf("#")) : ""; } };
// These read the board's lanes: the Board layout, chosen as a browser keeps it.
const stored = new Map([["tend.home.cardLayout", "emphasis"]]);
globalThis.localStorage = {
  getItem: (k) => stored.get(k) ?? null, setItem: (k, v) => stored.set(k, v), removeItem: (k) => stored.delete(k),
  key: (i) => [...stored.keys()][i] ?? null, get length() { return stored.size; },
};
globalThis.setInterval = () => 0;
globalThis.CSS = { escape: (s) => s };
Object.defineProperty(globalThis, "navigator", { value: { languages: ["en-US"] }, configurable: true });

const recent = new Date(Date.now() - 60_000).toISOString();
const queue = {
  hosts: [{ alias: "mba", local: true, control: true, decides_reviews: true, queue: { items: [
    { kind: "human_request", request_id: "req_9", body: "Ship it?", created_at: recent, from_alias: "impl" },
  ] } }],
};
const fleet = { hosts: [{ alias: "mba", local: true, state: "online", remote: { agents: [
  { agent_session_id: "w1", kind: "codex", pane: "%4", state: "working", last_prompt: "port the board", state_entered_at: recent },
] } }] };
// An older daemon (or a proxy that does not forward it) has no board read:
// the page lays out the queue and the Fleet snapshot itself.
const status = { home: 404, decisions: 200, fleet: 200, history: 200, access: 200 };
let serverBoard = null;
let historyBody = { hosts: [] };
const posts = [];
let postGate = null;
let evidenceBody = null;
const evidenceReads = [];
// Fault injection for decisions: each POST takes the next step, if any.
// "drop" is a connection that died with no answer; an object is the
// answer to send instead.
const postPlan = [];
const ECHO = "<the submission sent>";
/// What POST /api/decisions/seen answers: {status, body}.
let seenReply = null;
let workStartAvailable = false;
let taskStarts = 0;
/// What GET task-options answers for a search, by query; null: the one
/// folder of an older daemon, which cannot search.
let folderAnswers = null;
const folderReads = [];
globalThis.fetch = async (path, init = {}) => {
  if (init.method === "POST") {
    posts.push({ path, init });
    if (postGate) await postGate;
    if (path.includes("/seen") && seenReply) return { ok: seenReply.status === 200, status: seenReply.status, json: async () => seenReply.body };
    if (path === "/api/work-control/task-preview") {
      return { ok: true, json: async () => ({
        base: "main", busy: true, recommend_worktree: true, head_commit: "head",
        first_run: [
          { id: "claude_trust", dialog: "server words", answer: "server answer", blocker: "b" },
          { id: "a_new_dialog", dialog: "A new dialog", answer: "Pick the safe one.", blocker: "b" },
        ],
      }) };
    }
    if (path === "/api/work-control/task-start") {
      taskStarts++;
      const reply = taskStarts === 1
        ? { state: "launch_failed", work: "TASK-TEST-12345678", detail: "Agent failed to start" }
        : { state: "started", work: "TASK-TEST-12345678", task: { workspace_id: "project" } };
      return { ok: true, json: async () => reply };
    }
    const step = postPlan.shift();
    if (step === "drop") throw new TypeError("Failed to fetch");
    // A server's receipt names the submission it was sent.
    const submission = JSON.parse(init.body || "{}").submission;
    const echo = (body) => (body?.receipt?.submission === ECHO ? { ...body, receipt: { ...body.receipt, submission } } : body);
    if (step) return { ok: step.status < 300, status: step.status, json: async () => echo(step.body) };
    const reply = path.includes("close-unanswerable")
      ? { closed: ["rq_a"], skipped: [{ request_id: "rq_b", reason: "no longer unanswerable" }] }
      : path.includes("/keep")
        ? { request_id: "rq_a", episode: "ep_a" }
        : { request_id: "req_9", status: "completed", ...(submission ? { receipt: { state: "recorded", submission } } : {}) };
    return { ok: true, status: 200, json: async () => reply };
  }
  if (path.includes("/evidence")) {
    evidenceReads.push(path);
    return { ok: true, status: 200, json: async () => evidenceBody };
  }
  if (path.startsWith("/api/work-control/task-options") && folderAnswers) {
    const query = new URLSearchParams(path.split("?")[1]).get("q") || "";
    folderReads.push(query);
    return { ok: true, status: 200, json: async () => ({
      host: "mba", default_agent: "claude", agents: [{ id: "claude", label: "Claude" }], ...await folderAnswers[query],
    }) };
  }
  if (path === "/api/work-control/task-options") {
    return { ok: true, json: async () => ({
      host: "mba", projects: ["/w/project"], default_agent: "claude", agents: [{ id: "claude", label: "Claude" }],
    }) };
  }
  const name = path.includes("/api/home") ? "home" : path.includes("history") ? "history" : path.includes("decisions") ? "decisions" : path.includes("fleet") ? "fleet" : "access";
  const code = status[name];
  const body = { home: serverBoard, decisions: queue, fleet, history: historyBody, access: { mode: "token", write_authorized: true, capabilities: { work_start: workStartAvailable }, login: { role: "operator" } } }[name];
  return { ok: code === 200, status: code, json: async () => body };
};

const settle = () => new Promise((resolve) => setTimeout(resolve, 20));
const home = await import("../src/dashboard/web/home.mjs");
await settle();
const lanes = () => document.getElementById("lanes");

test("the token moves from the fragment into storage, out of the address bar", () => {
  assert.equal(stored.get("tend.token"), "t0ken");
  assert.equal(replaced, "/home#item=req_9");
});

test("the three lanes render with the Mac's words and counts", () => {
  const sections = lanes().children;
  assert.equal(sections.length, 3);
  assert.match(sections[0].text, /Your turn 1 Decide or review/);
  assert.match(sections[0].text, /Ship it\?/);
  assert.match(sections[1].text, /In progress 1/);
  assert.match(sections[1].text, /port the board/);
  assert.match(sections[2].text, /No recent activity\./);
  assert.equal(document.getElementById("conn-label").textContent, "tendd");
  assert.equal(document.getElementById("rail-badge").textContent, "1");
});

test("a question offers Answer… and Decline… on the card; a reason is optional (apps/shared/Design/CARDS.md)", () => {
  const card = find(lanes(), (n) => n.dataset?.id === "req_9");
  const labels = [];
  const walk = (n) => {
    if (n.tag === "button") labels.push(n.text.trim());
    for (const c of n.children || []) if (typeof c !== "string") walk(c);
  };
  walk(card);
  assert.ok(labels.includes("Answer…") && labels.includes("Decline…"), labels.join(" | "));
  assert.ok(labels.indexOf("Answer…") < labels.indexOf("Decline…"), "Answer… comes first");
  // An answer drafted and cancelled never becomes the decline's reason.
  find(card, (n) => n.tag === "button" && n.text.includes("Answer…")).click();
  const answering = find(lanes(), (n) => n.dataset?.id === "req_9");
  const draft = find(answering, (n) => n.tag === "textarea");
  draft.value = "half an answer";
  draft.fire("input");
  find(answering, (n) => n.tag === "button" && n.text.includes("Cancel")).click();
  find(find(lanes(), (n) => n.dataset?.id === "req_9"), (n) => n.tag === "button" && n.text.includes("Decline…")).click();
  const fresh = find(lanes(), (n) => n.dataset?.id === "req_9");
  const area = find(fresh, (n) => n.tag === "textarea");
  assert.equal(area.placeholder, "Reason (optional)");
  assert.equal(area.value, "", "the cancelled answer is not the reason");
  const decline = find(fresh, (n) => n.tag === "button" && n.text.trim() === "Decline");
  assert.equal(decline.disabled, false, "Decline needs no reason");
  find(fresh, (n) => n.tag === "button" && n.text.includes("Cancel")).click();
  assert.equal(posts.length, 0, "nothing was sent");
});

test("answering sends the audited route with the operator header", async () => {
  const card = find(lanes(), (n) => n.dataset?.id === "req_9");
  find(card, (n) => n.tag === "button" && n.text.includes("Answer…")).click();
  const fresh = find(lanes(), (n) => n.dataset?.id === "req_9");
  const area = find(fresh, (n) => n.tag === "textarea");
  assert.ok(area, "the composer opened");
  area.value = "yes, behind a flag";
  area.fire("input");
  find(fresh, (n) => n.tag === "button" && n.text.includes("Send")).click();
  await settle();
  assert.equal(posts.length, 1);
  assert.equal(posts[0].path, "/api/decisions/requests/req_9");
  assert.equal(posts[0].init.headers["X-Tend-Operator"], "1");
  assert.equal(posts[0].init.headers.Authorization, "Bearer t0ken");
  const sent = JSON.parse(posts[0].init.body);
  assert.match(sent.submission, /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/, "a v4 submission key");
  assert.deepEqual({ ...sent, submission: undefined }, { answer: "yes, behind a flag", submission: undefined }, "no generation: the queue gave none");
});

test("a refused optional read (a proxy or a paired device) keeps the page", async () => {
  status.fleet = 403;
  status.access = 403;
  await home.refresh();
  assert.equal(document.getElementById("login").hidden, true, "no sign-in prompt");
  assert.match(lanes().children[0].text, /Ship it\?/, "Your turn stays");
  assert.match(lanes().children[1].text, /No agent is working\./);
  status.fleet = 200;
  status.access = 200;
});

test("a credential that may only decide (a paired device: 401 on the Fleet read) keeps the queue", async () => {
  status.fleet = 401;
  status.access = 401;
  await home.refresh();
  assert.equal(document.getElementById("login").hidden, true, "not signed out");
  assert.match(lanes().children[0].text, /Ship it\?/);
  assert.doesNotMatch(lanes().text, /port the board/, "nothing from the refused read");
  status.fleet = 200;
  status.access = 200;
  await home.refresh();
});

test("what a narrowed credential may no longer see goes at once, even under a draft", async () => {
  await home.refresh();
  assert.match(lanes().text, /port the board/);
  // Someone is typing in a composer.
  const typing = { value: "half an answer", closest: (sel) => (sel === ".composer" ? {} : null) };
  document.activeElement = typing;
  status.fleet = 403;
  await home.refresh();
  assert.doesNotMatch(lanes().text, /port the board/, "the Fleet data left the page");
  document.activeElement = null;
  status.fleet = 200;
  await home.refresh();
});

test("a lost sign-in drops everything private and offers sign-in back to the card", async () => {
  status.decisions = 401;
  await home.refresh();
  assert.equal(lanes().children.length, 0);
  const login = document.getElementById("login");
  assert.equal(login.hidden, false);
  assert.equal(login.href, `/auth/login?return_to=${encodeURIComponent("/home#item=req_9")}`);
  assert.equal(document.getElementById("hosts-list").children.length, 0, "no host names left");
  assert.equal(document.getElementById("filter-host").children.length, 0, "no filter options left");
  assert.equal(document.getElementById("start-work").hidden, true);
  assert.equal(document.getElementById("review-list").children.length, 0, "no Review contents left");
  assert.equal(document.getElementById("review-button").hidden, true);
  status.decisions = 200;
  await home.refresh();
  assert.equal(login.hidden, true, "back once the queue reads again");
  assert.equal(lanes().children.length, 3);
});

test("the daemon's board, when it has one, is what the page draws", async () => {
  serverBoard = {
    hosts: [{ alias: "mba", local: true, state: "online" }],
    agent_count: 2,
    projects: ["tend"],
    decision_hosts: [{ alias: "mba", local: true, control: true, decides_reviews: true }],
    backlog: [{ workspace: "tend", work: "next-up", title: "next-up", line: "Plan the release", priority: 1 }],
    scheduled: [{ id: "q1", title: "Prepare the release", state: "waiting", wait: "no_slot" }],
    lanes: {
      needs_you: { count: 1, groups: [{ project: null, system: false, items: [
        { type: "decision", id: "human:mba:req_9", host: "mba", local: true, actionable: true, since: recent,
          entry: { kind: "human_request", request_id: "req_9", body: "Ship it?", created_at: recent } },
      ] }] },
      running: { count: 1, groups: [{ project: "tend", system: false, items: [
        { type: "unit", id: "work:tend/fix-login", lane: "running", title: "fix-login", repo: "tend",
          headline: { key: "waiting_on", owner: "codex · mba", text: "Reading the diff" },
          stages: [{ name: "Implement", state: "done", kind: "claude_code" }, { name: "Review", state: "running", kind: "codex" }],
          shown_time: recent, agents: [], helpers: [], focus: { host: "mba", local: true, kind: "codex", pane: "%4" },
          host_aliases: ["mba"], agent_kinds: ["claude_code", "codex"], recent: true },
      ] }] },
      finished: { count: 2, groups: [{ project: "tend", system: false, items: [
        { type: "unit", id: "agent:mba:d", lane: "finished", title: "fix toast", repo: "tend", headline: "Toast fixed.",
          stages: [{ name: "claude", state: "done" }], shown_time: recent, agents: [], helpers: [], focus: { host: "mba", local: true },
          host_aliases: ["mba"], agent_kinds: ["claude_code"], recent: true, reviewed: true, requested_by_person: true },
        { type: "unit", id: "agent:mba:e", lane: "finished", title: "write docs", repo: "tend", headline: "Docs written.",
          stages: [{ name: "claude", state: "done" }], shown_time: recent, agents: [], helpers: [], focus: { host: "mba", local: true },
          host_aliases: ["mba"], agent_kinds: ["claude_code"], recent: true, reviewed: false, requested_by_person: true },
      ] }] },
    },
  };
  status.home = 200;
  await home.refresh();
  const text = lanes().text;
  assert.match(text, /Planned 1 Start manually/);
  assert.match(text, /Scheduled to start 1 Starts automatically/);
  assert.match(text, /Prepare the release Waiting for a free slot: too many agents are busy/);
  assert.match(text, /fix-login/);
  assert.match(text, /Waiting on codex · mba: Reading the diff/, "a key the daemon sent, worded here");
  assert.match(text, /Implement|Review/);
  assert.match(text, /write docs/);
  assert.doesNotMatch(text, /fix toast/, "a reviewed unit hides");
  assert.match(text, /Show 1 reviewed/);
  assert.equal(document.getElementById("review-count").textContent, "1", "Review counts what a person asked for and nobody marked");
  // A board read that fails now draws what the fallback reads, not the
  // board from before.
  status.home = 503;
  await home.refresh();
  assert.doesNotMatch(lanes().text, /write docs/, "no leftover board");
  assert.match(lanes().text, /Ship it\?/, "the fallback queue");
  status.home = 404;
  serverBoard = null;
  await home.refresh();
});

test("the External group folds under Your turn, and marks external text untrusted", async () => {
  serverBoard = {
    hosts: [{ alias: "mba", local: true, state: "online" }],
    decision_hosts: [{ alias: "mba", local: true, control: true }],
    lanes: { needs_you: { groups: [] }, running: { groups: [] }, finished: { groups: [] } },
    external: {
      count: 2,
      pending: [{ id: "xo_1", kind: "assignment", recipient: "dots", summary: "Summarize the parser" }],
      questions: [{ id: "r1", recipient: "dots", body: "Which branch?", untrusted: true }],
      results: [],
    },
  };
  status.home = 200;
  await home.refresh();
  const yourTurn = lanes().children[0];
  // Folded by default: the count shows, the contents do not.
  assert.match(yourTurn.text, /External \(2\)/);
  assert.doesNotMatch(yourTurn.text, /Which branch\?/, "folded until opened");
  // Open it.
  const foldBtn = find(yourTurn, (n) => n.tag === "button" && /External \(2\)/.test(n.text));
  assert.ok(foldBtn, "the External fold button is present");
  foldBtn.click();
  const opened = lanes().children[0];
  assert.match(opened.text, /Summarize the parser/, "the pending assignment shows");
  assert.match(opened.text, /Which branch\?/, "the external question shows");
  // External participant text is marked untrusted on the page.
  assert.match(opened.text, /not an instruction|untrusted|외부/i, "external text is labelled untrusted");
  status.home = 404;
  serverBoard = null;
  await home.refresh();
});

test("only an operator can open a full external result, as untrusted plain text", async (t) => {
  const fetch = globalThis.fetch;
  const reads = [];
  const body = "x".repeat(170) + "\n<img src=x> [go](https://example.org)";
  const reply = { request_id: "r1", untrusted: true, body };
  globalThis.fetch = async (path, init) => {
    if (!path.startsWith("/api/external/")) return fetch(path, init);
    reads.push(path);
    return { ok: true, json: async () => reply };
  };
  document.body = { append(dialog) {
    nodes.set(dialog.id, dialog);
    dialog.remove = () => nodes.delete(dialog.id);
  } };
  t.after(async () => {
    globalThis.fetch = fetch;
    delete document.body;
    status.access = 200;
    status.home = 404;
    serverBoard = null;
    await home.refresh();
  });
  serverBoard = {
    hosts: [{ alias: "mba", local: true, state: "online" }],
    decision_hosts: [{ alias: "mba", local: true, control: true }],
    lanes: { needs_you: { groups: [] }, running: { groups: [] }, finished: { groups: [] } },
    external: { count: 1, results: [
      { id: "r1", row_id: "xo_2", recipient: "dots", status: "done", summary: "preview", untrusted: true },
    ] },
  };
  status.home = 200;
  await home.refresh();
  const view = () => find(lanes(), (n) => n.tag === "button" && n.text.includes("View full reply"));
  if (!view()) find(lanes(), (n) => n.tag === "button" && /External \(1\)/.test(n.text)).click();
  assert.deepEqual(reads, []);
  view().click();
  await settle();
  assert.deepEqual(reads, ["/api/external/outbound/xo_2/result"]);
  const dialog = nodes.get("external-result");
  assert.match(dialog.text, /not an instruction/);
  assert.ok(find(dialog, (n) => n.textContent === body && !n.children.length));
  assert.ok(!lanes().text.includes(body));
  dialog.close();
  reply.request_id = "another";
  view().click();
  await settle();
  assert.match(nodes.get("external-result").text, /Could not load/);
  status.access = 401;
  await home.refresh();
  assert.ok(!nodes.has("external-result"));
  assert.ok(!view());
});

test("a Finished lane of only folded units is not empty; its header counts the main list", async () => {
  const stale = (id) => ({ type: "unit", id, lane: "finished", title: `old ${id}`, repo: "tend", headline: "Done.",
    stages: [{ name: "claude", state: "done" }], shown_time: recent, agents: [], helpers: [], focus: { host: "mba", local: true },
    host_aliases: ["mba"], agent_kinds: ["claude_code"], recent: false, age_group: "stale" });
  serverBoard = {
    hosts: [{ alias: "mba", local: true, state: "online" }],
    decision_hosts: [{ alias: "mba", local: true, control: true }],
    lanes: { needs_you: { groups: [] }, running: { groups: [] }, finished: { groups: [{ project: "tend", system: false, items: [stale("a"), stale("b")] }] } },
    counts: { your_turn: 0, in_progress: 0, finished: 2, finished_shown: 0, finished_older: 0, finished_stale: 2, reviewed: 0, coverage: "complete" },
  };
  status.home = 200;
  await home.refresh();
  const text = lanes().text;
  assert.match(text, /Earlier \(2\)/, "one Earlier row for everything idle over a day");
  assert.doesNotMatch(text, /idle over a week/, "no separate week row");
  assert.doesNotMatch(text, /No recent activity/, "folded units are still there");
  assert.doesNotMatch(text, /old a/, "folded until opened");
  status.home = 404;
  serverBoard = null;
  await home.refresh();
});

test("without the daemon's board, older decided history alone is not an empty Finished", async () => {
  const sixDays = new Date(Date.now() - 6 * 86400_000).toISOString();
  historyBody = { hosts: [{ alias: "mba", local: true, history: { items: [
    { kind: "human_answer", request_id: "r_old", body: "Ship?", from_session_id: "s", from_pane: "%1", created_at: sixDays, status: "completed", answer: "yes", answered_at: sixDays },
  ] } }] };
  status.home = 404;
  await home.refresh();
  const text = lanes().text;
  assert.match(text, /1 older decided/);
  assert.doesNotMatch(text, /No recent activity/);
  historyBody = { hosts: [] };
  await home.refresh();
});

test("without /api/access (the Windows app), the board alone offers Mark reviewed and nothing more", async () => {
  serverBoard = {
    hosts: [{ alias: "mba", local: true, state: "online" }],
    agent_count: 1,
    projects: ["tend"],
    decision_hosts: [{ alias: "mba", local: true, control: true, decides_reviews: true }],
    backlog: [],
    lanes: {
      needs_you: { count: 0, groups: [] },
      running: { count: 0, groups: [] },
      finished: { count: 1, groups: [{ project: "tend", system: false, items: [
        { type: "unit", id: "agent:mba:e", lane: "finished", title: "write docs", repo: "tend", headline: "Docs written.",
          review_key: "rk1", stages: [{ name: "claude", state: "done" }], shown_time: recent, agents: [], helpers: [],
          focus: { host: "mba", local: true }, host_aliases: ["mba"], agent_kinds: ["claude_code"], recent: true,
          reviewed: false, requested_by_person: true },
      ] }] },
    },
  };
  const dialog = document.getElementById("review-dialog");
  dialog.open = true;
  // The digest's mark is an icon button named by its title.
  const looksGood = () => find(document.getElementById("review-list"),
    (n) => n.tag === "button" && (/Mark reviewed/.test(n.text) || n.title === "Mark reviewed"));
  try {
    status.home = 200;
    status.access = 403;
    await home.refresh();
    document.getElementById("review-button").click();
    const good = looksGood();
    assert.ok(good, "Mark reviewed is offered from the board read alone");
    assert.equal(document.getElementById("start-work").hidden, true, "Start Work stays hidden");
    assert.equal(document.getElementById("rail-explore").hidden, true, "Explore stays hidden");
    posts.length = 0;
    good.click();
    await settle();
    assert.equal(posts.length, 1);
    assert.equal(posts[0].path, "/api/home/reviewed");
    assert.deepEqual(JSON.parse(posts[0].init.body), { id: "agent:mba:e", review_key: "rk1" });
    // No board (an older daemon, or a credential that may only decide): no mark.
    status.home = 404;
    serverBoard = null;
    await home.refresh();
    assert.equal(looksGood(), null, "no board, no Mark reviewed");
  } finally {
    dialog.open = false;
    status.access = 200;
    status.home = 404;
    serverBoard = null;
    posts.length = 0;
    await home.refresh();
  }
});

test("a reply goes only to the agent and question it was written for", async () => {
  const unitAt = (session, since) => ({
    type: "unit", id: "work:ws/job", lane: "needs_you", title: "job", repo: "tend", headline: "Which way?",
    stages: [{ name: "impl", state: "needs_you" }], shown_time: recent, host_aliases: ["mba"], agent_kinds: ["claude_code"],
    agents: [], helpers: [], recent: true,
    focus: { host: "mba", local: true, pane: "%1", socket: "s", state: "waiting_input", session_id: session, state_entered_at: since, owner: `claude · mba` },
  });
  const boardWith = (unit) => ({
    hosts: [{ alias: "mba", local: true, state: "online" }], decision_hosts: [], backlog: [],
    lanes: { needs_you: { count: 1, groups: [{ project: "tend", items: [unit] }] }, running: { groups: [] }, finished: { groups: [] } },
  });
  serverBoard = boardWith(unitAt("first", "t1"));
  status.home = 200;
  await home.refresh();
  find(lanes(), (n) => n.dataset?.id === "work:ws/job").click();
  const inspector = document.getElementById("inspector");
  const area = find(inspector, (n) => n.tag === "textarea");
  assert.ok(area, "a reply field for the waiting agent");
  area.value = "ANSWER FOR FIRST";
  area.fire("input");
  const send = find(inspector, (n) => n.tag === "button" && n.text.includes("Answer"));
  // Another session takes the same pane while the field keeps focus: the
  // page does not redraw under the cursor, but the old Send must not send.
  document.activeElement = { value: area.value, closest: (sel) => (sel === ".composer" ? {} : null) };
  serverBoard = boardWith(unitAt("second", "t2"));
  await home.refresh();
  const before = posts.length;
  send.click();
  await settle();
  assert.equal(posts.length, before, "nothing typed to the replacement session");
  document.activeElement = null;
  // The same agent at the same question: sent, and the draft frozen while
  // the answer is pending.
  serverBoard = boardWith(unitAt("first", "t1"));
  await home.refresh();
  const area2 = find(document.getElementById("inspector"), (n) => n.tag === "textarea");
  assert.equal(area2?.value, "ANSWER FOR FIRST", "the draft kept its own target");
  let release;
  postGate = new Promise((resolve) => (release = resolve));
  find(document.getElementById("inspector"), (n) => n.tag === "button" && n.text.includes("Answer")).click();
  await settle();
  assert.equal(posts.at(-1).path, "/api/panes/%251/prompt");
  assert.equal(find(document.getElementById("inspector"), (n) => n.tag === "textarea")?.disabled, true, "frozen while sending");
  release();
  postGate = null;
  await settle();
  // The words went; tendd records them as the Mac's decision.
  const record = posts.find((p) => p.path === "/api/home/instruction");
  assert.ok(record, "the answer is recorded");
  assert.deepEqual(JSON.parse(record.init.body), {
    id: "work:ws/job", session_id: "first", state_entered_at: "t1", kind: "answer", text: "ANSWER FOR FIRST", question: "Which way?",
  });
  status.home = 404;
  serverBoard = null;
  await home.refresh();
});

test("a Fleet approval opens the exact request on its own authenticated dashboard", async () => {
  const host = "mini";
  const request = "req_approval";
  const item = {
    type: "decision", id: `question:${host}:${request}`, host, local: false, actionable: true, since: recent,
    entry: { kind: "human_request", request_id: request, action: "approval", body: "Change the config?", created_at: recent },
  };
  const section = { alias: host, local: false, control: true, approval_dashboard: "https://mini.example.invalid/needs" };
  serverBoard = {
    hosts: [{ alias: host, local: false, state: "online" }], decision_hosts: [section], backlog: [],
    lanes: { needs_you: { count: 1, groups: [{ project: null, items: [item] }] }, running: { groups: [] }, finished: { groups: [] } },
  };
  status.home = 200;
  layoutButtons[1].click();
  window.location.hash = "#item=req_approval&host=mini";
  await home.refresh();
  const inspector = document.getElementById("inspector");
  const link = find(inspector, (n) => n.tag === "a" && /Open approval on mini/.test(n.text));
  assert.equal(link?.href, "https://mini.example.invalid/needs#item=req_approval");
  assert.equal(link?.rel, "noopener noreferrer");
  assert.equal(find(inspector, (n) => n.tag === "button" && /^Answer|^Decline/.test(n.text)), null);
  section.approval_dashboard = "javascript:alert(1)";
  await home.refresh();
  assert.match(inspector.text, /authenticated dashboard on mini to decide req_approval/);
  status.home = 404;
  serverBoard = null;
  window.location.hash = "";
  await home.refresh();
});

test("approving an external participant's send allows that send only", async () => {
  const saved = queue.hosts;
  // An older host's offer to let later ones go is not taken up here.
  const card = {
    kind: "human_request", request_id: "req_ext", action: "approval", group: "external", body: "Send this to @dots?", created_at: recent,
    text_allowance: { preset: 10, max: 25, recipient: "dots" },
  };
  queue.hosts = [{ alias: "mba", local: true, control: true, queue: { items: [card] } }];
  status.home = 404;
  layoutButtons[1].click();
  window.location.hash = "#item=req_ext&host=mba";
  await home.refresh();
  const inspector = document.getElementById("inspector");
  find(inspector, (n) => n.tag === "button" && /^Approve/.test(n.text.trim())).click();
  assert.equal(find(inspector, (n) => n.tag === "input" && ["checkbox", "number"].includes(n.type)), null);
  find(inspector, (n) => n.tag === "button" && n.text.trim() === "Approve").click();
  await settle();
  const sent = JSON.parse(posts.at(-1).init.body);
  assert.equal(sent.approval, "approved");
  assert.equal("allow_text" in sent, false);
  queue.hosts = saved;
  posts.length = 0;
});

test("a paired device with operate access approves another host's approval card here; an operator is told why not", async () => {
  const saved = queue.hosts;
  const card = { kind: "human_request", request_id: "req_far", action: "approval", body: "Change the config?", created_at: recent, generation: 2 };
  const mini = { alias: "mini", local: false, control: true, owner_approvals: true, approval_dashboard: "https://mini.example.invalid/needs", queue: { items: [card] } };
  queue.hosts = [{ alias: "mba", local: true, control: true, queue: { items: [] } }, mini];
  queue.remote_approvals = true;
  status.home = 404;
  layoutButtons[1].click();
  window.location.hash = "#item=req_far&host=mini";
  await home.refresh();
  const inspector = () => document.getElementById("inspector");
  find(inspector(), (n) => n.tag === "button" && /^Approve/.test(n.text.trim())).click();
  find(inspector(), (n) => n.tag === "button" && n.text.trim() === "Approve").click();
  await settle();
  const sent = JSON.parse(posts.at(-1).init.body);
  assert.equal(posts.at(-1).path, "/api/decisions/requests/req_far");
  assert.equal(sent.approval, "approved");
  assert.equal(sent.host, "mini");
  assert.equal(sent.generation, 2);
  assert.ok(sent.submission, "keyed, as the attested path requires");
  // An operator session (no remote_approvals) keeps the host's dashboard,
  // and says what would approve it from here.
  queue.remote_approvals = false;
  await home.refresh();
  assert.ok(find(inspector(), (n) => n.tag === "a" && /Open approval on mini/.test(n.text)));
  assert.match(inspector().text, /paired device with operate access/);
  assert.equal(find(inspector(), (n) => n.tag === "button" && /^Approve/.test(n.text.trim())), null);
  // A host that cannot take it keeps the link, even for such a device.
  queue.remote_approvals = true;
  mini.owner_approvals = false;
  await home.refresh();
  assert.equal(find(inspector(), (n) => n.tag === "button" && /^Approve/.test(n.text.trim())), null);
  assert.match(inspector().text, /only on its own dashboard/);
  assert.doesNotMatch(inspector().text, /approve it from anywhere/);
  delete queue.remote_approvals;
  queue.hosts = saved;
  posts.length = 0;
  window.location.hash = "";
  layoutButtons[0].click();
  await home.refresh();
});

test("a decision the owner's paired device made says who, verified", async () => {
  historyBody = { hosts: [{ alias: "mba", local: true, history: { items: [
    { kind: "human_answer", request_id: "r_ver", body: "Ship?", from_session_id: "s", from_pane: "%1", created_at: recent, status: "completed", answer: "Approved.", answered_at: recent,
      verified_by: { device: "app:Muse#1a2b3c4d", hub: "jiun-mini", hub_node_id: "node-1" } },
  ] } }] };
  await home.refresh();
  assert.match(lanes().text, /Verified: owner via app:Muse#1a2b3c4d \(hub jiun-mini\)/);
  historyBody = { hosts: [] };
  await home.refresh();
});

test("one review id on two hosts: a link and a click open the named host's, and decide it there", async () => {
  const review = (host, local) => ({
    type: "decision", id: local ? "review:rv_same" : `review:${host}:rv_same`, host, local, actionable: true, since: recent,
    entry: { kind: "review", id: "rv_same", summary: `result on ${host}`, requested_at: recent, target: { kind: "session", session_id: "s" } },
  });
  serverBoard = {
    hosts: [{ alias: "mba", local: true, state: "online" }, { alias: "mini", local: false, state: "online" }],
    decision_hosts: [
      { alias: "mba", local: true, control: true, decides_reviews: true },
      { alias: "mini", local: false, control: true, decides_reviews: true },
    ],
    backlog: [],
    lanes: {
      needs_you: { count: 2, groups: [{ project: null, system: false, items: [review("mba", true), review("mini", false)] }] },
      running: { groups: [] }, finished: { groups: [] },
    },
  };
  status.home = 200;
  layoutButtons[1].click();
  // Tend for Mac's link names the host that holds the item.
  window.location.hash = "#item=rv_same&host=mini";
  await home.refresh();
  const inspector = () => document.getElementById("inspector");
  assert.match(inspector().text, /result on mini/);
  assert.doesNotMatch(inspector().text, /result on mba/);
  find(inspector(), (n) => n.tag === "button" && n.text.includes("Accept result")).click();
  await settle();
  assert.equal(posts.at(-1).path, "/api/decisions/reviews/rv_same");
  assert.equal(JSON.parse(posts.at(-1).init.body).host, "mini", "decided on the host the link named");
  // The other host's row opens that host's item.
  find(lanes(), (n) => n.dataset?.id === "rv_same" && n.dataset?.host === "mba").click();
  assert.match(inspector().text, /result on mba/);
  assert.doesNotMatch(inspector().text, /result on mini/);
  layoutButtons[0].click();
  window.location.hash = "";
  status.home = 404;
  serverBoard = null;
  posts.length = 0;
  await home.refresh();
});

test("Your turn filters questions, approvals and results, and a deep link reveals a filtered item", async () => {
  const items = queue.hosts[0].queue.items;
  items.push(
    { kind: "human_request", action: "approval", request_id: "req_permission", body: "Allow this action?", created_at: recent },
    { kind: "review", id: "rv_result", summary: "Ready to ship", requested_at: recent, target: { kind: "session", session_id: "s" } },
  );
  try {
    await home.refresh();
    const pick = (filter) => find(lanes(), (node) => node.dataset?.turnFilter === filter).click();
    const card = (id) => find(lanes(), (node) => node.dataset?.id === id);
    for (const [filter, id] of Object.entries({ questions: "req_9", approvals: "req_permission", results: "rv_result" })) {
      pick(filter);
      for (const candidate of ["req_9", "req_permission", "rv_result"]) {
        assert.equal(Boolean(card(candidate)), candidate === id, `${filter}: ${candidate}`);
      }
    }
    window.location.hash = "#item=req_permission";
    await home.refresh();
    assert.ok(card("req_permission"), "a deep link reveals the approval");
    assert.equal(find(lanes(), (node) => node.dataset?.turnFilter === "all").getAttribute("aria-pressed"), "true");
  } finally {
    items.splice(-2);
    window.location.hash = "";
    await home.refresh();
  }
});

test("Review goes through results three ways, with Later and Send feedback", async () => {
  const older = new Date(Date.now() - 120_000).toISOString();
  const result = (id, title, at, extra = {}) => ({
    type: "unit", id, lane: "finished", title, repo: "tend", headline: `${title} done.`,
    stages: [{ name: "claude", state: "done" }], shown_time: at, agents: [], helpers: [], host_aliases: ["mba"], agent_kinds: ["claude_code"],
    recent: true, reviewed: false, requested_by_person: true, review_key: `home:${id}`,
    focus: { host: "mba", local: true, pane: id === "agent:mba:a" ? "%7" : "%8", socket: "s", state: "idle", session_id: id.slice(-1), state_entered_at: at, owner: "claude · mba" },
    review: { asked: `Please ${title}`, result: `# Report\n${title} is done. All tests pass.`, result_truncated: false },
    ...extra,
  });
  serverBoard = {
    hosts: [{ alias: "mba", local: true, state: "online" }], decision_hosts: [], backlog: [],
    lanes: { needs_you: { groups: [] }, running: { groups: [] }, finished: { groups: [
      { project: "tend", items: [result("agent:mba:a", "fix toast", recent), result("agent:mba:b", "write docs", older)] },
    ] } },
  };
  status.home = 200;
  await home.refresh();
  const list = document.getElementById("review-list");
  const dialog = document.getElementById("review-dialog");
  dialog.open = true;
  document.getElementById("review-button").click();
  // The digest, the Mac's default: by project, each result in a line.
  assert.match(list.text, /tend 2/);
  assert.match(list.text, /fix toast Report fix toast is done\. All tests pass\./, "the result's digest, Markdown marks dropped");
  assert.match(list.text, /Mark project reviewed/);
  // Cards: one at a time, what was asked and what came back.
  modeButtons[1].click();
  assert.equal(stored.get("tend.home.review.mode"), "cards");
  assert.match(list.text, /1 of 2/);
  assert.match(list.text, /fix toast/);
  assert.match(list.text, /Asked Please fix toast/);
  assert.match(list.text, /Agent's report +Report +fix toast is done\. All tests pass\./, "the report as Markdown");
  assert.ok(find(list, (n) => n.tag === "h2" && n.text.includes("Report")), "a heading, not a literal #");
  // H puts it off: the next result comes up, the first goes last.
  dialog.fire("keydown", { key: "h" });
  assert.match(list.text, /write docs/);
  assert.doesNotMatch(list.text, /fix toast/);
  // R opens Send feedback: the reply goes to that agent's pane, then is
  // recorded as sent back. Home's filters do not narrow Review, nor whom
  // its replies reach.
  document.getElementById("filter-project").fire("change", { target: { value: "elsewhere" } });
  dialog.fire("keydown", { key: "r" });
  const area = find(list, (n) => n.tag === "textarea");
  assert.ok(area, "Send feedback's reply field");
  area.value = "also the README";
  area.fire("input");
  find(list, (n) => n.tag === "button" && n.text.includes("Send feedback") && n.className.includes("primary")).click();
  await settle();
  const sent = posts.findLast((p) => p.path.startsWith("/api/panes/"));
  assert.equal(sent.path, "/api/panes/%258/prompt");
  const record = JSON.parse(posts.findLast((p) => p.path === "/api/home/instruction").init.body);
  assert.equal(record.kind, "send_back");
  assert.equal(record.id, "agent:mba:b");
  assert.equal(record.text, "also the README");
  // Inbox: the list and the selected result; J moves, E marks it.
  modeButtons[2].click();
  assert.match(list.text, /Mark all reviewed…/);
  assert.match(list.text, /J\/K Move/);
  dialog.fire("keydown", { key: "j" });
  dialog.fire("keydown", { key: "e" });
  await settle();
  const mark = JSON.parse(posts.findLast((p) => p.path === "/api/home/reviewed").init.body);
  assert.equal(mark.id, "agent:mba:a", "J moved to the result put off last");
  // A radio owns its arrows, and a focused button its Return: neither marks.
  const marks = posts.filter((p) => p.path === "/api/home/reviewed").length;
  dialog.fire("keydown", { key: "ArrowRight", target: { tagName: "BUTTON", getAttribute: (name) => (name === "role" ? "radio" : null) } });
  dialog.fire("keydown", { key: "ArrowRight", target: { tagName: "BUTTON", getAttribute: () => null } });
  await settle();
  assert.equal(posts.filter((p) => p.path === "/api/home/reviewed").length, marks, "no mark from a control's own keys");
  document.getElementById("filter-project").fire("change", { target: { value: "" } });
  // Typing in a field is left alone.
  const before = posts.length;
  dialog.fire("keydown", { key: "e", target: { tagName: "TEXTAREA" } });
  await settle();
  assert.equal(posts.length, before);
  dialog.fire("close");
  modeButtons[0].click();
  status.home = 404;
  serverBoard = null;
  await home.refresh();
});

test("the workbench's old links open Explore; Home's own stay (legacy-link.mjs has every case)", () => {
  assert.deepEqual(home.legacyLink("/", "", "#pane=%251&socket=s"), { token: null, href: "/explore#pane=%251&socket=s" });
  assert.deepEqual(home.legacyLink("/", "", "#item=req_9"), { token: null, href: "/#item=req_9" });
  assert.deepEqual(home.legacyLink("/home", "", "#pane=%251"), { token: null, href: "/home#pane=%251" });
  assert.equal(home.paneLink({ pane: "%1", socket: "s" }), "/explore#pane=%251&socket=s");
});

test("pane blockers hand off the exact target and keep usable local pane links", async () => {
  const focus = (host, local, state) => ({
    host, local, state, pane: "%4", socket: local ? "local-socket" : "remote-socket",
    session_id: `${host}-session`, kind: "codex",
  });
  const unit = (id, ref) => ({
    type: "unit", id, lane: "needs_you", title: id, headline: "Agent is blocked", shown_time: recent,
    stages: [{ name: "Implement", state: "needs_you" }], focus: ref, agents: [ref],
  });
  const clipboard = [];
  navigator.clipboard = { writeText: async (text) => clipboard.push(text) };
  status.home = 200;
  serverBoard = {
    hosts: [{ alias: "mba", local: true }, { alias: "mini", local: false }],
    lanes: {
      needs_you: { groups: [{ items: [
        unit("remote-choice", focus("mini", false, "waiting_choice")),
        unit("local-choice", focus("mba", true, "waiting_choice")),
        unit("local-error", focus("mba", true, "error")),
        unit("local-question", focus("mba", true, "waiting_input")),
      ] }] },
    },
  };
  try {
    await home.refresh();
    const select = (id) => find(lanes(), (node) => node.dataset?.id === id).click();
    const inspector = document.getElementById("inspector");
    const action = () => find(inspector, (node) => node.className === "blocker-handoff");
    select("remote-choice");
    assert.match(action().text, /Choose an option in the agent/);
    assert.equal(find(action(), (node) => node.tag === "input").value, "mini · mini-session · remote-socket · %4");
    assert.equal(find(action(), (node) => node.tag === "a"), null);
    find(action(), (node) => node.tag === "button" && node.text.includes("Copy Target")).click();
    await settle();
    assert.deepEqual(clipboard, ["mini · mini-session · remote-socket · %4"]);
    select("local-choice");
    assert.match(action().text, /Choose an option in the agent/);
    assert.equal(find(action(), (node) => node.tag === "a").href, "/explore#pane=%254&socket=local-socket");
    assert.ok(find(action(), (node) => node.tag === "button"), "the live preview still needs the terminal-choice handoff");
    select("local-error");
    assert.match(action().text, /Inspect the agent/);
    assert.equal(find(action(), (node) => node.tag === "a").href, "/explore#pane=%254&socket=local-socket");
    select("local-question");
    assert.equal(action(), null);
    assert.ok(find(inspector, (node) => node.tag === "textarea" && node.dataset?.key === "reply:local-question"));
  } finally {
    delete navigator.clipboard;
    status.home = 404;
    serverBoard = null;
    await home.refresh();
  }
});

test("Steer this Work sends the next instruction to every agent of the Work, operator-only", async () => {
  const agent = (host, local, pane) => ({ host, local, kind: "codex", pane, socket: "s", state: "working", session_id: `${host}${pane}`, owner: `codex · ${host}` });
  const work = (agents) => ({
    type: "unit", id: "work:tend/fix-login", source: { kind: "work", workspace: "tend", work: "fix-login" },
    lane: "running", title: "fix-login", repo: "tend", headline: "Reading the diff",
    stages: [{ name: "Implement", state: "running", kind: "codex" }], shown_time: recent, host_aliases: ["mba"], agent_kinds: ["codex"],
    agents, helpers: [], recent: true, focus: agents[0],
  });
  const boardWith = (unit, decisionHosts = []) => ({
    hosts: [{ alias: "mba", local: true, state: "online" }, { alias: "mini", local: false, state: "online" }],
    decision_hosts: decisionHosts, backlog: [],
    lanes: { needs_you: { groups: [] }, running: { count: 1, groups: [{ project: "tend", items: [unit] }] }, finished: { groups: [] } },
  });
  const inspector = () => document.getElementById("inspector");
  const steerArea = () => find(inspector(), (n) => n.tag === "textarea" && n.dataset?.key === "steer:work:tend/fix-login");
  const steerSend = () => find(inspector(), (n) => n.tag === "button" && /Send to \d/.test(n.text));
  try {
    serverBoard = boardWith(work([agent("mba", true, "%4"), agent("mba", true, "%5")]));
    status.home = 200;
    await home.refresh();
    find(lanes(), (n) => n.dataset?.id === "work:tend/fix-login").click();
    assert.match(inspector().text, /Steer this Work/);
    assert.match(steerSend().text, /Send to 2/, "the Mac's count: the Work's agents");
    assert.equal(steerSend().disabled, true, "nothing to send yet");
    steerArea().value = "  rebase on main, then rerun the tests  ";
    steerArea().fire("input");
    let release;
    postGate = new Promise((resolve) => (release = resolve));
    posts.length = 0;
    steerSend().click();
    await settle();
    assert.equal(posts.length, 1);
    assert.equal(posts[0].path, "/api/work-control/prompt");
    assert.equal(posts[0].init.headers["X-Tend-Operator"], "1");
    assert.deepEqual(JSON.parse(posts[0].init.body), {
      identity: { workspace_id: "tend", work_id: "fix-login" }, text: "rebase on main, then rerun the tests", submit: true,
    });
    assert.equal(steerArea().disabled, true, "frozen while sending");
    release();
    postGate = null;
    await settle();
    assert.equal(steerArea().value, "", "the sent draft clears");
    assert.match(inspector().text, /Sent to/, "the result line");

    // A host in observe mode is never steered, as on the Mac.
    serverBoard = boardWith(work([agent("mba", true, "%4"), agent("mini", false, "%2")]), [
      { alias: "mba", local: true, control: true }, { alias: "mini", local: false, control: false },
    ]);
    await home.refresh();
    assert.match(inspector().text, /registered in observe mode/);
    steerArea().value = "go";
    steerArea().fire("input");
    assert.equal(steerSend().disabled, true);

    // A Work whose agents are all on another host: the route reaches only
    // this host's panes, so nothing can be sent from here.
    serverBoard = boardWith(work([agent("mini", false, "%2"), agent("mini", false, "%3")]), [
      { alias: "mba", local: true, control: true }, { alias: "mini", local: false, control: true },
    ]);
    await home.refresh();
    assert.match(steerSend().text, /Send to 0/);
    steerArea().value = "go";
    steerArea().fire("input");
    assert.equal(steerSend().disabled, true, "no agent here to send to");
    assert.match(inspector().text, /steer the 2 on other hosts from there/);
    posts.length = 0;
    steerSend().click();
    await settle();
    assert.equal(posts.length, 0, "nothing posted");

    // A mixed Work, this host and a control-mode host: the count is this
    // host's agents, the notice names the others, and the send goes through
    // this host's Work control (which reaches only its own panes).
    serverBoard = boardWith(work([agent("mba", true, "%4"), agent("mini", false, "%2")]), [
      { alias: "mba", local: true, control: true }, { alias: "mini", local: false, control: true },
    ]);
    await home.refresh();
    assert.match(steerSend().text, /Send to 1/, "this host's agents only");
    assert.match(inspector().text, /This reaches the agents on this host; steer the 1 on other hosts from there\./);
    assert.doesNotMatch(inspector().text, /observe mode/);
    steerArea().value = "ship it";
    steerArea().fire("input");
    assert.equal(steerSend().disabled, false);
    posts.length = 0;
    steerSend().click();
    await settle();
    assert.equal(posts.length, 1, "one request, to this host's daemon");
    assert.equal(posts[0].path, "/api/work-control/prompt");
    assert.deepEqual(JSON.parse(posts[0].init.body), { identity: { workspace_id: "tend", work_id: "fix-login" }, text: "ship it", submit: true });
    assert.equal(JSON.parse(posts[0].init.body).host, undefined, "never addressed to the other host");

    // Not an operator: no composer.
    status.access = 403;
    await home.refresh();
    assert.equal(steerArea(), null, "Steer is operator-only");
  } finally {
    postGate = null;
    status.access = 200;
    status.home = 404;
    serverBoard = null;
    posts.length = 0;
    await home.refresh();
  }
});

test("sign-in returns to Home, and to the linked card", () => {
  assert.equal(home.homeReturnPath(""), "/home");
  assert.equal(home.homeReturnPath("#item=a b"), "/home#item=a%20b");
  assert.equal(home.homeReturnPath("#item=rv_1&host=mini"), "/home#item=rv_1&host=mini");
  // A collaboration link comes back to the message, never with a token.
  assert.equal(home.homeReturnPath("#message=req_1&host=mba&token=t", "/explore/messages"), "/explore/messages#message=req_1&host=mba");
});

test("a planned-task link reveals that exact workspace and task", async () => {
  const query = document.querySelectorAll;
  const hash = window.location.hash;
  const path = "#item=backlog%3Asecond%2Ftask%2B1";
  window.location.hash = path;
  document.querySelectorAll = (selector) => selector === ".backlog-card[data-id]"
    ? lanes().children.find((lane) => lane.classList.contains("backlog"))?.children[1].children || []
    : query(selector);
  serverBoard = {
    ...questionBoard(),
    backlog: [
      { workspace: "first", work: "task+1", title: "Unrelated workspace" },
      { workspace: "second", work: "task+1", title: "The phone's planned task" },
    ],
  };
  status.home = 200;
  try {
    await home.refresh();
    assert.equal(home.homeReturnPath(path), "/home" + path);
    assert.equal(document.getElementById("board").dataset.lane, "backlog");
    const linked = find(lanes(), (node) => node.classList?.contains("linked"));
    assert.equal(linked?.dataset.id, "backlog:second/task+1");
    serverBoard.backlog.pop();
    await home.refresh();
    assert.match(document.getElementById("status").textContent, /planned task is no longer listed/);
  } finally {
    document.querySelectorAll = query;
    window.location.hash = hash;
    status.home = 404;
    serverBoard = null;
    await home.refresh();
  }
});

test("the report's Markdown becomes nodes, never markup", () => {
  const blocks = home.markdown("# Done\n\nRan **all** tests with `cargo test`.\n- one\n- two <b>x</b>\n```\nlet a = 1;\n```");
  assert.deepEqual(blocks.map((b) => b.tag), ["h2", "p", "ul", "pre"]);
  assert.ok(find(blocks[1], (n) => n.tag === "strong" && n.textContent === "all"));
  assert.ok(find(blocks[1], (n) => n.tag === "code" && n.textContent === "cargo test"));
  assert.equal(blocks[2].children.length, 2);
  assert.ok(blocks[2].children[1].children.includes("two <b>x</b>"), "angle brackets stay text");
  assert.equal(blocks[3].children[0].textContent, "let a = 1;");
});

test("consecutive list items share one list, as a browser's elements see it", () => {
  // Browser elements have tagName, not this fake's `tag`: hide it.
  const make = document.createElement;
  document.createElement = (tag) => {
    const node = make(tag);
    Object.defineProperty(node, "tag", { get: () => undefined, configurable: true });
    node.tagName = tag.toUpperCase();
    return node;
  };
  try {
    const blocks = home.markdown("1. First\n2. Second\n\n- a\n- b");
    assert.equal(blocks.length, 2);
    assert.deepEqual(blocks.map((b) => [b.tagName, b.children.length]), [["OL", 2], ["UL", 2]]);
  } finally {
    document.createElement = make;
  }
});

test("questions nobody can answer fold out of Your turn; Keep and Close all send the listed pairs", async () => {
  const old = new Date(Date.now() - 4 * 86400_000).toISOString();
  const since = new Date(Date.now() - 2 * 86400_000).toISOString();
  const gone = (id, cause, episode) => ({
    type: "decision", id: `human:mba:${id}`, host: "mba", local: true, actionable: true, since: old,
    entry: { kind: "human_request", request_id: id, body: `Deploy ${id}?`, created_at: old, from_session_id: "s",
      unanswerable: { cause, episode, since } },
  });
  const board = (closeUnanswerable) => ({
    hosts: [{ alias: "mba", local: true, state: "online" }],
    agent_count: 0,
    projects: [],
    decision_hosts: [{ alias: "mba", local: true, control: true, decides_reviews: true, subject_check: true,
      close_unanswerable: closeUnanswerable, truncated: true, unanswerable_count: 3 }],
    backlog: [],
    lanes: {
      needs_you: { count: 3, groups: [{ project: null, system: false, items: [
        { type: "decision", id: "human:mba:req_9", host: "mba", local: true, actionable: true, since: recent,
          entry: { kind: "human_request", request_id: "req_9", body: "Ship it?", created_at: recent } },
        gone("rq_a", "pane_gone", "ep_a"),
        gone("rq_b", "replaced", "ep_b"),
      ] }] },
      running: { count: 0, groups: [] },
      finished: { count: 0, groups: [] },
    },
  });
  const yourTurn = () => lanes().children.find((n) => n.className.includes("needsYou"));
  serverBoard = board(false);
  status.home = 200;
  await home.refresh();
  let section = yourTurn();
  assert.match(section.text, /Your turn 1\+ Decide or review/, "the count leaves them out, and says the cut queue may hold more");
  assert.equal(document.getElementById("rail-badge").textContent, "1+");
  assert.match(section.text, /Can't be answered \(3\)/, "the exact count, not just the listed two");
  assert.doesNotMatch(section.text, /Deploy rq_a/, "collapsed by default");
  find(section, (n) => n.tag === "button" && n.text.includes("Can't be answered")).click();
  section = yourTurn();
  assert.match(section.text, /Deploy rq_a\?/);
  assert.match(section.text, /Pane gone · since/);
  assert.match(section.text, /Replaced by another agent/);
  assert.match(section.text, /1 more not listed/);
  assert.equal(find(section, (n) => n.tag === "button" && n.text.includes("Close all")), null, "hidden while the switch is off");
  const row = find(section, (n) => n.dataset?.id === "rq_a");
  find(row, (n) => n.tag === "button" && n.text.includes("Keep")).click();
  await settle();
  assert.equal(posts.at(-1).path, "/api/decisions/keep");
  assert.deepEqual(JSON.parse(posts.at(-1).init.body), { request_id: "rq_a", episode: "ep_a" });

  serverBoard = board(true);
  await home.refresh();
  section = yourTurn();
  find(section, (n) => n.tag === "button" && n.text.includes("Close all")).click();
  section = yourTurn();
  assert.match(section.text, /Close 2 questions\? Each asking agent gets a reply that you dismissed it\. This can't be undone\./);
  // That it is final is said in the dialog itself, on its own line, and
  // the button that closes says how many, styled as destructive.
  assert.ok(find(section, (n) => n.tag === "p" && n.className === "undo" && n.text.includes("This can't be undone.")));
  assert.match(find(section, (n) => n.tag === "button" && n.text.includes("Close 2")).className, /danger/);
  const sent = posts.length;
  find(section, (n) => n.tag === "button" && n.text.includes("Close 2")).click();
  await settle();
  assert.equal(posts.length, sent + 1, "one request after one confirmation");
  assert.equal(posts.at(-1).path, "/api/decisions/close-unanswerable");
  assert.deepEqual(JSON.parse(posts.at(-1).init.body), {
    items: [{ request_id: "rq_a", episode: "ep_a" }, { request_id: "rq_b", episode: "ep_b" }],
    by_label: "web",
  });
  assert.match(yourTurn().text, /Closed 1 question\. Skipped 1: rq_b \(no longer unanswerable\)/);
  // Both rows now leave the fold: rq_a was closed; rq_b is live again.
  serverBoard.lanes.needs_you.groups = [];
  serverBoard.decision_hosts[0].unanswerable_count = 0;
  await home.refresh();
  assert.doesNotMatch(yourTurn().text, /Can't be answered/, "the empty group is gone");
  assert.match(yourTurn().text, /Skipped 1: rq_b \(no longer unanswerable\)/,
    "the result must remain visible when the refreshed fold is empty");
  find(yourTurn(), (n) => n.tag === "button" && n.text.includes("Dismiss")).click();
  assert.doesNotMatch(yourTurn().text, /Skipped 1/, "Dismiss clears it");
  status.home = 404;
  serverBoard = null;
  await home.refresh();
});

test("FYI sits below Your turn, outside its number; Seen posts and removes the row (C1-A)", async () => {
  const fyiItem = (id, host, local) => ({
    type: "decision", id: `human:${host}:${id}`, host, local, actionable: true, since: recent, attention: "fyi",
    entry: { kind: "human_request", request_id: id, body: `Deployed ${id} to staging.`, created_at: recent, from_alias: "impl", attention: "fyi" },
  });
  serverBoard = {
    hosts: [{ alias: "mba", local: true, state: "online" }, { alias: "mini", local: false, state: "online" }],
    agent_count: 0, projects: [], backlog: [],
    decision_hosts: [{ alias: "mba", local: true, control: true, decides_reviews: true }, { alias: "mini", local: false, control: true }],
    lanes: {
      needs_you: { count: 1, groups: [{ project: null, system: false, items: [
        { type: "decision", id: "human:mba:req_9", host: "mba", local: true, actionable: true, since: recent, attention: "decide",
          entry: { kind: "human_request", request_id: "req_9", body: "Ship it?", created_at: recent, attention: "decide" } },
      ] }] },
      fyi: { count: 2, groups: [{ project: null, system: false, items: [fyiItem("fy_1", "mba", true), fyiItem("fy_2", "mini", false)] }] },
      running: { count: 0, groups: [] },
      finished: { count: 0, groups: [] },
    },
    counts: { your_turn: 1, fyi: 2, in_progress: 0, finished: 0, coverage: "complete" },
  };
  status.home = 200;
  await home.refresh();
  const yourTurn = () => lanes().children.find((n) => n.className.includes("needsYou"));
  let section = yourTurn();
  assert.match(section.text, /Your turn 1 Decide or review/, "FYIs are not counted");
  assert.equal(document.getElementById("rail-badge").textContent, "1");
  assert.match(document.title, /^\(1\) /, "the tab title counts decisions only");
  assert.match(section.text, /FYI 2 Not your turn/);
  assert.match(section.text, /Deployed fy_1 to staging\./, "the body is readable");
  const row = find(section, (n) => n.dataset?.id === "fy_1");
  assert.equal(find(row, (n) => n.tag === "button" && n.text.includes("Answer")), null, "no answer box");
  assert.equal(find(row, (n) => n.tag === "textarea"), null);
  const before = posts.length;
  row.click();
  await settle();
  assert.equal(posts.length, before, "opening the row marks nothing seen");

  find(row, (n) => n.tag === "button" && n.text.includes("Seen")).click();
  await settle();
  assert.equal(posts.at(-1).path, "/api/decisions/seen");
  assert.equal(posts.at(-1).init.headers["X-Tend-Operator"], "1");
  assert.deepEqual(JSON.parse(posts.at(-1).init.body), { request_id: "fy_1" }, "this host: no host field");
  section = yourTurn();
  assert.equal(find(section, (n) => n.dataset?.id === "fy_1"), null, "the row leaves at once");
  assert.match(section.text, /FYI 1/);

  // Another host's: the host goes along; a refusal is said on the row.
  seenReply = { status: 409, body: { error: "mini cannot take Seen: upgrade tend there" } };
  const remote = find(section, (n) => n.dataset?.id === "fy_2");
  find(remote, (n) => n.tag === "button" && n.text.includes("Seen")).click();
  await settle();
  assert.deepEqual(JSON.parse(posts.at(-1).init.body), { request_id: "fy_2", host: "mini" });
  section = yourTurn();
  assert.ok(find(section, (n) => n.dataset?.id === "fy_2"), "kept on an error");
  assert.match(section.text, /mini cannot take Seen: upgrade tend there/);
  seenReply = null;
  status.home = 404;
  serverBoard = null;
  await home.refresh();
});

test("a partial read with nothing listed is never shown as all clear (COUNTS.md coverage)", async () => {
  serverBoard = {
    hosts: [{ alias: "mba", local: true, state: "online" }],
    agent_count: 0, projects: [], backlog: [],
    decision_hosts: [],
    lanes: { needs_you: { count: 0, groups: [] }, running: { count: 0, groups: [] }, finished: { count: 0, groups: [] } },
    counts: { your_turn: 0, actionable: 0, cant_answer: 0, in_progress: 0, finished: 0, reviewed: 0, coverage: "partial" },
  };
  status.home = 200;
  await home.refresh();
  assert.equal(document.getElementById("empty-board").hidden, true, "no all-clear on a partial read");
  const yourTurn = lanes().children.find((n) => n.className.includes("needsYou"));
  assert.match(yourTurn.text, /Your turn 0\+/);
  assert.doesNotMatch(yourTurn.text, /Nothing needs you right now/);
});

// ---- A decision is never lost on a bad connection (decision_submission_v1)

const longSettle = () => new Promise((resolve) => setTimeout(resolve, 2200));

function questionBoard(generation) {
  return {
    hosts: [{ alias: "mba", local: true, state: "online" }],
    agent_count: 0, projects: [], backlog: [],
    decision_hosts: [{ alias: "mba", local: true, control: true, decides_reviews: true }],
    lanes: {
      needs_you: { count: 1, groups: [{ project: null, system: false, items: [
        { type: "decision", id: "human:mba:req_7", host: "mba", local: true, actionable: true, since: recent,
          entry: { kind: "human_request", request_id: "req_7", body: "Which region?", created_at: recent, generation } },
      ] }] },
      running: { count: 0, groups: [] },
      finished: { count: 0, groups: [] },
    },
  };
}

async function answerReq7(text) {
  const card = () => find(lanes(), (n) => n.dataset?.id === "req_7");
  const open = find(card(), (n) => n.tag === "button" && n.text.includes("Answer…"));
  if (open) open.click();
  const area = find(card(), (n) => n.tag === "textarea");
  area.value = text;
  area.fire("input");
  find(card(), (n) => n.tag === "button" && n.text.trim() === "Send").click();
}

const bodies = () => posts.map((p) => JSON.parse(p.init.body));

test("a lost answer after it was applied: the retry reuses the key and reads back Recorded", async () => {
  serverBoard = questionBoard(2);
  status.home = 200;
  await home.refresh();
  posts.length = 0;
  // The server applied it, then the connection died before the answer.
  postPlan.push("drop", { status: 200, body: { request_id: "req_7", status: "completed", receipt: { state: "recorded", submission: ECHO } } });
  await answerReq7("eu-west");
  await longSettle();
  assert.equal(posts.length, 2, "one retry, then the receipt ends it");
  const [first, second] = bodies();
  assert.equal(first.submission, second.submission, "the same submission both times");
  assert.equal(first.generation, 2, "the generation the person read");
  assert.deepEqual(first, second, "the retry is byte-for-byte the same decision");
  assert.match(find(lanes(), (n) => n.dataset?.id === "req_7").text, /Answered · Recorded/);
  postPlan.length = 0;
});

test("a lost answer before it was applied: Still pending, the draft stays, and Send retries the same key", async () => {
  serverBoard = questionBoard(0);
  await home.refresh();
  posts.length = 0;
  postPlan.push("drop", "drop", "drop");
  await answerReq7("us-east");
  await longSettle();
  assert.equal(posts.length, 3, "retried, then given up");
  const card = () => find(lanes(), (n) => n.dataset?.id === "req_7");
  assert.match(card().text, /Still pending — not confirmed yet/);
  assert.equal(find(card(), (n) => n.tag === "textarea").value, "us-east", "the draft is kept");
  const key = bodies()[0].submission;
  postPlan.push({ status: 200, body: { request_id: "req_7", status: "completed", receipt: { state: "recorded", submission: ECHO } } });
  find(card(), (n) => n.tag === "button" && n.text.trim() === "Send").click();
  await settle();
  assert.equal(bodies().at(-1).submission, key, "the person's retry is the same submission");
  assert.match(card().text, /Recorded/);
  // Answered: a new answer later would be a new submission.
  postPlan.length = 0;
});

test("an edited draft is a new submission", async () => {
  serverBoard = questionBoard(0);
  await home.refresh();
  posts.length = 0;
  postPlan.push("drop", "drop", "drop");
  await answerReq7("first words");
  await longSettle();
  postPlan.push({ status: 200, body: { receipt: { state: "recorded", submission: ECHO } } });
  await answerReq7("better words");
  await settle();
  const keys = new Set(bodies().map((b) => b.submission));
  assert.equal(keys.size, 2, "the edit has its own key");
  postPlan.length = 0;
});

test("answered elsewhere and changed since: an accurate receipt, the draft kept, nothing retried", async () => {
  serverBoard = questionBoard(1);
  await home.refresh();
  posts.length = 0;
  postPlan.push({ status: 409, body: { error: "request req_7 is already terminal", receipt: { state: "answered_elsewhere", outcome: "completed", answer: "ap-south", by: "app:Phone#1234" } } });
  await answerReq7("eu-west");
  await settle();
  assert.equal(posts.length, 1, "a receipt is final: no retry");
  const card = () => find(lanes(), (n) => n.dataset?.id === "req_7");
  assert.match(card().text, /Answered elsewhere: ap-south \(app:Phone#1234\)/);

  posts.length = 0;
  postPlan.push({ status: 409, body: { error: "changed", receipt: { state: "changed", generation: 2 } } });
  await answerReq7("eu-west, again");
  await settle();
  assert.equal(posts.length, 1);
  assert.match(card().text, /This changed since you opened it/);
  assert.equal(find(card(), (n) => n.tag === "textarea").value, "eu-west, again", "the draft is kept");
  postPlan.length = 0;
  status.home = 404;
  serverBoard = null;
  await home.refresh();
});

test("a keyed 2xx without this submission's receipt is not taken as recorded", async () => {
  serverBoard = questionBoard(0);
  status.home = 200;
  await home.refresh();
  posts.length = 0;
  // A proxy's empty 200, then a receipt for some other key, then pending.
  postPlan.push({ status: 200, body: null }, { status: 200, body: { receipt: { state: "recorded", submission: "other" } } },
    { status: 202, body: { receipt: { state: "pending" } } });
  await answerReq7("eu-west");
  await longSettle();
  const card = () => find(lanes(), (n) => n.dataset?.id === "req_7");
  assert.match(card().text, /Still pending/);
  assert.equal(find(card(), (n) => n.tag === "textarea").value, "eu-west", "the draft is kept");
  const key = bodies()[0].submission;
  postPlan.push({ status: 200, body: { receipt: { state: "recorded", submission: ECHO } } });
  find(card(), (n) => n.tag === "button" && n.text.trim() === "Send").click();
  await settle();
  assert.equal(bodies().at(-1).submission, key, "the key was kept through it all");
  assert.match(card().text, /Recorded/);
  postPlan.length = 0;
  status.home = 404;
  serverBoard = null;
  await home.refresh();
});

test("what the asker added since asking is on the card, so a retry at the new generation has read it", async () => {
  serverBoard = questionBoard(1);
  serverBoard.lanes.needs_you.groups[0].items[0].entry.updates = [{ sequence: 1, body: "Also: EU only.", at: recent }];
  status.home = 200;
  await home.refresh();
  const card = find(lanes(), (n) => n.dataset?.id === "req_7");
  assert.match(card.text, /Added since it was asked/);
  assert.match(card.text, /Also: EU only\./);
  status.home = 404;
  serverBoard = null;
  await home.refresh();
});

test("a task's page shows its result with what it changed, read from the host that holds it", async () => {
  const agent = { host: "mba", local: true, kind: "codex", pane: "%4", socket: "s", state: "idle", session_id: "s-task", owner: "codex · mba" };
  const work = {
    type: "unit", id: "work:tend/TASK-FIX-1", source: { kind: "work", workspace: "tend", work: "TASK-FIX-1" },
    lane: "finished", title: "fix the login", repo: "tend-fix-checkout", headline: "Done",
    runs: [{host: "mba", generation: 2, checkout: "/w/tend-fix-checkout", branch: "fix-login", terminals: ["tend:1.0"]}],
    stages: [{ name: "codex", state: "done", kind: "codex" }], shown_time: recent, host_aliases: ["mba"], agent_kinds: ["codex"],
    agents: [agent], helpers: [], recent: true, focus: agent,
  };
  const review = (id, target, summary) => ({
    type: "decision", id: `review:${id}`, host: "mba", local: true, actionable: true, since: recent,
    entry: { kind: "review", id, summary, requested_at: recent, target, anchor: "pr:https://github.com/Open330/tend/pull/37" },
  });
  serverBoard = {
    hosts: [{ alias: "mba", local: true, state: "online" }],
    decision_hosts: [{ alias: "mba", local: true, control: true, decides_reviews: true }], backlog: [],
    lanes: {
      needs_you: { count: 3, groups: [{ project: null, system: false, items: [
        review("rv_task", { kind: "work", workspace: "tend", work: "TASK-FIX-1" }, "login fixed"),
        review("rv_other_ws", { kind: "work", workspace: "other", work: "TASK-FIX-1" }, "another workspace"),
        review("rv_unrelated", { kind: "session", session_id: "s-elsewhere" }, "someone else"),
      ] }] },
      running: { groups: [] },
      finished: { count: 1, groups: [{ project: "tend", items: [work] }] },
    },
  };
  evidenceBody = {
    review_id: "rv_task", host: "mba", status: "available", checkout_name: "tend-task",
    base_revision: "a".repeat(40), revision: "b".repeat(40),
    summary: { files: 5, added: 9, deleted: 1, binary: 0 },
    files: [{ path: "src/login.rs", status: "M", added: 5, deleted: 1 }, { path: "<b>evil</b>.md", status: "A", added: 2, deleted: 0 }],
    files_omitted: 3, private_paths_omitted: 1, diff: "diff --git a/src/login.rs b/src/login.rs\n+<script>x</script>", truncated: true,
  };
  status.home = 200;
  evidenceReads.length = 0;
  await home.refresh();
  const inspector = () => document.getElementById("inspector");
  const pending = find(lanes(), (n) => n.dataset?.id === "rv_task");
  assert.ok(find(pending, (n) => n.tag === "button" && n.text.trim() === "Review changes"));
  assert.ok(find(pending, (n) => n.tag === "button" && n.text.trim() === "Accept result"));
  assert.ok(find(pending, (n) => n.tag === "button" && n.text.trim() === "Return for changes"));
  assert.deepEqual(evidenceReads, [], "the board reads diffs on demand");
  find(lanes(), (n) => n.dataset?.id === "work:tend/TASK-FIX-1").click();
  await settle();
  assert.match(inspector().text, /Project · tend/);
  assert.match(inspector().text, /Run · 2/);
  assert.match(inspector().text, /Checkout \/w\/tend-fix-checkout Branch fix-login Terminal tend:1\.0/);
  assert.match(inspector().text, /Result/);
  assert.match(inspector().text, /login fixed/, "the task's own result");
  assert.doesNotMatch(inspector().text, /another workspace/, "same id, other workspace");
  assert.doesNotMatch(inspector().text, /someone else/);
  assert.deepEqual(evidenceReads, ["/api/decisions/reviews/rv_task/evidence"]);
  assert.match(inspector().text, /5 files · \+9 −1/, "the totals count every file, listed or not");
  assert.match(inspector().text, /On mba at bbbbbbbbbbbb/);
  assert.match(inspector().text, /Checkout · tend-task/);
  assert.match(inspector().text, /Open330\/tend#37/, "legacy PR evidence is beside the decision");
  assert.match(inspector().text, /1 path changed before the task started/);
  assert.doesNotMatch(inspector().text, /src\/login\.rs/, "files wait for Review changes");
  find(inspector(), (n) => n.tag === "button" && n.text.includes("Review changes")).click();
  assert.match(inspector().text, /src\/login\.rs/);
  assert.match(inspector().text, /3 more files not listed/);
  assert.match(inspector().text, /The diff is cut here/);
  const patch = find(inspector(), (n) => n.tag === "pre");
  assert.equal(patch.textContent, evidenceBody.diff, "the patch is text, never markup");
  assert.equal(patch.children.length, 0);
  const hostile = find(inspector(), (n) => n.className === "path" && n.textContent.includes("evil"));
  assert.equal(hostile.textContent, "<b>evil</b>.md", "a path is text, never markup");
  assert.equal(hostile.children.length, 0);
  // Read once: drawing the page again reads nothing more.
  await home.refresh();
  await settle();
  assert.deepEqual(evidenceReads, ["/api/decisions/reviews/rv_task/evidence"]);

  // A review stays with its task's project even in a differently named checkout.
  document.getElementById("filter-project").fire("change", { target: { value: "tend" } });
  assert.match(lanes().text, /login fixed/);
  assert.doesNotMatch(lanes().text, /another workspace|someone else/);
  assert.match(inspector().text, /login fixed/, "the task's own result");
  document.getElementById("filter-project").fire("change", { target: { value: "" } });

  // A lost sign-in forgets every diff; the next look reads again.
  status.home = 401;
  status.decisions = 401;
  await home.refresh();
  assert.equal(document.getElementById("inspector").hidden, true, "nothing private left");
  status.home = 200;
  status.decisions = 200;
  await home.refresh();
  find(lanes(), (n) => n.dataset?.id === "work:tend/TASK-FIX-1").click();
  await settle();
  assert.equal(evidenceReads.length, 2, "read again after access came back");

  // A busy source host: its words, and a second read on request.
  evidenceBody = { review_id: "rv_other_ws", host: "mba", status: "unavailable", reason: "busy", message: "The source host is already reading diffs. Try again." };
  layoutButtons[1].click();
  find(lanes(), (n) => n.dataset?.id === "rv_other_ws").click();
  await settle();
  assert.match(inspector().text, /already reading diffs/);
  evidenceBody = { ...evidenceBody, status: "available", summary: { files: 1, added: 1, deleted: 0, binary: 0 }, files: [], diff: "", revision: "c".repeat(40) };
  find(inspector(), (n) => n.tag === "button" && n.text.includes("Try again")).click();
  await settle();
  assert.match(inspector().text, /1 file · \+1 −0/);
  layoutButtons[0].click();

  // Unavailable: the source host's own words, on the review's own panel.
  evidenceBody = { review_id: "rv_unrelated", host: "mba", status: "unavailable", reason: "no_checkout_record", message: "This review has no recorded task checkout." };
  layoutButtons[1].click();
  find(lanes(), (n) => n.dataset?.id === "rv_unrelated").click();
  await settle();
  assert.match(inspector().text, /This review has no recorded task checkout\./);
  layoutButtons[0].click();
  status.home = 404;
  serverBoard = null;
  evidenceBody = null;
  await home.refresh();
});

test("taskDecisions: a Work id needs its workspace, or the task's own asker", () => {
  const unit = { source: { kind: "work", workspace: "A", work: "build" }, hosts: ["mba"], agents: [{ host: "mba", session: "s1" }], helpers: [] };
  const d = (id, extra) => ({ type: "decision", id, host: "mba", remote: false, ...extra });
  const found = home.taskDecisions(unit, [
    d("exact", { work: { workspace: "A", work: "build" } }),
    d("otherWs", { work: { workspace: "B", work: "build" }, askerSession: "s1" }),
    d("legacyMine", { work: { workspace: null, work: "build" }, askerSession: "s1" }),
    d("legacyOther", { work: { workspace: null, work: "build" }, askerSession: "s2" }),
    d("otherHost", { host: "mini", remote: true, work: { workspace: "A", work: "build" } }),
    d("bySession", { askerSession: "s1" }),
    d("folded", { askerSession: "s1", unanswerable: { episode: "e" } }),
  ]).map((x) => x.id);
  assert.deepEqual(found, ["exact", "legacyMine", "bySession"]);
});

test("another host's diff is read only under control mode, and leaves when control does", async () => {
  const review = { type: "decision", id: "review:mini:rv_far", host: "mini", local: false, actionable: true, since: recent,
    entry: { kind: "review", id: "rv_far", summary: "far result", requested_at: recent, target: { kind: "session", session_id: "s-far" } } };
  const board = (control) => ({
    hosts: [{ alias: "mba", local: true, state: "online" }, { alias: "mini", local: false, state: "online" }],
    decision_hosts: [{ alias: "mba", local: true, control: true, decides_reviews: true }, { alias: "mini", local: false, control, decides_reviews: true }],
    backlog: [],
    lanes: { needs_you: { count: 1, groups: [{ project: null, system: false, items: [review] }] }, running: { groups: [] }, finished: { groups: [] } },
  });
  serverBoard = board(true);
  evidenceBody = { review_id: "rv_far", host: "mini", status: "available", base_revision: "a".repeat(40), revision: "d".repeat(40),
    summary: { files: 1, added: 2, deleted: 0, binary: 0 }, files: [{ path: "far.rs", status: "M", added: 2, deleted: 0 }],
    files_omitted: 0, private_paths_omitted: 0, diff: "far patch", truncated: false };
  status.home = 200;
  evidenceReads.length = 0;
  await home.refresh();
  layoutButtons[1].click();
  const inspector = () => document.getElementById("inspector");
  find(lanes(), (n) => n.dataset?.id === "rv_far" && n.dataset?.host === "mini").click();
  await settle();
  assert.deepEqual(evidenceReads, ["/api/decisions/reviews/rv_far/evidence?host=mini"]);
  assert.match(inspector().text, /On mini at dddddddddddd/);
  serverBoard = board(false);
  await home.refresh();
  assert.doesNotMatch(inspector().text, /On mini at/, "observe mode takes the diff off the page");
  assert.match(inspector().text, /observe mode/);
  serverBoard = board(true);
  await home.refresh();
  await settle();
  assert.equal(evidenceReads.length, 2, "control back: read again, nothing kept from before");
  layoutButtons[0].click();
  status.home = 404;
  serverBoard = null;
  evidenceBody = null;
  await home.refresh();
});

test("the task form confirms a busy checkout and retries a saved task with its original key", async () => {
  workStartAvailable = true;
  await home.refresh();
  const get = (id) => document.getElementById(id);
  get("start-work").click();
  await settle();
  assert.equal(get("start-advanced").open, false);
  assert.equal(get("start-agent").value, "claude");
  assert.equal(get("start-checkout").value, "checkout");
  get("start-project").value = "/w/project";
  get("start-body").value = "Check the greeting";
  get("start-body").fire("input");
  await settle();
  assert.equal(get("start-share-checkout").hidden, false);
  assert.equal(get("start-submit").disabled, true);
  assert.match(get("start-placement").textContent, /main/);
  // What you'll see next: this page's words for a known dialog, the
  // daemon's for one it does not know yet.
  assert.equal(get("start-first-run").hidden, false);
  const steps = get("start-first-run-steps").children.map((step) => step.textContent);
  assert.deepEqual(steps, [
    "Do you trust the files in this folder?: Yes, I trust this folder: it is the project you picked.",
    "A new dialog: Pick the safe one.",
  ]);
  get("start-share").checked = true;
  get("start-share").fire("change");
  assert.equal(get("start-submit").disabled, false);
  get("start-form").fire("submit");
  await settle();
  const first = JSON.parse(posts.at(-1).init.body);
  assert.equal(first.task.shared_checkout, true);
  assert.equal(first.task.bypass_permissions, undefined);
  assert.equal(first.task.expect_head, "head");
  assert.equal(first.retry, false);
  assert.equal(get("start-submit").textContent, "Retry task");
  get("start-form").fire("submit");
  await settle();
  const second = JSON.parse(posts.at(-1).init.body);
  assert.deepEqual(second, { ...first, retry: true });
  assert.equal(get("start-dialog").open, false);
  workStartAvailable = false;
});


test("a folder past the first ones is found by name, and several matches choose none", async () => {
  workStartAvailable = true;
  await home.refresh();
  const get = (id) => document.getElementById(id);
  const listed = () => get("start-project").children.map((item) => item.value);
  const type = async (text) => {
    get("start-project-search").value = text;
    get("start-project-search").fire("input");
    await new Promise((resolve) => setTimeout(resolve, 300));
  };
  const previews = () => posts.filter((p) => p.path === "/api/work-control/task-preview").map((p) => JSON.parse(p.init.body).project);

  // An older daemon has no search to offer.
  get("start-work").click();
  await settle();
  assert.equal(get("start-find").hidden, true);
  get("start-dialog").close();

  let late;
  folderAnswers = {
    "": { projects: ["/w/a", "/w/b"], projects_total: 40, projects_truncated: true },
    site: { projects: ["/w/site-1", "/w/site-2"], projects_matched: 9, projects_truncated: true },
    kestrel: { projects: ["/w/kestrel"], projects_matched: 1, projects_truncated: false },
    absent: { projects: [], projects_matched: 0, projects_truncated: false },
    slow: new Promise((resolve) => { late = resolve; }),
    // Matches that hold the folder the form chose itself.
    a: { projects: ["/w/a2", "/w/a"], projects_matched: 2, projects_truncated: false },
    kes: { projects: ["/w/kestrel", "/w/kestrel-2"], projects_matched: 2, projects_truncated: false },
  };
  try {
    get("start-work").click();
    await settle();
    assert.equal(get("start-find").hidden, false);
    assert.equal(get("start-project").value, "/w/a");
    get("start-body").value = "Check the greeting";
    get("start-body").fire("input");
    await settle();
    posts.length = 0;
    assert.match(get("start-placement").textContent, /main/, "/w/a is busy");

    // The form's own default among several matches is no pick.
    await type("a");
    assert.deepEqual(listed(), ["", "/w/a2", "/w/a"]);
    assert.equal(get("start-project").value, "");
    assert.equal(get("start-submit").disabled, true);

    await type("site");
    assert.deepEqual(listed(), ["", "/w/site-1", "/w/site-2"]);
    assert.equal(get("start-project").value, "", "the person chooses");
    assert.equal(get("start-placement").textContent, "", "nothing is said of a folder no longer chosen");
    assert.match(get("start-find-status").textContent, /9 folders match; the first 2/);
    assert.equal(get("start-submit").disabled, true);
    assert.deepEqual(previews(), []);

    await type("kestrel");
    assert.equal(get("start-project").value, "/w/kestrel", "the only match");
    assert.deepEqual(previews(), ["/w/kestrel"]);

    // Broadened to several: the only match before was not picked either.
    await type("kes");
    assert.equal(get("start-project").value, "");
    // One picked by hand stays while a search still lists it.
    get("start-project").value = "/w/kestrel";
    get("start-project").fire("change");
    await type("kestrel");
    await type("kes");
    assert.equal(get("start-project").value, "/w/kestrel");
    await settle();
    posts.length = 0;
    await type("kestrel");

    // Cleared: the first folders again, the found one still chosen.
    await type("");
    assert.deepEqual(listed(), ["/w/kestrel", "/w/a", "/w/b"]);
    assert.equal(get("start-project").value, "/w/kestrel");
    assert.deepEqual(previews(), [], "nothing changed, nothing checked again");

    // Until a typed name is answered, the task cannot start in the folder
    // chosen before it; picking one by hand ends the wait.
    // (The preview says the checkout is busy, so both starts share it.)
    const share = () => { get("start-share").checked = true; get("start-share").fire("change"); };
    share();
    assert.equal(get("start-submit").disabled, false);
    await type("slow");
    assert.equal(get("start-project").value, "/w/kestrel");
    assert.equal(get("start-submit").disabled, true);
    get("start-project").fire("change");
    await settle();
    share();
    assert.equal(get("start-submit").disabled, false);
    // Clearing a search that chose none chooses none.
    await type("site");
    await type("");
    assert.deepEqual(listed(), ["", "/w/a", "/w/b"]);
    assert.equal(get("start-project").value, "");

    // An answer that comes after the next search is dropped.
    await type("slow");
    await type("absent");
    late({ projects: ["/w/slow"], projects_truncated: false });
    await settle();
    assert.deepEqual(listed(), []);
    assert.match(get("start-find-status").textContent, /No folder/);
    assert.equal(get("start-submit").disabled, true);
    assert.deepEqual(folderReads, ["", "a", "site", "kestrel", "kes", "kestrel", "kes", "kestrel", "slow", "site", "slow", "absent"]);

    let kept = true;
    get("start-project-search").fire("keydown", { key: "Enter", preventDefault() { kept = false; } });
    assert.equal(kept, false, "Enter does not start the task");
  } finally {
    folderAnswers = null;
    get("start-dialog").close();
    workStartAvailable = false;
    posts.length = 0;
  }
});

test("provider decisions keep the request and session together, and decide-only can deny", async () => {
  const waiting = {
    kind: "agent_waiting", agent_kind: "claude_code", session_id: "s-approval", pane: "%33",
    state: "waiting_choice", since: recent, message: "Provider permission requested",
    provider_approvals: [{ id: "exact-request", session_id: "s-approval", tool: "Bash", detail: "echo fixture" }],
  };
  status.home = 404;
  queue.hosts[0].queue.items.push(waiting);
  const action = (text) => find(lanes(), (node) => node.tag === "button" && node.text.includes(text));
  try {
    await home.refresh();
    assert.ok(action("Allow once"));
    assert.ok(action("Deny"));
    status.access = 401;
    status.fleet = 401;
    await home.refresh();
    assert.equal(action("Allow once"), null);
    action("Deny").click();
    await settle();
    assert.equal(posts.at(-1).path, "/api/decisions/provider-permissions/exact-request");
    assert.deepEqual(JSON.parse(posts.at(-1).init.body), { session_id: "s-approval", choice: "deny" });
  } finally {
    status.access = 200;
    status.fleet = 200;
    queue.hosts[0].queue.items.pop();
    await home.refresh();
  }
});

// ---- Receipt across relaunch (C3-C) ------------------------------------

const { PENDING_PREFIX, putPending } = await import("../src/dashboard/web/pending-decisions.mjs");
let keptIdentity = null;
/// What is kept, each submission under its own key.
const keptRaw = () => [...stored.keys()].filter((k) => k.startsWith(PENDING_PREFIX)).map((k) => JSON.parse(stored.get(k)));
const keptEntries = () => keptRaw().map((r) => r.entry);
const noneKept = () => keptEntries().length === 0;
const clearKept = () => { for (const k of [...stored.keys()]) if (k.startsWith(PENDING_PREFIX)) stored.delete(k); };
const yourTurnNow = () => lanes().children.find((n) => n.className.includes("needsYou"));

test("killed mid-submit: the kept decision is checked by its key on reopen, never resent on its own (C3-C)", async () => {
  serverBoard = questionBoard(0);
  status.home = 200;
  await home.refresh();
  posts.length = 0;
  postPlan.length = 0;
  postPlan.push("drop", "drop", "drop");
  await answerReq7("eu-west");
  await longSettle();
  const key = bodies()[0].submission;
  const kept = { entries: keptEntries() };
  keptIdentity = keptRaw()[0].identity;
  assert.equal(kept.entries.length, 1, "saved before it was sent, kept while unconfirmed");
  const [entry] = kept.entries;
  assert.equal(entry.submission, key);
  assert.equal(entry.id, "req_7");
  assert.equal(entry.generation, 0);
  assert.equal(entry.draft.text, "eu-west");
  assert.ok(![...stored.keys()].filter((k) => k.startsWith(PENDING_PREFIX)).some((k) => k.includes("t0ken") || stored.get(k).includes("t0ken")), "the token is not copied into the record");

  // The tab is killed and the page opens again.
  posts.length = 0;
  postPlan.push({ status: 200, body: { receipt: { state: "pending", generation: 0 } } });
  await import("../src/dashboard/web/home.mjs?reopen=pending");
  await settle();
  assert.deepEqual(posts.map((p) => p.path), ["/api/decisions/submissions"], "checked, not resent");
  assert.deepEqual(bodies()[0], { kind: "request", id: "req_7", submission: key, generation: 0 });
  assert.match(yourTurnNow().text, /Still pending — send again/);
  const card = () => find(lanes(), (n) => n.dataset?.id === "req_7");
  assert.equal(find(card(), (n) => n.tag === "textarea").value, "eu-west", "the draft is back");

  // Only the person's press sends it, as the same submission.
  postPlan.push({ status: 200, body: { request_id: "req_7", status: "completed", receipt: { state: "recorded", submission: ECHO } } });
  find(yourTurnNow(), (n) => n.tag === "button" && n.text.includes("Send again")).click();
  await settle();
  assert.equal(posts.at(-1).path, "/api/decisions/requests/req_7");
  assert.equal(bodies().at(-1).submission, key, "the same submission");
  assert.match(yourTurnNow().text, /Recorded/);
  assert.ok(noneKept(), "settled: nothing kept");
  postPlan.length = 0;
});

function keepRecord(entries) {
  clearKept();
  for (const entry of entries) putPending(localStorage, keptIdentity, entry);
}

function keptAnswer(key, generation, text, at = Date.now()) {
  return {
    card: JSON.stringify(["mba", "decision", "question", "req_7"]),
    path: "/api/decisions/requests/req_7",
    sent: { answer: text, generation, submission: key },
    submission: key, kind: "request", id: "req_7", host: null, generation,
    title: "Which region?", draft: { key: `${JSON.stringify(["mba", "decision", "question", "req_7"])}#answer`, mode: "answer", option: null, text }, at,
  };
}

test("reopened after the answer landed: Recorded earlier, even off Your turn; a changed item returns the draft (C3-C)", async () => {
  assert.ok(keptIdentity);
  const recordedKey = "7a1c2b3a-0000-4000-8000-0000000000a1";
  keepRecord([keptAnswer(recordedKey, 0, "eu-west")]);
  // The question already left Your turn.
  serverBoard = { ...questionBoard(0), lanes: { ...questionBoard(0).lanes, needs_you: { count: 0, groups: [] } } };
  posts.length = 0;
  postPlan.push({ status: 200, body: { receipt: { state: "recorded", submission: recordedKey } } });
  await import("../src/dashboard/web/home.mjs?reopen=recorded");
  await settle();
  assert.deepEqual(posts.map((p) => p.path), ["/api/decisions/submissions"]);
  assert.match(yourTurnNow().text, /Recorded earlier Which region\?/);
  assert.equal(find(yourTurnNow(), (n) => n.tag === "button" && n.text.includes("Send again")), null);
  assert.ok(noneKept());

  // Generation conflict: the draft comes back to be read and sent anew,
  // with no Send again of the old submission.
  const changedKey = "7a1c2b3a-0000-4000-8000-0000000000a2";
  keepRecord([keptAnswer(changedKey, 0, "us-east")]);
  serverBoard = questionBoard(1);
  posts.length = 0;
  postPlan.push({ status: 200, body: { receipt: { state: "changed", generation: 1 } } });
  await import("../src/dashboard/web/home.mjs?reopen=changed");
  await settle();
  assert.deepEqual(posts.map((p) => p.path), ["/api/decisions/submissions"]);
  assert.match(yourTurnNow().text, /Changed since you wrote this/);
  assert.equal(find(yourTurnNow(), (n) => n.tag === "button" && n.text.includes("Send again")), null);
  const card = () => find(lanes(), (n) => n.dataset?.id === "req_7");
  assert.equal(find(card(), (n) => n.tag === "textarea").value, "us-east");
  assert.ok(noneKept());
  postPlan.push({ status: 200, body: { request_id: "req_7", status: "completed", receipt: { state: "recorded", submission: ECHO } } });
  find(card(), (n) => n.tag === "button" && n.text.trim() === "Send").click();
  await settle();
  assert.equal(bodies().at(-1).generation, 1, "sent at the generation now read");
  assert.notEqual(bodies().at(-1).submission, changedKey, "a new submission");
  postPlan.length = 0;
});

test("another identity never sees what was kept; lost access clears it (C3-C)", async () => {
  // Kept by someone else on this browser: dropped unread, nothing checked.
  clearKept();
  putPending(localStorage, "https://elsewhere\naccount:other@example.com", keptAnswer("7a1c2b3a-0000-4000-8000-0000000000b1", 0, "theirs"));
  serverBoard = questionBoard(0);
  posts.length = 0;
  const reopened = await import("../src/dashboard/web/home.mjs?reopen=other");
  await settle();
  assert.equal(posts.filter((p) => p.path === "/api/decisions/submissions").length, 0);
  assert.ok(noneKept());
  assert.doesNotMatch(yourTurnNow().text, /theirs/);

  // Signed out or downgraded: what was kept goes with the page's private state.
  keepRecord([keptAnswer("7a1c2b3a-0000-4000-8000-0000000000b2", 0, "mine")]);
  status.home = 401;
  status.decisions = 401;
  try {
    await reopened.refresh();
    assert.ok(noneKept(), "cleared on lost access");
  } finally {
    status.home = 404;
    status.decisions = 200;
    serverBoard = null;
    await reopened.refresh();
  }
});

function twoQuestionBoard() {
  const item = (id, body) => ({ type: "decision", id: `human:mba:${id}`, host: "mba", local: true, actionable: true, since: recent,
    entry: { kind: "human_request", request_id: id, body, created_at: recent, generation: 0 } });
  const board = questionBoard(0);
  board.lanes.needs_you = { count: 2, groups: [{ project: null, system: false, items: [item("req_7", "Which region?"), item("req_8", "Which size?")] }] };
  return board;
}

async function answerCard(id, text) {
  const card = () => find(lanes(), (n) => n.dataset?.id === id);
  const open = find(card(), (n) => n.tag === "button" && n.text.includes("Answer…"));
  if (open) open.click();
  const area = find(card(), (n) => n.tag === "textarea");
  area.value = text;
  area.fire("input");
  find(card(), (n) => n.tag === "button" && n.text.trim() === "Send").click();
}

test("two tabs keep their own decisions: neither overwrites the other's record (C3-C)", async () => {
  clearKept();
  serverBoard = twoQuestionBoard();
  status.home = 200;
  postPlan.length = 0;
  // Both tabs open before either decides: each read an empty record.
  const tabA = await import("../src/dashboard/web/home.mjs?tab=a");
  const tabB = await import("../src/dashboard/web/home.mjs?tab=b");
  await settle();
  await tabA.refresh();
  postPlan.push("drop", "drop", "drop");
  await answerCard("req_7", "eu-west");
  await longSettle();
  await tabB.refresh();
  postPlan.push("drop", "drop", "drop");
  await answerCard("req_8", "large");
  await longSettle();
  const kept = keptEntries().map((e) => e.id).sort();
  assert.deepEqual(kept, ["req_7", "req_8"], "both tabs' decisions are kept");
  // Reopened, both are recovered.
  posts.length = 0;
  postPlan.push({ status: 200, body: { receipt: { state: "pending", generation: 0 } } }, { status: 200, body: { receipt: { state: "pending", generation: 0 } } });
  await import("../src/dashboard/web/home.mjs?tab=c");
  await settle();
  assert.equal(posts.filter((p) => p.path === "/api/decisions/submissions").length, 2);
  assert.equal((yourTurnNow().text.match(/Still pending — send again/g) || []).length, 2);
  postPlan.length = 0;
});

test("a recovered notice and its card never act apart: an edit retires the notice, busy is shared (C3-C)", async () => {
  clearKept();
  serverBoard = questionBoard(0);
  status.home = 200;
  postPlan.length = 0;
  const tab = await import("../src/dashboard/web/home.mjs?edit=1");
  await settle();
  await tab.refresh();
  postPlan.push("drop", "drop", "drop");
  await answerReq7("eu-west");
  await longSettle();
  const oldKey = keptEntries()[0].submission;
  posts.length = 0;
  postPlan.push({ status: 200, body: { receipt: { state: "pending", generation: 0 } } });
  await import("../src/dashboard/web/home.mjs?edit=2");
  await settle();
  const card = () => find(lanes(), (n) => n.dataset?.id === "req_7");
  const sendAgain = () => find(yourTurnNow(), (n) => n.tag === "button" && n.text.includes("Send again"));
  assert.ok(sendAgain());

  // While Send again is in flight the card cannot send too.
  let release;
  postGate = new Promise((resolve) => { release = resolve; });
  postPlan.push({ status: 200, body: { request_id: "req_7", status: "completed", receipt: { state: "pending" } } });
  sendAgain().click();
  await settle();
  const inFlight = posts.length;
  find(card(), (n) => n.tag === "button" && n.text.trim() === "Send").click();
  await settle();
  assert.equal(posts.length, inFlight, "the card shares the notice's busy state");
  postGate = null;
  release();
  await longSettle();
  postPlan.length = 0;

  // Edited on the card and lost: a new submission is kept, the old
  // notice is retired, and nothing of the old one can clear it.
  posts.length = 0;
  postPlan.push("drop", "drop", "drop");
  const area = find(card(), (n) => n.tag === "textarea");
  area.value = "eu-west, edited";
  area.fire("input");
  find(card(), (n) => n.tag === "button" && n.text.trim() === "Send").click();
  await longSettle();
  const newKey = bodies().at(-1).submission;
  assert.notEqual(newKey, oldKey, "an edit is a new submission");
  assert.equal(sendAgain(), null, "the superseded notice is retired");
  const kept = keptEntries();
  assert.deepEqual(kept.map((e) => e.submission), [newKey], "the newer draft stays kept");
  assert.equal(kept[0].draft.text, "eu-west, edited");
  postPlan.length = 0;
  clearKept();
});

test("Send again re-reads what is kept: another tab's newer decision on the card is never overridden (C3-C)", async () => {
  clearKept();
  serverBoard = questionBoard(0);
  status.home = 200;
  postPlan.length = 0;
  putPending(localStorage, keptIdentity, keptAnswer("7a1c2b3a-0000-4000-8000-0000000000c1", 0, "eu-west", Date.now() - 1000));
  posts.length = 0;
  postPlan.push({ status: 200, body: { receipt: { state: "pending", generation: 0 } } });
  await import("../src/dashboard/web/home.mjs?revalidate=1");
  await settle();
  const sendAgain = () => find(yourTurnNow(), (n) => n.tag === "button" && n.text.includes("Send again"));
  assert.ok(sendAgain());
  // Meanwhile another tab decides the card again, under a new key.
  const newer = keptAnswer("7a1c2b3a-0000-4000-8000-0000000000c2", 0, "eu-west, from the other tab");
  putPending(localStorage, keptIdentity, newer);
  posts.length = 0;
  sendAgain().click();
  await settle();
  assert.equal(posts.filter((p) => p.path === "/api/decisions/requests/req_7").length, 0, "the superseded submission is not sent");
  assert.equal(sendAgain(), null, "its notice is retired");
  assert.deepEqual(keptEntries().map((e) => e.submission), [newer.submission], "the other tab's decision stays kept");
  postPlan.length = 0;
  clearKept();
});

test("remote finish sends the preview and confirm to the owner and keeps an offline confirmation pending", async () => {
  const result = (id) => ({
    kind: "review", id, summary: "Fixed",
    target: { kind: "work", workspace: "app", work: "TASK-7" },
    disposition: { kind: "accepted", at: recent }, work_close: { state: "done" },
  });
  historyBody = { hosts: [
    { alias: "builder", local: false, can_finish_tasks: true, history: { items: [result("rv_builder")] } },
    { alias: "observer", local: false, can_finish_tasks: false, history: { items: [result("rv_observer")] } },
  ] };
  const card = (id) => find(lanes(), (node) => node.dataset?.id?.endsWith(id));
  const action = (label) => find(card("rv_builder"), (node) => node.tag === "button" && node.text.trim() === label);
  const lastBody = () => JSON.parse(posts.at(-1).init.body);
  try {
    await home.refresh();
    assert.match(card("rv_observer").text, /Ask an operator on observer/);
    assert.doesNotMatch(card("rv_observer").text, /Create PR/);
    postPlan.push({ status: 200, body: { enabled: true, token: "preview", branch: "task/7", remote: "origin" } });
    action("Create PR…").click();
    await settle();
    assert.equal(posts.at(-1).path, "/api/tasks/app/TASK-7/pr");
    assert.deepEqual(lastBody(), { dry_run: true, host: "builder" });
    assert.match(card("rv_builder").text, /Runs on builder/);
    postPlan.push({ status: 503, body: { error: "builder is offline.", receipt: { state: "pending" } } });
    action("Create PR").click();
    await settle();
    assert.deepEqual(lastBody(), { token: "preview", host: "builder" });
    assert.match(card("rv_builder").text, /builder is offline/);
    postPlan.push({ status: 200, body: { created: true, url: "https://github.com/example/app/pull/2", receipt: { state: "done" } } });
    action("Create PR").click();
    await settle();
    assert.match(card("rv_builder").text, /Opened a pull request/);
    // Uncommitted task changes: the preview lists them, Commit Them sends
    // the commit's own token to the owner, and Create PR is previewed again.
    postPlan.push({ status: 200, body: {
      enabled: false, reason: "The task's changes are not committed on task/7 yet. Commit them first, then Create PR.",
      token: "pr-token", commits: 0, uncommitted: true,
      commit: { message: "Fix it", token: "commit-token",
        files: [{ path: "src/a.rs", change: "modified" }, { path: "src/b.rs", change: "added" }],
        left_out: [{ path: "notes.txt", reason: "It already had changes when the task started." }] },
    } });
    action("Create PR…").click();
    await settle();
    assert.match(card("rv_builder").text, /Commit them as “Fix it”/);
    assert.match(card("rv_builder").text, /Changed src\/a\.rs/);
    assert.match(card("rv_builder").text, /Added src\/b\.rs/);
    assert.match(card("rv_builder").text, /Not committed: notes\.txt/);
    assert.ok(!action("Create PR"), "nothing to push yet");
    postPlan.push({ status: 200, body: { commit: "abc", branch: "task/7", files: 2, receipt: { state: "done" } } });
    postPlan.push({ status: 200, body: { enabled: true, token: "pr-2", branch: "task/7", remote: "origin", commits: 1 } });
    action("Commit Them").click();
    await settle();
    assert.equal(posts.at(-2).path, "/api/tasks/app/TASK-7/commit");
    assert.deepEqual(JSON.parse(posts.at(-2).init.body), { token: "commit-token", host: "builder" });
    assert.deepEqual(lastBody(), { dry_run: true, host: "builder" });
    assert.match(card("rv_builder").text, /Committed 2 files on task\/7/);
    assert.ok(action("Create PR"), "Create PR is offered once committed");
  } finally {
    historyBody = { hosts: [] };
    await home.refresh();
  }
});

test("remote Retry reconciles its lost response before offering another action", async () => {
  clearKept();
  serverBoard = questionBoard(0);
  const item = serverBoard.lanes.needs_you.groups[0].items[0];
  item.host = "owner";
  item.local = false;
  item.entry.from_session_id = "tend:start-failed";
  status.home = 200;
  status.access = 200;
  posts.length = 0;
  postPlan.length = 0;
  const action = (label) => find(yourTurnNow(), (node) => node.tag === "button" && node.text.trim() === label);
  try {
    await home.refresh();
    postPlan.push("drop");
    action("Retry").click();
    await settle();
    assert.equal(posts.length, 1, "the browser does not automatically retry a recovery");
    const key = bodies()[0].submission;
    assert.ok(keptEntries().some((entry) => entry.submission === key && entry.startRecovery));
    assert.equal(action("Retry"), null);
    assert.equal(action("Send again"), null);
    assert.match(yourTurnNow().text, /Recovery on owner is unconfirmed/);

    postPlan.push({ status: 200, body: { receipt: { state: "unknown" } } });
    action("Check status").click();
    await settle();
    assert.equal(action("Retry"), null, "the owner still cannot say");
    postPlan.push({ status: 200, body: { receipt: { state: "recorded", submission: ECHO, host: "owner" } } });
    action("Check status").click();
    await settle();
    assert.deepEqual(posts.map((post) => post.path), [
      "/api/decisions/requests/req_7", "/api/decisions/submissions", "/api/decisions/submissions",
    ]);
    assert.equal(bodies()[2].submission, key);
    assert.match(yourTurnNow().text, /Recovery request recorded on owner/);
    assert.ok(!keptEntries().some((entry) => entry.submission === key));
    assert.equal(action("Retry"), null);
  } finally {
    postPlan.length = 0;
    clearKept();
    status.home = 404;
    await home.refresh();
  }
});

test("a paired device keeps its remote Retry and shows an earlier Discard", async () => {
  clearKept();
  const oldAccess = status.access;
  const oldHome = status.home;
  const item = questionBoard(0).lanes.needs_you.groups[0].items[0].entry;
  item.from_session_id = "tend:start-failed";
  item.request_id = "req_device_recovery";
  item.body = "Start on the paired device";
  const owner = { alias: "owner", node_id: "bc152e0e-1be4-45b4-b931-2c28a96ea333", local: false, control: true, recovers_starts: true, queue: { items: [item] } };
  queue.hosts.push(owner);
  queue.can_allow_provider_permissions = true;
  status.home = 401;
  status.access = 401;
  posts.length = 0;
  postPlan.length = 0;
  const action = (label) => find(yourTurnNow(), (node) => node.tag === "button" && node.text.trim() === label);
  try {
    await home.refresh();
    postPlan.push("drop");
    action("Retry").click();
    await settle();
    const key = bodies()[0].submission;
    assert.ok(keptEntries().some((entry) => entry.submission === key));

    postPlan.push({ status: 200, body: { receipt: { state: "recorded_earlier", answer: "Discard", host: "owner" } } });
    action("Check status").click();
    await settle();
    assert.equal(bodies()[1].submission, key);
    assert.equal(bodies()[1].host_node, owner.node_id);
    const notice = find(yourTurnNow(), (node) => node.classList.contains("kept-notice") && node.text.includes(item.body));
    assert.match(notice.text, /Your earlier answer was recorded: Discard/);
    assert.equal(notice.classList.contains("ok"), false);
    assert.ok(!keptEntries().some((entry) => entry.submission === key));
  } finally {
    queue.hosts.pop();
    delete queue.can_allow_provider_permissions;
    postPlan.length = 0;
    clearKept();
    status.access = oldAccess;
    status.home = oldHome;
    await home.refresh();
  }
});

test("Bulk Older confirms only eligible generations and reports kept items separately", async () => {
  const question = (id, body, mine) => ({
    type: "decision", host: "mba", local: true, older: true, mine,
    entry: { kind: "human_request", request_id: id, body, generation: 7 },
  });
  status.home = 200;
  serverBoard = {
    person_targeting: true,
    bulk_older: true,
    counts: { your_turn: 2 },
    lanes: { needs_you: { groups: [{ items: [
      question("older-gone", "Old eligible question", true),
      question("older-live", "Old live question", false),
    ] }] } },
  };
  await home.refresh();
  const lanes = document.getElementById("lanes");
  const press = (text) => {
    const control = find(lanes, (n) => n.tag === "button" && n.text.trim() === text);
    assert.ok(control, text);
    control.click();
  };
  press("All (2)");
  press("Older (2)");
  const eligible = { id: "older-gone", generation: 7, kind: "question", title: "Old eligible question" };
  const nodeID = "adcf0b68-a8e4-4e1a-8766-0cc1305b08e6";
  postPlan.push({ status: 200, body: { kept: 1, confirmation: "fixture-preview", hosts: [{ host: "mba", node_id: nodeID, items: [
    { ...eligible, status: "eligible" },
    { id: "older-live", generation: 7, kind: "question", status: "kept", reason: "asker is still live" },
  ] }] } });
  press("Close up to 2…");
  await settle();
  assert.deepEqual(JSON.parse(posts.at(-1).init.body), {
    action: "preview", selection: [{ host: "mba", id: "older-gone" }, { host: "mba", id: "older-live" }],
  });
  assert.match(lanes.text, /1 will be kept/);
  postPlan.push({ status: 200, body: { kept: 0, removed: 1, unconfirmed: 0, hosts: [
    { host: "mba", items: [{ ...eligible, status: "removed" }] },
  ] } });
  press("Close or mark reviewed (1)");
  await settle();
  assert.deepEqual(JSON.parse(posts.at(-1).init.body), {
    action: "confirm", confirmation: "fixture-preview", items: [{ host: "mba", node_id: nodeID, item: { id: "older-gone", kind: "question", generation: 7 } }],
  });
  assert.match(lanes.text, /1 removed · 1 kept/);
  status.home = 404;
  serverBoard = null;
});

test("A pending All preview is invalidated when the viewer selects Mine", async () => {
  status.home = 200;
  serverBoard = {
    person_targeting: true, bulk_older: true, counts: { your_turn: 2 },
    lanes: { needs_you: { groups: [{ items: [true, false].map((mine, index) => ({
      type: "decision", host: mine ? "mba" : "remote", local: mine, older: true, mine,
      entry: { kind: "human_request", request_id: "scope-switch-" + index, body: "Older question", generation: 7 },
    })) }] } },
  };
  const lanes = document.getElementById("lanes");
  const control = (text) => find(lanes, (node) => node.tag === "button" && node.text.trim() === text);
  const press = (text) => {
    const button = control(text);
    assert.ok(button, text);
    button.click();
  };
  await home.refresh();
  press("All (2)");
  const priorBatch = find(lanes, (node) => node.classList.contains("older-batch") && node.text.includes("1 removed"));
  if (priorBatch) find(priorBatch, (node) => node.tag === "button" && node.text.trim() === "Dismiss")?.click();
  if (!control("Close up to 2…")) press("Older (2)");
  const gate = Promise.withResolvers();
  postGate = gate.promise;
  postPlan.push({ status: 200, body: { kept: 0, confirmation: "fixture-scope-switch", hosts: [
    { host: "remote", items: [{ id: "scope-switch-1", generation: 7, kind: "question", title: "Remote Older question", status: "eligible" }] },
  ] } });
  try {
    press("Close up to 2…");
    press("Mine");
    gate.resolve();
    await settle();
    assert.equal(control("Mine").getAttribute("aria-pressed"), "true");
    assert.equal(Boolean(control("Close or mark reviewed (1)")), false, "a preview of the remote question must not survive the scope switch");
  } finally {
    gate.resolve();
    postGate = null;
    status.home = 404;
    serverBoard = null;
  }
});

test("Stale offers three choices and Close opens a signed preview before applying", async () => {
  const target = { authority: "stale-authority", revision: "shown-revision", project_revision: "shown-project" };
  const lanes = document.getElementById("lanes");
  const control = (label) => find(lanes, (node) => node.tag === "button" && node.text.trim() === label);
  const press = (label) => {
    const button = control(label);
    assert.ok(button, label);
    button.click();
  };
  status.home = 200;
  serverBoard = {
    bulk_older: true, counts: { your_turn: 2, coverage: "partial" },
    lanes: { needs_you: { groups: [{ items: [
      { type: "decision", host: "mba", local: true, older: true, stale: true, stale_close: true, triage: target,
        entry: { kind: "human_request", request_id: "stale-ask", body: "Old question", generation: 7, can_wait_outside: true } },
      { type: "decision", host: "mba", local: true,
        entry: { kind: "human_request", request_id: "fresh-ask", body: "Fresh question", generation: 1 } },
    ] }] } },
  };
  await home.refresh();
  try {
    const incoming = posts.length;
    press("Stale (1)…");
    assert.ok(control("Waiting on me (outside Tend)"));
    assert.ok(control("Snooze this project until I’m back"));
    assert.equal(posts.length, incoming);

    const item = { id: "stale-ask", kind: "question", generation: 7 };
    postPlan.push({ status: 200, body: { kept: 0, confirmation: "signed-stale",
      hosts: [{ host: "mba", items: [{ ...item, title: "Old question", status: "eligible" }] }],
    } });
    press("Close (dismiss)…");
    await settle();
    assert.deepEqual(JSON.parse(posts.at(-1).init.body), { action: "preview_stale", cards: [target] });
    assert.equal(posts.length, incoming + 1);
    assert.match(lanes.text, /Review Stale items/);

    postPlan.push({ status: 200, body: { kept: 0, removed: 1, unconfirmed: 0,
      hosts: [{ host: "mba", items: [{ ...item, status: "removed" }] }],
    } });
    press("Close or mark reviewed (1)");
    await settle();
    assert.deepEqual(JSON.parse(posts.at(-1).init.body), {
      action: "confirm", confirmation: "signed-stale", items: [{ host: "mba", item }],
    });
    assert.match(lanes.text, /1 removed/);
    press("Dismiss");
  } finally {
    status.home = 404;
    serverBoard = null;
  }
});

test("in the Windows app's window, what its proxy refuses is not offered", async () => {
  const waiting = {
    kind: "agent_waiting", agent_kind: "claude_code", session_id: "s-app", pane: "%34",
    state: "waiting_choice", since: recent, message: "Provider permission requested",
    provider_approvals: [{ id: "app-request", session_id: "s-app", tool: "Bash", detail: "echo fixture" }],
  };
  status.home = 404;
  queue.hosts[0].queue.items.push(waiting);
  historyBody = { hosts: [{ alias: "mba", local: true, history: { items: [{
    kind: "review", id: "rv_app", summary: "Fixed",
    target: { kind: "work", workspace: "app", work: "TASK-9" },
    disposition: { kind: "accepted", at: recent }, work_close: { state: "done" },
  }] } }] };
  const action = (text) => find(lanes(), (node) => node.tag === "button" && node.text.includes(text));
  try {
    window.location.origin = "http://tend.localhost";
    status.access = 403;
    await home.refresh();
    // A new credential reads the board again.
    await settle();
    assert.ok(action("Deny"));
    assert.equal(action("Allow once"), null);
    assert.equal(action("Create PR"), null);
    assert.equal(action("Clean up"), null);
    assert.match(lanes().text, /open the dashboard in a browser/);
  } finally {
    delete window.location.origin;
    status.access = 200;
    historyBody = { hosts: [] };
    queue.hosts[0].queue.items.pop();
    await home.refresh();
  }
});
