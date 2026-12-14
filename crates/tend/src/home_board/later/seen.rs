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
#[derive(Clone)]
pub(crate) struct Row {
    pub revision: String,
    pub title: String,
}

/// What Dismiss seen offers on this projected board: the Older cards in
/// Your turn and FYIs, and the Unknown agents given.
pub(crate) fn rows(
    board: &Value,
    agents: Option<&[crate::state::Agent]>,
) -> BTreeMap<(Kind, String), Row> {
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
        .unwrap_or_default()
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

/// Every row's current revision by mark key, whether shown, folded or
/// deferred, and whether this host's agent list was read: a mark is only
/// dropped when its row is known at another revision, or is an agent the
/// complete local registry no longer has. A card missing from a (possibly
/// partial) board keeps its mark.
pub(crate) struct Current {
    revisions: HashMap<String, String>,
    agents_known: bool,
}

impl Current {
    fn get(&self, key: &str) -> Option<&String> {
        self.revisions.get(key)
    }

    /// Whether the row under `key` is no longer at `mark`'s revision.
    fn moved(&self, key: &str, mark: &Mark) -> bool {
        match self.revisions.get(key) {
            Some(revision) => *revision != mark.revision,
            None => self.agents_known && key.starts_with(AGENT),
        }
    }
}

pub(crate) fn current(board: &Value, agents: Option<&[crate::state::Agent]>) -> Current {
    let lanes = [
        "needs_you",
        "fyi",
        "dismissed",
        "deferred",
        "waiting_on_you",
        "needs_account",
    ];
    let mut current: HashMap<String, String> = lanes
        .into_iter()
        .flat_map(|lane| cards(board, lane))
        .filter_map(|card| {
            Some((
                key(Kind::Card, card["authority"].as_str()?),
                card["later_revision"].as_str()?.to_owned(),
            ))
        })
        .collect();
    current.extend(agents.unwrap_or_default().iter().map(|agent| {
        (
            key(Kind::Agent, &agent.session_id),
            crate::home_board::dismiss::agent_revision(agent),
        )
    }));
    Current {
        revisions: current,
        agents_known: agents.is_some(),
    }
}

fn split(key: &str) -> Option<(Kind, &str)> {
    key.strip_prefix(AGENT)
        .map(|id| (Kind::Agent, id))
        .or_else(|| key.strip_prefix(CARD).map(|id| (Kind::Card, id)))
}

impl Store {
    /// Dismiss exactly `targets`, each only at the revision shown. Checked
    /// against the marks under the store's lock, so two dismissals of the
    /// same revision cannot both claim it. With `listed_only` (a paired
    /// device), a card that is not on the board read is answered as one that
    /// does not exist, whatever mark the operator keeps for it.
    pub(crate) async fn dismiss_seen(
        &self,
        actor: &str,
        rows: &BTreeMap<(Kind, String), Row>,
        current: Current,
        targets: Vec<Target>,
        listed_only: bool,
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
        let wanted: Vec<(Target, Option<Row>)> = targets
            .into_iter()
            .map(|target| {
                let row = rows.get(&(target.kind, target.id.clone())).cloned();
                (target, row)
            })
            .collect();
        let id = batch.clone();
        let items = self
            .update(actor, move |own| {
                // A mark is done once its row is known at another revision.
                own.retain(|key, mark| split(key).is_none() || !current.moved(key, mark));
                let mut items = Vec::with_capacity(wanted.len());
                for (target, row) in wanted {
                    let key = key(target.kind, &target.id);
                    let shown =
                        !listed_only || target.kind == Kind::Agent || current.get(&key).is_some();
                    let reason = match &row {
                        None if shown
                            && own.get(&key).is_some_and(|m| m.revision == target.revision) =>
                        {
                            Some("already dismissed".to_owned())
                        }
                        None => Some(format!("no longer {}", target.kind.label())),
                        Some(row) if row.revision != target.revision => {
                            Some("changed since shown".to_owned())
                        }
                        Some(row) if own.get(&key).is_some_and(|m| m.revision == row.revision) => {
                            Some("already dismissed".to_owned())
                        }
                        Some(row) => {
                            own.insert(
                                key,
                                Mark {
                                    revision: row.revision.clone(),
                                    batch: Some(id.clone()),
                                    title: Some(row.title.clone()),
                                    ..Mark::default()
                                },
                            );
                            None
                        }
                    };
                    items.push(Receipt {
                        title: row.map(|row| row.title),
                        status: if reason.is_some() {
                            Status::Kept
                        } else {
                            Status::Dismissed
                        },
                        target,
                        reason,
                    });
                }
                items
            })
            .await?;
        let dismissed = items.iter().any(|item| item.status == Status::Dismissed);
        Ok(Outcome::new(dismissed.then_some(batch), items))
    }

    /// Bring back what `batch` hid. A row that already changed is back on
    /// its own and says so; its mark is dropped either way. With
    /// `listed_only` (a paired device), only cards on the board read are
    /// touched or named: a card that board leaves out (an external card)
    /// keeps its mark, and its stored title is never returned.
    pub(crate) async fn undo_seen(
        &self,
        actor: &str,
        current: Current,
        batch: &str,
        listed_only: bool,
    ) -> Result<Outcome, String> {
        let batch = batch.to_owned();
        let items = self
            .update(actor, move |own| {
                let keys: Vec<String> = own
                    .iter()
                    .filter(|(key, mark)| {
                        split(key).is_some() && mark.batch.as_deref() == Some(batch.as_str())
                    })
                    .filter(|(key, _)| {
                        !listed_only || key.starts_with(AGENT) || current.get(key).is_some()
                    })
                    .map(|(key, _)| key.clone())
                    .collect();
                let mut items = Vec::new();
                for key in keys {
                    let (Some(mark), Some((kind, id))) = (own.remove(&key), split(&key)) else {
                        continue;
                    };
                    let reason = match current.get(&key) {
                        Some(rev) if *rev == mark.revision => None,
                        Some(_) => Some("changed since; already showing"),
                        None => Some("no longer listed"),
                    };
                    items.push(Receipt {
                        target: Target {
                            kind,
                            id: id.to_owned(),
                            revision: mark.revision,
                        },
                        status: if reason.is_some() {
                            Status::Kept
                        } else {
                            Status::Restored
                        },
                        title: mark.title,
                        reason: reason.map(str::to_owned),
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

#[cfg(test)]
impl Store {
    /// Give every Dismiss-seen mark of `actor` the stored title `title`, as
    /// a build before the upgrade could have written it (route tests).
    pub(crate) async fn retitle_seen_for_test(&self, actor: &str, title: &str) {
        let title = title.to_owned();
        self.update(actor, move |own| {
            for (key, mark) in own.iter_mut() {
                if split(key).is_some() {
                    mark.title = Some(title.clone());
                }
            }
        })
        .await
        .unwrap();
    }
}
