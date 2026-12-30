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
    /// ID@REVISION selections from status --expand-turn. Plain IDs fetch the current revision.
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
    let mut refused = 0;
    if let Some(host) = args.host {
        selected = group_selection(cards, &host, args.project.as_deref(), args.system)?;
        warn_current_revisions();
    } else {
        if args.ids.iter().any(|id| split_selection(id).is_none()) {
            warn_current_revisions();
        }
        for selection in &args.ids {
            if let Some((id, seen)) = split_selection(selection) {
                if let Some(found) = displayed_card(cards, id, seen) {
                    selected.push(found);
                } else {
                    eprintln!("{}  changed since shown", clean(id));
                    refused += 1;
                }
            } else {
                selected.push(crate::review_cmd::find_card(&board, selection)?);
            }
        }
    }
    if selected.is_empty() && refused == 0 {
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

fn group_selection<'a>(
    cards: &'a serde_json::Map<String, Value>,
    host: &str,
    project: Option<&str>,
    system: bool,
) -> Result<Vec<(&'a String, &'a Value)>> {
    let candidates: Vec<_> = cards
        .iter()
        .filter(|(_, card)| {
            card["host"] == host && card["counted"] == true && (card["system"] == true) == system
        })
        .collect();
    let project_id = project
        .map(|project| {
            if candidates
                .iter()
                .any(|(_, card)| card["project_id"] == project)
            {
                return Ok(project);
            }
            let ids: std::collections::BTreeSet<_> = candidates
                .iter()
                .filter(|(_, card)| card["project"] == project)
                .filter_map(|(_, card)| project_key(card))
                .collect();
            if ids.len() > 1 {
                bail!("multiple projects share that name on {host}; select cards with ID@REVISION");
            }
            Ok(ids.first().copied().unwrap_or(project))
        })
        .transpose()?;
    Ok(candidates
        .into_iter()
        .filter(|(_, card)| system || project_key(card) == project_id)
        .collect())
}

fn split_selection(selection: &str) -> Option<(&str, &str)> {
    selection
        .rsplit_once('@')
        .filter(|(_, seen)| seen.len() == 64 && seen.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn displayed_card<'a>(
    cards: &'a serde_json::Map<String, Value>,
    id: &str,
    revision: &str,
) -> Option<(&'a String, &'a Value)> {
    cards
        .get_key_value(id)
        .filter(|(_, card)| card["revision"] == revision)
}

fn warn_current_revisions() {
    eprintln!("Warning: selection uses current card revisions. Use ID@REVISION from tend status --expand-turn to bind the selection to what you saw.");
}

fn project_key(card: &Value) -> Option<&str> {
    card["project_id"]
        .as_str()
        .or_else(|| card["project"].as_str())
}

fn clean(text: &str) -> String {
    tend::fleet::sanitize_terminal_text(text).replace(['\n', '\t'], " ")
}

pub(crate) fn show_stale(board: &Value, json: bool) -> Result<()> {
    if board["counts"]["stale"].as_u64().is_none() {
        bail!("upgrade tendd to list Stale cards");
    }
    let cards: Vec<_> = board["cards"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, card)| card["stale"] == true)
        .map(|(id, card)| {
            serde_json::json!({
                "selection": format!("{id}@{}", card["revision"].as_str().unwrap_or_default()),
                "host": card["host"],
                "title": card["title"],
                "waiting": card["can_wait_outside"] == true,
                "snooze_project": card["triage"]["project_revision"].is_string(),
                "close": card["stale_close"] == true,
            })
        })
        .collect();
    let partial = board["counts"]["coverage"] == "partial";
    if json {
        println!(
            "{}",
            serde_json::json!({
                "cards": cards, "coverage": board["counts"]["coverage"], "partial_hosts": board["partial_hosts"]
            })
        );
        return Ok(());
    }
    let suffix = if partial { "+" } else { "" };
    println!("Stale ({}{suffix})", cards.len());
    for card in cards {
        let actions = [
            ("waiting", "Waiting on me"),
            ("snooze_project", "Snooze project"),
            ("close", "Close (dismiss)"),
        ]
        .into_iter()
        .filter_map(|(key, label)| (card[key] == true).then_some(label))
        .collect::<Vec<_>>();
        let label = if actions.is_empty() {
            "Open in Your turn".into()
        } else {
            actions.join(" / ")
        };
        println!(
            "  {}  {} · {} · {label}",
            clean(card["selection"].as_str().unwrap_or_default()),
            clean(card["host"].as_str().unwrap_or_default()),
            clean(card["title"].as_str().unwrap_or_default())
        );
    }
    if partial {
        let hosts = board["partial_hosts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(clean)
            .collect::<Vec<_>>();
        println!("Partial coverage {}", hosts.join(", "));
    }
    println!("Waiting on me   tend review triage waiting ID@REVISION");
    println!("Snooze project  tend review triage snooze-project ID@REVISION");
    println!("Close (dismiss) tend review stale --close ID@REVISION");
    Ok(())
}

pub(crate) fn stale_close_selection(board: &Value, selections: &[String]) -> Result<Vec<Target>> {
    let cards = board["cards"]
        .as_object()
        .context("Home cards unavailable")?;
    selections
        .iter()
        .map(|selection| {
            let (id, seen) = split_selection(selection)
                .context("select an ID@REVISION from tend review stale")?;
            let (_, card) = displayed_card(cards, id, seen)
                .filter(|(_, card)| card["stale_close"] == true)
                .context("The Stale selection changed or cannot be closed. Refresh Your turn.")?;
            serde_json::from_value(card["triage"].clone()).context("missing Stale triage target")
        })
        .collect()
}

pub(crate) fn shown_cards(board: &Value) -> Value {
    Value::Array(
        board["cards"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, card)| card["counted"] == true)
            .map(|(id, card)| {
                serde_json::json!({
                    "id": id,
                    "revision": card["revision"],
                    "title": card["title"],
                })
            })
            .collect(),
    )
}

pub(crate) const EXPAND_HINT: &str = "  --expand-turn lists the cards in each group\n";

pub(crate) fn groups(board: &Value, expanded: bool, include: impl Fn(&Value) -> bool) -> String {
    let mut groups = BTreeMap::new();
    for (id, card) in board["cards"].as_object().into_iter().flatten() {
        if card["counted"] != true || !include(card) {
            continue;
        }
        let system = card["system"] == true;
        let project = project_key(card).filter(|_| !system);
        let host = card["host"].as_str().unwrap_or("local");
        groups
            .entry((system, project, host))
            .or_insert_with(Vec::new)
            .push((id, card));
    }
    let mut out = String::new();
    for ((system, _, host), cards) in groups {
        let label = if system {
            "From tend itself"
        } else {
            cards
                .first()
                .and_then(|(_, card)| card["project"].as_str())
                .unwrap_or("No project")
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
                let selection = card["revision"]
                    .as_str()
                    .map_or_else(|| id.clone(), |rev| format!("{id}@{rev}"));
                let _ = writeln!(
                    out,
                    "    {}  {}{reason}",
                    clean(&selection),
                    clean(card["title"].as_str().unwrap_or(""))
                );
            }
        }
    }
    if !expanded && !out.is_empty() {
        out.push_str(EXPAND_HINT);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn expanded_selection_refuses_a_revised_card() {
        let revision = "a".repeat(64);
        let mut board = json!({"cards": {
            "human:local:rq_1": {"counted": true, "revision": revision, "title": "Approve?",
                "project": "app", "host": "local"}
        }});
        let expanded = groups(&board, true, |_| true);
        let selection = expanded
            .split_whitespace()
            .find(|word| word.contains('@'))
            .unwrap();
        let (id, seen) = split_selection(selection).unwrap();
        assert_eq!(
            shown_cards(&board)[0],
            json!({"id": id, "revision": seen, "title": "Approve?"})
        );
        assert!(displayed_card(board["cards"].as_object().unwrap(), id, seen).is_some());
        board["cards"][id]["revision"] = json!("b".repeat(64));
        assert!(displayed_card(board["cards"].as_object().unwrap(), id, seen).is_none());
    }
}
