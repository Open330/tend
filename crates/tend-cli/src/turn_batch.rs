//! CLI group rollups and batch actions share the daemon's reconciled Home card identities.
use std::collections::BTreeMap;
use std::fmt::Write;

use crate::Client;
use anyhow::{bail, Context, Result};
use serde_json::Value;
use tend::home_board::triage::{Action, Batch, Target};
use time::OffsetDateTime;

#[derive(Debug, clap::Args)]
#[command(group(clap::ArgGroup::new("selection").required(true).args(["ids", "host"])))]
pub(crate) struct Args {
    #[arg(value_enum)]
    action: Choice,
    /// Card IDs from status --expand-turn.
    ids: Vec<String>,
    /// Select the displayed group on this host. Without --project, selects the unprojected group.
    #[arg(long)]
    host: Option<String>,
    #[arg(long, requires = "host", conflicts_with = "system")]
    project: Option<String>,
    /// Select the host's "From tend itself" group.
    #[arg(long, requires = "host")]
    system: bool,
    /// Outside re-check instant (RFC 3339). Defaults to 30 days, capped by each deadline.
    #[arg(long)]
    recheck: Option<String>,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum Choice {
    Waiting,
    SnoozeProject,
}

pub(crate) async fn run(client: &Client, args: Args) -> Result<()> {
    let board = client.home_turn().await?;
    let cards = board["cards"]
        .as_object()
        .context("Home cards unavailable")?;
    let mut selected = Vec::new();
    if let Some(host) = args.host {
        selected.extend(cards.iter().filter(|(_, card)| {
            card["host"] == host
                && card["counted"] == true
                && (card["system"] == true) == args.system
                && (args.system || card["project"].as_str() == args.project.as_deref())
        }));
    } else {
        for id in &args.ids {
            selected.push(crate::review_cmd::find_card(&board, id)?);
        }
    }
    if selected.is_empty() {
        bail!("no cards in that group");
    }
    let mut named = BTreeMap::new();
    for (id, card) in selected {
        let target: Target = serde_json::from_value(card["triage"].clone())
            .context("refresh Your turn or upgrade tendd for batch triage")?;
        named.insert(target.authority.clone(), (id, target));
    }
    let recheck_at = args
        .recheck
        .as_deref()
        .map(|s| OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339))
        .transpose()?;
    if recheck_at.is_some() && matches!(args.action, Choice::SnoozeProject) {
        bail!("--recheck applies to waiting");
    }
    let until = recheck_at.unwrap_or_else(|| OffsetDateTime::now_utc() + time::Duration::days(30));
    let mut refused = 0;
    let targets: Vec<_> = named.values().map(|(_, target)| target.clone()).collect();
    for chunk in targets.chunks(8) {
        let action = match args.action {
            Choice::Waiting => Action::Waiting(tend::collaboration::outside::Plan {
                recheck_at: until,
                note: None,
            }),
            Choice::SnoozeProject => Action::SnoozeProject,
        };
        for receipt in client
            .home_triage(&Batch {
                cards: chunk.to_vec(),
                action,
            })
            .await?
        {
            let id = named
                .get(&receipt.authority)
                .context("unknown card in triage receipt")?
                .0;
            let status = receipt.error.as_deref().unwrap_or("saved");
            println!("{}  {}", clean(id), clean(status));
            refused += usize::from(receipt.error.is_some());
        }
    }
    if refused > 0 {
        bail!("{refused} cards could not be updated");
    }
    Ok(())
}

fn clean(text: &str) -> String {
    tend::fleet::sanitize_terminal_text(text).replace(['\n', '\t'], " ")
}

pub(crate) fn groups(board: &Value, expanded: bool, include: impl Fn(&Value) -> bool) -> String {
    let mut groups = BTreeMap::new();
    for (id, card) in board["cards"].as_object().into_iter().flatten() {
        if card["counted"] != true || !include(card) {
            continue;
        }
        let system = card["system"] == true;
        let project = card["project"].as_str().filter(|_| !system);
        let host = card["host"].as_str().unwrap_or("local");
        groups
            .entry((system, project, host))
            .or_insert_with(Vec::new)
            .push((id, card));
    }
    let mut out = String::new();
    for ((system, project, host), cards) in groups {
        let label = if system {
            "From tend itself"
        } else {
            project.unwrap_or("No project")
        };
        let urgent = cards
            .iter()
            .filter(|(_, card)| card["urgent"] == true)
            .count();
        let urgency = if urgent > 0 {
            format!(" · {urgent} urgent")
        } else {
            String::new()
        };
        let _ = writeln!(
            out,
            "  {} · {} ({}){urgency}",
            clean(label),
            clean(host),
            cards.len()
        );
        if expanded {
            for (id, card) in cards {
                let reason = match card["snooze_wake"]["reason"].as_str() {
                    Some("your_turn") => " · Returned because Your turn changed in this project.",
                    Some("fyi") => " · Returned because a project FYI changed.",
                    Some("backlog") => " · Returned because the project backlog changed.",
                    Some("scheduled") => " · Returned because scheduled project work changed.",
                    Some("cap") => " · Returned at the deadline or 30-day limit.",
                    _ => "",
                };
                let _ = writeln!(
                    out,
                    "    {}  {}{reason}",
                    clean(id),
                    clean(card["title"].as_str().unwrap_or(""))
                );
            }
        }
    }
    if !expanded && !out.is_empty() {
        out.push_str("  --expand-turn lists the cards in each group\n");
    }
    out
}
