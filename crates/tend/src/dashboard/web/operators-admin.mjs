// Operator-only "access" dialog: who is using the dashboard right now,
// accounts enrolled as operators with the token (see /auth/enroll), viewer
// rules for read-only sign-in, and paired devices (a phone that decides,
// and, if granted, sees hosts and starts work; see docs/DASHBOARD.md
// "Paired devices"). Removing an operator, a
// rule or a device ends what it allowed immediately.
import { languageOf, stringsFor } from "./home-strings.mjs";

const VIA = {
  group: "operator group",
  enrollment: "registered account",
  token: "access token",
  viewer_group: "viewer group",
  viewer_rule: "viewer rule",
};

// "ann@example.com" -> email:ann@example.com, "*@example.com" ->
// email:*@example.com; explicit email:/sub: rules pass through.
function toRule(input) {
  const text = input.trim();
  if (/^(email|sub):/.test(text)) return text;
  if (text.includes("@")) return `email:${text}`;
  return text;
}

function describeRule(rule) {
  if (rule.startsWith("email:*@")) return `anyone @${rule.slice("email:*@".length)}`;
  if (rule.startsWith("email:")) return rule.slice("email:".length);
  if (rule.startsWith("sub:")) return `subject ${rule.slice("sub:".length)}`;
  return rule;
}

/// Lookup, then approve that exact request. The code approved is the one
/// looked up, held here: never re-read from an input that may have changed
/// while the lookup was in flight. A newer lookup or a cancel makes an older
/// lookup's late answer void.
export function devicePairing(request) {
  let pending = null;
  let attempt = 0;
  return {
    /// The request behind `code` (name, platform, scope, age), or null when
    /// a newer lookup or a cancel replaced this one.
    async lookup(code) {
      const mine = ++attempt;
      pending = null;
      const data = await request("/api/devices/lookup", {
        method: "POST",
        body: JSON.stringify({ user_code: code }),
      });
      if (mine !== attempt) return null;
      pending = code;
      return data.request;
    },
    /// Approve the looked-up request. A bare scope string (`approve("operate")`)
    /// — the existing device-pairing signature — approves it as a device with
    /// that scope. An options object `{ external, name, kind }` approves it as
    /// an external participant (the OAuth flow's external path); `{ scope }`
    /// still approves as a device. The server refuses an external approval for
    /// a request that is not external-eligible, so the UI can never turn a
    /// phone pairing into an external participant.
    async approve(options = {}) {
      const opts = typeof options === "string" ? { scope: options } : options;
      const { scope, external = false, name = "", kind = "agent" } = opts;
      if (pending === null) throw new Error("Look the code up first.");
      const code = pending;
      pending = null;
      attempt += 1;
      const body = external
        ? { user_code: code, external: true, external_name: name, external_kind: kind }
        : { user_code: code, scope };
      return request("/api/devices/approve", {
        method: "POST",
        body: JSON.stringify(body),
      });
    },
    cancel() {
      pending = null;
      attempt += 1;
    },
  };
}

/// Remembers "Not now" on the suggestion to turn remote MCP on.
export const ASSISTANT_DISMISS_KEY = "tend.access.remoteMcpSuggestion";
const GUIDE = "https://github.com/Open330/tend/blob/main/docs/";

/// What the "Connect ChatGPT or Claude" card shows, from the operator-only
/// `remote_mcp` field of `GET /api/devices`: how to connect when remote MCP
/// is on, a dismissible suggestion when this dashboard could turn it on,
/// and nothing otherwise (loopback only, no token, no https address).
export function assistantCard(remoteMcp, { lang = "en", dismissed = false } = {}) {
  const guide = `${GUIDE}${lang === "ko" ? "REMOTE_MCP.ko.md" : "REMOTE_MCP.md"}`;
  if (remoteMcp?.enabled && remoteMcp.url) return { kind: "on", url: remoteMcp.url, guide };
  if (remoteMcp?.eligible && !dismissed) {
    return { kind: "suggest", snippet: "remote_mcp = true", guide };
  }
  return null;
}

/// Remembers dismissing Home's tip that points to Access.
export const ASSISTANT_TIP_KEY = "tend.home.remoteMcpTip";

/// Home's one tip: remote MCP is on and no ChatGPT or Claude (platform
/// `mcp`) is paired yet, and it was not dismissed.
export function assistantTipShown(devicesData, { dismissed = false } = {}) {
  if (dismissed || !devicesData?.remote_mcp?.enabled) return false;
  return !(devicesData.devices || []).some((device) => device.platform === "mcp");
}

/// Keeps Home's tip current: while the page may show it, re-reads pairing at
/// most once per `every` ms (so pairing a client hides it), and an answer
/// that arrives after access was lost, or after a newer read, is dropped.
export function assistantTipController({ load, show, isDismissed, now = () => Date.now(), every = 60_000 }) {
  let generation = 0;
  let checkedAt = -Infinity;
  return {
    update(allowed) {
      if (!allowed || isDismissed()) {
        generation += 1;
        checkedAt = -Infinity;
        show(false);
        return Promise.resolve();
      }
      if (now() - checkedAt < every) return Promise.resolve();
      checkedAt = now();
      const mine = ++generation;
      return load().then(
        (data) => { if (mine === generation) show(assistantTipShown(data, { dismissed: isDismissed() })); },
        () => { if (mine === generation) show(false); },
      );
    },
  };
}

export function remembered(key) {
  try { return globalThis.localStorage?.getItem(key) === "dismissed"; } catch { return false; }
}

export function openAccessManager(request, { login = true, devices: pairing = false, workStart = false, showConnection = false } = {}) {
  const lang = languageOf(navigator.languages || [navigator.language]);
  const words = stringsFor(lang);
  const dialog = document.createElement("dialog");
  dialog.className = "share-dialog";
  dialog.innerHTML = `<h2>${showConnection ? words.pairPhone : words.pairAccess}</h2>
    <p class="access-current"></p>
    <p class="share-message" role="status"></p>
    <section class="access-devices-section" hidden>
    <h3>${words.pairDevices}</h3>
    <button type="button" class="access-show-qr">${words.pairQr}</button>
    <div class="access-connect" hidden>
      <p class="access-connect-message" role="status"></p>
      <canvas class="access-qr" role="img" aria-label="${words.pairQr}" hidden></canvas>
      <p class="access-address"></p>
    </div>
    <p>${words.pairSafety}</p>
    <form class="access-pair-device"><label>${words.pairCode}<input name="code" autocomplete="off" autocapitalize="characters" maxlength="16" placeholder="BCDF-GHJK" required></label><button type="submit">${words.pairLookUp}</button></form>
    <form class="access-approve-device" hidden>
      <p class="access-approve-what"></p>
      <p>${words.pairCheckName}</p>
      <fieldset class="access-approve-principal" hidden>
        <legend>${words.pairPrincipalLegend}</legend>
        <label><input type="radio" name="principal" value="external" checked> ${words.pairPrincipalExternal}</label>
        <label><input type="radio" name="principal" value="device"> ${words.pairPrincipalDevice}</label>
        <label class="access-approve-extname">${words.pairExternalName}<input name="external_name" autocomplete="off" maxlength="64" placeholder="dots"></label>
      </fieldset>
      <label class="access-approve-operate" hidden><input type="checkbox" name="operate"> ${words.pairOperateGrant}</label>
      <p class="access-approve-launch" hidden>${workStart ? `${words.pairStartGrant} ${words.pairStartWarning}` : words.pairStartOff}</p>
      <div class="access-approve-buttons"><button type="submit">${words.pairApprove}</button> <button type="button" class="access-approve-cancel">${words.pairCancel}</button></div>
    </form>
    <div class="access-assistant" hidden></div>
    <p>${words.pairDeviceLifetime}</p>
    <div class="access-devices"></div>
    </section>
    <section class="access-login-section">
    <h3>Operators</h3>
    <p>Operators have full control. Members of the identity provider's operator group are allowed automatically and aren't listed. Other accounts become operators by entering the access token once.</p>
    <div class="access-operators"></div>
    <h3>Viewers</h3>
    <p>Viewers can see the dashboard but not change anything. Add an email address, or <code>*@domain</code> for everyone at that domain; the provider must have verified the address.</p>
    <form class="access-add-viewer"><label>Add viewer<input name="rule" autocomplete="off" maxlength="300" placeholder="ann@example.com or *@example.com" required></label><button type="submit">Add viewer</button></form>
    <div class="access-viewers"></div>
    </section>
    <button type="button" class="share-close">${words.pairClose}</button>`;
  const current = dialog.querySelector(".access-current");
  const message = dialog.querySelector(".share-message");
  const operators = dialog.querySelector(".access-operators");
  const viewers = dialog.querySelector(".access-viewers");
  const form = dialog.querySelector(".access-add-viewer");
  const deviceSection = dialog.querySelector(".access-devices-section");
  const deviceList = dialog.querySelector(".access-devices");
  const assistant = dialog.querySelector(".access-assistant");
  const pairForm = dialog.querySelector(".access-pair-device");
  const approveForm = dialog.querySelector(".access-approve-device");
  const approveWhat = approveForm.querySelector(".access-approve-what");
  const approveOperate = approveForm.querySelector(".access-approve-operate");
  const approvePrincipal = approveForm.querySelector(".access-approve-principal");
  const approveExtName = approveForm.querySelector(".access-approve-extname");
  const pairingFlow = devicePairing(request);
  // `read`: a remote MCP client that may only read decisions.
  const scopeLabel = (scope) => (scope === "operate" ? words.pairOperate : scope === "read" ? words.pairRead : words.pairDecide);
  const showQr = dialog.querySelector(".access-show-qr");
  showQr.addEventListener("click", async () => {
    const connect = dialog.querySelector(".access-connect");
    const status = dialog.querySelector(".access-connect-message");
    const canvas = dialog.querySelector(".access-qr");
    connect.hidden = false;
    if (window.location.protocol !== "https:") {
      status.textContent = words.pairQrUnavailable;
      return;
    }
    showQr.disabled = true;
    try {
      const { address, width, modules } = await request("/api/devices/pairing-qr", {
        method: "POST",
        body: JSON.stringify({ origin: window.location.origin }),
      });
      const size = 4, quiet = 4;
      canvas.width = canvas.height = (width + 2 * quiet) * size;
      const context = canvas.getContext("2d");
      context.fillStyle = "#fff";
      context.fillRect(0, 0, canvas.width, canvas.height);
      context.fillStyle = "#000";
      modules.forEach((dark, index) => {
        if (dark) context.fillRect((index % width + quiet) * size, (Math.floor(index / width) + quiet) * size, size, size);
      });
      canvas.hidden = false;
      showQr.hidden = true;
      dialog.querySelector(".access-address").textContent = address;
      status.textContent = words.pairQrHelp;
    } catch (error) {
      status.textContent = error.status === 400 ? words.pairQrUnavailable : words.pairQrFailed;
      showQr.disabled = false;
    }
  });
  deviceSection.hidden = !pairing;
  dialog.querySelector(".access-login-section").hidden = !login;
  const when = (seconds) => new Date(seconds * 1000).toLocaleString();
  const note = (text) => {
    const p = document.createElement("p");
    p.textContent = text;
    return p;
  };

  function row(text, title, onRemove) {
    const item = document.createElement("div");
    item.className = "share-row";
    const label = document.createElement("p");
    label.textContent = text;
    if (title) label.title = title;
    item.append(label);
    if (onRemove) {
      const remove = document.createElement("button");
      remove.type = "button";
      remove.textContent = words.pairRemove;
      remove.addEventListener("click", async () => {
        remove.disabled = true;
        try {
          await onRemove();
        } catch (error) {
          message.textContent = error.message;
          remove.disabled = false;
        }
      });
      item.append(remove);
    }
    return item;
  }

  function renderOperators(data) {
    const account = data.account || { role: "operator", via: "token" };
    current.textContent = account.via === "token"
      ? words.pairTokenOperator
      : `Signed in as ${account.email || `subject ${account.subject}`} · ${account.role} · ${VIA[account.via] || account.via}`;
    operators.replaceChildren();
    if (!data.enrollment) {
      operators.append(note("Registering accounts is turned off (dashboard.login.enrollment = false); only the operator group can operate."));
    }
    if (!data.operators.length) operators.append(note("No registered accounts yet."));
    for (const operator of data.operators) {
      const who = operator.email || `subject ${operator.subject}`;
      const flags = [
        operator.current ? "you" : null,
        operator.active ? null : "other issuer, not honored",
      ].filter(Boolean);
      operators.append(row(
        `${who}${flags.length ? ` (${flags.join(", ")})` : ""} · registered ${when(operator.created_at)} · last sign-in ${when(operator.last_seen_at)}`,
        `issuer ${operator.issuer} · subject ${operator.subject}`,
        async () => {
          if (operator.current && !window.confirm("Remove your own account? This browser will be signed out.")) {
            throw new Error("");
          }
          await request(`/api/operators/${encodeURIComponent(operator.id)}/remove`, { method: "POST" });
          if (operator.current) { window.location.reload(); return; }
          await refresh();
          message.textContent = "Operator removed and signed out.";
        },
      ));
    }
  }

  function renderViewers(data) {
    viewers.replaceChildren();
    if (data.viewer_group) {
      viewers.append(note(`Members of the provider group "${data.viewer_group}" are viewers (set in the configuration).`));
    }
    if (!data.rules.length) viewers.append(note("No viewer rules yet."));
    for (const rule of data.rules) {
      const flags = [
        rule.source === "config" ? "from configuration" : null,
        rule.active ? null : "other issuer, not honored",
      ].filter(Boolean);
      const added = rule.created_at ? ` · added ${when(rule.created_at)}` : "";
      viewers.append(row(
        `${describeRule(rule.rule)}${flags.length ? ` (${flags.join(", ")})` : ""}${added}`,
        rule.rule,
        rule.source === "config" ? null : async () => {
          await request(`/api/viewers/${encodeURIComponent(rule.id)}/remove`, { method: "POST" });
          await refresh();
          message.textContent = "Viewer rule removed; its sessions ended.";
        },
      ));
    }
  }

  function renderAssistant(remoteMcp) {
    // The phone dialog stays about the phone.
    const card = showConnection ? null : assistantCard(remoteMcp, { lang, dismissed: remembered(ASSISTANT_DISMISS_KEY) });
    assistant.hidden = !card;
    if (!card) {
      assistant.replaceChildren();
      return;
    }
    const heading = document.createElement("h3");
    const guide = document.createElement("a");
    guide.href = card.guide;
    guide.target = "_blank";
    guide.rel = "noopener";
    guide.textContent = words.assistantGuide;
    if (card.kind === "on") {
      heading.textContent = words.assistantTitle;
      const url = document.createElement("p");
      url.className = "access-assistant-url";
      const code = document.createElement("code");
      code.textContent = card.url;
      const copy = document.createElement("button");
      copy.type = "button";
      copy.textContent = words.assistantCopy;
      copy.addEventListener("click", async () => {
        try {
          await navigator.clipboard.writeText(card.url);
          copy.textContent = words.assistantCopied;
        } catch {
          message.textContent = words.clipboardUnavailable;
        }
      });
      url.append(`${words.assistantUrl} `, code, " ", copy);
      const steps = document.createElement("ol");
      for (const step of words.assistantSteps) {
        const item = document.createElement("li");
        item.textContent = step;
        steps.append(item);
      }
      const notes = note(`${words.assistantNoToken} `);
      notes.append(guide);
      assistant.replaceChildren(heading, note(words.assistantOnLead), url, steps, notes);
      return;
    }
    heading.textContent = words.assistantSuggestTitle;
    const snippet = document.createElement("pre");
    snippet.textContent = card.snippet;
    const actions = document.createElement("p");
    const dismiss = document.createElement("button");
    dismiss.type = "button";
    dismiss.textContent = words.assistantDismiss;
    dismiss.addEventListener("click", () => {
      try { globalThis.localStorage?.setItem(ASSISTANT_DISMISS_KEY, "dismissed"); } catch { /* not remembered */ }
      assistant.hidden = true;
    });
    actions.append(guide, " ", dismiss);
    assistant.replaceChildren(heading, note(words.assistantSuggestLead), snippet, actions);
  }

  function renderDevices(data) {
    renderAssistant(data.remote_mcp);
    deviceList.replaceChildren();
    const push = data.push;
    if (push?.enabled) {
      deviceList.append(note(words.pairNotificationsOn(push.environments.join(", "))));
      if (push.content_allowed) deviceList.append(note(words.pairNotificationsContent));
      if (push.refused_environments?.length) {
        deviceList.append(note(words.pairNotificationsRefused(push.refused_environments.join(", "))));
      }
    } else if (push?.reason) {
      deviceList.append(note(`${words.pairNotificationsOff} · ${push.reason}`));
    }
    if (!data.devices.length) {
      deviceList.append(note(words.pairNoDevices));
      return;
    }
    for (const device of data.devices) {
      const by = device.approved_by?.email || (device.approved_by?.credential === "token" ? words.pairAccessToken : words.pairOperator);
      const operates = device.scope === "operate";
      const item = row(
        `${device.name} (${device.platform}) · ${scopeLabel(device.scope)} · ${words.pairDeviceDetails(by, when(device.created_at), when(device.last_seen_at))}`,
        device.id,
        async () => {
          await request(`/api/devices/${encodeURIComponent(device.id)}/remove`, { method: "POST" });
          await refresh();
          message.textContent = words.pairRemoved;
        },
      );
      if (operates) {
        const limit = document.createElement("button");
        limit.type = "button";
        limit.textContent = words.pairLimit;
        limit.addEventListener("click", async () => {
          limit.disabled = true;
          try {
            await request(`/api/devices/${encodeURIComponent(device.id)}/limit`, { method: "POST" });
            await refresh();
            message.textContent = words.pairLimited;
          } catch (error) {
            message.textContent = error.message;
            limit.disabled = false;
          }
        });
        item.append(limit);
      }
      deviceList.append(item);
    }
    const all = document.createElement("button");
    all.type = "button";
    all.textContent = words.pairRemoveAll;
    all.addEventListener("click", async () => {
      all.disabled = true;
      try {
        await request("/api/devices/remove-all", { method: "POST" });
        await refresh();
        message.textContent = words.pairRemovedAll;
      } catch (error) {
        message.textContent = error.message;
        all.disabled = false;
      }
    });
    deviceList.append(all);
  }

  async function refresh() {
    const [operatorData, viewerData, deviceData] = await Promise.all([
      login ? request("/api/operators", { method: "GET" }) : null,
      login ? request("/api/viewers", { method: "GET" }) : null,
      pairing ? request("/api/devices", { method: "GET" }) : null,
    ]);
    if (operatorData) renderOperators(operatorData);
    else current.textContent = words.pairTokenOperator;
    if (viewerData) renderViewers(viewerData);
    if (deviceData) renderDevices(deviceData);
  }

  // Look the code up first (grants nothing), show what asked and for
  // what, then approve that exact request.
  pairForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    const input = pairForm.elements.code;
    const button = pairForm.querySelector("button");
    // The code approved later is exactly the one looked up now, never what
    // the field holds when the answer arrives.
    const code = input.value;
    button.disabled = true;
    input.disabled = true;
    try {
      const asked = await pairingFlow.lookup(code);
      if (!asked) return;
      approveWhat.textContent = `${asked.name} (${asked.platform}) · ${scopeLabel(asked.scope)}`;
      // A remote MCP authorization may become an external participant. Offer
      // the choice and default to external — so following the browser flow
      // for a client meant to be external never silently grants Fleet-wide
      // device access. A plain phone pairing shows no choice (device only).
      const external = Boolean(asked.external_eligible);
      approvePrincipal.hidden = !external;
      if (external) {
        approveForm.elements.principal.value = "external";
        approveForm.elements.external_name.value = asked.name || "";
      }
      const asDevice = !external;
      approveOperate.hidden = asDevice ? asked.scope !== "operate" : true;
      approveForm.querySelector(".access-approve-launch").hidden = approveOperate.hidden;
      approveForm.elements.operate.checked = false;
      approveExtName.hidden = !external;
      approveForm.hidden = false;
      pairForm.hidden = true;
      message.textContent = "";
    } catch (error) {
      message.textContent = error.message;
    } finally {
      button.disabled = false;
      input.disabled = false;
    }
  });

  // When the operator flips device↔external on an eligible request, show the
  // device scope controls only for a device approval and the name only for an
  // external one.
  approvePrincipal.addEventListener("change", () => {
    const asExternal = approveForm.elements.principal.value === "external";
    approveExtName.hidden = !asExternal;
    approveOperate.hidden = asExternal;
    approveForm.querySelector(".access-approve-launch").hidden = asExternal;
  });

  function closeApproval() {
    pairingFlow.cancel();
    approveForm.hidden = true;
    approvePrincipal.hidden = true;
    pairForm.hidden = false;
    pairForm.elements.code.value = "";
  }

  approveForm.querySelector(".access-approve-cancel").addEventListener("click", closeApproval);

  approveForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    const button = approveForm.querySelector("button[type=submit]");
    button.disabled = true;
    try {
      // External only when the request is eligible AND the operator chose it.
      const asExternal =
        !approvePrincipal.hidden && approveForm.elements.principal.value === "external";
      if (asExternal) {
        const name = approveForm.elements.external_name.value.trim();
        if (!name) throw new Error(words.pairExternalNameMissing);
        await pairingFlow.approve({ external: true, name });
      } else {
        const scope =
          !approveOperate.hidden && approveForm.elements.operate.checked ? "operate" : "decide";
        await pairingFlow.approve({ scope });
      }
      closeApproval();
      await refresh();
      message.textContent = words.pairPaired;
    } catch (error) {
      message.textContent = error.message;
    } finally {
      button.disabled = false;
    }
  });

  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const input = form.elements.rule;
    const button = form.querySelector("button");
    button.disabled = true;
    try {
      await request("/api/viewers", {
        method: "POST",
        body: JSON.stringify({ rule: toRule(input.value) }),
      });
      input.value = "";
      await refresh();
      message.textContent = "Viewer added.";
    } catch (error) {
      message.textContent = error.message;
    } finally {
      button.disabled = false;
    }
  });
  dialog.querySelector(".share-close").addEventListener("click", () => dialog.close());
  dialog.addEventListener("close", () => dialog.remove());
  document.body.append(dialog);
  dialog.showModal();
  if (showConnection) showQr.click();
  refresh().catch((error) => { message.textContent = error.message; });
}
