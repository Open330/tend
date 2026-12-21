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

/// The mark key of a card's dismissal, by its public authority.
pub(super) fn card_key(authority: &str) -> String {
    key(Kind::Card, authority)
}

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
        .is_some_and(|mark| super::holds(&mark.revision, card))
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

/// A row Dismiss seen may take now: its revision and title, and whether
/// the text the title comes from is external
/// ([`crate::collaboration::stale_external_text`] on the whole text, before
/// a first line is taken or it is cut: a stored full-format progress wake
/// carries its marker below the first line). The operator reads the title
/// as it always was; a paired device reads a generic one ([`shown_title`]).
#[derive(Clone)]
pub(crate) struct Row {
    pub revision: String,
    pub title: String,
    pub external: bool,
}

/// The title a receipt carries: for a paired device (`listed_only`), none
/// for an external card and the session id for an external agent row;
/// otherwise the title as taken.
fn shown_title(
    kind: Kind,
    id: &str,
    title: Option<String>,
    external: bool,
    listed_only: bool,
) -> Option<String> {
    if listed_only && external {
        (kind == Kind::Agent).then(|| id.to_owned())
    } else {
        title
    }
}

/// What Dismiss seen offers on this projected board: the Older cards in
/// Your turn and FYIs, and the Unknown agents given, each agent at the
/// revision its reader binds (a paired device's, `device`:
/// [`crate::home_board::dismiss::device_agent_revision`]).
pub(crate) fn rows(
    board: &Value,
    agents: Option<&[crate::state::Agent]>,
    device: bool,
) -> BTreeMap<(Kind, String), Row> {
    let mut rows = BTreeMap::new();
    for card in cards(board, "needs_you").chain(cards(board, "fyi")) {
        if card["older"] != true {
            continue;
        }
        let Some(authority) = card["authority"].as_str() else {
            continue;
        };
        let needed_or_body = card["entry"]
            .pointer("/decision/needed")
            .and_then(Value::as_str)
            .or_else(|| card["entry"]["body"].as_str());
        let summary = needed_or_body
            .is_none()
            .then(|| card["entry"]["summary"].as_str())
            .flatten();
        let source = needed_or_body
            .or(summary)
            .or_else(|| card["headline"].as_str());
        // A review's summary also carries how tendd classified it when it
        // was stored: anything but `ordinary` (external, unknown, or stored
        // before summaries were classified) counts as external, as a device
        // reads the summary itself ([`crate::review::ReviewItem::hide_external_summary`]).
        // A device's board already shows such a summary generic.
        let unclassified_summary = summary.is_some_and(|summary| {
            summary != crate::review::GENERIC_SUMMARY
                && summary != crate::review::GENERIC_HOME_SUMMARY
        }) && card["entry"]["kind"] == "review"
            && card["entry"]["summary_external"] != "ordinary";
        let external =
            unclassified_summary || source.is_some_and(crate::collaboration::stale_external_text);
        let title = source
            .and_then(crate::home_board::first_line)
            .unwrap_or_else(|| "Older item".to_owned());
        rows.insert(
            (Kind::Card, authority.to_owned()),
            Row {
                revision: card["later_revision"]
                    .as_str()
                    .map_or_else(|| revision(card), str::to_owned),
                title,
                external,
            },
        );
    }
    for agent in agents
        .unwrap_or_default()
        .iter()
        .filter(|a| crate::home_board::dismiss::is_unknown(a))
    {
        let external = agent
            .last_prompt
            .as_deref()
            .is_some_and(crate::collaboration::stale_external_text);
        let title = agent
            .last_prompt
            .as_deref()
            .and_then(crate::home_board::first_line)
            .unwrap_or_else(|| agent.session_id.clone());
        rows.insert(
            (Kind::Agent, agent.session_id.clone()),
            Row {
                revision: if device {
                    crate::home_board::dismiss::device_agent_revision(agent)
                } else {
                    crate::home_board::dismiss::agent_revision(agent)
                },
                title: crate::fleet::sanitize_terminal_text(&title)
                    .chars()
                    .take(240)
                    .collect(),
                external,
            },
        );
    }
    rows
}

pub(crate) fn preview(rows: &BTreeMap<(Kind, String), Row>, listed_only: bool) -> Outcome {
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
                title: shown_title(
                    *kind,
                    id,
                    Some(row.title.clone()),
                    row.external,
                    listed_only,
                ),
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
    /// Each agent's revision as a paired device binds it
    /// ([`crate::home_board::dismiss::device_agent_revision`]).
    device_agents: HashMap<String, String>,
    agents_known: bool,
}

impl Current {
    fn get(&self, key: &str) -> Option<&String> {
        self.revisions.get(key)
    }

    /// The row's revision as its reader binds it: a paired device's
    /// (`device`) for an agent, the operator's otherwise.
    fn get_for(&self, key: &str, device: bool) -> Option<&String> {
        if device {
            if let Some(revision) = self.device_agents.get(key) {
                return Some(revision);
            }
        }
        self.revisions.get(key)
    }

    /// Whether the row under `key` is no longer at `mark`'s revision (a
    /// mark a paired device set holds that device's revision).
    fn moved(&self, key: &str, mark: &Mark) -> bool {
        match self.get_for(key, mark.device) {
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
        device_agents: agents
            .unwrap_or_default()
            .iter()
            .map(|agent| {
                (
                    key(Kind::Agent, &agent.session_id),
                    crate::home_board::dismiss::device_agent_revision(agent),
                )
            })
            .collect(),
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
                // Only the operator's own board prunes: a paired device's
                // board is redacted (a card's body or decision naming an
                // external id, a generic review summary, agent rows without
                // external wake prompts), so its revision of an unchanged
                // card can differ from the operator's, and its dismissal
                // must never drop a mark the operator's board still matches.
                if !listed_only {
                    own.retain(|key, mark| split(key).is_none() || !current.moved(key, mark));
                }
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
                                    external: Some(row.external),
                                    // A device's agent mark holds its own
                                    // revision: an agent it cannot see all of
                                    // stays shown to the operator.
                                    device: listed_only && target.kind == Kind::Agent,
                                    ..Mark::default()
                                },
                            );
                            None
                        }
                    };
                    items.push(Receipt {
                        title: row.and_then(|row| {
                            shown_title(
                                target.kind,
                                &target.id,
                                Some(row.title),
                                row.external,
                                listed_only,
                            )
                        }),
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
                    let reason = match current.get_for(&key, mark.device) {
                        Some(rev) if *rev == mark.revision => None,
                        Some(_) => Some("changed since; already showing"),
                        None => Some("no longer listed"),
                    };
                    // A device reads the revision its own board shows, or
                    // none: never the stored one, which for a mark saved
                    // before cards carried keys is an unkeyed digest of the
                    // card's stored text.
                    let revision = if listed_only {
                        current.get_for(&key, true).cloned().unwrap_or_default()
                    } else {
                        mark.revision
                    };
                    items.push(Receipt {
                        target: Target {
                            kind,
                            id: id.to_owned(),
                            revision,
                        },
                        status: if reason.is_some() {
                            Status::Kept
                        } else {
                            Status::Restored
                        },
                        // A mark saved before the flag was recorded may be
                        // external: a device reads its generic title.
                        title: shown_title(
                            kind,
                            id,
                            mark.title,
                            mark.external.unwrap_or(true),
                            listed_only,
                        ),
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
                    mark.external = None;
                }
            }
        })
        .await
        .unwrap();
    }

    /// Defer `authority` with Later at `revision` for `actor`, as a build
    /// before the upgrade could have saved it (route tests).
    pub(crate) async fn later_for_test(&self, actor: &str, authority: &str, revision: &str) {
        let (authority, revision) = (authority.to_owned(), revision.to_owned());
        self.update(actor, move |own| {
            own.insert(
                authority,
                super::Mark {
                    revision,
                    ..super::Mark::default()
                },
            );
        })
        .await
        .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device's dismissal reads its own, redacted board: an unchanged
    /// card the operator dismissed can carry another revision there, and
    /// that mark stays.
    #[tokio::test]
    async fn a_device_dismissal_never_prunes_a_mark_its_redacted_board_misreads() {
        let store = Store::open(None).unwrap();
        let row = |revision: &str| Row {
            revision: revision.into(),
            title: "t".into(),
            external: false,
        };
        let target = |id: &str, revision: &str| Target {
            kind: Kind::Card,
            id: id.into(),
            revision: revision.into(),
        };
        let current = |a: &str, b: &str| Current {
            revisions: HashMap::from([
                (key(Kind::Card, "a"), a.to_owned()),
                (key(Kind::Card, "b"), b.to_owned()),
            ]),
            device_agents: HashMap::new(),
            agents_known: false,
        };
        // The operator dismisses card a at its revision.
        let rows = BTreeMap::from([((Kind::Card, "a".to_owned()), row("owner-a"))]);
        let out = store
            .dismiss_seen(
                "p",
                &rows,
                current("owner-a", "b1"),
                vec![target("a", "owner-a")],
                false,
            )
            .await
            .unwrap();
        assert_eq!(out.dismissed, 1);
        // A device whose board shows card a redacted (another revision)
        // dismisses card b: a's mark stays.
        let rows = BTreeMap::from([((Kind::Card, "b".to_owned()), row("b1"))]);
        let out = store
            .dismiss_seen(
                "p",
                &rows,
                current("device-a", "b1"),
                vec![target("b", "b1")],
                true,
            )
            .await
            .unwrap();
        assert_eq!(out.dismissed, 1);
        let marks = store.update("p", |own| own.clone()).await.unwrap();
        assert_eq!(
            marks
                .get(&key(Kind::Card, "a"))
                .map(|m| m.revision.as_str()),
            Some("owner-a")
        );
        // The operator's own next dismissal still prunes a mark whose card
        // moved on its board.
        let rows = BTreeMap::from([((Kind::Card, "b".to_owned()), row("b2"))]);
        store
            .dismiss_seen(
                "p",
                &rows,
                current("owner-a2", "b2"),
                vec![target("b", "b2")],
                false,
            )
            .await
            .unwrap();
        let marks = store.update("p", |own| own.clone()).await.unwrap();
        assert!(!marks.contains_key(&key(Kind::Card, "a")));
    }

    /// A Dismiss seen mark saved before cards carried keys holds an
    /// unkeyed digest of the card's stored text. When the card changed
    /// before any read could move the mark, a device's Undo names the
    /// revision its own board shows, never the stored one; the operator's
    /// Undo names the stored one as before.
    #[tokio::test]
    async fn a_devices_undo_never_returns_a_stored_unkeyed_revision() {
        let stored = "0123456789abcdef-unkeyed-digest-of-the-stored-text";
        let board = json!({"lanes": {"needs_you": {"groups": [{"items": [
            {"type": "decision", "authority": "a", "later_revision": "keyed-now"}
        ]}]}}});
        for (device, expected) in [(true, "keyed-now"), (false, stored)] {
            let store = Store::open(None).unwrap();
            store.operators.lock().await.insert(
                "p".into(),
                HashMap::from([(
                    key(Kind::Card, "a"),
                    Mark {
                        revision: stored.into(),
                        batch: Some("b".into()),
                        ..Mark::default()
                    },
                )]),
            );
            let undone = store
                .undo_seen("p", current(&board, None), "b", device)
                .await
                .unwrap();
            let receipt = serde_json::to_value(&undone).unwrap();
            assert_eq!(receipt["items"][0]["revision"], expected, "{receipt}");
            assert_eq!(receipt["items"][0]["status"], "kept", "{receipt}");
            if device {
                assert!(!receipt.to_string().contains(stored), "{receipt}");
            }
        }
    }

    /// An Older review's title comes from its summary: it counts as
    /// external unless tendd stored the summary classified `ordinary`
    /// (external, unknown, or stored before summaries were classified), and
    /// when its text names an external row; a device's Undo then names no
    /// title. A summary a device's board already shows generic is not.
    #[test]
    fn an_older_reviews_title_is_external_unless_its_summary_was_stored_ordinary() {
        let board = |class: Option<&str>, summary: &str| {
            let mut entry = json!({"kind": "review", "id": "r", "summary": summary});
            if let Some(class) = class {
                entry["summary_external"] = json!(class);
            }
            json!({"lanes": {"needs_you": {"groups": [{"items": [
                {"type": "decision", "authority": "a", "older": true, "entry": entry}
            ]}]}}})
        };
        let external = |class: Option<&str>, summary: &str| {
            rows(&board(class, summary), None, false)[&(Kind::Card, "a".to_owned())].external
        };
        assert!(!external(Some("ordinary"), "Check the parser"));
        assert!(external(Some("external"), "Check the parser"));
        assert!(external(Some("unknown"), "Check the parser"));
        assert!(external(None, "Check the parser"));
        assert!(external(
            Some("ordinary"),
            "after xreq_18e7f3fc81ee47e8_36_x"
        ));
        assert!(!external(None, crate::review::GENERIC_SUMMARY));
    }

    /// A mark saved before the external flag was recorded may hold only a
    /// full-format wake's header (its marker cut off): a device's Undo names
    /// the session id, the operator's the stored title.
    #[tokio::test]
    async fn a_device_undo_never_returns_a_pre_upgrade_marks_title() {
        let header = "[tend:req_18e7f3fc81ee47e8_1] Notice from console (dashboard).";
        let now = time::OffsetDateTime::now_utc();
        let mut agent = crate::agent_locator::tests::agent("silent", None);
        agent.state_entered_at = now - time::Duration::hours(50);
        agent.last_activity_at = now - time::Duration::hours(50);
        agent.working_unverified_since = Some(now - time::Duration::hours(1));
        let agents = vec![agent];
        let board = json!({});
        let rows = rows(&board, Some(&agents), false);
        for (device, expected) in [(true, "silent"), (false, header)] {
            let store = Store::open(None).unwrap();
            let dismissed = store
                .dismiss_seen(
                    "p",
                    &rows,
                    current(&board, Some(&agents)),
                    preview(&rows, false).eligible(),
                    false,
                )
                .await
                .unwrap();
            // As a build before the flag wrote it: the header alone, no flag.
            let saved =
                serde_json::to_value(store.update("p", |own| own.clone()).await.unwrap()).unwrap();
            assert!(saved.to_string().contains("\"external\":false"), "{saved}");
            store.retitle_seen_for_test("p", header).await;
            let undone = store
                .undo_seen(
                    "p",
                    current(&board, Some(&agents)),
                    dismissed.batch.as_deref().unwrap(),
                    device,
                )
                .await
                .unwrap();
            assert_eq!(undone.items[0].title.as_deref(), Some(expected));
        }
    }

    /// An Unknown agent whose last prompt is a stored full-format progress
    /// wake (its external marker below the first line): the operator's
    /// preview, dismissal and Undo name the prompt's first line as before; a
    /// paired device's name only the session id, the stored title included.
    #[tokio::test]
    async fn a_full_format_external_wake_never_titles_a_devices_dismiss_seen_row() {
        let header = "[tend:req_18e7f3fc81ee47e8_1] Notice from console (dashboard).";
        let now = time::OffsetDateTime::now_utc();
        let mut agent = crate::agent_locator::tests::agent("silent", None);
        agent.state_entered_at = now - time::Duration::hours(50);
        agent.last_activity_at = now - time::Duration::hours(50);
        agent.working_unverified_since = Some(now - time::Duration::hours(1));
        agent.last_prompt = Some(format!(
            "{header}\n\n[tend:dispatch-secret-1] @muse (external participant) posted an update: done"
        ));
        let agents = vec![agent];
        let board = json!({});
        let rows = rows(&board, Some(&agents), false);
        let title = |outcome: &Outcome| outcome.items[0].title.clone();
        assert_eq!(title(&preview(&rows, false)).as_deref(), Some(header));
        assert_eq!(title(&preview(&rows, true)).as_deref(), Some("silent"));
        let store = Store::open(None).unwrap();
        let targets = preview(&rows, false).eligible();
        // The operator dismisses: its receipt names the header as before.
        let owner = store
            .dismiss_seen("p", &rows, current(&board, Some(&agents)), targets, false)
            .await
            .unwrap();
        assert_eq!(title(&owner).as_deref(), Some(header));
        // A device undoes that batch: the stored title is not returned.
        let undone = store
            .undo_seen(
                "p",
                current(&board, Some(&agents)),
                owner.batch.as_deref().unwrap(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(title(&undone).as_deref(), Some("silent"));
        // A device dismisses: its receipt names the session id.
        let targets = preview(&rows, true).eligible();
        let device = store
            .dismiss_seen("p", &rows, current(&board, Some(&agents)), targets, true)
            .await
            .unwrap();
        assert_eq!(device.dismissed, 1);
        assert_eq!(title(&device).as_deref(), Some("silent"));
    }
}
