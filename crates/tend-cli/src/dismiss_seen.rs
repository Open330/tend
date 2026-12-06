//! `tend status --dismiss-seen` and `--undo-dismiss BATCH`: fold the Older
//! and Unknown rows in one step, with a receipt per row and the batch to
//! undo. Nothing is answered or closed; a row comes back when it changes.

use anyhow::Result;
use tend::home_board::dismiss::{Outcome, Request, Status};

use crate::Client;

pub(crate) async fn dismiss(client: &Client, json: bool) -> Result<()> {
    let preview = client.home_dismiss_seen(&Request::Preview).await?;
    let targets = preview.eligible();
    if targets.is_empty() {
        if json {
            println!("{}", serde_json::to_string(&preview)?);
        } else {
            println!("Nothing Older or Unknown to dismiss.");
        }
        return Ok(());
    }
    let outcome = client
        .home_dismiss_seen(&Request::Dismiss { targets })
        .await?;
    emit(&outcome, json)
}

pub(crate) async fn undo(client: &Client, batch: &str, json: bool) -> Result<()> {
    let outcome = client
        .home_dismiss_seen(&Request::Undo {
            batch: batch.to_owned(),
        })
        .await?;
    emit(&outcome, json)
}

fn emit(outcome: &Outcome, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string(outcome)?);
    } else {
        print!("{}", render(outcome));
    }
    Ok(())
}

fn clean(text: &str) -> String {
    tend::fleet::sanitize_terminal_text(text).replace(['\n', '\r', '\t'], " ")
}

pub(crate) fn render(outcome: &Outcome) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let mut kinds = std::collections::BTreeMap::new();
    for item in &outcome.items {
        *kinds.entry(item.target.kind).or_insert(0) += 1;
    }
    let _ = writeln!(
        out,
        "{}",
        kinds
            .iter()
            .map(|(kind, n)| format!("{} ({n})", kind.label()))
            .collect::<Vec<_>>()
            .join(" · ")
    );
    for item in &outcome.items {
        let status = match item.status {
            Status::Eligible => "eligible",
            Status::Dismissed => "dismissed",
            Status::Kept => "kept",
            Status::Restored => "restored",
        };
        let detail = item
            .reason
            .as_deref()
            .or(item.title.as_deref())
            .unwrap_or("");
        let id: String = clean(&item.target.id).chars().take(16).collect();
        let _ = writeln!(
            out,
            "  {:<7}  {id:<16}  {status:<9}  {}",
            item.target.kind.label(),
            clean(detail)
        );
    }
    if outcome.restored > 0 {
        let _ = writeln!(out, "{} restored", outcome.restored);
    } else {
        let _ = writeln!(
            out,
            "{} dismissed · {} kept",
            outcome.dismissed, outcome.kept
        );
    }
    if let Some(batch) = &outcome.batch {
        let _ = writeln!(
            out,
            "They come back when they change. Undo: tend status --undo-dismiss {}",
            clean(batch)
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tend::home_board::dismiss::{Kind, Receipt, Target};

    fn receipt(kind: Kind, id: &str, status: Status, title: &str) -> Receipt {
        Receipt {
            target: Target {
                kind,
                id: id.into(),
                revision: "r".into(),
            },
            status,
            title: Some(title.into()),
            reason: (status == Status::Kept).then(|| "changed since shown".into()),
        }
    }

    #[test]
    fn receipts_name_each_row_and_the_batch_to_undo() {
        let outcome = Outcome::new(
            Some("abc123".into()),
            vec![
                receipt(Kind::Card, "c1", Status::Dismissed, "Ship the docs?"),
                receipt(
                    Kind::Agent,
                    "s1",
                    Status::Dismissed,
                    "fix \x1b[31mthe build",
                ),
                receipt(Kind::Card, "c2", Status::Kept, "Old ask"),
            ],
        );
        let text = render(&outcome);
        assert!(text.starts_with("Older (2) · Unknown (1)\n"), "{text}");
        assert!(text.contains("dismissed  Ship the docs?"), "{text}");
        assert!(text.contains("kept       changed since shown"), "{text}");
        assert!(!text.contains('\x1b'), "{text}");
        assert!(text.contains("2 dismissed · 1 kept"), "{text}");
        assert!(
            text.contains("Undo: tend status --undo-dismiss abc123"),
            "{text}"
        );
    }

    #[test]
    fn an_undo_says_what_came_back() {
        let outcome = Outcome::new(
            None,
            vec![receipt(
                Kind::Agent,
                "s1",
                Status::Restored,
                "fix the build",
            )],
        );
        let text = render(&outcome);
        assert!(text.contains("restored   fix the build"), "{text}");
        assert!(text.contains("1 restored"), "{text}");
        assert!(!text.contains("Undo:"), "{text}");
    }
}
