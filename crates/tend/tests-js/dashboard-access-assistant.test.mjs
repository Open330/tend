// Access ▸ Connect ChatGPT or Claude: what the card shows for each state of
// the operator-only `remote_mcp` field of GET /api/devices.
import test from "node:test";
import assert from "node:assert/strict";
import { assistantCard } from "../src/dashboard/web/operators-admin.mjs";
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
  assert.equal(card.snippet, "[dashboard]\nremote_mcp = true");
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
