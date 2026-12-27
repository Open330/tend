//! CLI access to the same worker routing and permission contract as `tend_call_peer`.
use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::{json, Value};
use tend::{config::Config, ipc::Client};

#[derive(Debug, Parser)]
#[command(subcommand_negates_reqs = true, args_conflicts_with_subcommands = true)]
#[allow(clippy::struct_excessive_bools)] // independent CLI switches, not internal state
pub(crate) struct Args {
    /// Worker provider (codex/claude), auto for an opposite-provider review, or @alias.
    ///
    /// Advanced targeting accepts an exact pane, role:<role>, or
    /// a project/task/role[@alias] path.
    #[arg(required = true)]
    pub target: Option<String>,
    /// Bounded instructions. Review and question requests are read-only.
    #[arg(required_unless_present = "preview")]
    pub body: Option<String>,
    /// Show the current target or proposed worker without sending or starting anything.
    #[arg(long)]
    pub preview: bool,
    #[arg(long, default_value = "review", value_parser = ["review", "question", "task"])]
    pub intent: String,
    /// Authorize edits within the user's delegated scope; requires --intent task.
    #[arg(long)]
    pub execute: bool,
    /// Require this exact conversation; protected primaries then need explicit acceptance.
    #[arg(long)]
    pub context_bound: bool,
    /// The user told you to deliver to this exact session: a protected
    /// primary takes it at its next turn boundary instead of holding it for
    /// acceptance.
    #[arg(long)]
    pub user_authorized: bool,
    /// Reuse workers only; do not create one when missing.
    #[arg(long)]
    pub no_spawn: bool,
    /// Wait for the structured reply instead of returning its durable request id.
    #[arg(long)]
    pub wait: bool,
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..=crate::mcp::MAX_WAIT_SECS))]
    pub timeout_secs: u64,
    #[arg(long = "path")]
    pub paths: Vec<String>,
    #[command(subcommand)]
    action: Option<Action>,
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Allow read-only reviews to wake this agent's pane when idle.
    AcceptReviews { setting: ReviewSetting },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ReviewSetting {
    On,
    Off,
}

async fn set_review_opt_in(client: &Client, setting: ReviewSetting) -> Result<()> {
    let origin = crate::mcp::resolve_collaboration_origin(client)
        .await
        .map_err(anyhow::Error::msg)?;
    let room = client.collaboration_context(&origin).await?;
    let enabled = matches!(setting, ReviewSetting::On);
    let pane = room.current.pane.clone();
    tokio::task::spawn_blocking(move || {
        tend::collaboration::protected_review::set_review_opt_in(&room.current, enabled)
    })
    .await?
    .map_err(anyhow::Error::msg)?;
    let setting = if enabled { "on" } else { "off" };
    println!("Review wake is {setting} for {pane}");
    Ok(())
}

pub(crate) async fn run(client: &Client, config: &Config, args: Args) -> Result<()> {
    if let Some(Action::AcceptReviews { setting }) = args.action {
        return set_review_opt_in(client, setting).await;
    }
    let target = args.target.context("missing peer target")?;
    let mut request = json!({
        "target": target, "body": args.body, "intent": args.intent,
        "execute": args.execute, "context_bound": args.context_bound,
        "wait": args.wait, "timeout_secs": args.timeout_secs, "paths": args.paths,
    });
    // Omission preserves the user's auto_spawn_workers policy.
    if args.no_spawn {
        request["spawn_if_missing"] = json!(false);
    }
    if args.user_authorized {
        request["user_authorized"] = json!(true);
    }
    if args.preview {
        return preview(client, config, &request).await;
    }
    let result = Box::pin(crate::mcp::call_peer(client, &request, config)).await;
    print_result(&result)
}

async fn preview(client: &Client, config: &Config, request: &Value) -> Result<()> {
    let description = crate::mcp::preview_peer(client, request, config)
        .await
        .map_err(anyhow::Error::msg)?;
    println!("Delivery preview → {description}");
    Ok(())
}

fn print_result(result: &Value) -> Result<()> {
    let text = result["content"][0]["text"]
        .as_str()
        .context("peer call returned no receipt")?;
    if result["isError"].as_bool() == Some(true) {
        bail!("{text}");
    }
    // Keep correlation data even on timeout; never hide an already-sent request.
    let receipt: Value = serde_json::from_str(text).context("invalid peer receipt")?;
    println!("{text}");
    if receipt["sent"] == false {
        bail!(
            "peer request was not dispatched; inspect the readiness/launch receipt before retrying"
        );
    }
    if receipt["reason"] == "timeout" {
        bail!("peer reply timed out; resume the same request with tend msg wait REQUEST_ID");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn review_defaults_do_not_wait_or_escalate_permissions() {
        let args = Args::try_parse_from(["peer", "%16", "Read-only review"]).unwrap();
        assert_eq!(args.intent, "review");
        assert!(!args.execute && !args.context_bound && !args.wait && !args.no_spawn);
        assert!(Args::try_parse_from(["peer", "codex", "review", "--timeout-secs", "0"]).is_err());
    }

    #[test]
    fn preview_accepts_a_target_without_instructions() {
        let args = Args::try_parse_from(["delegate", "codex", "--preview"]).unwrap();
        assert!(args.preview && args.body.is_none());
        assert!(Args::try_parse_from(["delegate", "codex"]).is_err());
    }

    #[test]
    fn review_opt_in_is_a_separate_command() {
        for value in ["on", "off"] {
            let args = Args::try_parse_from(["peer", "accept-reviews", value]).unwrap();
            assert!(matches!(args.action, Some(Action::AcceptReviews { .. })));
            assert!(args.target.is_none());
        }
        assert!(Args::try_parse_from(["peer", "accept-reviews", "yes"]).is_err());
        assert!(Args::try_parse_from(["peer", "accept-reviews", "on", "--execute"]).is_err());
    }

    #[test]
    fn peer_errors_are_not_successful_delivery() {
        assert!(
            print_result(&json!({"isError": true,"content":[{"text":"no worker available"}]}))
                .is_err()
        );
        assert!(print_result(
            &json!({"content":[{"text":"{\"request_id\":\"req_1\",\"reason\":\"timeout\"}"}]})
        )
        .is_err());
        assert!(print_result(&json!({"content":[{"text":"{\"request_id\":\"req_1\",\"reason\":\"sent_without_waiting\"}"}]})).is_ok());
    }
    #[test]
    fn a_created_but_unready_worker_is_not_cli_success() {
        for reason in [
            "launch_pending",
            "worker_spawn_failed",
            "worker_spawn_disabled",
        ] {
            let text = json!({"sent": false, "reason": reason, "launch_id":"known"}).to_string();
            assert!(print_result(&json!({"content":[{"text":text}]})).is_err());
        }
    }
}
