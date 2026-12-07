// Access ▸ Connect ChatGPT or Claude: what the card shows for each state of
// the operator-only `remote_mcp` field of GET /api/devices.
import test from "node:test";
import assert from "node:assert/strict";
import { assistantCard, assistantTipController, assistantTipShown } from "../src/dashboard/web/operators-admin.mjs";
import { stringsFor } from "../src/dashboard/web/home-strings.mjs";

const GUIDE = "https://github.com/Open330/tend/blob/main/docs/";

test("remote MCP on: the exact /mcp URL and the guide in the page's language", () => {
  const on = { enabled: true, url: "https://tend.example/mcp", eligible: true };
  assert.deepEqual(assistantCard(on), { kind: "on", url: "https://tend.example/mcp", guide: `${GUIDE}REMOTE_MCP.md` });
  assert.equal(assistantCard(on, { lang: "ko" }).guide, `${GUIDE}REMOTE_MCP.ko.md`);
  // "Not now" only hides the suggestion, never the instructions.
  assert.equal(assistantCard(on, { dismissed: true }).kind, "on");
});

test("off but eligible: a suggestion with the config line, until dismissed", () => {
  const off = { enabled: false, url: null, eligible: true };
  const card = assistantCard(off);
  assert.equal(card.kind, "suggest");
  // Only the line: a second [dashboard] header would break an existing config.
  assert.equal(card.snippet, "remote_mcp = true");
  assert.match(stringsFor("en").assistantSuggestLead, /existing \[dashboard\] section/);
  assert.match(stringsFor("ko").assistantSuggestLead, /기존 \[dashboard\] 섹션/);
  assert.equal(assistantCard(off, { dismissed: true }), null);
});

test("not eligible, or an older daemon without the field: nothing", () => {
  assert.equal(assistantCard({ enabled: false, url: null, eligible: false }), null);
  assert.equal(assistantCard(undefined), null);
});

test("the card's words exist in English and Korean", () => {
  for (const lang of ["en", "ko"]) {
    const words = stringsFor(lang);
    for (const key of ["assistantTitle", "assistantOnLead", "assistantUrl", "assistantCopy", "assistantNoToken", "assistantSuggestTitle", "assistantSuggestLead", "assistantGuide", "assistantDismiss"]) {
      assert.equal(typeof words[key], "string", `${lang} ${key}`);
    }
    assert.equal(words.assistantSteps.length, 3);
  }
  assert.match(stringsFor("ko").assistantSteps[1], /기기에 표시된 코드/);
  assert.equal(stringsFor("ko").pairCode, "기기에 표시된 코드");
});

test("Home's tip: remote MCP on and no ChatGPT or Claude paired yet, until dismissed", () => {
  const on = { enabled: true, url: "https://tend.example/mcp", eligible: true };
  assert.equal(assistantTipShown({ devices: [], remote_mcp: on }), true);
  assert.equal(assistantTipShown({ devices: [{ platform: "ios" }], remote_mcp: on }), true);
  assert.equal(assistantTipShown({ devices: [{ platform: "mcp" }], remote_mcp: on }), false);
  assert.equal(assistantTipShown({ devices: [], remote_mcp: on }, { dismissed: true }), false);
  assert.equal(assistantTipShown({ devices: [], remote_mcp: { enabled: false, url: null, eligible: true } }), false);
  assert.equal(assistantTipShown({ devices: [] }), false);
  for (const lang of ["en", "ko"]) assert.equal(typeof stringsFor(lang).assistantTip, "string");
});

function tipHarness() {
  const pending = [];
  const shown = [];
  let clock = 0;
  let dismissed = false;
  const tip = assistantTipController({
    load: () => new Promise((resolve) => pending.push(resolve)),
    show: (value) => shown.push(value),
    isDismissed: () => dismissed,
    now: () => clock,
    every: 60_000,
  });
  return { tip, pending, shown, tick: (ms) => { clock += ms; }, dismiss: () => { dismissed = true; } };
}

const ON = { enabled: true, url: "https://tend.example/mcp", eligible: true };

test("the tip re-reads pairing and goes once ChatGPT or Claude is paired", async () => {
  const h = tipHarness();
  let read = h.tip.update(true);
  h.pending.shift()({ devices: [], remote_mcp: ON });
  await read;
  assert.equal(h.shown.at(-1), true);
  // Within the minute: no new read.
  await h.tip.update(true);
  assert.equal(h.pending.length, 0);
  h.tick(60_000);
  read = h.tip.update(true);
  h.pending.shift()({ devices: [{ platform: "mcp" }], remote_mcp: ON });
  await read;
  assert.equal(h.shown.at(-1), false);
});

test("an answer that lands after operator access was lost never shows the tip", async () => {
  const h = tipHarness();
  const read = h.tip.update(true);
  await h.tip.update(false);
  assert.equal(h.shown.at(-1), false);
  h.pending.shift()({ devices: [], remote_mcp: ON });
  await read;
  assert.equal(h.shown.at(-1), false);
});

test("a dismissed tip is never read or shown", async () => {
  const h = tipHarness();
  h.dismiss();
  await h.tip.update(true);
  assert.equal(h.pending.length, 0);
  assert.equal(h.shown.at(-1), false);
});
