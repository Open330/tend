// Pure view model for the "Needs you" page: turns the daemon's
// `decision_queue` / `decision_history` entries into cards. No DOM here, so
// node's test runner covers it; the page renders cards with textContent
// only, never as HTML.

const AGENT_STATES = {
  error: "error",
  waiting_choice: "waiting for a choice",
  waiting_input: "waiting for input",
  idle: "asked you something",
};

export function ago(iso, now = Date.now()) {
  const then = Date.parse(iso);
  if (!Number.isFinite(then)) return "";
  const seconds = Math.max(0, Math.round((now - then) / 1000));
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `${minutes}m`;
  const hours = Math.round(minutes / 60);
  if (hours < 48) return `${hours}h`;
  return `${Math.round(hours / 24)}d`;
}

function firstLine(text) {
  return String(text || "").split("\n").find((line) => line.trim())?.trim() || "";
}

/// Only http(s) links are clickable; anything else stays text.
export function safeHref(url) {
  try {
    const parsed = new URL(String(url));
    return parsed.protocol === "https:" || parsed.protocol === "http:" ? parsed.href : null;
  } catch {
    return null;
  }
}

export function evidenceLine(evidence) {
  switch (evidence?.kind) {
    case "commit":
      return { text: `commit ${evidence.sha}${evidence.repo ? ` in ${evidence.repo}` : ""}` };
    case "pull_request":
      return { text: `pull request ${evidence.url}`, href: safeHref(evidence.url) };
    case "diff":
      return { text: `diff ${evidence.range}${evidence.repo ? ` in ${evidence.repo}` : ""}` };
    case "test": {
      const outcome = evidence.passed === true ? "passed" : evidence.passed === false ? "failed" : "ran";
      // `verified`: tend ran it (a Work's declared check), not the agent.
      return {
        text: `${evidence.verified === true ? "check run by tend" : "test"} ${outcome}: ${evidence.command}`,
        cls: evidence.passed === true ? "pass" : evidence.passed === false ? "fail" : "",
        tail: evidence.tail || null,
      };
    }
    case "path":
      return { text: `path ${evidence.path}` };
    default:
      return { text: "evidence of an unknown kind" };
  }
}

/// What tend ran itself before the result reached the person (the Work's
/// declared checks, `verification`), shown ahead of the agent's account.
/// Null when tend ran nothing.
export function checksOf(verification) {
  const checks = Array.isArray(verification?.checks) ? verification.checks : [];
  if (!checks.length) return null;
  const passed = checks.filter((check) => check?.passed === true).length;
  // Counts and facts only: the page says them in its language
  // (home-strings.mjs `checksRan`, `checkLine`), as the apps do.
  return {
    passed: verification.passed === true && passed === checks.length,
    passedCount: passed,
    total: checks.length,
    ranAt: verification.ran_at || null,
    lines: checks.map((check) => {
      const ok = check?.passed === true;
      return {
        ok,
        label: check?.name || check?.command || "check",
        // Why a check failed: it timed out, exited with a code, or was killed.
        how: ok ? null : check?.timed_out ? { timedOut: true } : Number.isInteger(check?.exit_code) ? { exit: check.exit_code } : { killed: true },
        cls: ok ? "pass" : "fail",
        // The command under its name, so the person sees what ran.
        command: check?.name && check?.command ? check.command : null,
        tail: ok ? null : check?.tail || null,
      };
    }),
  };
}

/// The asker's decision. With tend's own checks shown above, the copies
/// tendd also put in the evidence (marked `verified`) are not repeated.
function decisionParts(decision, verification = null, now = Date.now()) {
  const checks = checksOf(verification);
  const evidence = Array.isArray(decision?.evidence) ? decision.evidence : [];
  return {
    checks,
    needed: decision?.needed || null,
    options: Array.isArray(decision?.options) ? decision.options : [],
    recommendation: decision?.recommendation || null,
    evidence: evidence
      .filter((item) => !(checks && item?.kind === "test" && item.verified === true))
      .map(evidenceLine),
  };
}

function target(review) {
  const t = review?.target || {};
  if (t.kind === "work") return `${t.workspace}/${t.work}${t.alias ? ` @${t.alias}` : ""}`;
  if (t.kind === "session") return `session ${t.provider ? `${t.provider} ` : ""}${String(t.session_id || "").slice(0, 8)}`;
  if (t.kind === "request") return `request ${t.request_id}`;
  return "";
}

function asker(entry) {
  const who = entry.from_alias ? `@${entry.from_alias}` : entry.from_pane || entry.from_session_id || "an agent";
  return entry.workspace_id && entry.work_id ? `${who} · ${entry.workspace_id}/${entry.work_id}` : who;
}

const TEND_SERVICES = ["tend:peer-recovery", "muxa:peer-recovery", "tend:reply-wake", "muxa:reply-wake"];

/// An item tend opened itself (peer recovery, a reply for a gone sender),
/// not an agent's question. Older daemons do not send `system`; their items
/// are known by the service session that opened them.
export function isSystemAsk(item) {
  return item?.kind === "human_request" && (item.system === true || TEND_SERVICES.includes(item.from_session_id));
}

/// One card for a pending entry.
export function pendingCard(item, now = Date.now()) {
  switch (item?.kind) {
    case "human_request":
      // Nobody can answer it (`subject_check_v1`): listed last, marked.
      if (item.unanswerable?.episode) {
        return {
          id: item.request_id,
          kind: "ask",
          label: "can't be answered",
          title: item.body,
          meta: `${asker(item)} · ${ago(item.created_at, now)}`,
          unanswerable: { cause: String(item.unanswerable.cause || ""), episode: String(item.unanswerable.episode), since: item.unanswerable.since || null },
          ...decisionParts(item.decision),
        };
      }
      if (isSystemAsk(item)) {
        return {
          id: item.request_id,
          kind: "ask",
          system: true,
          label: item.action ? `from tend · ${item.action}` : "from tend",
          title: item.body,
          meta: `${asker(item)} · ${ago(item.created_at, now)}`,
          ...decisionParts(item.decision),
        };
      }
      return {
        id: item.request_id,
        kind: "ask",
        label: item.action ? `asks you · ${item.action}` : "asks you",
        title: item.body,
        meta: `${asker(item)} · ${ago(item.created_at, now)}`,
        ...decisionParts(item.decision),
      };
    case "agent_waiting":
      return {
        id: item.session_id,
        kind: "agent",
        label: AGENT_STATES[item.state] || item.state,
        title: item.message || "waiting in its pane",
        meta: `${item.agent_kind} ${item.pane || item.session_id} · ${ago(item.since, now)}`,
        pane: item.pane || null,
        socket: item.tmux_socket || null,
        ...decisionParts(null),
      };
    case "review": {
      const parts = decisionParts(item.decision, item.verification, now);
      return {
        id: item.id,
        kind: "review",
        label: "to review",
        title: item.summary,
        meta: `${target(item)} · ${ago(item.requested_at, now)}`,
        ...parts,
      };
    }
    default:
      return null;
  }
}

/// One card for a past decision.
export function decidedCard(item, now = Date.now()) {
  if (item?.kind === "review") {
    const d = item.disposition || {};
    return {
      id: item.id,
      kind: "review",
      label: d.kind || "decided",
      title: item.summary,
      meta: `${target(item)} · ${ago(d.at, now)}${d.by?.label ? ` · ${d.by.label}` : ""}`,
      outcome: d.note ? `${d.kind}: ${firstLine(d.note)}` : d.kind || "",
      ...decisionParts(item.decision, item.verification, now),
    };
  }
  if (item?.kind === "human_answer") {
    return {
      id: item.request_id,
      kind: "ask",
      label: item.status === "completed" ? "answered" : item.status,
      title: item.body,
      meta: `${asker(item)} · ${ago(item.answered_at, now)}`,
      outcome: firstLine(item.answer),
      ...decisionParts(item.decision),
    };
  }
  // tend closed one of its own items (`?closures=true`), with why.
  if (item?.kind === "closed_by_tend") {
    return {
      id: item.request_id,
      kind: "ask",
      label: "closed by tend",
      title: item.body,
      meta: `${asker(item)} · ${ago(item.closed_at, now)}`,
      outcome: String(item.reason_text || item.reason || ""),
      ...decisionParts(item.decision),
    };
  }
  return null;
}

/// The per-host queue as sections of cards. Each card knows its host;
/// cards from another host carry `remote` (no local pane link) and can be
/// acted on only where the host allows it (`control`; for review items also
/// `decides_reviews`). An older response
/// with a single top-level `queue` reads as one local section.
export function hostSections(data, now = Date.now()) {
  const hosts = Array.isArray(data?.hosts)
    ? data.hosts
    : [{ alias: data?.covers || "this host", local: true, control: true, covers: [], unavailable: data?.queue?.unavailable || [], queue: data?.queue }];
  return hosts.map((host) => {
    const remote = !host.local;
    const cards = (host.queue?.items || [])
      .map((item) => pendingCard(item, now))
      .filter(Boolean)
      // Agents' questions and results first, tend's own items after, even
      // from an older host that still lists them first; questions nobody
      // can answer last. Stable otherwise.
      .map((card, index) => ({ card, index }))
      .sort((a, b) => Boolean(a.card.unanswerable) - Boolean(b.card.unanswerable) || (a.card.system === true) - (b.card.system === true) || a.index - b.index)
      .map(({ card }) => card)
      .map((card) => ({
        ...card,
        host: host.alias,
        remote,
        // A remote review item only where that host applies decisions
        // exactly over Fleet (`decides_reviews`).
        actionable:
          !remote ||
          (host.control && card.kind === "ask") ||
          (host.control && host.decides_reviews === true && card.kind === "review"),
        pane: remote ? null : card.pane,
      }));
    const notes = [];
    if (host.queue?.truncated) notes.push("more than shown");
    for (const source of host.unavailable || []) notes.push(`unavailable: ${source}`);
    if (remote && !host.control) notes.push("observe-only: answer on that host");
    else if (remote && host.decides_reviews !== true && cards.some((card) => card.kind === "review")) {
      notes.push("results: decide on that host (its tend cannot take decisions over Fleet)");
    }
    return {
      alias: host.alias,
      local: !remote,
      covers: Array.isArray(host.covers) ? host.covers : [],
      notes,
      cards,
    };
  });
}

/// The history as sections per host, like the queue. An older response with
/// a single `history` reads as one local section.
export function historySections(data, now = Date.now()) {
  const hosts = Array.isArray(data?.hosts)
    ? data.hosts
    : [{ alias: data?.covers || "this host", local: true, unavailable: data?.history?.unavailable || [], history: data?.history }];
  return hosts.map((host) => {
    const notes = [];
    if (host.history?.truncated) notes.push("more than shown");
    for (const source of host.unavailable || []) notes.push(`unavailable: ${source}`);
    return {
      alias: host.alias,
      local: host.local === true,
      covers: [],
      notes,
      cards: (host.history?.items || [])
        .map((item) => decidedCard(item, now))
        .filter(Boolean)
        .map((card) => ({ ...card, host: host.alias, remote: host.local !== true, actionable: false })),
    };
  });
}

/// Request ids are per host (two hosts can hold the same one), so an unsent
/// answer belongs to the host, the kind of item and its id together.
export function draftKey(card) {
  return JSON.stringify([card.host || "", card.remote ? 1 : 0, card.kind, card.id]);
}

/// The card a notification links to (`#item=<id>`), if any.
export function linkedItemOf(hash) {
  return new URLSearchParams(String(hash || "").replace(/^#/, "")).get("item");
}

/// The host a link names beside its card (`&host=<alias>`): a review id
/// is per host, so Tend for Mac names the host that holds the item.
export function linkedHostOf(hash) {
  return new URLSearchParams(String(hash || "").replace(/^#/, "")).get("host");
}

/// Identify a review deep link in a sanitized dashboard return path.
export function reviewReturnTarget(path) {
  const [page, hash] = path.split("#", 2);
  if (page !== "/home" && page !== "/needs") return null;
  const id = linkedItemOf(hash);
  return id?.startsWith("rv_") ? { id, host: linkedHostOf(hash) } : null;
}

/// The `#item=<id>[&host=<alias>]` part of a link to a card.
export function itemHash(item, host = null) {
  return `#item=${encodeURIComponent(item)}${host ? `&host=${encodeURIComponent(host)}` : ""}`;
}

/// Where sign-in should come back to: this page, and the linked card.
export function needsReturnPath(hash) {
  const item = linkedItemOf(hash);
  return item ? `/needs${itemHash(item, linkedHostOf(hash))}` : "/needs";
}
