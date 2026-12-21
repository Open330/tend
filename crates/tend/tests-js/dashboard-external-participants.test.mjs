// The access dialog's External participants list: state, linked device,
// open engagements only, and which devices can still be linked.
import test from "node:test";
import assert from "node:assert/strict";
import { engagementLines, externalParticipantRows, linkableDevices } from "../src/dashboard/web/operators-admin.mjs";
import { stringsFor } from "../src/dashboard/web/home-strings.mjs";

const now = 1_000_000;
const devices = [
  { id: "dev_a", name: "Muse VM", platform: "mcp" },
  { id: "dev_b", name: "Phone", platform: "ios" },
];
const participants = [
  { id: "external_old", name: "dots", kind: "agent", created_at: 10, revoked_at: 50 },
  { id: "external_muse", name: "muse", kind: "agent", device: "dev_a", device_paired: true, created_at: 20 },
  { id: "external_gone", name: "ghost", kind: "human", device: "dev_x", device_paired: false, created_at: 30 },
  { id: "external_dots", name: "dots", kind: "agent", client: "c1", created_at: 40 },
];
const engagements = [
  { id: "eng_live", participant_id: "external_muse", workspace_id: "ws", work_id: "w1", actions: ["converse", "patch"], expires_at: now + 60 },
  { id: "eng_expired", participant_id: "external_muse", workspace_id: "ws", work_id: "w0", actions: [], expires_at: now - 1 },
  { id: "eng_revoked", participant_id: "external_muse", workspace_id: "ws", work_id: "w2", actions: [], expires_at: now + 60, revoked_at: now - 5 },
  { id: "eng_of_revoked", participant_id: "external_old", workspace_id: "ws", work_id: "w3", actions: [], expires_at: now + 60 },
];

test("live first (newest first), then device removed, then revoked", () => {
  const rows = externalParticipantRows(participants, engagements, devices, now);
  assert.deepEqual(rows.map((r) => [r.id, r.state]), [
    ["external_dots", "live"],
    ["external_muse", "live"],
    ["external_gone", "device_removed"],
    ["external_old", "revoked"],
  ]);
});

test("a linked device shows by name, an unknown one by id", () => {
  const rows = externalParticipantRows(participants, engagements, devices, now);
  assert.equal(rows.find((r) => r.id === "external_muse").device, "Muse VM");
  assert.equal(rows.find((r) => r.id === "external_gone").device, "dev_x");
  assert.equal(rows.find((r) => r.id === "external_dots").device, null);
});

test("only open engagements are listed, and none for a revoked participant", () => {
  const rows = externalParticipantRows(participants, engagements, devices, now);
  const muse = rows.find((r) => r.id === "external_muse");
  assert.deepEqual(muse.engagements.map((e) => e.id), ["eng_live"]);
  assert.deepEqual(muse.engagements[0].actions, ["converse", "patch"]);
  assert.deepEqual(rows.find((r) => r.id === "external_old").engagements, []);
});

test("a device linked to a participant that is not revoked cannot be linked again", () => {
  assert.deepEqual(linkableDevices(devices, participants).map((d) => d.id), ["dev_b"]);
});

test("the section is localized in English and Korean", () => {
  for (const lang of ["en", "ko"]) {
    const words = stringsFor(lang);
    for (const key of ["externalTitle", "externalHelp", "externalNone", "externalRevoke", "externalLinkSubmit"]) {
      assert.equal(typeof words[key], "string", `${lang} ${key}`);
    }
    assert.equal(typeof words.externalRevokeConfirm("muse"), "string");
    assert.ok(words.externalActions.patch);
  }
  assert.equal(stringsFor("ko").externalTitle, "외부 참가자");
});

test("a failed engagements read says so, never \"no open engagements\"", () => {
  const words = stringsFor("en");
  const when = (seconds) => `t${seconds}`;
  const failed = externalParticipantRows(participants, null, devices, now);
  const muse = failed.find((r) => r.id === "external_muse");
  assert.equal(muse.engagements, null);
  assert.deepEqual(engagementLines(muse, words, when), ["Couldn't load engagements."]);
  assert.deepEqual(failed.find((r) => r.id === "external_old").engagements, []);
  const read = externalParticipantRows(participants, engagements, devices, now);
  assert.deepEqual(engagementLines(read.find((r) => r.id === "external_dots"), words, when), ["No open engagements."]);
  assert.deepEqual(engagementLines(read.find((r) => r.id === "external_muse"), words, when), [
    `Engagement on w1 · conversation, patch · until t${now + 60}`,
  ]);
  assert.equal(stringsFor("ko").externalEngagementsUnavailable, "참여를 불러오지 못했습니다.");
});
