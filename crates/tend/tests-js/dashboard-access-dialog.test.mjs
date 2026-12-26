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
}

const settle = () => new Promise((resolve) => { setTimeout(resolve, 0); });

// Opens the dialog on `external` and returns its parts once it has loaded.
async function open(t, external) {
  let dialog;
  const globals = {
    document: { createElement: (tag) => new Element(tag), body: { append: (node) => { dialog = node; } } },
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
    "/api/external/participants": { participants: [{ id: "external_dots", name: "dots", kind: "agent", client: "c1", created_at: 40 }] },
    "/api/external/outbound": { outbound: external.outbound || [] },
    "/api/external/engagements": external.engagements,
  };
  openAccessManager(async (path, { method }) => {
    calls.push(`${method} ${path}`);
    if (method === "GET") {
      assert.ok(path in answers, path);
      return answers[path];
    }
    return {};
  }, { login: false, devices: true });
  await settle();
  const list = dialog.querySelector(".access-external");
  return {
    calls,
    list,
    message: dialog.querySelector(".share-message"),
    end: list.all("button").find((button) => button.textContent === words.externalTextAllowanceEnd),
  };
}

const engagement = (text_allowance) => ({
  id: "eng_1", participant_id: "external_dots", workspace_id: "ws", work_id: "w1", actions: ["text_result"],
  input_level: "repo", expires_at: Math.floor(Date.now() / 1000) + 3600, ...(text_allowance ? { text_allowance } : {}),
});

test("the loaded list shows the participants, their text allowance and its end", async (t) => {
  const { list, message, end, calls } = await open(t, { engagements: { engagements: [engagement({ granted: 10, remaining: 7 })] } });
  assert.equal(message.textContent, "");
  assert.match(list.textContent, /^dots/);
  assert.ok(list.textContent.includes(words.externalTextAllowance(7, 10)));
  await end.click();
  assert.ok(calls.includes("POST /api/external/engagements/eng_1/end-text-allowance"));
  assert.equal(message.textContent, words.externalTextAllowanceEnded);
});

test("a used-up allowance can be ended while a request sent under it is waiting", async (t) => {
  const { list, message, end } = await open(t, {
    engagements: { engagements: [engagement({ granted: 1, remaining: 0 })] },
    outbound: [{
      id: "xo_1", engagement_id: "eng_1", state: "awaiting_approval", created_at: 1,
      payload: { type: "assignment", objective: "Same words" }, text_allowance: { granted: 1, remaining: 0 },
    }],
  });
  assert.equal(message.textContent, "");
  assert.ok(list.textContent.includes(words.externalTextAllowance(0, 1)));
  assert.ok(end);
});

test("an allowance that cannot be read is said, with the participants still listed", async (t) => {
  const { list, message, end } = await open(t, { engagements: { engagements: [engagement()], text_allowances_unavailable: true } });
  assert.equal(message.textContent, "");
  assert.match(list.textContent, /^dots/);
  assert.ok(list.textContent.includes(words.externalTextAllowanceUnavailable));
  assert.equal(end, undefined);
});

test("engagements that cannot be read leave the participants listed", async (t) => {
  const { list, message } = await open(t, { engagements: null });
  assert.equal(message.textContent, "");
  assert.match(list.textContent, /^dots/);
});
