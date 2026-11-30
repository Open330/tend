//! One private app-server connection for a task's Codex TUI. Forward every
//! unrelated message and leave unanswered requests with the TUI.

use anyhow::{bail, Context, Result};
use futures_util::{stream::FuturesUnordered, SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    process::Stdio,
    time::Duration,
};
use tend::{
    adapters::hook::HookPlace,
    ipc::Client,
    provider_approval::{Choice, OPEN_AGENT},
    AgentEvent, AgentId, AgentKind,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixListener,
    process::Command,
};
use tokio_tungstenite::tungstenite::Message;

fn command(words: &[String]) -> Result<Command> {
    let (program, args) = words.split_first().context("missing Codex command")?;
    let mut cmd = Command::new(program);
    cmd.args(args).kill_on_drop(true);
    Ok(cmd)
}

async fn fallback(argv: &[String]) -> Result<i32> {
    Ok(command(argv)?.status().await?.code().unwrap_or(1))
}

/// A remote TUI skips Codex's local trust dialog. Only use it when the
/// exact checkout was already trusted in the provider config it will read.
fn explicitly_trusted(profile: &Path, cwd: &Path) -> bool {
    let Some(cwd) = cwd.to_str() else {
        return false;
    };
    std::fs::read_to_string(profile.join("config.toml"))
        .ok()
        .and_then(|text| text.parse::<toml::Value>().ok())
        .and_then(|config| {
            config
                .get("projects")?
                .get(cwd)?
                .get("trust_level")?
                .as_str()
                .map(|value| value == "trusted")
        })
        .unwrap_or(false)
}

fn profile(argv: &[String]) -> Option<std::path::PathBuf> {
    match argv {
        [program] => {
            // An aas shim may supply a different profile at exec. It must
            // retain the provider's own local trust flow.
            let resolved = which::which(program).ok()?;
            if resolved.parent()?.ends_with("aas/shims") {
                return None;
            }
            crate::init::integration::codex_home()
        }
        [env, bindings @ .., _program] if tend::shell::program_name(env) == "env" => bindings
            .iter()
            .rev()
            .find_map(|arg| {
                arg.strip_prefix("CODEX_HOME=")
                    .filter(|value| !value.is_empty())
            })
            .map(std::path::PathBuf::from),
        _ => None,
    }
}

async fn supports_remote(argv: &[String]) -> bool {
    let Ok(mut check) = command(argv) else {
        return false;
    };
    check
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .arg("--help");
    tokio::time::timeout(Duration::from_secs(3), check.output())
        .await
        .ok()
        .and_then(Result::ok)
        .is_some_and(|output| {
            output.status.success()
                && String::from_utf8_lossy(&output.stdout).contains("--remote <")
        })
}

pub(super) async fn run(client: &Client, server: &str, tui: &str) -> Result<i32> {
    let server: Vec<String> = serde_json::from_str(server)?;
    let mut tui: Vec<String> = serde_json::from_str(tui)?;
    // The server and TUI have the same program prefix (direct or aas).
    let prefix_len = server.len().checked_sub(2).context("missing app server")?;
    anyhow::ensure!(
        server
            .get(prefix_len)
            .is_some_and(|arg| arg == "app-server")
            && tui.get(..prefix_len) == server.get(..prefix_len),
        "Codex launch programs differ"
    );
    let launcher = &tui[..prefix_len];
    let trusted = profile(launcher).is_some_and(|profile| {
        std::env::current_dir()
            .ok()
            .and_then(|cwd| cwd.canonicalize().ok())
            .is_some_and(|cwd| explicitly_trusted(&profile, &cwd))
    });
    if !trusted || !supports_remote(launcher).await {
        return fallback(&tui).await;
    }

    // A short private path also fits macOS's Unix-domain sockaddr limit.
    let private = tempfile::Builder::new()
        .prefix("tend-approval-")
        .tempdir_in("/tmp")?;
    let socket = private.path().join("codex.sock");
    let listener = UnixListener::bind(&socket)?;
    let mut app = command(&server)?
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("start the task's Codex app server")?;
    let endpoint = format!("unix://{}", socket.display());
    tui.splice(prefix_len..prefix_len, ["--remote".into(), endpoint]);
    let mut terminal = command(&tui)?
        .spawn()
        .context("start the task's Codex TUI")?;
    let transport = relay(client, &listener, &mut app);
    tokio::pin!(transport);
    tokio::select! {
        // The TUI may quit without connecting (for example while showing help).
        status = terminal.wait() => Ok(status?.code().unwrap_or(1)),
        result = &mut transport => {
            result?;
            Ok(terminal.wait().await?.code().unwrap_or(1))
        }
    }
}

#[derive(Debug)]
struct Approval<'a> {
    id: &'a Value,
    session: &'a str,
    params: &'a Value,
    deny: &'static str,
}

fn approval(message: &Value) -> Option<Approval<'_>> {
    if message.get("method")?.as_str()? != "item/commandExecution/requestApproval" {
        return None;
    }
    let id = message.get("id")?;
    if !(id.is_string() || id.is_i64()) {
        return None;
    }
    let params = message.get("params")?;
    if params
        .get("networkApprovalContext")
        .is_some_and(|value| !value.is_null())
        || params
            .get("command")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    {
        return None;
    }
    let mut deny = "decline";
    if let Some(options) = params.get("availableDecisions").and_then(Value::as_array) {
        let offers = |choice: &str| options.iter().any(|option| option == choice);
        if !offers("accept") {
            return None;
        }
        if !offers("decline") {
            if !offers("cancel") {
                return None;
            }
            deny = "cancel";
        }
    }
    Some(Approval {
        id,
        session: params.get("threadId")?.as_str()?,
        params,
        deny,
    })
}

fn fallback_thread(message: &Value) -> Option<&str> {
    match message.get("method")?.as_str()? {
        "item/commandExecution/requestApproval"
        | "item/fileChange/requestApproval"
        | "item/permissions/requestApproval" => message.pointer("/params/threadId")?.as_str(),
        _ => None,
    }
}

fn wait_event(session: &str) -> AgentEvent {
    let place = HookPlace::resolve(AgentKind::Codex);
    let pane = place.pane.clone();
    place.bind(AgentEvent::NotificationFired {
        id: AgentId {
            session_id: session.into(),
            kind: AgentKind::Codex,
            pane,
            tmux_socket: None,
            surface: None,
            cwd: std::env::current_dir()
                .ok()
                .as_deref()
                .and_then(Path::to_str)
                .map(str::to_owned),
        },
        level: tend::event::NotificationLevel::NeedsChoice,
        message: OPEN_AGENT.into(),
        at: time::OffsetDateTime::now_utc(),
    })
}

async fn relay(
    client: &Client,
    listener: &UnixListener,
    app: &mut tokio::process::Child,
) -> Result<()> {
    let (stream, _) = listener.accept().await?;
    let mut terminal = tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::accept_async(stream),
    )
    .await??;
    let mut input = app.stdin.take().context("app server stdin")?;
    let mut output = BufReader::new(app.stdout.take().context("app server stdout")?).lines();
    let mut pending = HashMap::new();
    let mut decided_by_tend = HashSet::new();
    let mut choices = FuturesUnordered::new();
    loop {
        tokio::select! {
            biased;
            incoming = terminal.next() => {
                let Some(incoming) = incoming else { return Ok(()) };
                let message = incoming?;
                match message {
                    Message::Text(text) => {
                        if let Ok(value) = serde_json::from_str::<Value>(&text) {
                            if value.get("method").is_none() {
                                if let Some(id) = value.get("id") {
                                    if decided_by_tend.contains(id) {
                                        continue;
                                    }
                                    pending.remove(id);
                                }
                            }
                        }
                        input.write_all(text.as_bytes()).await?;
                        input.write_all(b"\n").await?;
                    }
                    Message::Close(_) => return Ok(()),
                    _ => {}
                }
            }
            outgoing = output.next_line() => {
                let Some(line) = outgoing? else { bail!("Codex app server disconnected") };
                if let Ok(value) = serde_json::from_str::<Value>(&line) {
                    if let Some(request) = approval(&value).filter(|request| !decided_by_tend.contains(request.id)) {
                        let id = request.id.clone();
                        let token = uuid::Uuid::new_v4();
                        let agent = wait_event(request.session).id().clone();
                        // Preserve all provider fields for the operator. Render
                        // only as text. Oversized detail falls back in tendd.
                        let detail = serde_json::to_string_pretty(request.params)?;
                        let deny = request.deny;
                        let (cancel, connected) = tokio::sync::oneshot::channel::<()>();
                        pending.insert(id.clone(), (token, cancel));
                        choices.push(async move {
                            let choice = tokio::select! {
                                biased;
                                _ = connected => None,
                                choice = client.provider_permission(&agent, "Codex command", &detail) => choice,
                            };
                            (id, token, choice, deny)
                        });
                    } else if value.get("method").and_then(Value::as_str) == Some("serverRequest/resolved") {
                        if let Some(id) = value.pointer("/params/requestId") {
                            pending.remove(id);
                        }
                    } else if let Some(thread) = fallback_thread(&value) {
                        let event = wait_event(thread);
                        let client = client.clone();
                        tokio::spawn(async move { let _ = client.ingest(&event).await; });
                    }
                }
                terminal.send(Message::Text(line.into())).await?;
            }
            Some((id, token, choice, deny)) = choices.next(), if !choices.is_empty() => {
                if pending.get(&id).is_none_or(|(current, _)| *current != token) {
                    continue;
                }
                pending.remove(&id);
                if let Some(choice) = choice {
                    decided_by_tend.insert(id.clone());
                    let decision = match choice { Choice::AllowOnce => "accept", Choice::Deny => deny };
                    let reply = json!({"id": id, "result": {"decision": decision}});
                    input.write_all(&serde_json::to_vec(&reply)?).await?;
                    input.write_all(b"\n").await?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_approval_uses_the_exact_denial_the_provider_offers() {
        let command = |decisions| {
            json!({
                "method": "item/commandExecution/requestApproval",
                "id": 18,
                "params": {"threadId": "codex-thread", "command": "echo fixture", "availableDecisions": decisions}
            })
        };
        let prompt = command(["accept", "cancel"]);
        let request = approval(&prompt).unwrap();
        assert_eq!(request.id, &json!(18));
        assert_eq!(request.session, "codex-thread");
        assert_eq!(request.deny, "cancel");
        let prompt = command(["accept", "decline"]);
        assert_eq!(approval(&prompt).unwrap().deny, "decline");
        assert!(approval(&command(["acceptForSession", "cancel"])).is_none());
        let mut network = command(["accept", "cancel"]);
        network["params"]["networkApprovalContext"] = json!({});
        assert!(approval(&network).is_none());
    }
}
