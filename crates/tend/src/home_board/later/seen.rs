//! Dismiss seen ([`crate::home_board::dismiss`]) in the operator's marks.
//!
//! A card mark is `seen:<authority>` and an agent mark `seen-agent:<session>`,
//! each holding the revision it was dismissed at and its batch. A mark whose
//! row has a new revision no longer hides it; the next dismissal drops it.

use std::collections::{BTreeMap, HashMap};

use super::{cards, identity, public_id, revision, Mark, Marks, Store};
use crate::home_board::dismiss::{Kind, Outcome, Receipt, Status, Target, MAX_TARGETS};
use serde_json::{json, Value};

const CARD: &str = "seen:";
const AGENT: &str = "seen-agent:";

fn key(kind: Kind, id: &str) -> String {
    match kind {
        Kind::Card => format!("{CARD}{id}"),
        Kind::Agent => format!("{AGENT}{id}"),
    }
}

/// Whether a dismissal still hides `card` (its revision is unchanged).
pub(super) fn hides(marks: Option<&Marks>, card: &Value) -> bool {
    let Some(authority) = identity(card).map(public_id) else {
        return false;
    };
    marks
        .and_then(|marks| marks.get(&key(Kind::Card, &authority)))
        .is_some_and(|mark| mark.revision == revision(card))
}

/// The dismissed agents' revisions by session, for `tend status` to match
/// against the rows it reads.
pub(super) fn agents(marks: Option<&Marks>) -> Value {
    let map: serde_json::Map<String, Value> = marks
        .into_iter()
        .flatten()
        .filter_map(|(key, mark)| Some((key.strip_prefix(AGENT)?.to_owned(), json!(mark.revision))))
        .collect();
    Value::Object(map)
}

/// A row Dismiss seen may take now: its revision and title.
pub(crate) struct Row {
    pub revision: String,
    pub title: String,
}

/// What Dismiss seen offers on this projected board: the Older cards in
/// Your turn and FYIs, and the Unknown agents given.
pub(crate) fn rows(board: &Value, agents: &[crate::state::Agent]) -> BTreeMap<(Kind, String), Row> {
    let mut rows = BTreeMap::new();
    for card in cards(board, "needs_you").chain(cards(board, "fyi")) {
        if card["older"] != true {
            continue;
        }
        let Some(authority) = card["authority"].as_str() else {
            continue;
        };
        let title = card["entry"]
            .pointer("/decision/needed")
            .and_then(Value::as_str)
            .or_else(|| card["entry"]["body"].as_str())
            .or_else(|| card["entry"]["summary"].as_str())
            .or_else(|| card["headline"].as_str())
            .and_then(crate::home_board::first_line)
            .unwrap_or_else(|| "Older item".to_owned());
        rows.insert(
            (Kind::Card, authority.to_owned()),
            Row {
                revision: card["later_revision"]
                    .as_str()
                    .map_or_else(|| revision(card), str::to_owned),
                title,
            },
        );
    }
    for agent in agents
        .iter()
        .filter(|a| crate::home_board::dismiss::is_unknown(a))
    {
        let title = agent
            .last_prompt
            .as_deref()
            .and_then(crate::home_board::first_line)
            .unwrap_or_else(|| agent.session_id.clone());
        rows.insert(
            (Kind::Agent, agent.session_id.clone()),
            Row {
                revision: crate::home_board::dismiss::agent_revision(agent),
                title: crate::fleet::sanitize_terminal_text(&title)
                    .chars()
                    .take(240)
                    .collect(),
            },
        );
    }
    rows
}

pub(crate) fn preview(rows: &BTreeMap<(Kind, String), Row>) -> Outcome {
    Outcome::new(
        None,
        rows.iter()
            .map(|((kind, id), row)| Receipt {
                target: Target {
                    kind: *kind,
                    id: id.clone(),
                    revision: row.revision.clone(),
                },
                status: Status::Eligible,
                title: Some(row.title.clone()),
                reason: None,
            })
            .collect(),
    )
}

impl Store {
    /// Dismiss exactly `targets`, each only at the revision shown.
    pub(crate) async fn dismiss_seen(
        &self,
        actor: &str,
        rows: &BTreeMap<(Kind, String), Row>,
        targets: Vec<Target>,
    ) -> Result<Outcome, String> {
        let mut unique = std::collections::HashSet::new();
        if targets.is_empty()
            || targets.len() > MAX_TARGETS
            || !targets
                .iter()
                .all(|t| unique.insert((t.kind, t.id.clone())))
        {
            return Err(format!("name from 1 to {MAX_TARGETS} distinct rows"));
        }
        let batch = uuid::Uuid::new_v4().simple().to_string()[..12].to_owned();
        let mut items = Vec::with_capacity(targets.len());
        let mut marks = HashMap::new();
        for target in targets {
            let row = rows.get(&(target.kind, target.id.clone()));
            let (status, reason) = match row {
                None => (
                    Status::Kept,
                    Some(format!("no longer {}", target.kind.label())),
                ),
                Some(row) if row.revision != target.revision => {
                    (Status::Kept, Some("changed since shown".to_owned()))
                }
                Some(row) => {
                    marks.insert(
                        key(target.kind, &target.id),
                        Mark {
                            revision: row.revision.clone(),
                            batch: Some(batch.clone()),
                            title: Some(row.title.clone()),
                            ..Mark::default()
                        },
                    );
                    (Status::Dismissed, None)
                }
            };
            items.push(Receipt {
                title: row.map(|row| row.title.clone()),
                target,
                status,
                reason,
            });
        }
        if !marks.is_empty() {
            let live: HashMap<String, String> = rows
                .iter()
                .map(|((kind, id), row)| (key(*kind, id), row.revision.clone()))
                .collect();
            self.update(actor, move |own| {
                // A mark whose row came back (new revision) or left is done.
                own.retain(|key, mark| {
                    !(key.starts_with(CARD) || key.starts_with(AGENT))
                        || live.get(key).is_some_and(|rev| *rev == mark.revision)
                });
                own.extend(marks);
            })
            .await?;
        }
        let dismissed = items.iter().any(|item| item.status == Status::Dismissed);
        Ok(Outcome::new(dismissed.then_some(batch), items))
    }

    /// Bring back what `batch` hid and is still hidden.
    pub(crate) async fn undo_seen(&self, actor: &str, batch: &str) -> Result<Outcome, String> {
        let batch = batch.to_owned();
        let items = self
            .update(actor, move |own| {
                let keys: Vec<String> = own
                    .iter()
                    .filter(|(_, mark)| mark.batch.as_deref() == Some(batch.as_str()))
                    .map(|(key, _)| key.clone())
                    .collect();
                let mut items = Vec::new();
                for key in keys {
                    let Some(mark) = own.remove(&key) else {
                        continue;
                    };
                    let (kind, id) = if let Some(id) = key.strip_prefix(AGENT) {
                        (Kind::Agent, id)
                    } else if let Some(id) = key.strip_prefix(CARD) {
                        (Kind::Card, id)
                    } else {
                        continue;
                    };
                    items.push(Receipt {
                        target: Target {
                            kind,
                            id: id.to_owned(),
                            revision: mark.revision,
                        },
                        status: Status::Restored,
                        title: mark.title,
                        reason: None,
                    });
                }
                items.sort_by(|a, b| {
                    (a.target.kind, &a.target.id).cmp(&(b.target.kind, &b.target.id))
                });
                items
            })
            .await?;
        if items.is_empty() {
            return Err("nothing from that dismissal is still hidden".into());
        }
        Ok(Outcome::new(None, items))
    }

    /// Change one operator's marks and persist them atomically.
    async fn update<T: Send + 'static>(
        &self,
        actor: &str,
        change: impl FnOnce(&mut Marks) -> T + Send + 'static,
    ) -> Result<T, String> {
        let store = self.clone();
        let actor = actor.to_owned();
        tokio::spawn(async move {
            let mut operators = store.operators.lock().await;
            let mut updated = operators.clone();
            let out = change(updated.entry(actor).or_default());
            store.persist(&updated).await?;
            *operators = updated;
            Ok(out)
        })
        .await
        .map_err(|error| error.to_string())?
    }
}
