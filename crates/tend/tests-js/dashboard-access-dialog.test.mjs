// The access dialog itself, through its own load and render: what the owner
// sees of the external participants. The DOM is a small stand-in, enough for
// the dialog's calls; `innerHTML` is not parsed, so a selector's element is
// made when it is first asked for.
import test from "node:test";
import assert from "node:assert/strict";
import { openAccessManager } from "../src/dashboard/web/operators-admin.mjs";
import { stringsFor } from "../src/dashboard/web/home-strings.mjs";

const words = stringsFor("en");

class Element {
  constructor(tag) {
    this.tag = tag;
    this.children = [];
    this.found = new Map();
    this.fields = new Map();
    this.listeners = {};
    this.elements = new Proxy({}, { get: (_, name) => this.lookUp(this.fields, name) });
  }
  lookUp(map, key) {
    if (!map.has(key)) map.set(key, new Element(key));
    return map.get(key);
  }
  querySelector(selector) { return this.lookUp(this.found, selector); }
  get options() { return this.children; }
  get textContent() { return this.children.map((c) => (typeof c === "string" ? c : c.textContent)).join(""); }
  set textContent(text) { this.children = [String(text)]; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  addEventListener(name, listener) { this.listeners[name] = listener; }
  click() { return this.listeners.click(); }
  all(tag) {
    return this.children.flatMap((c) => (typeof c === "string" ? [] : [...(c.tag === tag ? [c] : []), ...c.all(tag)]));
  }
  reset() {}
  remove() {}
  showModal() {}
  focus() {}
}

const settle = () => new Promise((resolve) => { setTimeout(resolve, 0); });

// Opens the dialog on `external` and returns its parts once it has loaded.
async function open(t, external) {
  let dialog;
  const globals = {
    document: { createElement: (tag) => new Element(tag), body: { append: (node) => { dialog = node; } } },
    window: { confirm: external.confirm },
    navigator: { languages: ["en"], language: "en" },
    Option: class extends Element {
      constructor(text, value) {
        super("option");
        this.textContent = text;
        this.value = value;
      }
    },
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
    "/api/external/participants": { participants: [{ id: "external_dots", name: "dots", kind: "agent", client: "c1", created_at: 40, standing_text: external.standing_text ?? null }], ...external.top },
    "/api/external/outbound": { outbound: external.outbound === undefined ? [] : external.outbound },
    "/api/external/engagements": external.engagements ?? { engagements: [engagement()] },
  };
  openAccessManager(async (path, { method, body }) => {
    calls.push(`${method} ${path}${body ? ` ${body}` : ""}`);
    if (method === "POST" && external.refuse) throw new Error(external.refuse);
    if (method === "GET") {
      assert.ok(path in answers, path);
      if (answers[path] === "unreadable") throw new Error("503");
      return answers[path];
    }
    const row = answers["/api/external/participants"].participants[0];
    if (path.endsWith("/end-standing-text") && row.standing_text) row.standing_text = { ...row.standing_text, enabled: false };
    return { unsent_left: external.unsent?.shift() ?? 0, ...external.reply };
  }, { login: false, devices: true });
  await settle();
  const list = dialog.querySelector(".access-external");
  return {
    calls,
    list,
    refresh: dialog.querySelector(".access-external-refresh"),
    message: dialog.querySelector(".share-message"),
    form: dialog.querySelector(".access-standing-text"),
    button: (text) => list.all("button").find((button) => button.textContent === text),
  };
}

const engagement = () => ({
  id: "eng_1", participant_id: "external_dots", workspace_id: "ws", work_id: "w1", actions: ["text_result"],
  input_level: "repo", expires_at: Math.floor(Date.now() / 1000) + 3600,
});

const said = words.externalStanding;
const on = { enabled: true, expires_at: new Date(Date.now() + 86_400_000).toISOString(), daily_limit: 10, used_24h: 3 };
const signedIn = { can_enable_standing_text: true };

test("the signed-in owner turns text-only questions without asking on from the participant's row", async (t) => {
  const { list, message, form, button, calls } = await open(t, { top: signedIn });
  assert.equal(message.textContent, "");
  assert.match(list.textContent, /^dots/);
  assert.ok(list.textContent.includes(said.off));
  assert.ok(!list.textContent.includes(said.signIn));
  assert.equal(button(said.turnOff), undefined);
  button(said.turnOn).click();
  assert.equal(form.hidden, false);
  assert.equal(form.querySelector(".access-standing-to").textContent, said.title("dots"));
  assert.ok(!calls.some((call) => call.startsWith("POST")), "opening the form turns nothing on");
  form.elements.days.value = "7";
  form.elements.limit.value = "5";
  await form.listeners.submit({ preventDefault() {} });
  assert.ok(calls.includes('POST /api/external/participants/external_dots/standing-text {"days":7,"daily_limit":5}'));
  assert.equal(message.textContent, said.turnedOn);
  assert.equal(form.hidden, true);
});

test("one press turns it off, with the dashboard token too, which cannot turn it on", async (t) => {
  const { list, message, button, calls } = await open(t, { standing_text: on, top: { can_enable_standing_text: false } });
  assert.match(list.textContent, /3 of 10 used in the last 24 hours/);
  assert.ok(list.textContent.includes(said.remaining(7)));
  assert.ok(list.textContent.includes(said.scope));
  assert.equal(button(said.turnOn), undefined);
  assert.equal(button(said.change), undefined);
  assert.ok(list.textContent.includes(said.signIn));
  await button(said.turnOff).click();
  assert.ok(calls.includes("POST /api/external/participants/external_dots/end-standing-text"));
  assert.equal(message.textContent, said.turnedOff);
  assert.ok(list.textContent.includes(said.off));
  assert.equal(button(said.turnOff), undefined);
});

test("texts that could not be made into cards are said, and turning off can be pressed again", async (t) => {
  const { list, message, button } = await open(t, { standing_text: on, top: signedIn, unsent: [2, 0] });
  await button(said.turnOff).click();
  assert.equal(message.textContent, said.unsentLeft(2));
  assert.ok(list.textContent.includes(said.off));
  await button(said.turnOff).click();
  assert.equal(message.textContent, said.turnedOff);
  assert.equal(button(said.turnOff), undefined);
});

test("a count that could not be read is not called done", async (t) => {
  const { message, button } = await open(t, { standing_text: on, top: signedIn, reply: { unsent_left: null } });
  await button(said.turnOff).click();
  assert.equal(message.textContent, said.unsentLeft(null));
  assert.ok(button(said.turnOff));
});

test("a refused change says so and keeps the form", async (t) => {
  const { message, form, button } = await open(t, { standing_text: on, top: signedIn, refuse: "not allowed" });
  button(said.change).click();
  assert.equal(form.elements.limit.value, "10");
  await form.listeners.submit({ preventDefault() {} });
  assert.equal(message.textContent, "not allowed");
  assert.equal(form.hidden, false);
  await button(said.turnOff).click();
  assert.equal(message.textContent, "not allowed", "a failed turn-off is not called done");
});

test("a setting that cannot be read is said, with the participants still listed", async (t) => {
  const { list, message, button } = await open(t, { top: { ...signedIn, standing_text_unavailable: true } });
  assert.equal(message.textContent, "");
  assert.match(list.textContent, /^dots/);
  assert.ok(list.textContent.includes(said.unavailable));
  assert.ok(button(said.turnOff));
  assert.equal(button(said.turnOn), undefined);
});

test("engagements that cannot be read leave the participants listed", async (t) => {
  const { list, message } = await open(t, { engagements: "unreadable" });
  assert.equal(message.textContent, "");
  assert.match(list.textContent, /^dots/);
});

test("lowering the shared limit below recent usage shows exhaustion and keeps the off switch", async (t) => {
  const { list, button } = await open(t, { standing_text: { ...on, daily_limit: 2 } });
  assert.equal(list.textContent.match(/limit is used up/g)?.length, 1);
  assert.ok(!list.textContent.includes(said.remaining(-1)));
  assert.ok(button(said.turnOff));
});

const expired = {
  participant_id: "external_dots", engagement_id: "old", workspace_id: "ws", work_id: "w1",
  id: "a/b", state: "expired", renewable: true, payload: { type: "assignment", objective: "Evaluate idea" },
};

test("renewing an expired assignment asks again even with automatic sending enabled", async (t) => {
  let accept = false;
  const { list, button, calls, message } = await open(t, {
    engagements: { engagements: [] }, standing_text: on,
    outbound: [expired, { ...expired, renewable: false }, { ...expired, participant_id: "other" }],
    confirm: (text) => {
      assert.equal(text, words.externalRenewConfirm("dots", "ws/w1", "Evaluate idea"));
      return accept;
    },
    reply: { state: "awaiting_approval", approval_request_id: "new" },
  });
  assert.ok(list.textContent.includes(words.externalRenewal("ws/w1", "Evaluate idea")));
  assert.equal(list.all("button").filter((b) => b.textContent === words.externalRenew).length, 1);
  const renew = button(words.externalRenew);
  await renew.click();
  assert.ok(!calls.some((call) => call.startsWith("POST")));
  accept = true;
  await renew.click();
  assert.deepEqual(calls.filter((call) => call.startsWith("POST")), ["POST /api/external/outbound/a%2Fb/renew"]);
  assert.equal(calls.filter((call) => call === "GET /api/external/outbound").length, 2);
  assert.equal(message.textContent, words.externalAskResults.awaiting_approval);
});

test("a refused renewal stays retryable and does not claim the request was sent", async (t) => {
  const { button, message } = await open(t, { outbound: [expired], confirm: () => true, refuse: "revoked" });
  const renew = button(words.externalRenew);
  await renew.click();
  assert.equal(message.textContent, "revoked");
  assert.equal(renew.disabled, false);
});

test("when outbound status is unavailable, refresh retries without writing", async (t) => {
  const { list, button, refresh, calls } = await open(t, { outbound: null });
  assert.ok(list.textContent.includes(words.externalOutboundUnavailable));
  assert.equal(button(words.externalRenew), undefined);
  await refresh.click();
  assert.equal(calls.filter((call) => call === "GET /api/external/outbound").length, 2);
  assert.ok(!calls.some((call) => call.startsWith("POST")));
});
