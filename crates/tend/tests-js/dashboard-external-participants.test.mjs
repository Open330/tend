// The access dialog's External participants list: state, linked device,
// open engagements only, and which devices can still be linked.
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { GENERAL_WORK, askReason, assignmentInputs, assignmentLines, engagementLines, externalParticipantRows, linkableDevices, openableWorks, parseWork, sendStatus, standingTextState } from "../src/dashboard/web/operators-admin.mjs";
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

test("a participant says whether text-only questions go out without asking, and what can be done", () => {
  const at = Date.parse("2027-01-10T00:00:00Z");
  const show = (seconds) => new Date(seconds * 1000).toISOString().slice(0, 10);
  const setting = { enabled: true, expires_at: "2027-01-12T00:00:00Z", daily_limit: 10, used_24h: 3 };
  const row = (standing_text) => externalParticipantRows([{ ...participants[0], revoked_at: null, device: null, standing_text }], [], [], at / 1000)[0];
  assert.equal(row(undefined).standingText, null);
  for (const words of [stringsFor("en"), stringsFor("ko")]) {
    const said = words.externalStanding;
    const state = (standing, options = {}, change = {}) => standingTextState({ ...row(standing), ...change }, { canEnable: true, ...options }, words, show);
    assert.deepEqual(state(setting), { text: said.on("2027-01-12", 3, 10), on: true, canEnd: true, canSet: true });
    assert.deepEqual(state(null), { text: said.off, on: false, canEnd: false, canSet: true });
    assert.deepEqual(state({ ...setting, enabled: false }), { text: said.off, on: false, canEnd: false, canSet: true });
    // The host's clock decides: past its end by this browser's clock, one the
    // server calls on is still on and can be turned off, and the other way round.
    const past = "2001-01-09T00:00:00Z", ahead = "2999-01-09T00:00:00Z";
    assert.deepEqual(state({ ...setting, expires_at: past }), { text: said.on("2001-01-09", 3, 10), on: true, canEnd: true, canSet: true });
    assert.deepEqual(state({ ...setting, enabled: false, expires_at: ahead }), { text: said.off, on: false, canEnd: false, canSet: true });
    // Unreadable is not "off", and can still be turned off.
    assert.deepEqual(state(null, { unavailable: true }), { text: said.unavailable, on: false, canEnd: true, canSet: false });
    // The token, and a participant whose device is gone, can only turn it off.
    assert.deepEqual(state(setting, { canEnable: false }), { text: said.on("2027-01-12", 3, 10), on: true, canEnd: true, canSet: false });
    assert.deepEqual(state(setting, {}, { state: "device_removed" }), { text: said.on("2027-01-12", 3, 10), on: true, canEnd: true, canSet: false });
  }
});

test("a request says it went without asking, or why the text check asked", () => {
  const en = stringsFor("en"), ko = stringsFor("ko");
  const row = { engagement_id: "e1", created_at: 1, state: "sent", request_id: "r", approval_request_id: "a", payload: { type: "assignment", objective: "job" } };
  assert.deepEqual(assignmentLines([{ ...row, unasked: true }], "e1", en), ["job — sent without asking you"]);
  // Not on its way yet: not called sent.
  assert.deepEqual(assignmentLines([{ ...row, unasked: true, request_id: null }], "e1", en), ["job — queued, not sent yet"]);
  const waiting = { ...row, state: "awaiting_approval" };
  assert.deepEqual(assignmentLines([{ ...waiting, ask_findings: ["secret", "email"] }], "e1", en),
    ["job — waiting for your approval in Home (it looks like it has a password, key or token; an email address or account)"]);
  assert.deepEqual(assignmentLines([{ ...waiting, ask_findings: ["check_failed"] }], "e1", ko), ["job — 홈에서 승인 대기 (글을 검사하지 못함)"]);
  assert.deepEqual(assignmentLines([{ ...waiting, ask_findings: [] }], "e1", en), ["job — waiting for your approval in Home"]);
  // Refused or closed: the server's reason. The note of a `sent` row is its own.
  const refused = { ...row, state: "refused", unasked: false, note: "the engagement ended" };
  assert.match(assignmentLines([refused], "e1", en)[0], /^job — .+ \(the engagement ended\)$/);
  assert.match(assignmentLines([{ ...refused, state: "expired" }], "e1", ko)[0], /^job — .+ \(the engagement ended\)$/);
  assert.doesNotMatch(assignmentLines([{ ...refused, note: undefined }], "e1", en)[0], /\(/);
  assert.doesNotMatch(assignmentLines([{ ...refused, state: "sent" }], "e1", en)[0], /engagement ended/);
  // A kind this page does not know, even one named like an object's own.
  assert.equal(askReason(["constructor", "later_kind"], en), "it looks like it has something the text check stops");
});

test("the page names every kind the text check finds and says its limits in its own words", () => {
  const source = readFileSync(new URL("../src/external_text_check.rs", import.meta.url), "utf8");
  const limits = source.match(/pub const LIMITS: &str = "([^"]*)"/)[1].replace(/\\\n\s*/g, "");
  assert.equal(stringsFor("en").externalStanding.limits, limits);
  const kinds = [...source.matchAll(/^\s+Self::(\w+) => "([^"]*)",$/gm)];
  assert.equal(kinds.length, 11);
  const key = (name) => name.replace(/(?!^)[A-Z]/g, (c) => `_${c}`).toLowerCase();
  assert.deepEqual(stringsFor("en").externalFindingKinds, Object.fromEntries(kinds.map(([, name, label]) => [key(name), label])));
  assert.deepEqual(Object.keys(stringsFor("ko").externalFindingKinds).sort(), kinds.map(([, name]) => key(name)).sort());
});

test("the standing setting is not said to stop, hold or guarantee more than it does", () => {
  const en = stringsFor("en").externalStanding, ko = stringsFor("ko").externalStanding;
  assert.match(en.turnedOff, /identical to a request you approved/);
  assert.match(ko.turnedOff, /전에 승인한 요청과 내용이 똑같은 텍스트만 있는 질문/);
  assert.match(en.covers, /before you see it, and cannot be taken back/);
  assert.match(ko.covers, /내가 보기 전에 나가고, 나간 글은 되돌릴 수 없습니다/);
  assert.match(ko.limits, /알아내지 못합니다/);
  // Only new text this setting sends is checked.
  assert.match(en.check, /^Each new text this setting would send is checked.*identical to a request you approved before goes out without this check/);
  assert.match(ko.check, /^이 설정으로 보낼 새 글은.*전에 승인한 요청과 내용이 똑같은 텍스트만 있는 질문은 .*검사 없이 나갑니다/);
  for (const said of [en, ko]) {
    assert.doesNotMatch(Object.values(said).map(String).join(" "), /\bsafe|안전|every request|모든 요청/i);
  }
});

test("a request is called sent, or waiting for you, only when it is", () => {
  assert.equal(sendStatus({ state: "sent", request_id: "r" }), "sent");
  assert.equal(sendStatus({ state: "awaiting_approval", approval_request_id: "a" }), "awaiting_approval");
  for (const row of [{ state: "sent" }, { state: "sending", approval_request_id: "a" }, { state: "awaiting_approval" }, { state: "new" }, {}, undefined]) {
    assert.equal(sendStatus(row), "queued", JSON.stringify(row));
  }
  for (const state of ["declined", "expired", "refused"]) assert.equal(sendStatus({ state, request_id: "r" }), state);
});

test("a blank request or card id counts as missing", () => {
  for (const blank of ["", " ", "\t\n", null]) {
    assert.equal(sendStatus({ state: "sent", request_id: blank, approval_request_id: "a" }), "queued", JSON.stringify(blank));
    assert.equal(sendStatus({ state: "awaiting_approval", request_id: "r", approval_request_id: blank }), "queued", JSON.stringify(blank));
  }
});

test("a setting that is on says when its 24-hour limit is used up, and that first requests wait", () => {
  const usedUp = { en: /limit is used up.*New ones wait for you/, ko: /한도를 다 썼습니다.*새 질문은 승인을 기다립니다/ };
  const isOn = { en: /is on until SOON/, ko: /SOON까지 켜/ };
  const first = { en: /first request of each engagement always waits/, ko: /참여마다 첫 요청은 항상 승인을 기다립니다/ };
  const count = { en: (used) => `${used} of 10 used in the last 24 hours`, ko: (used) => `최근 24시간 한도 10개 중 ${used}개 사용` };
  for (const lang of ["en", "ko"]) {
    const words = stringsFor(lang);
    // Over the limit: the owner lowered it after some went out.
    for (const [used, full] of [[0, false], [9, false], [10, true], [12, true]]) {
      const standingText = { enabled: true, expires_at: "2027-01-12T00:00:00Z", daily_limit: 10, used_24h: used };
      const state = standingTextState({ state: "live", standingText }, { canEnable: true }, words, () => "SOON");
      assert.equal(state.on, true, "used up is still on");
      assert.equal(state.canEnd, true);
      assert.match(state.text, isOn[lang]);
      assert.match(state.text, first[lang]);
      assert.ok(state.text.includes(count[lang](used)), state.text);
      assert.equal(usedUp[lang].test(state.text), full, state.text);
    }
  }
});

test("the assignment help opens with the first-request rule, then tells repeated text from new text", () => {
  const en = stringsFor("en").externalAskHelp, ko = stringsFor("ko").externalAskHelp;
  assert.match(en, /^The first request of each engagement always needs your approval\. After that, /);
  assert.match(en, /identical to one you approved in the same engagement can go out without asking\./);
  assert.match(en, /New text can do so only while [^.]* is on for the participant, its 24-hour limit is not used up and the text check finds nothing\./);
  assert.match(en, /a file or a repository link always needs your approval\./);
  assert.match(ko, /^새 연결의 첫 요청은 항상 승인이 필요합니다\. 같은 참가자라도 참여를 새로 열면 마찬가지입니다\. 그 뒤에는 /);
  assert.match(ko, /같은 참여에서 승인한 요청과 내용이 똑같은 텍스트만 있는 질문은 묻지 않고 나갈 수 있습니다\./);
  assert.match(ko, /새로 쓴 글은 [^.]*켜져 있고, 24시간 한도가 남아 있으며, 글 검사에 걸리는 것이 없을 때만 묻지 않고 나갈 수 있습니다\./);
  assert.match(ko, /파일이나 저장소 링크가 있는 요청은 항상 승인이 필요합니다\./);
  // Never again "each new request waits" beside "it can go out at once".
  assert.doesNotMatch(en, /Each request with new content waits/);
  assert.doesNotMatch(ko, /내용이 새로운 요청은|그래도/);
  for (const said of [en, ko]) assert.doesNotMatch(said, /[:;]/);
});

test("mailbox progress and sender read status follow actual sends only", () => {
  const row = { engagement_id: "e", payload: { type: "assignment", objective: "job" }, state: "sent", request_id: "r" };
  for (const words of [stringsFor("en"), stringsFor("ko")]) {
    const line = (fields) => assignmentLines([{ ...row, ...fields }], "e", words)[0];
    for (const status of ["queued", "claimed", "completed", "blocked", "declined", "failed", "expired", "cancelled"]) {
      assert.ok(words.externalMailbox[status]);
      assert.equal(line({ mailbox_status: status }), `job — ${words.externalSendStates.sent} · ${words.externalMailbox[status]}`);
    }
    const reply = { unasked: true, mailbox_status: "completed", reply_received: true, reply_read: false };
    const received = `job — ${words.externalUnasked} · ${words.externalMailbox.completed} · ${words.externalReplyReceived}`;
    assert.equal(line(reply), `${received} · ${words.externalReplyUnread}`);
    assert.equal(line({ ...reply, reply_read: true }), `${received} · ${words.externalReplyRead}`);
    assert.equal(line({ ...reply, request_id: null }), `job — ${words.externalSendStates.queued}`);
    assert.equal(line({ mailbox_status: "constructor", reply_read: true }), `job — ${words.externalSendStates.sent}`);
  }
});
