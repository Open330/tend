// Home's board, as Tend for Mac lays it out (FleetHome.swift,
// FleetHomeView.swift): three lanes, Your turn / In progress / Finished,
// each grouped by project, built from the decision queue (/api/decisions),
// what was decided (/api/decisions/history) and every host's agents
// (/api/fleet). Pure: no DOM, no clock of its own, no language; the page
// turns keys into words. Everything here is data an agent wrote and is
// rendered with textContent only.
//
// Unit rule (phase 1): one agent is one unit with one stage, which is how
// the Mac draws an agent that no Work owns. Work grouping (several agents
// and stages in one unit, helper folding) waits for the daemon-side board
// (docs/proposals/WEB_HOME.md, phase 2), so it is written once for every
// client instead of a second time here.

import { checksOf, decidedCard, isSystemAsk, safeHref } from "./needs-model.mjs";


export const FINISHED_WINDOW_MS = 24 * 60 * 60 * 1000;
/// tendd's STALE_FINISH. Finished units idle longer than a day, this
/// included, fold into one "Earlier" row (C1-A); kept for the age mark.
export const STALE_WINDOW_MS = 7 * 24 * 60 * 60 * 1000;

/// An agent's last turn: its last prompt or response, whichever is later,
/// else its start. Not `state_entered_at`, which hooks reset on agents
/// idle for days (tendd's `turn_time`).
export function lastTurn(agent) {
  const turn = Math.max(instant(agent.last_prompt_at) || 0, instant(agent.last_response_at) || 0);
  return turn || instant(agent.started_at) || instant(agent.state_entered_at || agent.last_activity_at) || 0;
}
export const LANES = ["needsYou", "running", "finished"];
const RUNNING = new Set(["working", "starting"]);
const WAITING = new Set(["waiting_input", "waiting_choice"]);
/// tendd's own asks group last, under their own heading.
export const TEND_PROJECT = "\u0000tend";

/// A registry row with no pane: a headless run (a script or bridge driving
/// an agent CLI without a terminal) whose hooks still reach tendd. The TUIs
/// hide these by default (`[watch] hide_paneless`), and so does the board.
export function isPaneless(agent) {
  return !agent?.pane;
}

/// An agent needs the operator when it waits on input or a choice, or failed.
export function needsAttention(agent) {
  return WAITING.has(agent?.state) || agent?.state === "error";
}

function firstLine(text) {
  return String(text || "").split("\n").find((line) => line.trim())?.trim() || "";
}

export function repoOf(cwd) {
  const parts = String(cwd || "").split(/[\\/]/).filter(Boolean);
  return parts.length ? parts[parts.length - 1] : "";
}

function instant(iso) {
  const at = Date.parse(iso || "");
  return Number.isFinite(at) ? at : 0;
}

/// FNV-1a of the alias, modulo the eight identity gradients (TendTheme).
export function hostHue(alias) {
  let hash = 0x811c9dc5;
  for (const byte of new TextEncoder().encode(String(alias || ""))) {
    hash ^= byte;
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash % 8;
}

function hostsOf(fleet) {
  return Array.isArray(fleet?.hosts) ? fleet.hosts : [];
}

/// A host's live agents, each with `project_path`: its pane's current path
/// first, then its recorded cwd, as the Mac's projection takes the repo
/// (FleetBoard.work(for:)). `cwd` stays what the agent recorded, which is
/// what a question's asker is grouped by (FleetDecisions.attachAskers).
function agentsOf(host) {
  const agents = Array.isArray(host?.remote?.agents) ? host.remote.agents : [];
  const panes = Array.isArray(host?.remote?.panes) ? host.remote.panes : [];
  const byPane = new Map(panes.map((pane) => [`${pane.socket || ""}\u0000${pane.pane_id}`, pane]));
  return agents
    .filter((agent) => !isPaneless(agent) && agent.state !== "stopped")
    .map((agent) => {
      const pane = byPane.get(`${agent.tmux_socket || ""}\u0000${agent.pane}`);
      return { ...agent, project_path: pane?.current_path || agent.cwd || null,
        project_workspace: pane?.work_id && pane.workspace_id || null };
    });
}

/// Which product an agent is, for its mark: the logos Tend for Mac ships.
export function productOf(kind) {
  const k = String(kind || "").toLowerCase();
  if (k.startsWith("claude")) return "claude";
  if (k.startsWith("codex") || k.startsWith("openai")) return "openai";
  return null;
}

/// A prompt as a card title (FleetBoard.promptTitle): tend's delivery
/// notices and Claude's background-task blocks read as what they are.
export function promptTitle(prompt) {
  const text = String(prompt || "").trimStart();
  if (!text) return "";
  if (text.startsWith("<task-notification>")) {
    const summary = text.match(/<summary>([\s\S]*?)<\/summary>/);
    const line = summary ? firstLine(summary[1]) : "";
    return line ? `⟳ ${line}` : { key: "backgroundTask" };
  }
  if (!text.startsWith("[tend:") || !text.includes("]")) return firstLine(text);
  const rest = text.slice(text.indexOf("]") + 1).trim();
  const line = rest.split("\n")[0];
  const reply = line.match(/(?:Completed )?reply from (\S+)/i);
  if (reply) return { key: "replyReady", who: reply[1] };
  return firstLine(line.split(".")[0]);
}

/// The title the Mac gives an agent on its own: its AI title, else its
/// prompt as a title, else "<kind> on <host>".
function agentTitle(agent, host) {
  return firstLine(agent.ai_title) || promptTitle(agent.last_prompt) || { key: "kindOnHost", kind: kindName(agent.kind), host: host.alias };
}

/// What the agent is doing or did last (FleetBoard.statusLine).
function statusLine(agent) {
  const line = firstLine(agent.recap) || firstLine(agent.last_response);
  return line ? { text: line } : { key: "state", state: agent.state };
}

export function kindName(kind) {
  const k = String(kind || "agent");
  return k === "claude_code" ? "claude" : k;
}

/// Index of agents by session id and by host+pane, so a question or a
/// waiting agent from the queue finds its repo and title.
function agentIndex(fleet) {
  const bySession = new Map();
  const byPane = new Map();
  for (const host of hostsOf(fleet)) {
    for (const agent of agentsOf(host)) {
      const entry = { agent, host };
      if (agent.agent_session_id) bySession.set(`${host.alias}\u0000${agent.agent_session_id}`, entry);
      if (agent.pane) byPane.set(`${host.alias}\u0000${agent.tmux_socket || ""}\u0000${agent.pane}`, entry);
      if (agent.pane) byPane.set(`${host.alias}\u0000\u0000${agent.pane}`, entry);
    }
  }
  return { bySession, byPane };
}

function findAgent(index, host, sessionId, pane, socket) {
  return (
    (sessionId && index.bySession.get(`${host}\u0000${sessionId}`)) ||
    (pane && index.byPane.get(`${host}\u0000${socket || ""}\u0000${pane}`)) ||
    (pane && index.byPane.get(`${host}\u0000\u0000${pane}`)) ||
    null
  );
}

/// An evidence item as a chip: icon, text, and a link only for http(s).
export function evidenceChip(item) {
  switch (item?.kind) {
    case "pull_request": {
      const match = String(item.url || "").match(/github\.com\/([^/]+\/[^/]+)\/pull\/(\d+)/);
      return { icon: "pr", text: match ? `${match[1]}#${match[2]}` : String(item.url || ""), href: safeHref(item.url) };
    }
    case "commit":
      return { icon: "commit", text: String(item.sha || "").slice(0, 7) + (item.repo ? ` ${repoOf(item.repo)}` : "") };
    case "diff":
      return { icon: "diff", text: String(item.range || "") };
    case "test":
      return {
        icon: item.passed === true ? "test-pass" : item.passed === false ? "test-fail" : "test",
        text: String(item.command || ""),
        tone: item.passed === true ? "pass" : item.passed === false ? "fail" : "",
      };
    case "path":
      return { icon: "doc", text: repoOf(item.path) || String(item.path || "") };
    default:
      return null;
  }
}

function decisionFields(decision, verification, anchor) {
  const checks = checksOf(verification);
  const evidence = Array.isArray(decision?.evidence) ? decision.evidence : [];
  // Older reviews can carry a PR link as an anchor instead of typed evidence.
  const anchorURL = typeof anchor === "string" ? safeHref(anchor.trim().replace(/^pr\s*:\s*/, "")) : null;
  const withAnchor = anchorURL && !evidence.some((item) => item?.kind === "pull_request" && safeHref(item.url) === anchorURL)
    ? [...evidence, { kind: "pull_request", url: anchorURL }]
    : evidence;
  return {
    checks,
    options: Array.isArray(decision?.options) ? decision.options.map(String) : [],
    recommendation: decision?.recommendation ? String(decision.recommendation) : null,
    evidence: withAnchor
      .filter((item) => !(checks && item?.kind === "test" && item.verified === true))
      .map(evidenceChip)
      .filter(Boolean),
  };
}

/// Why a question can no longer be answered (`subject_check_v1`):
/// `ended`, `replaced`, `pane_gone` or `agent_exited`, and since when.
/// Null for a live question, and for anything an older daemon sends.
export function unanswerableOf(item) {
  const u = item?.unanswerable;
  if (!u || typeof u !== "object" || !u.episode) return null;
  return { cause: String(u.cause || ""), episode: String(u.episode), since: u.since || null, pane: u.pane || null };
}

/// A question or a result to review: the Mac's decision card.
/** tendd's "did not start" items (`start_failed_card_v1`). */
const START_FAILED_SESSION = "tend:start-failed";

function decisionUnit(item, host, index) {
  const remote = !host.local;
  const control = host.control !== false;
  if (item.kind === "human_request") {
    const system = isSystemAsk(item);
    const startRecovery = item.from_session_id === START_FAILED_SESSION;
    const found = findAgent(index, host.alias, item.from_session_id, item.from_pane, null);
    const needed = item.decision?.needed ? String(item.decision.needed) : "";
    return {
      type: "decision",
      decision: "question",
      lane: "needsYou",
      id: item.request_id,
      host: host.alias,
      ...(host.node_id ? { hostNode: host.node_id } : {}),
      remote,
      actionable: !remote || (control && (!startRecovery || host.recovers_starts === true)),
      startRecovery,
      system,
      // Declared information (`attention: "fyi"`): listed apart, outside
      // Your turn and its number, cleared with Seen. Absent: a decision.
      fyi: item.attention === "fyi",
      asker: item.from_alias ? `@${item.from_alias}` : item.from_pane || (system ? "tend" : null),
      // tendd names nobody: the page says "an agent" in its language.
      askerMissing: !item.from_alias && !item.from_pane && !system,
      action: item.action || null,
      approvalDashboard: remote ? host.approval_dashboard || null : null,
      // The host takes an explicit approval from a paired device with
      // operate access as the owner's verified decision.
      ownerApprovals: remote && host.owner_approvals === true,
      title: needed || String(item.body || ""),
      detail: needed ? String(item.body || "") : "",
      since: item.created_at || null,
      project: system ? TEND_PROJECT : (item.work_id && item.workspace_id) || found?.agent?.project_workspace || repoOf(found?.agent?.cwd),
      pane: remote ? null : item.from_pane || null,
      socket: remote ? null : found?.agent?.tmux_socket || null,
      agentKind: found?.agent?.kind || null,
      unanswerable: unanswerableOf(item),
      // Keep and Close all, here or on a Fleet host whose section says it
      // takes them (docs/proposals/FLEET_UNANSWERABLE.md).
      // What the task page matches it by (taskDecisions in home.mjs).
      askerSession: item.from_session_id || null,
      work: item.work_id ? { workspace: item.workspace_id || null, work: String(item.work_id) } : null,
      keepable: host.subject_check === true,
      closable: host.close_unanswerable === true,
      // Sent back with the answer (`decision_submission_v1`).
      generation: Number.isInteger(item.generation) ? item.generation : null,
      updates: Array.isArray(item.updates) ? item.updates.filter((u) => u && typeof u.body === "string") : [],
      ...decisionFields(item.decision, null),
    };
  }
  if (item.kind === "review") {
    const target = item.target || {};
    const found = target.kind === "session" ? findAgent(index, host.alias, target.session_id, null, null) : null;
    const needed = item.decision?.needed ? String(item.decision.needed) : "";
    return {
      type: "decision",
      decision: "review",
      patchIncomplete: item.patch_incomplete || null,
      lane: "needsYou",
      id: item.id,
      host: host.alias,
      ...(host.node_id ? { hostNode: host.node_id } : {}),
      remote,
      actionable: !remote || (control && host.decides_reviews === true),
      system: false,
      asker: target.alias || (target.kind === "work" ? `${target.workspace}/${target.work}` : found ? kindName(found.agent.kind) : ""),
      title: needed || String(item.summary || ""),
      detail: needed ? String(item.summary || "") : "",
      since: item.requested_at || null,
      project: (target.kind === "work" && target.workspace) || found?.agent?.project_workspace || repoOf(found?.agent?.cwd),
      generation: Number.isInteger(item.generation) ? item.generation : null,
      askerSession: target.session_id || null,
      work: target.work ? { workspace: target.workspace || null, work: String(target.work) } : null,
      // Another host's diff is read only under control mode.
      control,
      ...decisionFields(item.decision, item.verification, item.anchor),
    };
  }
  return null;
}

/// One agent as a one-stage unit.
function agentUnit(agent, host, lane, overrides = {}) {
  const stage = lane === "needsYou" ? "needsYou" : lane === "running" ? "running" : "done";
  return {
    type: "work",
    lane,
    id: `${host.alias}:${agent.agent_session_id || agent.pane || ""}`,
    host: host.alias,
    remote: !host.local,
    title: agentTitle(agent, host),
    headline: statusLine(agent),
    stages: [{ name: kindName(agent.kind), state: stage }],
    agentKind: agent.kind || null,
    product: productOf(agent.kind),
    project: agent.project_workspace || repoOf(agent.project_path || agent.cwd),
    since: agent.state_entered_at || agent.last_activity_at || null,
    pane: agent.pane || null,
    socket: agent.tmux_socket || null,
    agents: [{ kind: agent.kind, name: kindName(agent.kind), product: productOf(agent.kind), state: agent.state, host: host.alias, pane: host.local ? agent.pane || null : null, socket: host.local ? agent.tmux_socket || null : null, session: agent.agent_session_id || null, targetPane: agent.pane || null, targetSocket: agent.tmux_socket || null, since: agent.state_entered_at || null, owner: `${kindName(agent.kind)} · ${host.alias}`, remote: !host.local, status: agent.awaiting_reply ? { key: "status", status: "asked" } : null }],
    ...overrides,
  };
}

/// A waiting agent from the queue (it stopped on a question in its pane).
function waitingUnit(item, host, index) {
  const found = findAgent(index, host.alias, item.session_id, item.pane, item.tmux_socket);
  const agent = found?.agent || { kind: item.agent_kind, pane: item.pane, tmux_socket: item.tmux_socket, state: item.state, agent_session_id: item.session_id };
  const message = firstLine(item.message);
  return agentUnit(agent, host, "needsYou", {
    id: `${host.alias}:${item.session_id || item.pane || ""}`,
    headline: message ? { text: String(item.message) } : { key: item.state === "waiting_choice" ? "genericChoice" : "genericAsk" },
    since: item.since || agent.state_entered_at || null,
    pane: host.local ? item.pane || agent.pane || null : null,
    socket: host.local ? item.tmux_socket || agent.tmux_socket || null : null,
    providerApprovals: host.local ? item.provider_approvals || [] : [],
    hasProviderApproval: Boolean(item.provider_approvals?.length),
    waiting: item.state || null,
    remote: !host.local,
  });
}

/// The task an accepted result closed, as `{workspace, work}`; null for
/// anything else.
export function taskOf(item) {
  if (item?.kind !== "review" || item.work_close?.state !== "done") return null;
  const target = item.target || {};
  if (target.kind !== "work" || !target.workspace || !target.work) return null;
  return { workspace: String(target.workspace), work: String(target.work) };
}

/// A verified owner as the host recorded it (`verified_owner` on a
/// request, `verified_by` on a decision): the paired device and the Fleet
/// hub that vouched for it, or null.
export function verifiedSender(value) {
  if (!value || typeof value.device !== "string" || !value.device) return null;
  return { device: value.device, hub: String(value.hub || value.hub_node_id || ""), hubNode: String(value.hub_node_id || "") };
}

/// A decision already made, shown in Finished.
function decidedUnit(item, host, now) {
  const card = decidedCard(item, now);
  if (!card) return null;
  if (item.kind === "closed_by_tend") {
    // tend closed one of its own items, with why (`?closures=true`).
    return {
      type: "decided",
      lane: "finished",
      id: `${item.kind}:${card.id}`,
      host: host.alias,
      remote: host.local !== true,
      decision: "question",
      title: item.decision?.needed ? String(item.decision.needed) : String(card.title || ""),
      outcome: "closedByTend",
      reason: String(item.reason || ""),
      reasonText: String(item.reason_text || item.reason || ""),
      subjectGone: item.subject_gone ? String(item.subject_gone) : null,
      note: "",
      by: null,
      since: item.closed_at || null,
      project: "",
    };
  }
  const disposition = item.kind === "review" ? item.disposition || {} : null;
  const homeKey = typeof item.idempotency_key === "string" ? item.idempotency_key : "";
  const olderReviewed = disposition?.kind === "withdrawn" && disposition.note === "Marked reviewed in Older.";
  const homeOutcome = homeKey.startsWith("home:") || olderReviewed ? "reviewed"
    : homeKey.startsWith("home-sendback:") ? "feedbackSent"
    : homeKey.startsWith("home-answer:") ? "answered" : null;
  const outcome = item.kind === "review" ? homeOutcome || disposition.kind || "decided" : item.status === "completed" ? "answered" : item.status || "answered";
  return {
    type: "decided",
    lane: "finished",
    id: `${item.kind}:${card.id}`,
    host: host.alias,
    remote: host.local !== true,
    decision: item.kind === "review" ? "review" : "question",
    title: item.decision?.needed ? String(item.decision.needed) : String(card.title || ""),
    outcome,
    note: item.kind === "review" ? firstLine(disposition.note) : firstLine(item.answer),
    by: disposition?.by?.label || null,
    since: (item.kind === "review" ? disposition.at : item.answered_at) || null,
    project: item.target?.workspace || item.workspace_id || "",
    // An accepted result that closed its task (`work_accept_done_v1`):
    // the task, for Create PR and Clean up; or why the task stayed open.
    task: taskOf(item),
    canFinishTask: host.local === true || host.can_finish_tasks === true,
    taskLeftOpen: item.kind === "review" && item.work_close?.state === "left_open" ? String(item.work_close.reason || "") : null,
    // A person closed it from Can't be answered: why (the asker's cause).
    closure: item.kind === "human_answer" && item.closure ? { cause: String(item.closure.cause || ""), surface: item.closure.surface || null, by: item.closure.by || "person" } : null,
    // Decided by the owner's paired device and verified by its host
    // (`docs/design/paired-device-provenance.md`).
    verified: item.kind === "human_answer" ? verifiedSender(item.verified_by) : null,
  };
}

/// Your turn's folded group, **Can't be answered**: questions whose asker
/// is gone (`subject_check_v1`), out of Your turn and its count. The count
/// is the hosts' exact `unanswerable_count` (their lists may be cut), never
/// less than what is listed; under a project filter only what is listed
/// can be counted. Close all offers exactly the listed pairs, one host at a
/// time, on each host that allows it (`close_unanswerable`); a host whose
/// folded questions cannot be kept or closed from here says why.
export function cantAnswerGroup(units, sections = [], filter = {}) {
  const listed = units.filter((u) => u.unanswerable);
  let count = listed.length;
  if (!filter.project) {
    // Each host's floor: its exact count, never less than it lists
    // (apps/shared/Design/COUNTS.md); summed, never maxed over the sum.
    count = 0;
    const aliases = new Set([...listed.map((u) => u.host), ...sections.map((s) => s.alias)]);
    for (const alias of aliases) {
      if (filter.host && alias !== filter.host) continue;
      const shown = listed.filter((u) => u.host === alias).length;
      const section = sections.find((s) => s.alias === alias);
      const exact = Number(section?.queue?.unanswerable_count ?? section?.unanswerable_count);
      count += Number.isFinite(exact) ? Math.max(shown, exact) : shown;
    }
  }
  const hosts = [...new Set(listed.map((u) => u.host))];
  const closeAll = [];
  const notes = [];
  for (const host of hosts) {
    const theirs = listed.filter((u) => u.host === host);
    const remote = theirs.some((u) => u.remote);
    const closable = theirs.filter((u) => u.closable && u.actionable !== false);
    if (closable.length) closeAll.push({ host, remote, count: closable.length, payload: closeAllPayload(closable) });
    if (!remote) continue;
    const section = sections.find((s) => s.alias === host) || {};
    const reason = cantAnswerReason(section);
    if (reason) notes.push({ host, reason });
  }
  return { count, units: listed, remote: listed.some((u) => u.remote), closeAll, notes };
}

/// Why another host's folded questions cannot be kept, or closed, from
/// here: an observe-only host, a relay that needs an upgrade, or Close all
/// turned off on that host. `null` when both work.
export function cantAnswerReason(section) {
  if (section.control === false) return "observeOnly";
  if (section.subject_check !== true) return "upgrade";
  if (section.close_unanswerable !== true) return "closeOff";
  return null;
}

/// `POST /api/decisions/keep`: this question, in this episode, back in
/// Your turn.
export function keepPayload(unit) {
  const payload = { request_id: unit.id, episode: unit.unanswerable.episode };
  return unit.remote ? { ...payload, host: unit.host } : payload;
}

/// `POST /api/decisions/seen`: this FYI seen, with its host when it is
/// another one.
export function seenPayload(unit) {
  const payload = { request_id: unit.id };
  return unit.remote ? { ...payload, host: unit.host } : payload;
}

/// The FYI group below Your turn's decisions: its own number, never the
/// badge's. `given` is tendd's unfiltered count when it sends one.
function fyiGroup(units, filter, given) {
  const filtered = Boolean(filter.host || filter.project);
  const count = !filtered && Number.isInteger(given) ? Math.max(given, units.length) : units.length;
  return { count, units };
}

/// `POST /api/decisions/close-unanswerable`: exactly these pairs.
export function closeAllPayload(units) {
  const payload = { items: units.map((u) => ({ request_id: u.id, episode: u.unanswerable.episode })), by_label: "web" };
  const remote = units.find((u) => u.remote);
  return remote ? { ...payload, host: remote.host } : payload;
}

function ordered(hosts) {
  return [...hosts].sort(
    (a, b) => Number(Boolean(b.local)) - Number(Boolean(a.local)) || String(a.alias || "").localeCompare(String(b.alias || "")),
  );
}

/// Groups a lane's units by project, the way the Mac does (FleetBoard
/// .byProject): a project sits where its first unit is, so the lane's own
/// order (the longest wait, the latest change) still decides which comes
/// first; units without one form "No project"; tend's own asks come last.
export function groupByProject(units) {
  const groups = new Map();
  for (const unit of units) {
    const key = unit.projectID || unit.project || "";
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(unit);
  }
  const all = [...groups.entries()].map(([projectID, list]) => ({ project: list[0].project || "", projectID, units: list }));
  return [...all.filter((g) => g.project !== TEND_PROJECT), ...all.filter((g) => g.project === TEND_PROJECT)];
}

/// The whole board. `filter` narrows to one host and/or one project.
export function buildBoard({ decisions = null, history = null, fleet = null, now = Date.now(), filter = {}, window = FINISHED_WINDOW_MS } = {}) {
  const index = agentIndex(fleet);
  const lanes = { needsYou: [], running: [], finished: [] };
  const notes = { needsYou: [], running: [], finished: [] };
  const turnTargeting = decisions?.person_targeting === true;
  const mine = Boolean(turnTargeting && filter.mine);
  const waiting = [];
  const queueHosts = Array.isArray(decisions?.hosts) ? decisions.hosts : [];

  for (const host of ordered(queueHosts)) {
    for (const item of host.queue?.items || []) {
      const unit = item?.kind === "agent_waiting" ? waitingUnit(item, host, index) : decisionUnit(item, host, index);
      if (!unit) continue;
      unit.mine = item.mine === true;
      const recheck = item.waiting_on_you?.recheck_at;
      const deadline = instant(item.decision?.deadline);
      if (!unit.unanswerable && instant(recheck) > now && (!deadline || deadline > now)) {
        waiting.push({ ...unit, waitingOutside: true, recheckAt: recheck });
      } else {
        lanes.needsYou.push(unit);
      }
    }
    if (host.queue?.truncated) notes.needsYou.push({ key: "more", host: host.alias });
    for (const source of host.unavailable || []) notes.needsYou.push({ key: "unavailable", host: host.alias, what: source });
    if (!host.local && host.control === false) notes.needsYou.push({ key: "observeOnly", host: host.alias });
  }

  // Agents the queue already lists as waiting are not also "in progress".
  const waitingIds = new Set(lanes.needsYou.filter((u) => u.type === "work").map((u) => u.id));
  for (const host of ordered(hostsOf(fleet))) {
    for (const agent of agentsOf(host)) {
      const id = `${host.alias}:${agent.agent_session_id || agent.pane || ""}`;
      if (waitingIds.has(id)) continue;
      if (RUNNING.has(agent.state) && !needsAttention(agent) && agent.awaiting_reply == null) {
        lanes.running.push(agentUnit(agent, host, "running"));
      } else if (agent.state === "idle" && agent.awaiting_reply == null && (agent.last_response || agent.last_prompt)) {
        const at = lastTurn(agent);
        if (at && now - at <= window && at - now <= 60_000) lanes.finished.push(agentUnit(agent, host, "finished"));
        else if (at && now - at > window) lanes.finished.push({ ...agentUnit(agent, host, "finished"), older: true });
      }
    }
    if (!host.local && host.state && host.state !== "online") {
      notes.running.push({ key: "hostState", host: host.alias, state: host.state, error: host.error || null });
    }
  }

  for (const host of ordered(Array.isArray(history?.hosts) ? history.hosts : [])) {
    for (const item of host.history?.items || []) {
      const unit = decidedUnit(item, host, now);
      if (!unit) continue;
      const at = instant(unit.since);
      if (at && now - at > window) unit.older = true;
      lanes.finished.push(unit);
    }
  }

  // FYIs leave Your turn: their own group, oldest first.
  const fyi = lanes.needsYou.filter((u) => u.fyi);
  lanes.needsYou = lanes.needsYou.filter((u) => !u.fyi);
  fyi.sort((a, b) => instant(a.since) - instant(b.since));
  // Your turn: the longest wait first; a decision before a unit on a tie.
  lanes.needsYou.sort((a, b) => instant(a.since) - instant(b.since) || (a.type === "decision" ? -1 : 1) - (b.type === "decision" ? -1 : 1));
  lanes.running.sort((a, b) => instant(b.since) - instant(a.since));
  lanes.finished.sort((a, b) => instant(b.since) - instant(a.since));

  const projects = [...new Set([...LANES.flatMap((lane) => lanes[lane]), ...waiting].map((u) => u.project).filter((p) => p && p !== TEND_PROJECT))].sort();
  const keep = (unit) => (!filter.host || unit.host === filter.host) && (!filter.project || unit.project === filter.project);
  const result = {};
  for (const lane of LANES) {
    const all = lanes[lane].filter((unit) => keep(unit) && (lane !== "needsYou" || !mine || unit.mine));
    const visible = all.filter((u) => !u.unanswerable);
    // apps/shared/Design/COUNTS.md: decided history never counts, and
    // Finished's header counts only its main list; its folds count their own.
    const counted = visible.filter((u) => u.type !== "decided" && (lane !== "finished" || !u.older));
    result[lane] = {
      count: counted.length,
      groups: groupByProject(visible.filter((u) => !u.older)),
      // One "Earlier" row: every unit idle over a day.
      older: visible.filter((u) => u.older && u.type !== "decided"),
      olderDecided: visible.filter((u) => u.older && u.type === "decided"),
      notes: notes[lane],
    };
    if (lane === "needsYou") {
      result[lane].waiting = waiting.filter((unit) => keep(unit) && (!mine || unit.mine));
      result[lane].cantAnswer = cantAnswerGroup(all, mine ? [] : queueHosts, filter);
      result[lane].fyi = fyiGroup(fyi.filter((unit) => keep(unit) && (!mine || unit.mine)), filter, null);
    }
    if (lane === "finished") result[lane].earlier = result[lane].older.length;
  }
  const filtered = Boolean(filter.host || filter.project);
  if (filtered) {
    for (const lane of LANES) {
      result[lane].total = lanes[lane].filter((u) => !u.unanswerable && u.type !== "decided" && (lane !== "finished" || !u.older)).length;
    }
  }
  return {
    lanes: result,
    turnTargeting,
    allTurn: lanes.needsYou.filter((u) => !u.unanswerable).length,
    yourTurn: lanes.needsYou.filter((u) => !u.unanswerable && (!mine || u.mine)).length,
    partial: LANES.some((lane) => notes[lane].some((note) => note.key === "more" || note.key === "unavailable")),
    projects,
    hosts: hostList(fleet, decisions),
    agentCount: hostsOf(fleet).reduce((sum, host) => sum + agentsOf(host).length, 0),
    empty: LANES.every((lane) => lanes[lane].length === 0) && !fyi.length && !waiting.length,
  };
}

/// Every host the page knows, for the Hosts button and its popover.
export function hostList(fleet, decisions) {
  const seen = new Map();
  for (const host of hostsOf(fleet)) {
    seen.set(host.alias, { alias: host.alias, local: Boolean(host.local), state: host.local ? "online" : host.state || "unknown", error: host.error || null, hue: hostHue(host.alias) });
  }
  for (const host of Array.isArray(decisions?.hosts) ? decisions.hosts : []) {
    if (!seen.has(host.alias)) seen.set(host.alias, { alias: host.alias, local: Boolean(host.local), state: "online", error: null, hue: hostHue(host.alias) });
  }
  return ordered([...seen.values()]);
}

/// Which lane a decision ends up in once decided: none (it leaves the queue).
export function laneCounts(board) {
  return Object.fromEntries(LANES.map((lane) => [lane, board.lanes[lane].count]));
}

// ---- The daemon's board (GET /api/home) ---------------------------------
//
// tendd computes the board once for every client (crates/tend/src/
// home_board.rs, Tend for Mac's FleetBoard rules: Work units with stages,
// helpers folded, usage-cap coverage, reviewed marks). This turns it into
// the shape the page draws; `buildBoard` above stays the fallback for a
// daemon without the read or a proxy that does not forward it.

const STAGE = { needs_you: "needsYou", running: "running", done: "done", waiting: "waiting" };
const LANE = { needs_you: "needsYou", running: "running", finished: "finished" };
const SERVER_COUNT = { needsYou: "your_turn", running: "in_progress", finished: "finished" };

function serverAgent(ref) {
  return {
    kind: ref?.kind || null,
    name: ref?.name || null,
    product: productOf(ref?.kind),
    state: ref?.state || null,
    status: ref?.status || null,
    owner: ref?.owner || null,
    host: ref?.host || null,
    session: ref?.session_id || null,
    since: ref?.state_entered_at || null,
    needsAttention: ref?.needs_attention === true,
    pane: ref?.local ? ref?.pane || null : null,
    socket: ref?.local ? ref?.socket || null : null,
    targetPane: ref?.pane || null,
    targetSocket: ref?.socket || null,
    remote: !ref?.local,
  };
}

function serverUnit(item) {
  // The daemon's focus, null included: a blocked stage nobody is on has
  // no agent to answer, and no other agent stands in for it.
  const focus = item.focus || null;
  const lane = LANE[item.lane] || "running";
  return {
    type: "work",
    lane,
    id: item.id,
    source: item.source || null,
    runs: Array.isArray(item.runs) ? item.runs : [],
    triage: item.triage,
    stale: item.stale === true,
    staleClose: item.stale_close === true,
    snoozeWake: item.snooze_wake?.reason,
    laterID: item.authority || item.id,
    laterRevision: item.later_revision,
    mine: item.mine === true,
    focus: focus ? serverAgent(focus) : null,
    host: focus?.host || item.host_aliases?.[0] || item.agents?.[0]?.host || "",
    hosts: item.host_aliases || [],
    remote: focus ? !focus.local : !(item.agents || []).some((a) => a.local),
    title: item.title,
    headline: item.headline,
    providerApprovals: item.provider_approvals || [],
    hasProviderApproval: item.has_provider_approval === true || Boolean(item.scoped_waiting?.provider_approvals?.length),
    stages: (item.stages || []).map((stage) => ({ name: stage.name, owner: stage.owner, state: STAGE[stage.state] || "waiting", kind: stage.kind })),
    agentKind: focus?.kind || null,
    product: productOf(item.agent_kinds?.[0] || focus?.kind),
    products: [...new Set((item.agent_kinds || []).map(productOf).filter(Boolean))],
    project: item.project || item.source?.workspace || item.repo || "",
    projectID: item.project_id,
    since: item.shown_time || item.since || null,
    pane: focus?.local ? focus.pane || null : null,
    socket: focus?.local ? focus.socket || null : null,
    agents: (item.agents || []).map(serverAgent),
    helpers: (item.helpers || []).map(serverAgent),
    handledLimit: item.handled_limit === true,
    // An agent of it goes on by itself when its background work finishes;
    // not said again under a headline that is only that status.
    inBackground: lane !== "needsYou" && item.headline?.status !== "background" && (item.agents || []).some((a) => a.status?.status === "background"),
    orphanHelper: item.orphan_helper === true,
    probableHelper: item.probable_helper === true,
    emptySession: item.empty_session === true,
    recent: item.recent !== false,
    // recent, older or stale by the last turn; an older tendd sends only
    // `recent`.
    ageGroup: item.age_group || (item.recent === false ? "older" : "recent"),
    reviewed: item.reviewed === true,
    reviewKey: item.review_key || null,
    requestedByPerson: item.requested_by_person === true,
    // What Review shows: what was asked and what came back (FleetReviewDetail).
    review: item.review ? { asked: item.review.asked || null, result: item.review.result || null, resultCut: item.review.result_truncated === true } : null,
  };
}

function serverDecision(item, sections) {
  const section = sections.find((s) => s.alias === item.host) || {};
  const host = {
    alias: item.host,
    node_id: section.node_id,
    local: item.local === true,
    control: section.control !== false,
    decides_reviews: section.decides_reviews === true,
    approval_dashboard: section.approval_dashboard,
    owner_approvals: section.owner_approvals === true,
    subject_check: section.subject_check === true,
    close_unanswerable: section.close_unanswerable === true,
  };
  const unit = decisionUnit(item.entry || {}, host, agentIndex(null));
  if (!unit) return null;
  // The asker as the daemon found it: its pane on its own socket.
  const asker = item.asker && item.asker.local ? { pane: item.asker.pane || unit.pane, socket: item.asker.socket || null } : null;
  return {
    ...unit,
    canWaitOutside: item.entry?.can_wait_outside === true,
    recheckAt: item.entry?.waiting_on_you?.recheck_at,
    triage: item.triage,
    stale: item.stale === true,
    staleClose: item.stale_close === true,
    snoozeWake: item.snooze_wake?.reason,
    laterID: item.authority || item.id,
    laterRevision: item.later_revision,
    older: item.older === true,
    mine: item.mine === true,
    overdue: item.overdue === true,
    project: item.system ? TEND_PROJECT : item.project || unit.project || item.repo || "",
    projectID: item.system ? TEND_PROJECT : item.project_id,
    actionable: item.actionable !== false,
    system: item.system === true,
    pane: asker ? asker.pane : unit.pane,
    socket: asker ? asker.socket : unit.socket,
  };
}

/// Whether a host's cards were cut, and each reason some could not be read
/// once: its ordinary cards and, on the operator's board only, its external
/// ones (`external_truncated`, `external_unavailable`).
function sectionGaps(section) {
  return {
    cut: Boolean(section.truncated || section.external_truncated),
    unavailable: [...new Set([...(section.unavailable || []), ...(section.external_unavailable || [])])],
  };
}

/// The daemon's board in the page's shape, with what was decided (the
/// history) after the finished units, and the folds the Mac applies.
export function fromServerBoard(server, { history = null, filter = {}, now = Date.now(), window = FINISHED_WINDOW_MS, showReviewed = false } = {}) {
  const sections = Array.isArray(server?.decision_hosts) ? server.decision_hosts : [];
  const lanes = { needsYou: [], running: [], finished: [] };
  for (const [key, lane] of Object.entries(LANE)) {
    for (const group of server?.lanes?.[key]?.groups || []) {
      for (const item of group.items || []) {
        const unit = item.type === "decision" ? serverDecision(item, sections) : serverUnit(item);
        if (unit) lanes[lane].push(unit);
      }
    }
  }
  // Declared FYIs (`lanes.fyi`, C1-A): apart from Your turn. An older
  // tendd sends none; one that lists an FYI in needs_you still has it
  // moved here by its `attention`.
  const extra = (lane) => (server?.lanes?.[lane]?.groups || []).flatMap((group) =>
    (group.items || []).map((item) => item.type === "decision" ? serverDecision(item, sections) : serverUnit(item)).filter(Boolean));
  const deferred = extra("deferred").map((unit) => ({ ...unit, deferred: true }));
  const account = extra("needs_account");
  const waiting = extra("waiting_on_you").map((unit) => ({ ...unit, waitingOutside: true }));
  const fyi = [];
  for (const group of server?.lanes?.fyi?.groups || []) {
    for (const item of group.items || []) {
      const unit = item.type === "decision" ? serverDecision(item, sections) : null;
      if (unit) fyi.push({ ...unit, fyi: true });
    }
  }
  for (const unit of lanes.needsYou.filter((u) => u.fyi)) if (!fyi.some((f) => f.id === unit.id && f.host === unit.host)) fyi.push(unit);
  lanes.needsYou = lanes.needsYou.filter((u) => !u.fyi);
  const notes = { needsYou: [], running: [], finished: [] };
  for (const section of sections) {
    const gaps = sectionGaps(section);
    if (gaps.cut) notes.needsYou.push({ key: "more", host: section.alias });
    for (const source of gaps.unavailable) notes.needsYou.push({ key: "unavailable", host: section.alias, what: source });
    if (!section.local && section.control === false) notes.needsYou.push({ key: "observeOnly", host: section.alias });
  }
  for (const host of server?.hosts || []) {
    if (!host.local && host.state && host.state !== "online") notes.running.push({ key: "hostState", host: host.alias, state: host.state, error: host.error || null });
  }
  for (const host of ordered(Array.isArray(history?.hosts) ? history.hosts : [])) {
    for (const item of host.history?.items || []) {
      const unit = decidedUnit(item, host, now);
      if (!unit) continue;
      const at = instant(unit.since);
      if (at && now - at > window) unit.older = true;
      lanes.finished.push(unit);
    }
  }
  const keep = (unit) =>
    (!filter.host || unit.host === filter.host || unit.hosts?.includes(filter.host)) && (!filter.project || unit.project === filter.project);
  const result = {};
  const allTurn = Number.isInteger(server?.counts?.your_turn)
    ? server.counts.your_turn : lanes.needsYou.filter((unit) => !unit.unanswerable).length;
  const mine = filter.mine === true && server?.person_targeting === true;
  const keepTurn = (unit) => keep(unit) && (!mine || unit.mine === true);
  for (const lane of LANES) {
    const all = lanes[lane].filter(lane === "needsYou" ? keepTurn : keep);
    const visible = all.filter((u) => !u.unanswerable);
    // The Mac's folds, outside Your turn: possible helpers, empty
    // sessions, then older than a day; reviewed units hide behind
    // "Show N reviewed".
    // Everything idle over a day, older and stale, is one "Earlier" fold.
    const folds = { helpers: [], empty: [], older: [], olderDecided: [], reviewed: [] };
    const shown = [];
    for (const unit of visible) {
      if (lane === "needsYou") (unit.older ? folds.older : shown).push(unit);
      else if (unit.reviewed && !showReviewed) folds.reviewed.push(unit);
      else if (unit.probableHelper) folds.helpers.push(unit);
      else if (unit.emptySession) folds.empty.push(unit);
      else if (unit.type === "decided" && unit.older) folds.olderDecided.push(unit);
      else if (unit.recent === false || unit.older || unit.ageGroup === "stale" || unit.ageGroup === "older") folds.older.push(unit);
      else shown.push(unit);
    }
    // tendd's numbers as given (apps/shared/Design/COUNTS.md); under a
    // filter, the filtered count by the same rule and the total beside it.
    // Finished's header counts only its main list (`finished_shown`).
    const inMain = (u) => lane !== "finished" || (!u.probableHelper && !u.emptySession && u.recent !== false && !u.older);
    const own = lane === "needsYou" ? visible.length : visible.filter((u) => u.type !== "decided" && !u.reviewed && inMain(u)).length;
    const unfiltered = lanes[lane].filter((u) => !u.unanswerable && u.type !== "decided" && (lane === "needsYou" || !u.reviewed) && inMain(u)).length;
    const given = lane === "finished" ? server?.counts?.finished_shown : server?.counts?.[SERVER_COUNT[lane]];
    const total = Number.isInteger(given) ? given : unfiltered;
    const filtered = Boolean(filter.host || filter.project);
    result[lane] = {
      count: filtered || (lane === "needsYou" && mine) ? own : total,
      total: filtered && !(lane === "needsYou" && mine) ? total : undefined,
      groups: groupByProject(shown),
      older: folds.older,
      folds,
      notes: notes[lane],
    };
    if (lane === "needsYou") {
      // What would leave the Fleet waits only for the owner: first in the
      // lane, whatever its project or age. Still one card each in the count.
      const asks = new Set(externalGroup(server?.external).pending.map((item) => item.approval_request_id).filter(Boolean));
      const leaving = (unit) => unit.type === "decision" && !unit.remote && asks.has(unit.id);
      result[lane].approvals = visible.filter(leaving);
      if (result[lane].approvals.length) {
        folds.older = folds.older.filter((unit) => !leaving(unit));
        result[lane].older = folds.older;
        result[lane].groups = groupByProject(shown.filter((unit) => !leaving(unit)));
      }
      result[lane].deferred = deferred.filter(keepTurn);
      result[lane].overdue = visible.filter((unit) => unit.overdue);
      result[lane].waiting = waiting.filter(keepTurn);
      result[lane].account = account.filter(keepTurn);
      // External participants (outside the Fleet): approvals of what would
      // go out, their questions, their submitted results.
      result[lane].external = externalGroup(server?.external, new Set(result[lane].approvals.map((unit) => unit.id)));
      // The host's total can include items outside Mine. Only the visible
      // rows establish a count for that scope.
      result[lane].cantAnswer = cantAnswerGroup(all, mine ? [] : sections, filter);
      // tendd's unfiltered number when it gives one.
      const given = server?.counts?.cant_answer;
      if (!mine && !filter.host && !filter.project && Number.isInteger(given)) result[lane].cantAnswer.count = Math.max(given, result[lane].cantAnswer.units?.length || 0);
      const scopedFYI = fyi.filter(keepTurn);
      folds.older.push(...scopedFYI.filter((unit) => unit.older));
      const recentFYI = scopedFYI.filter((unit) => !unit.older);
      const totalFYI = server?.counts?.fyi;
      result[lane].fyi = fyiGroup(recentFYI, filter, !mine && Number.isInteger(totalFYI)
        ? Math.max(0, totalFYI - (scopedFYI.length - recentFYI.length)) : undefined);

    }
    if (lane === "finished") {
      // tendd's one Earlier number (older + stale) when it sends it,
      // unfiltered; else the two it does send, else what is listed.
      const c = server?.counts || {};
      const sum = Number.isInteger(c.finished_older) && Number.isInteger(c.finished_stale) ? c.finished_older + c.finished_stale : null;
      const earlier = Number.isInteger(c.finished_earlier) ? c.finished_earlier : sum;
      result[lane].earlier = !filtered && Number.isInteger(earlier) ? Math.max(earlier, folds.older.length) : folds.older.length;
    }
  }
  const reviewedCount = result.finished.folds.reviewed.length;
  const counts = server?.counts || {};
  const scheduled = Array.isArray(server?.scheduled) ? server.scheduled : [];
  const local = (server?.hosts || []).find((host) => host.local);
  return {
    server: true,
    turnTargeting: server?.person_targeting === true,
    bulkOlder: server?.bulk_older === true,
    olderSuggestions: server?.older_suggestions === true,
    dismissSeen: server?.dismiss_seen === true,
    allTurn,
    scheduled: scheduled.filter((item) => (!filter.host || filter.host === local?.alias)
      && (!filter.project || item.project === filter.project)),
    lanes: result,
    // The badge: Your turn as tendd counts it, never narrowed by a filter.
    yourTurn: mine ? lanes.needsYou.filter((unit) => unit.mine && !unit.unanswerable).length : allTurn,
    // tendd's coverage, or (an older tendd) any section cut or unread.
    partial: counts.coverage ? counts.coverage === "partial" : sections.map(sectionGaps).some((gaps) => gaps.cut || gaps.unavailable.length),
    projects: Array.isArray(server?.projects) ? server.projects : [],
    hosts: ordered((server?.hosts || []).map((h) => ({ alias: h.alias, local: Boolean(h.local), state: h.local ? "online" : h.state || "unknown", error: h.error || null, hue: hostHue(h.alias) }))),
    agentCount: Number(server?.agent_count) || 0,
    // Hosts registered in observe mode: nothing is sent to their agents.
    observeHosts: sections.filter((s) => !s.local && s.control === false).map((s) => s.alias),
    backlog: (Array.isArray(server?.backlog) ? server.backlog : []).filter((item) =>
      (!filter.host || filter.host === local?.alias) && (!filter.project || item.project === filter.project)),
    reviewedCount,
    empty: LANES.every((lane) => lanes[lane].length === 0) && !fyi.length && !deferred.length && !account.length && !waiting.length && !(server?.backlog || []).length && !scheduled.length,
  };
}

/// The filter category for one item already on Your turn.
export function turnCategory(unit) {
  if (unit.fyi) return "fyi";
  if (unit.type === "decision") {
    if (unit.decision === "review") return "results";
    return unit.action === "approval" ? "approvals" : "questions";
  }
  return unit.hasProviderApproval || unit.providerApprovals?.length ? "approvals" : "questions";
}

/// Units Review lists (FleetReview.reviewQueue): finished, asked for by a
/// person, not yet marked, changed since the scope's start; newest first.
export function reviewQueue(board, scope = "day", now = Date.now()) {
  const start =
    scope === "all" ? -Infinity :
    scope === "week" ? now - 7 * 86400_000 :
    scope === "today" ? new Date(new Date(now).setHours(0, 0, 0, 0)).getTime() :
    now - 86400_000;
  const all = [
    ...board.lanes.finished.groups.flatMap((g) => g.units),
    ...board.lanes.finished.older,
    ...(board.lanes.finished.olderDecided || []),
    ...Object.values(board.lanes.finished.folds || {}).flat(),
  ];
  const seen = new Set();
  return all
    .filter((u) => u.type === "work" && u.requestedByPerson && !u.reviewed && !seen.has(u.id) && seen.add(u.id))
    .filter((u) => (instant(u.since) || -Infinity) >= start)
    .sort((a, b) => instant(b.since) - instant(a.since));
}


/// What the person may type to a unit's agent, and to whom
/// (FleetBoard.reply(for:) and FleetReplyTarget): an answer to an agent
/// asking or waiting for input in Your turn, or the next instruction to an
/// agent done with its turn in Finished. A choice dialog, an error or a
/// working agent is handled in the pane.
export function replyTarget(unit) {
  // The daemon names a focus (null for nobody); a unit built here is one agent.
  const focus = "focus" in unit ? unit.focus : unit.agents?.length === 1 ? unit.agents[0] : null;
  if (!focus || !focus.pane || focus.remote) return null;
  const asked = focus.status?.status === "asked" || (focus.state === "idle" && unit.lane === "needsYou");
  let kind = null;
  if (unit.lane === "needsYou" && (asked || focus.state === "waiting_input")) kind = "answer";
  else if (unit.lane === "finished" && (focus.state === "idle" || focus.state === "done")) kind = "sendBack";
  if (!kind) return null;
  return { kind, session: focus.session || null, state: focus.state || null, since: focus.since || null, owner: focus.owner || focus.name || focus.kind || "", pane: focus.pane, socket: focus.socket || null };
}

/// A terminal handoff can name a remote agent even when Home cannot act there.
export function blockerHandoff(agent, { note = "", permission = false } = {}) {
  if (!agent) return "inspectBlockedRun";
  if (permission || note === "Provider permission requested"
      || note.startsWith("Claude approval required:") || note.startsWith("codex permission:")) return "reviewAgentPermission";
  if (note.startsWith("Open the agent to answer")) return "respondInAgent";
  if (agent.status?.status === "limited") return "switchOrWait";
  if (agent.state === "waiting_choice") return "chooseInAgent";
  if (agent.state === "waiting_input" || agent.status?.status === "asked") return "answerAgentQuestion";
  return "inspectBlockedAgent";
}

export function blockerTarget(...parts) {
  const address = parts.filter(Boolean);
  return address.length > 1 ? address.join(" · ") : null;
}

/// A draft's target is still the agent at the same question.
export function sameTarget(a, b) {
  return Boolean(
    a && b && a.kind === b.kind && a.session === b.session && a.state === b.state && a.since === b.since && a.pane === b.pane && a.socket === b.socket,
  );
}

/// Review's queue with the results put off with Later at the end, in the
/// order they were put off (FleetReviewView.queue).
export function withLater(queue, later = []) {
  const deferred = new Set(later);
  return [...queue.filter((u) => !deferred.has(u.id)), ...later.map((id) => queue.find((u) => u.id === id)).filter(Boolean)];
}

/// Units by project, in the order each project first appears
/// (FleetBoard.byProject).
export function byProject(units) {
  const groups = new Map();
  for (const unit of units) {
    const key = unit.projectID || unit.project || "";
    if (!groups.has(key)) groups.set(key, { project: unit.project || null, projectID: key, units: [] });
    groups.get(key).units.push(unit);
  }
  return [...groups.values()];
}

/// A few plain lines of Markdown (FleetQuickLookText.digest): marks
/// trimmed, rules dropped, joined by spaces and cut at a sentence end past
/// the middle, else at a space, with an ellipsis.
export function digest(text, limit = 320) {
  if (!text) return null;
  const lines = String(text).split(/\r?\n/).map((raw) => {
    let line = raw.trim();
    while (line && "#>*-`".includes(line[0])) line = line.slice(1).trim();
    return line;
  }).filter((line) => line && ![...line].every((c) => "-=*_`|".includes(c)));
  const joined = lines.join(" ");
  if (!joined) return null;
  const chars = [...joined];
  if (chars.length <= limit) return joined;
  const head = chars.slice(0, limit);
  let stop = -1;
  for (let i = head.length - 1; i >= 0; i--) if (".!?。".includes(head[i])) { stop = i; break; }
  if (stop > limit / 2) return head.slice(0, stop + 1).join("");
  const space = head.lastIndexOf(" ");
  if (space >= 0) return `${head.slice(0, space).join("")}…`;
  return `${head.join("")}…`;
}

/// What the daemon's board says about each agent at a usage cap, keyed by
/// host and session: whether it still needs the person, which is whether
/// a limit policy covers it (AgentStatus.needsAttention). Only caps: every
/// other status is read from the live agent, which may be newer than the
/// board.
export function boardAttention(server) {
  if (!server?.lanes) return null;
  const attention = new Map();
  for (const lane of Object.values(server.lanes)) {
    for (const group of lane?.groups || []) {
      for (const item of group.items || []) {
        for (const ref of [...(item.agents || []), ...(item.helpers || []), ...(item.focus ? [item.focus] : [])]) {
          if (!ref?.host || !ref.session_id || typeof ref.needs_attention !== "boolean") continue;
          if (ref.status?.status !== "limited") continue;
          attention.set(`${ref.host}\u0000${ref.session_id}`, { needs: ref.needs_attention, until: ref.status.until || null });
        }
      }
    }
  }
  return attention;
}

/// A history read that answered in full for every host in `aliases` (the
/// board's or the Fleet's hosts): each has a section with a history in it,
/// none cut short or unavailable. A host missing from the history may hide
/// a decided task.
export function historyComplete(history, aliases) {
  if (!history || !Array.isArray(history.hosts) || !aliases?.length) return false;
  const whole = new Set(
    history.hosts
      .filter((host) => host.history && typeof host.history === "object")
      .filter((host) => !(host.unavailable || []).length && !host.history.truncated && !(host.history.unavailable || []).length)
      .map((host) => host.alias),
  );
  return aliases.every((alias) => whole.has(alias));
}

// The External group of Your turn, from `/api/home`'s `external`: sends
/// waiting for the owner's approval, external participants' questions and
/// messages, and their submitted results. Text in `questions` is the
/// participant's own (untrusted); the page labels it.
/// `carded`: approvals already on the page as cards, not listed again.
export function externalGroup(external, carded = new Set()) {
  const list = (key) => (Array.isArray(external?.[key]) ? external[key] : []);
  const pending = list("pending").filter((item) => !carded.has(item.approval_request_id));
  const questions = list("questions");
  const results = list("results");
  return { count: pending.length + questions.length + results.length, pending, questions, results };
}

const MINUTE_MS = 60_000;
const HOUR_MS = 60 * MINUTE_MS;

/// How close an approval is to its end (`expires_at`, Unix seconds): "day"
/// (24 hours or less), "soon" (3 hours), "urgent" (30 minutes) or "expired".
/// Null when it is further off or has no known end.
export function approvalExpiryStage(expiresAt, now) {
  if (!Number.isFinite(expiresAt) || expiresAt <= 0) return null;
  const left = expiresAt * 1000 - now;
  if (left <= 0) return "expired";
  if (left <= 30 * MINUTE_MS) return "urgent";
  if (left <= 3 * HOUR_MS) return "soon";
  return left <= 24 * HOUR_MS ? "day" : null;
}

/// The pending approvals to warn about, the soonest end first and each once.
/// Read from the raw `external`, so one already shown as a card is included.
export function expiringApprovals(external, now) {
  const rows = externalGroup(external).pending
    .map((item) => ({ item, key: item.approval_request_id || item.id, stage: approvalExpiryStage(item.expires_at, now) }))
    .filter((row) => row.key && row.stage)
    .sort((a, b) => a.item.expires_at - b.item.expires_at);
  const seen = new Set();
  return rows.filter((row) => !seen.has(row.key) && seen.add(row.key)).map(({ item, key, stage }) => {
    // Rounded up: a live approval never reads "0 min".
    const minutes = Math.max(0, Math.ceil((item.expires_at * 1000 - now) / MINUTE_MS));
    return { key, stage, recipient: item.recipient || "", summary: item.summary || "", at: item.expires_at * 1000, hours: Math.floor(minutes / 60), minutes: minutes % 60 };
  });
}

/// The rows not yet announced at their stage, remembered in `announced`.
export function unannouncedExpiries(rows, announced) {
  return rows.filter(({ key, stage }) => {
    const mark = JSON.stringify([key, stage]);
    return !announced.has(mark) && announced.add(mark);
  });
}

// ---- Waiting first (FleetHomeFocus.swift, FleetDecisionDelivery.swift) ----

/// What waits for the person, the longest wait first; what has no time last.
export function focusItems(board) {
  const data = board.lanes.needsYou;
  const at = (unit) => (unit.since && Date.parse(unit.since)) || Infinity;
  return [...(data.approvals || []), ...data.groups.flatMap((group) => group.units)]
    .sort((a, b) => (at(a) === at(b) ? 0 : at(a) - at(b)));
}

/// The item to show after the waiting list changed: `current` while it still
/// waits, or when it was not from this list; else the one after it in the old
/// order, else the first.
export function nextFocus(current, old, ids) {
  if (!current) return ids[0] ?? null;
  if (ids.includes(current)) return current;
  const index = old.indexOf(current);
  if (index < 0) return current;
  return old.slice(index + 1).find((id) => ids.includes(id)) ?? ids[0] ?? null;
}

/// The item the Next button goes to; null when there is no other.
export function followingFocus(current, ids) {
  const index = ids.indexOf(current);
  if (index < 0) return ids[0] ?? null;
  return ids.length < 2 ? null : ids[(index + 1) % ids.length];
}

/// What only the board shows: set aside, notes, planned, older.
export function focusElsewhere(board) {
  const data = board.lanes.needsYou;
  const lists = [data.older, data.deferred, data.account, data.waiting, board.backlog, board.scheduled];
  return lists.reduce((sum, list) => sum + (list?.length || 0), 0)
    + (data.fyi?.count || 0) + (data.cantAnswer?.count || 0) + (data.external?.count || 0);
}

function oneLine(text, limit, keepSpaces = false) {
  let line = String(text ?? "").replace(/[\p{Cc}\p{Zl}\p{Zp}]/gu, " ").replace(/(?!\u200D)[\p{Cf}\p{Co}\p{Cn}]/gu, "");
  if (!keepSpaces) line = line.split(" ").filter(Boolean).join(" ");
  const chars = [...line];
  return chars.length > limit ? `${chars.slice(0, limit - 1).join("")}…` : line;
}

/// One line for the asking agent, in English, as the Mac sends it; null when
/// there is nothing to tell: a plain accept, or a withdrawal.
export function tellMessage(summary, { disposition, option = null, note = "" }) {
  const quoted = (text, limit) => {
    const line = oneLine(text, limit, true);
    return line.includes('"') ? `“${line}”` : `"${line}"`;
  };
  const result = quoted(summary, 160);
  const said = oneLine(note, 2000);
  if (disposition === "returned") {
    const returned = `The person returned your result ${result} for changes`;
    return said ? `${returned}: ${said}` : `${returned}.`;
  }
  if (disposition !== "accepted" && disposition !== "accept_without_complete_patch") return null;
  if (!option && !said) return null;
  const decided = option ? `chose ${quoted(option, 512)}` : "accepted it";
  const noted = said ? ` Note: ${said}${/[.!?…]$/u.test(said) ? "" : "."}` : "";
  return `About your result ${result}: the person ${decided}.${noted} Carry on with that.`;
}

/// The agent that filed the result `unit`, wherever the board lists it.
export function askerAgent(board, unit) {
  if (!board || unit.remote) return null;
  const all = [];
  for (const lane of LANES) {
    const data = board.lanes[lane];
    const units = [...data.groups.flatMap((group) => group.units), ...(data.older || []),
      ...Object.values(data.folds || {}).flat(), ...(data.deferred || []), ...(data.account || []), ...(data.waiting || [])];
    for (const work of units) if (work.type === "work") all.push(...(work.agents || []), ...(work.helpers || []), ...(work.focus ? [work.focus] : []));
  }
  const local = all.filter((agent) => !agent.remote);
  if (unit.askerSession) return local.find((agent) => agent.session === unit.askerSession) || null;
  if (!unit.pane) return null;
  return local.find((agent) => agent.pane === unit.pane && (!unit.socket || agent.socket === unit.socket)) || null;
}

/// Whether the asker takes words now. tendd checks the same as it types
/// (`POST /api/home/tell`); this is what the card says before the press.
export function askerReach(board, unit) {
  if (unit.remote) return { ready: false, why: "host" };
  const agent = askerAgent(board, unit);
  if (!agent) return { ready: false, why: "unseen" };
  const name = kindName(agent.kind);
  if (!agent.pane || !agent.session) return { ready: false, why: "terminal", name };
  if (agent.state === "waiting_choice" || agent.state === "waiting_input") return { ready: false, why: "choice", name };
  if (agent.state !== "idle") return { ready: false, why: agent.state === "working" ? "working" : "prompt", name };
  return { ready: true, name, session: agent.session, pane: agent.pane, socket: agent.socket || null, since: agent.since || null };
}

/// What holds for a choice made on a card opened at `opened`, as things are
/// `now`: ready only while it is the same session, pane and state.
export function currentReach(opened, now) {
  if (!opened.ready) return opened;
  if (!now.ready) return now;
  return opened.session === now.session && opened.pane === now.pane && opened.since === now.since ? now : { ready: false, why: "moved", name: now.name };
}
