// The access dialog's External participants list: state, linked device,
// open engagements only, and which devices can still be linked.
import test from "node:test";
import assert from "node:assert/strict";
import { GENERAL_WORK, assignmentInputs, assignmentLines, engagementLines, externalParticipantRows, linkableDevices, openableWorks, parseWork, sendStatus, textAllowanceState } from "../src/dashboard/web/operators-admin.mjs";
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
    `Engagement on ws/w1 · conversation, patch · until t${now + 60}`,
  ]);
  assert.equal(stringsFor("ko").externalEngagementsUnavailable, "참여를 불러오지 못했습니다.");
});

test("an engagement can be opened on any Work that is not done", () => {
  const work = (workspace_id, work_id, stage, title) => ({ identity: { workspace_id, work_id }, stage, title });
  assert.deepEqual(openableWorks([work("b", "W2", "queued", ""), work("a", "OLD", "done", "Old"), work("a", "W1", "in_progress", "Parser")]), [
    { value: "a/W1", title: "Parser" },
    { value: "b/W2", title: "W2" },
  ]);
  assert.deepEqual(parseWork(GENERAL_WORK), { workspace: "advisor", work: "general" });
  assert.deepEqual(parseWork(" ws / a/b "), { workspace: "ws", work: "a/b" });
  for (const bad of ["", "ws", "/w", "ws/", " / "]) assert.equal(parseWork(bad), null, bad);
});

test("an assignment names files by path only, never their text", () => {
  assert.deepEqual(assignmentInputs("", ""), []);
  assert.deepEqual(assignmentInputs(" https://github.com/example/repo ", "src/a.rs:10-40\n\n docs/b.md \nsrc/c.rs:7"), [
    { kind: "repo", url: "https://github.com/example/repo" },
    { kind: "excerpt", path: "src/a.rs", lines: "10-40", text: "" },
    { kind: "excerpt", path: "docs/b.md", text: "" },
    { kind: "excerpt", path: "src/c.rs", lines: "7", text: "" },
  ]);
});

test("an engagement lists its newest assignments with where each stands", () => {
  const words = stringsFor("en");
  const sent = (engagement_id, created_at, state, type = "assignment") => ({ engagement_id, created_at, state, request_id: "r", approval_request_id: "a", payload: { type, objective: `job ${created_at}` } });
  const rows = [sent("e1", 1, "sent"), sent("e1", 3, "awaiting_approval"), sent("e2", 4, "sent"), sent("e1", 2, "message", "message"), sent("e1", 5, "later_state")];
  assert.deepEqual(assignmentLines(rows, "e1", words, 2), ["job 5 — queued, not sent yet", "job 3 — waiting for your approval in Home"]);
  assert.deepEqual(assignmentLines(null, "e1", words), []);
  for (const state of ["awaiting_approval", "queued", "sent", "declined", "expired", "refused"]) {
    for (const said of [words, stringsFor("ko")]) assert.ok(said.externalSendStates[state] && said.externalAskResults[state], state);
  }
});

test("a text allowance and the requests sent under it say so, with how many are left", () => {
  const text_allowance = { granted: 10, remaining: 7 };
  const live = { ...engagements[0], text_allowance };
  const muse = (e) => externalParticipantRows(participants, [e], devices, now).find((r) => r.id === "external_muse").engagements[0];
  assert.deepEqual(muse(live).textAllowance, text_allowance);
  assert.equal(muse({ ...live, text_allowance: { granted: 10, remaining: 0, ended_at: 5 } }).textAllowance, null);
  assert.equal(muse(engagements[0]).textAllowance, null);
  // Used up: gone from view, unless a send under it can still be stopped.
  const words = stringsFor("en");
  const used = { id: "e1", textAllowance: { granted: 10, remaining: 0 } };
  const waiting = { engagement_id: "e1", state: "awaiting_approval", text_allowance: { granted: 10, remaining: 0 } };
  assert.equal(textAllowanceState(used, [], words), null);
  assert.equal(textAllowanceState(used, [{ ...waiting, engagement_id: "e2" }, { ...waiting, state: "sent", request_id: "r" }], words), null);
  for (const rows of [[waiting], [{ ...waiting, state: "sending" }], null]) {
    assert.deepEqual(textAllowanceState(used, rows, words), { text: words.externalTextAllowance(0, 10), canEnd: true });
  }
  assert.equal(textAllowanceState({ id: "e1", textAllowance: text_allowance }, [], words).canEnd, true);
  // Not readable: said, never shown as "no allowance".
  for (const said of [words, stringsFor("ko")]) {
    const unread = externalParticipantRows(participants, engagements, devices, now, true).find((r) => r.id === "external_muse").engagements[0];
    assert.deepEqual(textAllowanceState(unread, [], said), { text: said.externalTextAllowanceUnavailable, canEnd: false });
    assert.ok(said.externalTextAllowanceUnavailable);
  }
  const row = { engagement_id: "e1", created_at: 1, state: "sent", request_id: "r", payload: { type: "assignment", objective: "job" }, text_allowance };
  assert.deepEqual(assignmentLines([row], "e1", stringsFor("en")), ["job — sent without asking (7 of 10 left after it)"]);
  assert.match(assignmentLines([row], "e1", stringsFor("ko"))[0], /묻지 않고 보냄.*10개 중 7개/);
  // Not on its way yet: not called sent.
  assert.deepEqual(assignmentLines([{ ...row, request_id: null }], "e1", stringsFor("en")), ["job — queued, not sent yet"]);
});

test("the text allowance is not said to stop or hold more than it does", () => {
  const en = stringsFor("en"), ko = stringsFor("ko");
  assert.doesNotMatch(en.externalTextAllowanceEnded, /every request/i);
  assert.match(en.externalTextAllowanceEnded, /identical to a request you approved/);
  assert.doesNotMatch(ko.externalTextAllowanceEnded, /모든 요청/);
  assert.match(ko.externalTextAllowanceEnded, /전에 승인한 요청과 내용이 똑같으면/);
  assert.match(en.textAllowanceHelp, /pasted into the text/);
  assert.match(en.textAllowanceHelp, /unless it is identical to one you approved/);
  assert.match(ko.textAllowanceHelp, /붙여 넣은/);
  assert.match(ko.textAllowanceHelp, /전에 승인한 요청과 똑같지 않으면/);
});

test("a request is called sent, or waiting for you, only when it is", () => {
  assert.equal(sendStatus({ state: "sent", request_id: "r" }), "sent");
  assert.equal(sendStatus({ state: "awaiting_approval", approval_request_id: "a" }), "awaiting_approval");
  for (const row of [{ state: "sent" }, { state: "sending", approval_request_id: "a" }, { state: "awaiting_approval" }, { state: "new" }, {}, undefined]) {
    assert.equal(sendStatus(row), "queued", JSON.stringify(row));
  }
  for (const state of ["declined", "expired", "refused"]) assert.equal(sendStatus({ state, request_id: "r" }), state);
});
