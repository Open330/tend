//! Operator-scoped triage applied to the fleet board.

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::Arc,
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime};
use tokio::sync::Mutex;

mod projects;
mod seen;
use super::triage::{Receipt, Target};
use super::{format_time, grouped, parse_time, str_of};
pub(crate) use projects::owner_sample;
use projects::{Activity, Snooze, Wake};
pub(super) use seen::{current as seen_current, preview as seen_preview, rows as seen_rows};

const DEFAULT_STALE_AGE: Duration = Duration::days(7);

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LaterChoice {
    Hour,
    Tomorrow,
    UntilChange,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LaterRequest {
    /// Board card ID, or its authoritative ID.
    pub id: String,
    /// Revision from the card as displayed.
    pub revision: String,
    /// None clears the deferral.
    pub choice: Option<LaterChoice>,
    /// 09:00 tomorrow in the operator's time zone.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub tomorrow: Option<OffsetDateTime>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Mark {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snooze: Option<Snooze>,
    revision: String,
    #[serde(with = "time::serde::rfc3339::option")]
    until: Option<OffsetDateTime>,
    /// Dismiss seen: the dismissal that set this mark, for Undo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    batch: Option<String>,
    /// Dismiss seen: the row's title when it was dismissed, for receipts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    /// Dismiss seen: whether the title came from external text (an external
    /// wake prompt, an external id), so a paired device's receipt never shows
    /// it. `None` on a mark saved before this was recorded: it may hold only
    /// the first line of such a prompt (its marker gone), so a device reads
    /// it as possibly external.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    external: Option<bool>,
    /// A project snooze set on a paired device's board: it hides the card
    /// on devices only, and from the operator only a card with no external
    /// part ([`snooze_applies`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    device: bool,
}

type Marks = HashMap<String, Mark>;
type Operators = HashMap<String, Marks>;

#[derive(Clone, Default)]
pub(super) struct Store {
    path: Option<PathBuf>,
    pub(super) stale_after: Option<Duration>,
    operators: Arc<Mutex<Operators>>,
}

impl Store {
    pub(super) fn open(path: Option<PathBuf>) -> Result<Self, String> {
        let operators = match path.as_deref().map(std::fs::read) {
            None => Operators::new(),
            Some(Ok(data)) => serde_json::from_slice(&data).map_err(|error| error.to_string())?,
            Some(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => Operators::new(),
            Some(Err(error)) => return Err(error.to_string()),
        };
        Ok(Self {
            path,
            stale_after: None,
            operators: Arc::new(Mutex::new(operators)),
        })
    }

    pub(super) async fn apply(
        &self,
        mut board: Value,
        actor: &str,
        decide_only: bool,
        person: Option<&str>,
    ) -> Value {
        let activity = Activity::read(&board);
        if let Some(fields) = board.as_object_mut() {
            fields.remove("project_activity");
            fields.remove(projects::QUIET_SAMPLE);
        }
        let now = OffsetDateTime::now_utc();
        let mut operators = self.operators.clone().lock_owned().await;
        let changed = operators.get_mut(actor).is_some_and(|marks| {
            let rekeyed = rekey_marks(marks, &board);
            record_wakes(marks, &activity, now, true) | rekeyed
        });
        apply_projection(
            &mut board,
            operators.get(actor),
            decide_only,
            person,
            now,
            &activity,
            self.stale_after.unwrap_or(DEFAULT_STALE_AGE),
        );
        if changed {
            // Hold the lock through the atomic file replacement even if the reader disconnects.
            let store = self.clone();
            let _ = tokio::spawn(async move {
                if let Err(error) = store.persist(&operators).await {
                    tracing::warn!(%error, "could not persist project snooze returns");
                }
            })
            .await;
        }
        board
    }

    /// A paired device's view, built from a board without external cards.
    /// It decides and saves no wake: every snooze is evaluated on the
    /// operator's board ([`Self::apply`]), whoever reads, and a device's
    /// read runs that evaluation first (`home::device_board_source`), so its
    /// own page, cut and baseline never decide one. It shows the marks as
    /// they are.
    pub(super) async fn view(
        &self,
        mut board: Value,
        actor: &str,
        decide_only: bool,
        person: Option<&str>,
    ) -> Value {
        let activity = Activity::read(&board);
        if let Some(fields) = board.as_object_mut() {
            fields.remove("project_activity");
            fields.remove(projects::QUIET_SAMPLE);
        }
        let now = OffsetDateTime::now_utc();
        let operators = self.operators.lock().await;
        apply_projection(
            &mut board,
            operators.get(actor),
            decide_only,
            person,
            now,
            &activity,
            self.stale_after.unwrap_or(DEFAULT_STALE_AGE),
        );
        board
    }

    /// Counts-only diagnostics sample clock and activity without writing operator state.
    pub(super) async fn preview(&self, mut board: Value, actor: &str) -> Value {
        let activity = Activity::read(&board);
        if let Some(fields) = board.as_object_mut() {
            fields.remove(projects::QUIET_SAMPLE);
        }
        let now = OffsetDateTime::now_utc();
        let mut marks = self
            .operators
            .lock()
            .await
            .get(actor)
            .cloned()
            .unwrap_or_default();
        record_wakes(&mut marks, &activity, now, false);
        apply_projection(
            &mut board,
            Some(&marks),
            false,
            None,
            now,
            &activity,
            self.stale_after.unwrap_or(DEFAULT_STALE_AGE),
        );
        board
    }

    pub(super) async fn suggested_older(&self, actor: &str) -> bool {
        Self::recent_suggestion(
            &*self.operators.lock().await,
            actor,
            OffsetDateTime::now_utc(),
        )
    }

    /// Whether [`Self::apply`] on any operator board could change `actor`'s
    /// marks: false only when the actor has no mark either step reads
    /// ([`evaluation_reads`]), so evaluating them would write nothing.
    pub(super) async fn needs_evaluation(&self, actor: &str) -> bool {
        self.operators
            .lock()
            .await
            .get(actor)
            .is_some_and(|marks| marks.iter().any(|(key, mark)| evaluation_reads(key, mark)))
    }

    fn recent_suggestion(operators: &Operators, actor: &str, now: OffsetDateTime) -> bool {
        operators
            .get(actor)
            .and_then(|marks| marks.get("suggest:older"))
            .and_then(|mark| mark.until)
            .is_some_and(|end| end > now)
    }

    async fn persist(&self, updated: &Operators) -> Result<(), String> {
        if let Some(path) = self.path.clone() {
            let data = serde_json::to_string(updated).map_err(|error| error.to_string())?;
            tokio::task::spawn_blocking(move || crate::automation::atomic_write(&path, &data))
                .await
                .map_err(|error| error.to_string())??;
        }
        Ok(())
    }

    pub(super) async fn claim_older_suggestion(&self, actor: &str) -> Result<bool, String> {
        let store = self.clone();
        let actor = actor.to_owned();
        tokio::spawn(async move {
            let mut operators = store.operators.lock().await;
            let now = OffsetDateTime::now_utc();
            if Self::recent_suggestion(&operators, &actor, now) {
                return Ok(false);
            }
            let mut updated = operators.clone();
            updated.entry(actor).or_default().insert(
                "suggest:older".into(),
                Mark {
                    until: Some(now + Duration::days(1)),
                    ..Mark::default()
                },
            );
            store.persist(&updated).await?;
            *operators = updated;
            Ok(true)
        })
        .await
        .map_err(|error| error.to_string())?
    }

    /// Save all eligible project snoozes in one atomic operator-store update.
    pub(super) async fn snooze(
        &self,
        board: &Value,
        actor: &str,
        targets: Vec<Target>,
        raw: &Value,
        device: bool,
    ) -> Result<Vec<Receipt>, String> {
        let now = OffsetDateTime::now_utc();
        let activity = Activity::read(raw);
        let eligible: HashMap<_, _> = cards(board, "needs_you")
            .filter_map(|card| Some((str_of(&card["triage"], "authority")?, card)))
            .collect();
        let mut changes = Vec::new();
        let mut receipts = Vec::new();
        for target in targets {
            let card = eligible.get(target.authority.as_str());
            let mark = card.and_then(|card| {
                let stamp = str_of(&card["triage"], "project_revision")?;
                if target.project_revision.as_deref() != Some(stamp)
                    || card["later_revision"] != target.revision
                {
                    return None;
                }
                let until = (now + Duration::days(30))
                    .min(deadline(card).unwrap_or(now + Duration::days(30)));
                let snooze = activity.snooze(project_id(card)?);
                (until > now).then(|| Mark {
                    snooze: Some(snooze),
                    revision: stamp.to_owned(),
                    until: Some(until),
                    device,
                    ..Mark::default()
                })
            });
            let error = if let Some(mark) = mark {
                changes.push((target.authority.clone(), mark));
                None
            } else {
                Some(
                    if card.is_none_or(|card| card["later_revision"] != target.revision) {
                        "changed since shown"
                    } else {
                        "project changed or this card cannot be snoozed; refresh Your turn"
                    }
                    .into(),
                )
            };
            receipts.push(Receipt {
                authority: target.authority,
                error,
            });
        }
        if !changes.is_empty() {
            let store = self.clone();
            let actor = actor.to_owned();
            tokio::spawn(async move {
                let mut operators = store.operators.lock().await;
                let mut updated = operators.clone();
                let marks = updated.entry(actor).or_default();
                marks.retain(|_, mark| {
                    mark.until.is_none_or(|end| {
                        end > now || (mark.snooze.is_some() && end + Duration::days(1) > now)
                    })
                });
                for (authority, mark) in changes {
                    marks.insert(format!("snooze:{authority}"), mark);
                }
                store.persist(&updated).await?;
                *operators = updated;
                Ok::<_, String>(())
            })
            .await
            .map_err(|error| error.to_string())??;
        }
        Ok(receipts)
    }

    pub(super) async fn record(
        &self,
        board: &Value,
        actor: &str,
        request: LaterRequest,
        decide_only: bool,
    ) -> Result<(), String> {
        let now = OffsetDateTime::now_utc();
        let card = cards(board, "needs_you")
            .chain(cards(board, "fyi"))
            .filter(|card| visible(card, decide_only))
            .find(|card| {
                str_of(card, "id") == Some(request.id.as_str())
                    || identity(card).is_some_and(|id| public_id(id) == request.id)
            })
            .ok_or("this card is no longer in the queue")?;
        let revision = revision(card);
        if request.revision != revision {
            return Err("this card changed; refresh before choosing Later".into());
        }
        let authority = identity(card).ok_or("this card has no identity")?;
        let until = match request.choice {
            Some(LaterChoice::Hour) => Some(now + Duration::hours(1)),
            Some(LaterChoice::Tomorrow) => {
                let date = now.date().next_day().ok_or("invalid date")?;
                let until = request
                    .tomorrow
                    .unwrap_or_else(|| date.with_time(time::macros::time!(9:00)).assume_utc());
                if until <= now || until > now + Duration::hours(35) {
                    return Err("tomorrow must be within the next 35 hours".into());
                }
                Some(until)
            }
            Some(LaterChoice::UntilChange) | None => None,
        };
        let until = until.into_iter().chain(deadline(card)).min();
        if request.choice.is_some() && until.is_some_and(|end| end <= now) {
            return Err("the decision deadline has already arrived".into());
        }
        let store = self.clone();
        let actor = actor.to_owned();
        let authority = authority.to_owned();
        tokio::spawn(async move {
            let mut operators = store.operators.lock().await;
            let mut updated = operators.clone();
            let marks = updated.entry(actor).or_default();
            marks.retain(|_, mark| {
                mark.until.is_none_or(|end| {
                    end > now || (mark.snooze.is_some() && end + Duration::days(1) > now)
                })
            });
            marks.remove(&format!("snooze:{}", public_id(&authority)));
            if request.choice.is_some() {
                marks.insert(
                    authority,
                    Mark {
                        revision,
                        until,
                        ..Mark::default()
                    },
                );
            } else {
                marks.remove(&authority);
            }
            store.persist(&updated).await?;
            *operators = updated;
            Ok(())
        })
        .await
        .map_err(|error| error.to_string())?
    }
}

/// `operator`: the operator's own read, the one that settles an older
/// snooze's baseline ([`Activity::settle_quiet`]). Every read moves a
/// baseline saved before cards carried keys first ([`Activity::rekey`]) and
/// then compares it as usual: an event it cannot move reads as a change,
/// so a snooze wakes rather than misses activity.
fn record_wakes(
    marks: &mut Marks,
    activity: &Activity,
    now: OffsetDateTime,
    operator: bool,
) -> bool {
    let mut changed = false;
    for (key, mark) in marks {
        let Some(snooze) = mark.snooze.as_mut().filter(|s| s.wake.is_none()) else {
            continue;
        };
        changed |= activity.migrate(key, snooze);
        changed |= activity.rekey(snooze);
        changed |= activity.settle_quiet(snooze, operator);
        changed |= activity.observe_queues(snooze);
        let wake = if let Some(at) = mark.until.filter(|at| *at <= now) {
            Some(("cap", at))
        } else {
            activity.wake_reason(snooze).map(|reason| (reason, now))
        };
        if let Some((reason, at)) = wake {
            snooze.returned(Wake {
                reason: reason.into(),
                at,
            });
            changed = true;
        }
    }
    changed
}

/// Whether an operator board's evaluation ([`Store::apply`]) may read and
/// change this mark. Only three kinds are known to be left alone: a project
/// snooze that already woke ([`record_wakes`] skips it; [`rekey_marks`]
/// never reads a `snooze:` key), a dismissed agent (`seen-agent:`, never a
/// card's key) and the Older suggestion. Anything else (a waiting snooze, a
/// Later or Dismiss seen card mark that may hold a pre-keys revision, an
/// unknown key) reads as needing evaluation.
fn evaluation_reads(key: &str, mark: &Mark) -> bool {
    match &mark.snooze {
        Some(snooze) => !(key.starts_with("snooze:") && snooze.wake.is_some()),
        None => !(key == "suggest:older" || key.starts_with("seen-agent:")),
    }
}

pub(crate) fn cards<'a>(board: &'a Value, lane: &str) -> impl Iterator<Item = &'a Value> {
    board["lanes"][lane]["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|group| group["items"].as_array().into_iter().flatten())
}

fn visible(card: &Value, decide_only: bool) -> bool {
    !decide_only || card["type"] == "decision" || card["scoped_waiting"].is_object()
}

fn project_for_scope(mut card: Value, decide_only: bool) -> Value {
    let authority = identity(&card).map(public_id);
    let waiting = card
        .as_object_mut()
        .and_then(|card| card.remove("scoped_waiting"));
    card["authority"] = json!(authority);
    if !decide_only {
        return card;
    }
    if let Some(waiting) = waiting {
        return json!({
            "type": "decision", "id": authority, "authority": authority,
            "later_revision": card["later_revision"], "deferred_until": card["deferred_until"],
            "host": card["focus"]["host"], "local": card["focus"]["local"],
            "mine": card["mine"], "triage": card["triage"], "snooze_wake": card["snooze_wake"],
            "entry": waiting, "actionable": false, "needs_account": card["needs_account"],
            "stale": card["stale"],
        });
    }
    if let Some(fields) = card.as_object_mut() {
        fields.remove("repo");
        fields.remove("project");
        fields.remove("project_id");
        fields.remove("asker");
        fields.remove("folded_wait");
    }
    if let Some(project) = card["entry"]["workspace_id"]
        .as_str()
        .or_else(|| card["entry"]["target"]["workspace"].as_str())
        .map(str::to_owned)
    {
        card["project_id"] = json!(project);
        card["project"] = json!(project);
    }
    card
}

fn project_id(card: &Value) -> Option<&str> {
    str_of(card, "project_id").or_else(|| str_of(card, "project"))
}

fn identity(card: &Value) -> Option<&str> {
    str_of(card, "authority").or_else(|| str_of(card, "id"))
}

fn public_id(id: &str) -> String {
    format!("{:x}", Sha256::digest(id))
}

fn deadline(card: &Value) -> Option<OffsetDateTime> {
    parse_time(
        card.pointer("/entry/decision/deadline")
            .and_then(Value::as_str),
    )
}

/// A card's keys: a queue card's from its host
/// ([`crate::decision_queue::CardKeys`], on its entry), a work or agent
/// unit's from the dashboard ([`attach_unit_keys`], on the card).
pub(super) fn card_keys(card: &Value) -> Option<&Value> {
    card.pointer("/entry/card_keys")
        .or_else(|| card.get("card_keys"))
        .filter(|keys| keys.is_object())
}

/// A card's revision: its keyed one ([`card_keys`]) when it carries one,
/// so the operator's board and a device's agree whatever each view shows;
/// otherwise (an older host's queue card) [`shown_revision`].
fn revision(card: &Value) -> String {
    card_keys(card)
        .and_then(|keys| keys["revision"].as_str())
        .map_or_else(|| shown_revision(card), str::to_owned)
}

/// The revision a mark saved before cards carried keys holds for this card:
/// the one taken from the card as the operator's board showed it
/// ([`crate::decision_queue::CardKeys::legacy_revision`]), the same on
/// every view; [`shown_revision`] for a card without one.
fn legacy_revision(card: &Value) -> String {
    card_keys(card)
        .and_then(|keys| keys["legacy_revision"].as_str())
        .map_or_else(|| shown_revision(card), str::to_owned)
}

fn unit_cards_mut(board: &mut Value) -> impl Iterator<Item = &mut Value> {
    board["lanes"]
        .as_object_mut()
        .into_iter()
        .flat_map(|lanes| lanes.values_mut())
        .filter_map(|lane| lane["groups"].as_array_mut())
        .flatten()
        .filter_map(|group| group["items"].as_array_mut())
        .flatten()
        .filter(|card| card["type"] == "unit")
}

fn board_units(board: &Value) -> impl Iterator<Item = &Value> {
    board["lanes"]
        .as_object()
        .into_iter()
        .flat_map(|lanes| lanes.values())
        .filter_map(|lane| lane["groups"].as_array())
        .flatten()
        .filter_map(|group| group["items"].as_array())
        .flatten()
        .filter(|card| card["type"] == "unit")
}

/// Every work and agent unit's keys, by unit id: HMAC-SHA256 under `key`
/// ([`crate::decision_queue::keyed_digest`]) of a rendered copy of the unit
/// ([`card_material`]), bound to its kind, id and host.
///
/// `owner` is the operator's rendering; `device`, a paired device's
/// rendering of the same draft (`None` when no unit has an external part:
/// then no copy differs). `external_parts` is the draft's own
/// classification ([`crate::home_board::BoardDraft::external_parts`]). A
/// unit with no external part has one revision, the operator's copy's,
/// which both boards share (a device's copy of it renders the same sources,
/// up to ordinary text an older host's projection drops). A unit with an
/// external part has two, each from its own copy after that copy was
/// rendered: `revision` from the operator's card and `device_revision` from
/// the device's (`null` material when a device has no copy of it), with
/// `external_part` set; a device's mark then never hides it from the
/// operator. `legacy_revision` is the revision the operator's board shows
/// ([`shown_revision`]), for a mark saved before units carried keys.
pub(crate) fn unit_keys(
    owner: &Value,
    device: Option<&Value>,
    external_parts: &HashMap<String, bool>,
    key: &[u8; 32],
) -> HashMap<String, Value> {
    let shown: HashMap<&str, &Value> = device
        .into_iter()
        .flat_map(board_units)
        .filter_map(|card| Some((card["id"].as_str()?, card)))
        .collect();
    board_units(owner)
        .filter_map(|card| {
            let id = card["id"].as_str()?;
            let host = card["focus"]["host"]
                .as_str()
                .or_else(|| card["host_aliases"].get(0).and_then(Value::as_str))
                .unwrap_or("");
            let digest = |kind: &str, material: Value| {
                let bound = json!(["revision", kind, id, host, material]);
                crate::decision_queue::keyed_digest(key, bound.to_string().as_bytes())
            };
            let material = card_material(card);
            let mut keys = json!({
                crate::decision_queue::LEGACY_REVISION_FIELD: shown_revision(card),
                "revision": digest("unit", material.clone()),
            });
            // What a device would receive of each copy, after its last
            // redaction: anything that changes is the operator's part.
            let copy = shown
                .get(id)
                .map(|copy| as_device_receives(card_material(copy)));
            let external = external_parts.get(id).copied().unwrap_or(false)
                || as_device_receives(material.clone()).1
                || copy.as_ref().is_some_and(|(_, changed)| *changed);
            if external {
                // The operator's is bound apart: it never equals a device
                // copy's, whatever the two copies render, so a device's
                // mark never holds on the operator's board. It covers
                // what only the operator's copy says too (approvals on
                // every host it reads).
                keys["revision"] = json!(digest(
                    "unit-owner",
                    json!([material, card[crate::home_board::OWNER_SOURCES]])
                ));
                let copy = copy.map_or(Value::Null, |(copy, _)| copy);
                // Digested as any copy is: a unit whose external part
                // comes or goes keeps the device revision its device copy
                // had (that copy rendered the same then as the operator's).
                keys[DEVICE_REVISION_FIELD] = json!(digest("unit", copy));
                keys[EXTERNAL_PART_FIELD] = json!(true);
            }
            let snoozed = match (external, shown.get(id)) {
                (true, Some(copy)) => as_device_receives(unit_material(copy)).0,
                _ => unit_material(card),
            };
            keys[SNOOZE_REVISION_FIELD] = json!(digest("unit-snooze", snoozed));
            Some((id.to_owned(), keys))
        })
        .collect()
}

/// `material` as a paired device receives it: after the last redaction
/// every answer to a device goes through (every string that is an external
/// wake prompt hidden, every id of the external shape redacted), field by
/// field, and whether that changed anything.
fn as_device_receives(material: Value) -> (Value, bool) {
    let mut shown = material.clone();
    crate::collaboration::hide_external_wake_value(&mut shown);
    crate::collaboration::redact::redact_value(&mut shown);
    let changed = shown != material;
    (shown, changed)
}

/// Whether `owner` (the operator's rendering) has a unit a device's copy
/// is needed for ([`unit_keys`]): one the draft says has an external part,
/// or one whose material a device would receive redacted.
pub(crate) fn needs_device_copy(owner: &Value, external_parts: &HashMap<String, bool>) -> bool {
    external_parts.values().any(|part| *part)
        || board_units(owner).any(|card| as_device_receives(card_material(card)).1)
}

/// A unit's revision as a paired device's board reads it, beside the
/// operator's `revision` when the unit has an external part
/// ([`EXTERNAL_PART_FIELD`]): what a device's mark is set against.
const DEVICE_REVISION_FIELD: &str = "device_revision";
/// Set on a unit that has an external part (something only external
/// participants asked): its two revisions come from different sources, and
/// a device's mark never hides it from the operator. Server-side only.
const EXTERNAL_PART_FIELD: &str = "external_part";
/// What a project snooze compares of a unit: main's revision inputs
/// ([`unit_material`]: focus state and moment, last turn, headline, this
/// host's provider approvals, stages) of the copy both boards agree on (a
/// device's as it receives it when the unit has an external part, so an
/// external participant's moment never moves it; the operator's
/// otherwise), keyed. Nothing read from a Fleet host's queue (a unit's
/// approval presence there) goes into it, so a failed queue read never
/// changes it. Server-side only.
pub(super) const SNOOZE_REVISION_FIELD: &str = "snooze_revision";
/// On a device's copy of such a unit, the operator's revision: a mark the
/// operator set there hides it on the device too. Server-side only (taken
/// out with `legacy_revision` before any reader gets the card).
const OWNER_REVISION_FIELD: &str = "owner_revision";

/// Put on every work and agent unit of `board` its keys from
/// [`unit_keys`]; a unit with none there keeps none, and compares by the
/// revision its own board shows. A device's board (`device`) gets the
/// device's revision as its `revision`, with the operator's beside it when
/// they differ.
pub(crate) fn attach_unit_keys(board: &mut Value, keys: &HashMap<String, Value>, device: bool) {
    crate::home_board::strip_revision_sources(board);
    for card in unit_cards_mut(board) {
        if let Some(keys) = card["id"].as_str().and_then(|id| keys.get(id)) {
            let mut keys = keys.clone();
            if device {
                if let Some(shown) = keys
                    .as_object_mut()
                    .and_then(|fields| fields.remove(DEVICE_REVISION_FIELD))
                {
                    let owner = std::mem::replace(&mut keys["revision"], shown);
                    keys[OWNER_REVISION_FIELD] = owner;
                }
                // Its Looks Good key, from the revision it was keyed with:
                // what the device's copy renders, never a moment it hides.
                if let (Some(id), Some(revision)) = (card["id"].as_str(), keys["revision"].as_str())
                {
                    card["review_key"] = json!(device_review_key(id, revision));
                }
            }
            card["card_keys"] = keys;
        }
    }
}

/// A paired device's Looks Good key for a unit: [`crate::home_board::review_key`]
/// of its keyed device revision (a digest under the install key of what the
/// device's copy renders), bound apart from the operator's. The record a
/// device's mark writes is still the unit's own key
/// ([`crate::home_board::review_key`] of its revision), so both boards read
/// it as marked.
fn device_review_key(id: &str, revision: &str) -> String {
    crate::home_board::review_key(id, &format!("device\n{revision}"))
}

/// The revision a mark set by the operator holds for this card: on a
/// device's copy of a unit only external participants asked part of, the
/// operator's ([`OWNER_REVISION_FIELD`]); its revision otherwise.
fn owner_revision(card: &Value) -> String {
    card_keys(card)
        .and_then(|keys| keys[OWNER_REVISION_FIELD].as_str())
        .map_or_else(|| revision(card), str::to_owned)
}

/// The revision both boards share for a card, which a snooze compares: a
/// device's (an operator's copy carries it as [`DEVICE_REVISION_FIELD`]
/// when it differs), so switching boards never reads as a change.
pub(super) fn shared_revision(card: &Value) -> String {
    card_keys(card)
        .and_then(|keys| keys[DEVICE_REVISION_FIELD].as_str())
        .map_or_else(|| revision(card), str::to_owned)
}

/// What a work or agent unit's revision covers, as it always has: its
/// focus agent's state and when it entered it, its last turn, its headline
/// (the question or notification it shows), its provider approvals and its
/// stages.
fn unit_material(card: &Value) -> Value {
    json!([
        card["focus"]["state"],
        card["focus"]["state_entered_at"],
        card["last_turn"],
        card["headline"],
        card["provider_approvals"],
        card["stages"],
    ])
}

/// What a unit's revision covers of a rendered copy, in a fixed layout:
/// the title and headline as that copy reads them, the focus and every
/// agent and helper as shown (state, status and the moments the copy
/// shows), the provider approvals and stages it shows (this host's: another
/// host's only mark `has_provider_approval`, which a device's board cannot
/// know for an older host whose queue it never reads), its last turn, and
/// each agent's ask as that copy words it
/// ([`crate::home_board::REVISION_SOURCES`]), every pipeline run it shows
/// as shown (host, generation, checkout, branch, terminals), and the
/// unit's other rendered fields that are not a reading of the clock (its
/// source, repo, lane, hosts, agent kinds and flags). Nothing else: a
/// moment the copy does not show never moves it, nor does the time of the
/// read (`recent`, `age_group`); whether it has a provider approval only
/// as the sources say (an older host's, which a device's board never
/// reads, stays out of both).
fn card_material(card: &Value) -> Value {
    json!([
        card["runs"],
        card["source"],
        card["repo"],
        card["lane"],
        card["host_aliases"],
        card["agent_kinds"],
        card["handled_limit"],
        card["orphan_helper"],
        card["probable_helper"],
        card["empty_session"],
        card["requested_by_person"],
        card["title"],
        card["headline"],
        rendered_ref(&card["focus"]),
        rendered_refs(&card["agents"]),
        rendered_refs(&card["helpers"]),
        card["provider_approvals"],
        card["stages"],
        card["last_turn"],
        card["needs_account"],
        card["external_text"],
        card[crate::home_board::REVISION_SOURCES],
    ])
}

/// An agent reference as a client renders it
/// ([`crate::home_board::AGENT_REF_FIELDS`], what a device receives): never
/// its pane, socket or index, which no reader shows.
fn rendered_ref(agent: &Value) -> Value {
    agent.as_object().map_or(Value::Null, |agent| {
        Value::Object(
            crate::home_board::AGENT_REF_FIELDS
                .iter()
                .filter_map(|field| Some(((*field).to_owned(), agent.get(*field)?.clone())))
                .collect(),
        )
    })
}

fn rendered_refs(agents: &Value) -> Value {
    agents.as_array().map_or(Value::Null, |agents| {
        agents.iter().map(rendered_ref).collect()
    })
}

/// The snooze revision of a unit ([`SNOOZE_REVISION_FIELD`]), else the
/// revision main took from its fields as shown.
pub(super) fn snooze_revision(card: &Value) -> String {
    card_keys(card)
        .and_then(|keys| keys[SNOOZE_REVISION_FIELD].as_str())
        .map_or_else(|| legacy_revision(card), str::to_owned)
}

/// The revision taken from the card's fields as this board shows them:
/// a card's without keys (an older host's, a work card).
fn shown_revision(card: &Value) -> String {
    let entry = &card["entry"];
    let material =
        crate::decision_queue::revision_material(entry).unwrap_or_else(|| unit_material(card));
    format!("{:x}", Sha256::digest(material.to_string()))
}

/// Whether a mark saved at `marked` still holds for `card`: its revision,
/// or the one a mark saved before cards carried keys holds
/// ([`legacy_revision`]), until a read moves it ([`rekey_marks`]).
///
/// A mark covers what the board it was set on showed: one set on a
/// device's copy of a unit only external participants asked part of holds
/// that device revision, so it hides the unit on devices only; the
/// operator's mark holds the operator's revision, which a device's copy
/// carries too ([`owner_revision`]), so it hides the unit everywhere.
fn holds(marked: &str, card: &Value) -> bool {
    marked == revision(card) || marked == owner_revision(card) || marked == legacy_revision(card)
}

/// Marks saved before cards carried keys (Later and Dismiss seen) move to
/// the card's keyed revision when they hold the revision its host took from
/// the card as stored. Any read does this, a device's included: that
/// revision is the same whatever text the view shows.
fn rekey_marks(marks: &mut Marks, board: &Value) -> bool {
    let mut changed = false;
    for card in cards(board, "needs_you").chain(cards(board, "fyi")) {
        if card_keys(card)
            .and_then(|keys| keys["revision"].as_str())
            .is_none()
        {
            continue;
        }
        // A mark from before keys was set on what the operator's board
        // showed: it moves to the operator's revision, from any board.
        let keyed = owner_revision(card);
        let keyed = keyed.as_str();
        let Some(id) = identity(card) else {
            continue;
        };
        let legacy = legacy_revision(card);
        for key in [id.to_owned(), seen::card_key(&public_id(id))] {
            if let Some(mark) = marks.get_mut(&key) {
                if mark.revision == legacy && mark.revision != keyed {
                    keyed.clone_into(&mut mark.revision);
                    changed = true;
                }
            }
        }
    }
    changed
}

fn older(card: &Value, now: OffsetDateTime) -> bool {
    let entry = &card["entry"];
    let eligible_kind = match entry["kind"].as_str() {
        Some("human_request") => true,
        Some("review") => serde_json::from_value::<crate::review::ReviewItem>(entry.clone())
            .is_ok_and(|item| crate::collaboration::older::non_blocking_result(&item)),
        _ => false,
    };
    if !eligible_kind || deadline(card).is_some() {
        return false;
    }
    turn_activity(card).is_some_and(|at| crate::collaboration::older::is_old(at, now))
}

fn turn_activity(card: &Value) -> Option<OffsetDateTime> {
    let update = card["entry"]["updates"]
        .as_array()
        .and_then(|updates| updates.last());
    parse_time(update.and_then(|u| str_of(u, "at"))).or_else(|| parse_time(str_of(card, "since")))
}

fn mark_turn_age(card: &mut Value, now: OffsetDateTime, stale_after: Duration) {
    if older(card, now) {
        card["older"] = json!(true);
    }
    if turn_activity(card).is_some_and(|at| now - at > stale_after) {
        card["stale"] = json!(true);
        if card["older"] == true
            && card["entry"]["action"] != "approval"
            && card["actionable"] == true
        {
            card["stale_close"] = json!(true);
        }
    }
    if deadline(card).is_some_and(|at| at <= now) {
        card["overdue"] = json!(true);
    }
}

fn active_mark<'a>(
    marks: Option<&'a Marks>,
    card: &Value,
    now: OffsetDateTime,
) -> Option<&'a Mark> {
    let mark = marks?.get(identity(card)?)?;
    (mark
        .until
        .into_iter()
        .chain(deadline(card))
        .all(|at| at > now)
        && holds(&mark.revision, card))
    .then_some(mark)
}

fn lane(items: Vec<Value>, count: usize) -> Value {
    json!({"count": count, "groups": grouped(items.into_iter().map(|item| (
        str_of(&item, "project").or_else(|| str_of(&item, "repo")).map(str::to_owned),
        item["system"].as_bool().unwrap_or(false),
        item,
    )).collect())})
}

fn in_mine(
    card: &Value,
    audience: Option<&Value>,
    person: &str,
    decide_only: bool,
    now: OffsetDateTime,
) -> bool {
    let unit = card["type"] != "decision";
    let (entry, local) = if unit {
        (&card["scoped_waiting"], card["focus"]["local"] == true)
    } else {
        (&card["entry"], card["local"] == true)
    };
    let kind = str_of(entry, "kind").unwrap_or_default();
    let id = match kind {
        "human_request" => str_of(entry, "request_id"),
        "review" => str_of(entry, "id"),
        "agent_waiting" => str_of(entry, "session_id"),
        _ => None,
    };
    let approval = entry["action"] == "approval"
        || entry["provider_approvals"]
            .as_array()
            .is_some_and(|v| !v.is_empty());
    let allowed = if unit {
        if decide_only {
            local && approval
        } else {
            local || audience.is_some()
        }
    } else {
        card["actionable"] == true
            && (!decide_only
                || (entry["from_session_id"]
                    != crate::collaboration::start_failed::START_FAILED_SESSION
                    && (!approval || local)))
    };
    if !allowed {
        return false;
    }
    let people = audience
        .and_then(|a| {
            id.and_then(|id| a.get(format!("{kind}:{id}"))).or_else(|| {
                let session = card.pointer("/focus/session_id")?.as_str()?;
                a.get(format!("unit:{session}"))
            })
        })
        .and_then(Value::as_array);
    if let Some(people) = people.filter(|v| !v.is_empty()) {
        return people.iter().any(|candidate| candidate == person);
    }
    // Unassigned time-sensitive decisions stay discoverable even on older hosts.
    entry["unanswerable"].is_null()
        && entry["attention"] != "fyi"
        && (approval || deadline(card).is_some_and(|at| at <= now) || entry["state"] == "error")
}

/// The fallback web queue exposes the same per-viewer flag as the board.
pub(crate) fn scope_queue(
    section: &mut Value,
    person: Option<&str>,
    decide_only: bool,
    now: OffsetDateTime,
) {
    let people = section["queue"]
        .as_object_mut()
        .and_then(|q| q.remove("turn_people"));
    let Some(person) = person else { return };
    let local = section["local"] == true;
    let control = local || section["control"] == true;
    let audience = control.then_some(people.unwrap_or_default());
    let mut items = section["queue"]["items"].take();
    for entry in items.as_array_mut().into_iter().flatten() {
        let card = if entry["kind"] == "agent_waiting" {
            json!({"focus": {"local": local, "session_id": entry["session_id"]}, "scoped_waiting": entry})
        } else {
            json!({"type": "decision", "local": local, "actionable": super::queue_actionable(entry, section), "entry": entry})
        };
        entry["mine"] = json!(in_mine(&card, audience.as_ref(), person, decide_only, now));
    }
    section["queue"]["items"] = items;
}

fn waits_outside(card: &Value, now: OffsetDateTime) -> bool {
    card.pointer("/entry/unanswerable").is_none()
        && parse_time(
            card.pointer("/entry/waiting_on_you/recheck_at")
                .and_then(Value::as_str),
        )
        .is_some_and(|at| at > now)
        && deadline(card).is_none_or(|at| at > now)
}

fn take_host_audiences(board: &mut Value) -> HashMap<String, Value> {
    let mut audiences = HashMap::new();
    for host in board["decision_hosts"].as_array_mut().into_iter().flatten() {
        let people = host
            .as_object_mut()
            .and_then(|row| row.remove("turn_people"))
            .unwrap_or_default();
        if host["control"] == true || host["local"] == true {
            if let Some(alias) = str_of(host, "alias") {
                audiences.insert(alias.to_owned(), people);
            }
        }
    }
    audiences
}

fn attach_triage(
    card: &mut Value,
    project: Option<&String>,
    decide_only: bool,
    now: OffsetDateTime,
) {
    // A decide-only device groups by a workspace already declared in the question or review.
    // It never learns a project inferred from private agent or checkout metadata.
    let declared = card["entry"]["workspace_id"]
        .as_str()
        .or_else(|| card["entry"]["target"]["workspace"].as_str());
    let can_snooze = !card["system"].as_bool().unwrap_or(false)
        && card["entry"]["action"] != "approval"
        && card["focus"]["state"] != "error"
        && card["focus"]["state"] != "waiting_choice"
        && card["folded_wait"]["provider_approvals"]
            .as_array()
            .is_none_or(Vec::is_empty)
        && card["has_provider_approval"] != true
        && card["provider_approvals"]
            .as_array()
            .is_none_or(Vec::is_empty)
        && deadline(card).is_none_or(|at| at > now)
        && (!decide_only || declared.is_some_and(|name| project_id(card) == Some(name)));
    if card.pointer("/entry/unanswerable").is_none()
        && card["attention"] != "fyi"
        && card["needs_account"] != true
    {
        card["triage"] = json!(Target {
            authority: public_id(identity(card).unwrap_or_default()),
            revision: revision(card),
            project_revision: project.filter(|_| can_snooze).cloned(),
        });
    }
}

#[cfg(test)]
fn apply(
    board: &mut Value,
    marks: Option<&Marks>,
    decide_only: bool,
    person: Option<&str>,
    now: OffsetDateTime,
) {
    let activity = Activity::read(board);
    apply_projection(
        board,
        marks,
        decide_only,
        person,
        now,
        &activity,
        DEFAULT_STALE_AGE,
    );
}

fn card_deferral<'a>(
    card: &mut Value,
    marks: Option<&'a Marks>,
    now: OffsetDateTime,
) -> Option<&'a Mark> {
    let snooze = identity(card).and_then(|id| marks?.get(&format!("snooze:{}", public_id(id))));
    let wake = snooze.and_then(|m| m.snooze.as_ref()?.wake.as_ref());
    if let Some(wake) = wake {
        card["snooze_wake"] = json!(wake);
    }
    active_mark(marks, card, now).or(snooze.filter(|m| {
        wake.is_none()
            && m.until.is_some_and(|at| at > now)
            && deadline(card).is_none_or(|d| d > now)
            && snooze_applies(m, card)
    }))
}

/// Whether a project snooze hides `card` on the board it is read on. The
/// operator's hides it everywhere. A device's hides it on devices, and from
/// the operator only a card with no external part (an ordinary card, or a
/// unit nothing in which only external participants asked): it never moves
/// an external question out of the operator's Your turn.
fn snooze_applies(mark: &Mark, card: &Value) -> bool {
    let keys = card_keys(card);
    let device_copy = keys.is_some_and(|keys| keys.get(OWNER_REVISION_FIELD).is_some());
    let external_part = keys.is_some_and(|keys| keys[EXTERNAL_PART_FIELD] == true)
        || crate::home_board::is_external_item(card);
    !mark.device || device_copy || !external_part
}

/// `card` as the board shows it ([`project_for_scope`]), once every mark
/// was compared: the legacy revision a Later, Dismiss seen or snooze mark
/// saved before cards carried keys moves by
/// ([`crate::decision_queue::CardKeys`]) is read up to here, a device's
/// board included, and no reader gets it.
fn shown_card(mut card: Value, decide_only: bool) -> Value {
    for keys in ["/entry/card_keys", "/card_keys"] {
        if let Some(keys) = card.pointer_mut(keys).and_then(Value::as_object_mut) {
            keys.remove(crate::decision_queue::LEGACY_REVISION_FIELD);
        }
    }
    project_for_scope(card, decide_only)
}

#[allow(clippy::too_many_lines)]
fn apply_projection(
    board: &mut Value,
    marks: Option<&Marks>,
    decide_only: bool,
    person: Option<&str>,
    now: OffsetDateTime,
    activity: &Activity,
    stale_after: Duration,
) {
    let projects = activity.stamps();
    let audiences = take_host_audiences(board);
    let mut deferred = Vec::new();
    let mut turn = Vec::new();
    let mut fyi = Vec::new();
    let mut account = Vec::new();
    let mut waiting = Vec::new();
    let mut your_turn = 0;
    let mut actionable = 0;
    let mut older_count = 0;
    let mut stale_count = 0;
    let mut overdue_count = 0;
    let mut cant_answer = 0;
    let mut dismissed = Vec::new();
    for card in cards(board, "needs_you").chain(cards(board, "fyi")) {
        if !visible(card, decide_only) {
            continue;
        }
        let mut card = card.clone();
        card["later_revision"] = json!(revision(&card));
        if decide_only && card["entry"]["action"] == "approval" && card["local"] != true {
            if let Some(entry) = card["entry"].as_object_mut() {
                entry.remove("can_wait_outside");
            }
        }
        if let Some(person) = person {
            let host = if card["type"] == "decision" {
                &card["host"]
            } else {
                &card["focus"]["host"]
            };
            let audience = host.as_str().and_then(|h| audiences.get(h));
            card["mine"] = json!(in_mine(&card, audience, person, decide_only, now));
        }
        let project = project_id(&card).and_then(|id| projects.get(id));
        attach_triage(&mut card, project, decide_only, now);
        if seen::hides(marks, &card) {
            if older(&card, now) {
                card["older"] = json!(true);
            }
            dismissed.push(shown_card(card, decide_only));
            continue;
        }
        let mark = card_deferral(&mut card, marks, now);
        if waits_outside(&card, now) {
            waiting.push(shown_card(card, decide_only));
        } else if let Some(mark) = mark {
            card["deferred_until"] = json!(format_time(
                mark.until.into_iter().chain(deadline(&card)).min()
            ));
            deferred.push(shown_card(card, decide_only));
        } else if card["needs_account"] == true {
            account.push(shown_card(card, decide_only));
        } else if card["attention"] == "fyi" {
            if older(&card, now) {
                card["older"] = json!(true);
            }
            fyi.push(shown_card(card, decide_only));
        } else {
            if card.pointer("/entry/unanswerable").is_none() {
                your_turn += 1;
                actionable += usize::from(card["actionable"] == true);
                mark_turn_age(&mut card, now, stale_after);
                older_count += usize::from(card["older"] == true);
                stale_count += usize::from(card["stale"] == true);
                overdue_count += usize::from(card["overdue"] == true);
            } else {
                cant_answer += 1;
            }
            turn.push(shown_card(card, decide_only));
        }
    }
    board["turn_targeting"] = json!(person.is_some());
    board["person_targeting"] = json!(person.is_some());
    board["bulk_older"] = json!(true);
    board["batch_triage"] = json!(true);
    board["older_suggestions"] = json!(true);
    board["counts"]["your_turn"] = json!(your_turn);
    board["counts"]["actionable"] = json!(actionable);
    board["counts"]["fyi"] = json!(fyi.len());
    board["counts"]["older"] = json!(older_count);
    board["counts"]["stale"] = json!(stale_count);
    board["counts"]["overdue"] = json!(overdue_count);
    board["counts"]["deferred"] = json!(deferred.len());
    let waiting_count = waiting.len();
    board["counts"]["waiting_on_you"] = json!(waiting_count);
    board["lanes"]["waiting_on_you"] = lane(waiting, waiting_count);
    board["counts"]["needs_account"] = json!(account.len());
    let deferred_unanswerable = deferred
        .iter()
        .filter(|card| card.pointer("/entry/unanswerable").is_some())
        .count();
    let unanswerable = board["counts"]["cant_answer"]
        .as_u64()
        .and_then(|count| usize::try_from(count).ok())
        .unwrap_or(0);
    board["counts"]["cant_answer"] =
        json!(cant_answer.max(unanswerable.saturating_sub(deferred_unanswerable)));
    board["lanes"]["needs_you"] = lane(turn, your_turn);
    let fyi_count = fyi.len();
    let deferred_count = deferred.len();
    let account_count = account.len();
    board["lanes"]["fyi"] = lane(fyi, fyi_count);
    board["lanes"]["deferred"] = lane(deferred, deferred_count);
    board["lanes"]["needs_account"] = lane(account, account_count);
    board["dismiss_seen"] = json!(true);
    board["counts"]["dismissed"] = json!(dismissed.len());
    let dismissed_count = dismissed.len();
    board["lanes"]["dismissed"] = lane(dismissed, dismissed_count);
    board["dismissed_agents"] = seen::agents(marks);
    // A unit's other revision was read to decide its marks above; no
    // reader gets it, in any lane.
    for card in unit_cards_mut(board) {
        if let Some(keys) = card.get_mut("card_keys").and_then(Value::as_object_mut) {
            keys.remove(DEVICE_REVISION_FIELD);
            keys.remove(OWNER_REVISION_FIELD);
            keys.remove(EXTERNAL_PART_FIELD);
            keys.remove(SNOOZE_REVISION_FIELD);
        }
    }
}

/// Wire projection for local Home clients, the fleet status table,
/// and the operator's expanded terminal status.
pub fn turn_summary(board: &Value, details: bool) -> Value {
    let local = board["hosts"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|host| host["local"] == true)
        .and_then(|host| str_of(host, "alias"));
    let card_summaries = [
        "needs_you",
        "fyi",
        "deferred",
        "needs_account",
        "waiting_on_you",
        "dismissed",
    ]
    .into_iter()
    .flat_map(|lane| {
        cards(board, lane).filter_map(move |card| {
            let id = str_of(card, "id")?;
            let entry = &card["entry"];
            let mut summary = json!({
                "lane": lane, "revision": card["later_revision"],
                "snooze_wake": card["snooze_wake"], "triage": card["triage"], "project": card["project"], "project_id": card["project_id"], "system": card["system"],
                "older": card["older"], "stale": card["stale"], "stale_close": card["stale_close"],
                "overdue": card["overdue"],
                "request_id": entry["request_id"],
                "authority": card["authority"], "generation": entry["generation"],
                "can_wait_outside": entry["can_wait_outside"],
                "recheck_at": entry["waiting_on_you"]["recheck_at"],
                "review_id": entry["id"],
                "session_id": card["focus"]["session_id"],
                "host": str_of(card, "host").or_else(|| str_of(&card["focus"], "host"))
                    .or_else(|| card.pointer("/host_aliases/0").and_then(Value::as_str)).or(local),
                "local": card["local"].as_bool().or_else(|| card["focus"]["local"].as_bool()),
                "review": entry["kind"] == "review",
                "urgent": deadline(card).is_some() || entry["action"] == "approval"
                    || card["has_provider_approval"] == true || card["focus"]["state"] == "error"
                    || card["provider_approvals"].as_array().is_some_and(|v| !v.is_empty())
                    || card["folded_wait"]["provider_approvals"].as_array().is_some_and(|v| !v.is_empty()),
                "counted": lane == "needs_you" && entry.get("unanswerable").is_none(),
            });
            if details {
                summary["title"] = json!(entry
                    .pointer("/decision/needed")
                    .and_then(Value::as_str)
                    .or_else(|| str_of(entry, "body"))
                    .or_else(|| str_of(entry, "summary"))
                    .or_else(|| str_of(card, "headline"))
                    .and_then(super::first_line)
                    .or_else(|| super::line_of(card, "title"))
                    .or_else(|| super::line_of(card, "headline"))
                    .or_else(|| super::line_of(&card["focus"], "owner"))
                    .or_else(|| Some("Untitled card".to_owned())));
                summary["deferred_until"] = card["deferred_until"].clone();
            }
            Some((id.to_owned(), summary))
        })
    })
    .collect::<serde_json::Map<_, _>>();
    let hosts = board["hosts"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let has_remote_hosts = hosts.iter().any(|host| host["local"] == false);
    let local_partial = local.is_none_or(|alias| {
        board["decision_hosts"].as_array().is_none_or(|sections| {
            !sections.iter().any(|host| host["alias"] == alias)
                || sections
                    .iter()
                    .any(|host| host["alias"] == alias && incomplete_decision_host(host))
        })
    });
    let partial_hosts: Vec<_> = board["decision_hosts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|host| incomplete_decision_host(host))
        .filter_map(|host| str_of(host, "alias"))
        .collect();
    // Native Home builds its own units and needs the same checkout keys
    // for active and recent Work as it receives on decision cards.
    let work_project_ids: BTreeMap<_, _> = board["lanes"]
        .as_object()
        .into_iter()
        .flat_map(|lanes| lanes.keys())
        .flat_map(|lane| cards(board, lane))
        .filter(|card| card["source"]["kind"] == "work" && card["source"]["workspace"] == "")
        .filter_map(|card| Some((str_of(card, "id")?, str_of(card, "project_id")?)))
        .collect();
    let mut summary = json!({
        "bulk_older": board["bulk_older"], "older_suggestions": board["older_suggestions"],
        "dismiss_seen": board["dismiss_seen"], "dismissed_agents": board["dismissed_agents"],
        "batch_triage": board["batch_triage"], "counts": board["counts"], "cards": card_summaries, "partial_hosts": partial_hosts,
        "has_remote_hosts": has_remote_hosts, "local_partial": local_partial,
        "decision_coverage": host_coverage(board),
    });
    if !work_project_ids.is_empty() {
        summary["work_project_ids"] = json!(work_project_ids);
    }
    summary
}

/// Aggregate only authoritative cards. Home reconciles relay copies before
/// this projection. Last asker activity, not a relay refresh, determines age.
pub(crate) fn queue_counts(
    board: &Value,
    aliases: Option<&[String]>,
    eligible: usize,
    now: OffsetDateTime,
) -> Value {
    use std::collections::HashSet;
    let selected = |host: &str| aliases.is_none_or(|list| list.iter().any(|alias| alias == host));
    let mut seen = HashSet::new();
    let mut kinds = BTreeMap::new();
    let mut actions = BTreeMap::new();
    let mut ages = BTreeMap::new();
    let mut hosts = BTreeMap::new();
    let mut waiting = 0;
    let mut decide_now = 0;
    let mut deferred = 0;
    let mut recently_woke = 0;
    for lane in [
        "needs_you",
        "fyi",
        "needs_account",
        "deferred",
        "waiting_on_you",
    ] {
        for card in cards(board, lane) {
            let host = str_of(card, "host")
                .or_else(|| str_of(&card["focus"], "host"))
                .unwrap_or("this host");
            let Some(id) = identity(card) else { continue };
            if !selected(host) || !seen.insert(id) {
                continue;
            }
            let entry = &card["entry"];
            let kind = str_of(entry, "kind").unwrap_or_else(|| {
                if card["source"]["kind"] == "work" {
                    "work"
                } else {
                    "agent_waiting"
                }
            });
            let action = str_of(entry, "action")
                .or_else(|| str_of(&card["focus"], "state"))
                .unwrap_or(kind);
            let at = entry["updates"]
                .as_array()
                .and_then(|items| items.last())
                .and_then(|v| str_of(v, "at"))
                .or_else(|| str_of(card, "since"));
            let age = match parse_time(at).map(|at| (now - at).whole_hours()) {
                None => "unknown",
                Some(..24) => "under_24h",
                Some(24..72) => "24h_to_72h",
                Some(72..168) => "72h_to_7d",
                _ => "7d_or_more",
            };
            *hosts.entry(host).or_insert(0usize) += 1;
            *kinds.entry(kind).or_insert(0usize) += 1;
            *actions.entry(action).or_insert(0usize) += 1;
            *ages.entry(age).or_insert(0usize) += 1;
            waiting += usize::from(lane == "waiting_on_you");
            deferred += usize::from(lane == "deferred");
            recently_woke += usize::from(
                lane == "needs_you"
                    && parse_time(str_of(&card["snooze_wake"], "at"))
                        .is_some_and(|at| at > now - Duration::hours(1)),
            );
            decide_now += usize::from(lane == "needs_you" && entry.get("unanswerable").is_none());
        }
    }
    let partial = board["decision_hosts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|host| {
            str_of(host, "alias").is_some_and(selected) && incomplete_decision_host(host)
        })
        .count();
    json!({"decide_now": decide_now, "deferred": deferred, "recently_woke": recently_woke, "waiting_on_you": waiting, "safe_older": eligible, "partial_hosts": partial,
           "by_kind": kinds, "by_action": actions, "by_age": ages, "by_host": hosts})
}

/// `decision_coverage` of [`turn_summary`]: one row per decision section, then
/// one per board host without a section. Only the alias and these fixed
/// values go out, never a read's error text.
fn host_coverage(board: &Value) -> Vec<Value> {
    let rows = |field: &str| {
        board[field]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
    };
    let (hosts, sections) = (rows("hosts"), rows("decision_hosts"));
    let named = |rows: &[Value], alias: &str| {
        rows.iter()
            .position(|row| str_of(row, "alias") == Some(alias))
    };
    let listed = sections.iter().filter_map(|section| {
        let alias = str_of(section, "alias")?;
        let host = named(hosts, alias).map_or(&Value::Null, |at| &hosts[at]);
        Some(coverage_row(alias, host, section))
    });
    let missing = hosts.iter().filter_map(|host| {
        let alias = str_of(host, "alias")?;
        named(sections, alias)
            .is_none()
            .then(|| coverage_row(alias, host, &Value::Null))
    });
    listed.chain(missing).collect()
}

/// `complete` needs positive evidence: a reachable host whose queue was read
/// uncut for every kind, external cards included. `unavailable` means nothing
/// was read or the host is now unreachable, `partial` a known gap, and
/// `unknown` that the board does not say. The `unavailable` flag is also set
/// on a `partial` host when any of its sources failed.
fn coverage_row(alias: &str, host: &Value, section: &Value) -> Value {
    const KINDS: [&str; 3] = ["questions", "waiting agents", "review items"];
    let reachable = if host["local"] == true {
        Some(true)
    } else {
        match str_of(host, "state") {
            None | Some("unknown") => None,
            Some(state) => Some(matches!(state, "online" | "degraded")),
        }
    };
    let has_reason = |field: &str| {
        section[field]
            .as_array()
            .is_some_and(|reasons| !reasons.is_empty())
    };
    let failed = has_reason("unavailable") || has_reason("external_unavailable");
    let truncated = section["truncated"] == true || section["external_truncated"] == true;
    let covers = section["covers"].as_array();
    let every_kind = covers.is_some_and(|covers| {
        KINDS
            .iter()
            .all(|kind| covers.iter().any(|cover| cover == kind))
    });
    let status = if reachable == Some(false) || covers.is_some_and(Vec::is_empty) {
        "unavailable"
    } else if covers.is_none() {
        "unknown"
    } else if failed || truncated || !every_kind || section["needs_update"] == true {
        "partial"
    } else if reachable.is_none() || section["truncated"] != false {
        // A queue that was read always says whether it was cut.
        "unknown"
    } else {
        "complete"
    };
    json!({
        "alias": alias, "status": status, "truncated": truncated,
        "unavailable": failed || status == "unavailable",
    })
}

fn incomplete_decision_host(host: &Value) -> bool {
    host["truncated"] == true
        || host["covers"]
            .as_array()
            .is_none_or(|covers| covers.len() < 3)
        || host["unavailable"]
            .as_array()
            .is_some_and(|reasons| !reasons.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home_board::{build, host_from_snapshot, BoardInput};

    const FIXTURE: &str = include_str!("../../../../apps/shared/Fixtures/home-turn-c3.json");

    fn fixture() -> (Value, OffsetDateTime) {
        let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
        let now = parse_time(str_of(&fixture, "now")).unwrap();
        let board = build(&BoardInput {
            hosts: fixture["hosts"]
                .as_array()
                .unwrap()
                .iter()
                .map(host_from_snapshot)
                .collect(),
            decisions: fixture["decisions"].as_array().unwrap().clone(),
            now: Some(now),
            ..BoardInput::default()
        });
        (board, now)
    }

    fn card<'a>(board: &'a Value, lane: &str, id: &str) -> &'a Value {
        cards(board, lane)
            .find(|card| card["entry"]["request_id"] == id)
            .unwrap()
    }

    #[test]
    fn stale_age_uses_the_last_asker_update_and_the_configured_cutoff() {
        let now = time::macros::datetime!(2026-12-01 12:00 UTC);
        let mut question = json!({
            "since": "2026-11-23T12:00:00Z", "actionable": true,
            "entry": { "kind": "human_request", "generation": 2 }
        });
        let mut default = question.clone();
        mark_turn_age(&mut default, now, DEFAULT_STALE_AGE);
        assert_eq!(default["stale_close"], true);

        let mut longer = question.clone();
        mark_turn_age(&mut longer, now, Duration::days(8));
        assert_eq!(longer["older"], true);
        assert!(longer["stale"].is_null());

        question["entry"]["updates"] = json!([{ "at": "2026-11-30T12:00:00Z" }]);
        mark_turn_age(&mut question, now, DEFAULT_STALE_AGE);
        assert!(question["stale"].is_null());
    }

    #[test]
    fn duplicate_relay_offline_host_and_older_folds_keep_one_count() {
        let (mut board, now) = fixture();
        apply(&mut board, None, false, None, now);
        assert_eq!(board["counts"]["your_turn"], 4);
        assert_eq!(board["counts"]["coverage"], "partial");
        assert_eq!(board["counts"]["older"], 1);
        assert_eq!(board["counts"]["needs_account"], 1);
        assert_eq!(card(&board, "needs_you", "old")["older"], true);
        assert!(card(&board, "needs_you", "deadline")["older"].is_null());
        assert!(card(&board, "needs_you", "edited")["older"].is_null());
        let duplicate = card(&board, "needs_you", "duplicate");
        assert_eq!(duplicate["host"], "relay-one");
        assert_eq!(duplicate["entry"]["generation"], 1);
    }

    #[test]
    fn mine_follows_the_person_across_hosts_and_keeps_unassigned_urgent_visible() {
        let (mut board, now) = fixture();
        for host in board["decision_hosts"].as_array_mut().unwrap() {
            host["turn_people"] = if host["local"] == true {
                json!({"human_request:old": ["bob"]})
            } else {
                json!({"human_request:duplicate": ["alice"]})
            };
        }
        for decide in [false, true] {
            let mut alice = board.clone();
            apply(&mut alice, None, decide, Some("alice"), now);
            assert_eq!(card(&alice, "needs_you", "old")["mine"], false);
            assert_eq!(card(&alice, "needs_you", "duplicate")["mine"], true);
            assert_eq!(alice["counts"]["coverage"], "partial");
            assert!(alice["decision_hosts"]
                .as_array()
                .unwrap()
                .iter()
                .all(|h| h.get("turn_people").is_none()));
        }
        let mut bob = board.clone();
        apply(&mut bob, None, false, Some("bob"), now + Duration::hours(1));
        assert_eq!(card(&bob, "needs_you", "old")["mine"], true);
        assert_eq!(card(&bob, "needs_you", "duplicate")["mine"], false);
        assert_eq!(card(&bob, "needs_you", "deadline")["mine"], true);
        apply(&mut board, None, true, None, now);
        assert_eq!(board["turn_targeting"], false);
        assert!(card(&board, "needs_you", "duplicate")["mine"].is_null());
    }

    #[test]
    fn a_deferred_deadline_returns_when_due_or_when_the_ask_changes() {
        let (board, now) = fixture();
        let ask = card(&board, "needs_you", "deadline");
        let authority = identity(ask).unwrap();
        let mut marks = Marks::from([(
            authority.to_owned(),
            Mark {
                revision: revision(ask),
                until: Some(now + Duration::hours(1)),
                ..Mark::default()
            },
        )]);
        let mut deferred = board.clone();
        apply(&mut deferred, Some(&marks), false, None, now);
        assert_eq!(deferred["counts"]["your_turn"], 3);
        assert_eq!(
            card(&deferred, "deferred", "deadline")["deferred_until"],
            "2026-11-30T08:30:00Z"
        );

        let mut due = board.clone();
        apply(
            &mut due,
            Some(&marks),
            false,
            None,
            now + Duration::minutes(30),
        );
        assert_eq!(due["counts"]["your_turn"], 4);
        assert_eq!(due["counts"]["deferred"], 0);
        assert_eq!(due["counts"]["overdue"], 1);
        assert_eq!(card(&due, "needs_you", "deadline")["overdue"], true);

        marks.get_mut(authority).unwrap().until = None;
        let mut unchanged = ask.clone();
        unchanged["heartbeat"] = json!("2026-11-30T08:01:00Z");
        assert!(active_mark(Some(&marks), &unchanged, now).is_some());
        unchanged["entry"]["generation"] = json!(1);
        assert!(active_mark(Some(&marks), &unchanged, now).is_none());
    }

    fn fleet_input(now: OffsetDateTime) -> BoardInput {
        let mut input = BoardInput::default();
        for h in 0..4 {
            let host = format!("host-{h}");
            let mut agents = Vec::new();
            for i in 0..52 {
                agents.push(json!({"agent_session_id": format!("{h}-{i}"), "kind":"codex",
                    "state":"idle", "cwd":"/scratch/project", "last_activity_at":format_time(Some(now))}));
            }
            if h == 3 {
                agents[45]["state"] = json!("working");
            }
            input.hosts.push(host_from_snapshot(
                &json!({"alias":host,"node_id":host,"local":h==0,
                "state":"online","mode":"control","remote":{"agents":agents}}),
            ));
            let mut items = Vec::new();
            let mut people = serde_json::Map::new();
            for i in 0..if h == 0 { 19 } else { 18 } {
                let id = format!("q{h}-{i}");
                let action = if i == 1 && h == 0 {
                    "approval"
                } else {
                    "information"
                };
                items.push(json!({"kind":"human_request","request_id":id,"generation":0,"body":id,
                    "from_session_id":format!("{h}-{i}"),"action":action,"workspace_id":"project","work_id":"work"}));
                if i == 0 {
                    people.insert(format!("human_request:{id}"), json!(["alice"]));
                }
            }
            input
                .decisions
                .push(json!({"alias":host,"control":true,"local":h==0,
                "covers":["questions","waiting agents","review items"],"queue":{"items":items,"turn_people":people}}));
        }
        input
    }

    /// Every rendered field a unit's revision covers moves it: a copy that
    /// differs in any one of them is another material.
    #[test]
    fn every_rendered_unit_field_moves_its_material() {
        let base = json!({"type": "unit", "runs": [{"host": "h", "generation": 1,
            "checkout": "/w/tend", "branch": "b", "terminals": ["s:1.0"]}],
            "source": {"kind": "work"}, "repo": "tend", "lane": "finished",
            "host_aliases": ["h"], "agent_kinds": ["codex"], "handled_limit": false,
            "orphan_helper": false, "probable_helper": false, "empty_session": false,
            "requested_by_person": true, "title": "t", "headline": "h", "focus": null,
            "agents": [], "helpers": [], "provider_approvals": [], "stages": [],
            "last_turn": null, "needs_account": false, "external_text": null,
            "revision_sources": []});
        let changes = [
            ("/runs/0/checkout", json!("/srv/tend")),
            ("/runs/0/branch", json!("c")),
            ("/runs/0/terminals", json!(["s:2.0"])),
            ("/runs/0/generation", json!(2)),
            ("/source/kind", json!("agent")),
            ("/repo", json!("site")),
            ("/lane", json!("needs_you")),
            ("/host_aliases", json!(["h", "i"])),
            ("/agent_kinds", json!(["claude"])),
            ("/handled_limit", json!(true)),
            ("/orphan_helper", json!(true)),
            ("/probable_helper", json!(true)),
            ("/empty_session", json!(true)),
            ("/requested_by_person", json!(false)),
            ("/title", json!("u")),
            ("/needs_account", json!(true)),
        ];
        for (at, value) in changes {
            let mut moved = base.clone();
            *moved.pointer_mut(at).unwrap() = value;
            assert_ne!(card_material(&base), card_material(&moved), "{at}");
        }
        // A reading of the clock does not.
        let mut later = base.clone();
        later["recent"] = json!(false);
        later["age_group"] = json!("older");
        assert_eq!(card_material(&base), card_material(&later));
    }

    /// The operator's board for `input` as the dashboard builds it: units
    /// keyed from both copies, with its own snooze sample.
    fn keyed_owner(input: &BoardInput) -> Value {
        let draft = crate::home_board::draft(input);
        let parts = draft.external_parts();
        let (mut owner, mut device) = draft.finish_for_device(None, input);
        let keys = unit_keys(&owner, Some(&device), &parts, &[9; 32]);
        attach_unit_keys(&mut owner, &keys, false);
        attach_unit_keys(&mut device, &keys, true);
        owner[projects::QUIET_SAMPLE] = owner_sample(&owner);
        owner
    }

    /// A Fleet host's queue section: read with `items`, or failed.
    fn fleet_section(alias: &str, items: Option<Vec<Value>>) -> Value {
        match items {
            Some(items) => json!({"alias": alias, "local": false, "control": true,
                "covers": ["questions", "waiting agents", "review items"],
                "queue": {"items": items}}),
            None => json!({"alias": alias, "local": false, "control": true, "covers": [],
                "unavailable": ["decision queue: timed out"], "queue": {"items": []}}),
        }
    }

    fn question(id: &str) -> Value {
        json!({"kind": "human_request", "request_id": id, "generation": 0, "body": id,
            "from_session_id": format!("s-{id}"), "action": "information",
            "workspace_id": "tend", "work_id": "w", "created_at": "2026-12-14T00:00:00Z"})
    }

    /// Snooze `id` through the handler from the operator's board of `raw`.
    async fn snooze_through_handler(store: &Store, raw: &Value, id: &str) {
        let visible = store.apply(raw.clone(), "alice", false, None).await;
        let shown = cards(&visible, "needs_you")
            .find(|card| card["id"] == id || card["authority"] == id)
            .unwrap_or_else(|| panic!("{visible}"))
            .clone();
        assert!(shown["triage"]["project_revision"].is_string(), "{shown}");
        let target = serde_json::from_value(shown["triage"].clone()).unwrap();
        let receipts = store
            .snooze(&visible, "alice", vec![target], raw, false)
            .await
            .unwrap();
        assert!(receipts[0].error.is_none(), "{receipts:?}");
    }

    /// Whether `id` is back on the operator's board with a snooze wake.
    async fn woken(store: &Store, raw: &Value, id: &str) -> bool {
        let shown = store.apply(raw.clone(), "alice", false, None).await;
        let back = cards(&shown, "needs_you").any(|card| {
            (card["id"] == id || card["authority"] == id)
                && card.get("snooze_wake").is_some_and(|wake| !wake.is_null())
        });
        back
    }

    fn question_in(id: &str, workspace: &str) -> Value {
        let mut asked = question(id);
        asked["workspace_id"] = json!(workspace);
        asked
    }

    /// An idle agent on a Fleet host asked an ordinary question from its
    /// exact waiting episode: the operator's board folds the agent into the
    /// question. The operator snoozes the project; a paired device's read
    /// then leaves out that host's queue (it needs an update), so its boards
    /// show the agent on its own and no question. That read wakes nothing,
    /// nor does a device's read of a page cut on what it receives (another
    /// card than the operator's page held); the operator's next read,
    /// nothing changed, wakes nothing; a new question there then wakes the
    /// snooze.
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn a_devices_read_without_a_hosts_queue_never_wakes_a_folded_question() {
        let since = "2026-12-14T00:00:00Z";
        let input = |queue: Option<Vec<Value>>| {
            let mut agent = json!({"agent_session_id": "b", "kind": "codex", "pane": "%2",
                "tmux_socket": "s", "state": "idle", "state_entered_at": since,
                "awaiting_reply": {"question": "Merge?", "since": since}});
            agent["cwd"] = json!("/w/tend");
            let pane = json!({"pane_id": "%2", "socket": "s", "window_id": "@1",
                "current_path": "/w/tend"});
            let mini = match queue {
                Some(items) => fleet_section("mini", Some(items)),
                None => json!({"alias": "mini", "local": false, "control": true,
                    "needs_update": true, "covers": [],
                    "unavailable": ["this host's tend must be updated before a paired device sees its decisions"],
                    "queue": {"items": []}}),
            };
            BoardInput {
                hosts: vec![crate::home_board::BoardHost {
                    alias: "mini".into(),
                    node_id: None,
                    local: false,
                    state: "online".into(),
                    error: None,
                    mode: None,
                    tend_version: None,
                    agents: vec![agent],
                    panes: vec![pane],
                    projects: crate::home_board::ProjectObservation::default(),
                }],
                decisions: vec![
                    json!({"alias": "mba", "local": true, "control": true,
                        "covers": ["questions", "waiting agents", "review items"],
                        "queue": {"items": []}}),
                    mini,
                ],
                now: Some(OffsetDateTime::now_utc()),
                ..Default::default()
            }
        };
        let wait = json!({"kind": "agent_waiting", "session_id": "b", "pane": "%2",
            "tmux_socket": "s", "state": "idle", "since": since});
        let ask = |id: &str| {
            let mut asked = question(id);
            asked["from_session_id"] = json!("b");
            asked["from_pane"] = json!("%2");
            asked["from_socket"] = json!("s");
            asked["source_wait_since"] = json!(since);
            if let Some(fields) = asked.as_object_mut() {
                fields.remove("workspace_id");
                fields.remove("work_id");
            }
            asked
        };
        // The device route's boards: both built from the reads a device
        // gets.
        let device_board = |input: &BoardInput| {
            let draft = crate::home_board::draft(input);
            let parts = draft.external_parts();
            let (owner, mut device) = draft.finish_for_device(None, input);
            let keys = unit_keys(&owner, Some(&device), &parts, &[9; 32]);
            attach_unit_keys(&mut device, &keys, true);
            device
        };
        let woke = |store: &Store| {
            let store = store.clone();
            async move {
                store.operators.lock().await["alice"].values().any(|mark| {
                    mark.snooze
                        .as_ref()
                        .is_some_and(|snooze| snooze.wake.is_some())
                })
            }
        };
        let owner = keyed_owner(&input(Some(vec![ask("Q"), wait.clone()])));
        let folded = cards(&owner, "needs_you")
            .find(|card| card["entry"]["request_id"] == "Q")
            .unwrap_or_else(|| panic!("{owner}"))
            .clone();
        assert!(folded["folded_wait"].is_object(), "{owner}");
        assert_eq!(cards(&owner, "needs_you").count(), 1, "{owner}");
        let id = folded["id"].as_str().unwrap().to_owned();
        let store = Store::open(None).unwrap();
        snooze_through_handler(&store, &owner, &id).await;
        let device = device_board(&input(None));
        assert!(
            cards(&device, "needs_you").any(|card| card["focus"]["session_id"] == "b"),
            "{device}"
        );
        store.view(device, "alice", false, None).await;
        assert!(!woke(&store).await);
        // A current relay whose human-request read failed: the agent shows
        // on its own there too, and the device's read wakes nothing.
        let mut failing = input(Some(vec![wait.clone()]));
        failing.decisions[1]["unavailable"] = json!(["human requests: timed out"]);
        store
            .view(device_board(&failing), "alice", false, None)
            .await;
        assert!(!woke(&store).await);
        // A section that names only the sources it read, with no note: one
        // without questions is not read in full either.
        let mut short = input(Some(vec![wait.clone()]));
        short.decisions[1]["covers"] = json!(["waiting agents"]);
        store.view(device_board(&short), "alice", false, None).await;
        assert!(!woke(&store).await);
        // A device's page cut on what the device receives: it holds a card
        // the operator's page did not (R), and the device's read decides
        // nothing there; the operator's read does.
        let mut cut = input(Some(vec![ask("Q"), ask("R"), wait.clone()]));
        cut.decisions[1]["queue"]["truncated"] = json!(true);
        store.view(device_board(&cut), "alice", false, None).await;
        assert!(!woke(&store).await);
        assert!(!woken(&store, &owner, &id).await);
        let asked = keyed_owner(&input(Some(vec![ask("Q"), ask("R"), wait])));
        assert!(woken(&store, &asked, &id).await);
        // The operator's reads decide as main does.
        let project = folded["project_id"].as_str().unwrap();
        assert!(!main_rule_wakes(&owner, &owner, project));
        assert!(main_rule_wakes(&owner, &asked, project));
    }

    /// Project `tend` has a Work unit focused on this host with an agent on
    /// a Fleet host whose queue read fails; project `site` has a local
    /// question and is snoozed. A second ordinary question in `site`
    /// arrives on the same read the Fleet host recovers on, or while it
    /// still fails: `site` wakes either way, and a `site` question answered
    /// wakes it too. Snoozing `tend` instead holds through the failure and
    /// the recovery (a unit's snooze event never reads the queue) and wakes
    /// on a later change.
    #[tokio::test]
    async fn a_failing_hosts_agent_never_hides_another_projects_change() {
        let input = |read: bool, site: Vec<Value>| {
            let agent = |session: &str, pane: &str| {
                json!({"agent_session_id": session, "kind": "codex", "pane": pane,
                    "tmux_socket": "s", "state": "waiting_input",
                    "state_entered_at": "2026-12-14T00:00:00Z"})
            };
            let pane = |id: &str| {
                json!({"pane_id": id, "socket": "s", "window_id": "@1",
                    "current_path": "/w/tend", "workspace_id": "tend", "work_id": "w"})
            };
            let host = |alias: &str, local: bool, agent: Value, pane: Value| {
                crate::home_board::BoardHost {
                    alias: alias.into(),
                    node_id: None,
                    local,
                    state: "online".into(),
                    error: None,
                    mode: None,
                    tend_version: None,
                    agents: vec![agent],
                    panes: vec![pane],
                    projects: crate::home_board::ProjectObservation::default(),
                }
            };
            let waiting = |session: &str| {
                json!({"kind": "agent_waiting", "session_id": session,
                    "state": "waiting_input", "since": "2026-12-14T00:00:00Z"})
            };
            let mut local = vec![waiting("a")];
            local.extend(site);
            BoardInput {
                hosts: vec![
                    host("mba", true, agent("a", "%1"), pane("%1")),
                    host("mini", false, agent("b", "%2"), pane("%2")),
                ],
                decisions: vec![
                    json!({"alias": "mba", "local": true, "control": true,
                        "covers": ["questions", "waiting agents", "review items"],
                        "queue": {"items": local}}),
                    fleet_section("mini", read.then(|| vec![waiting("b")])),
                ],
                now: Some(OffsetDateTime::now_utc()),
                ..Default::default()
            }
        };
        let one = || vec![question_in("first", "site")];
        let two = || vec![question_in("first", "site"), question_in("second", "site")];
        // The unit's own project, snoozed while the unit is left out: the
        // read that has it takes its event in (on this host, which was
        // read), so recovery wakes nothing; its agent waiting anew does.
        let store = Store::open(None).unwrap();
        let failed = keyed_owner(&input(false, one()));
        snooze_through_handler(&store, &failed, "work:tend/w").await;
        let recovered = keyed_owner(&input(true, one()));
        assert!(!woken(&store, &recovered, "work:tend/w").await);
        assert!(!woken(&store, &recovered, "work:tend/w").await);
        let mut moved = input(true, one());
        moved.hosts[0].agents[0]["state_entered_at"] = json!("2026-12-14T00:05:00Z");
        assert!(woken(&store, &keyed_owner(&moved), "work:tend/w").await);
        for recovered in [true, false] {
            let store = Store::open(None).unwrap();
            let failed = keyed_owner(&input(false, one()));
            let unit = cards(&failed, "needs_you")
                .find(|card| card["id"] == "work:tend/w")
                .unwrap_or_else(|| panic!("{failed}"));
            assert_eq!(unit["host"], "mba", "{unit}");
            snooze_through_handler(&store, &failed, "human:mba:first").await;
            assert!(!woken(&store, &failed, "human:mba:first").await);
            let changed = keyed_owner(&input(recovered, two()));
            assert!(
                woken(&store, &changed, "human:mba:first").await,
                "{recovered}"
            );
        }
        // A removal in `site` wakes it too: this host was read whole.
        for recovered in [true, false] {
            let store = Store::open(None).unwrap();
            let failed = keyed_owner(&input(false, two()));
            snooze_through_handler(&store, &failed, "human:mba:first").await;
            assert!(!woken(&store, &failed, "human:mba:first").await);
            let answered = keyed_owner(&input(recovered, one()));
            assert!(
                woken(&store, &answered, "human:mba:first").await,
                "{recovered}"
            );
        }
    }

    /// A question asked `minutes` after now (a snooze set now predates it).
    fn question_after(id: &str, minutes: i64) -> Value {
        let mut asked = question(id);
        let at = OffsetDateTime::now_utc() + Duration::minutes(minutes);
        asked["created_at"] = json!(at
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap());
        asked
    }

    /// This host reads its questions but not its review items (read in
    /// part, as main counts it): answering one of two questions of a
    /// snoozed project wakes nothing, a new question wakes it. A snooze set
    /// on a whole read does not wake while that host's questions fail (none
    /// shown), and wakes on a new question once they are read.
    #[tokio::test]
    async fn a_failing_source_masks_removals_but_never_an_addition() {
        let input = |failing: Option<&str>, items: Vec<Value>| BoardInput {
            hosts: Vec::new(),
            decisions: vec![json!({"alias": "mba", "local": true, "control": true,
                "covers": ["questions", "waiting agents", "review items"],
                "unavailable": failing.map(|source| vec![format!("{source}: timed out")])
                    .unwrap_or_default(),
                "queue": {"items": items}})],
            now: Some(OffsetDateTime::now_utc()),
            ..Default::default()
        };
        let two = || vec![question("first"), question("second")];
        let store = Store::open(None).unwrap();
        let reviews = Some("review items");
        snooze_through_handler(
            &store,
            &keyed_owner(&input(reviews, two())),
            "human:mba:first",
        )
        .await;
        let answered = keyed_owner(&input(reviews, vec![question("first")]));
        assert!(!woken(&store, &answered, "human:mba:first").await);
        let added = keyed_owner(&input(
            reviews,
            vec![question("first"), question_after("third", 1)],
        ));
        assert!(woken(&store, &added, "human:mba:first").await);
        let store = Store::open(None).unwrap();
        snooze_through_handler(&store, &keyed_owner(&input(None, two())), "human:mba:first").await;
        let failing = keyed_owner(&input(Some("human requests"), Vec::new()));
        assert!(!woken(&store, &failing, "human:mba:first").await);
        let added = keyed_owner(&input(None, vec![question("first"), question("third")]));
        assert!(woken(&store, &added, "human:mba:first").await);
    }

    /// A local question is snoozed while a Fleet host's question read
    /// fails; the host then reads whole with a question: it wakes the
    /// snooze, as on main, whatever moment the question shows (asked an
    /// hour before by a skewed clock, in the same second, or after), and so
    /// does one that was there all along. Nothing guesses from clocks.
    #[tokio::test]
    async fn a_question_shown_on_recovery_wakes_whatever_its_moment() {
        let input = |mini: Value| BoardInput {
            hosts: Vec::new(),
            decisions: vec![
                json!({"alias": "mba", "local": true, "control": true,
                    "covers": ["questions", "waiting agents", "review items"],
                    "queue": {"items": [question("local")]}}),
                mini,
            ],
            now: Some(OffsetDateTime::now_utc()),
            ..Default::default()
        };
        let failing = json!({"alias": "mini", "local": false, "control": true,
            "covers": ["questions", "waiting agents", "review items"],
            "unavailable": ["human requests: timed out"], "queue": {"items": []}});
        for (name, asked) in [
            ("skewed", question_after("asked", -60)),
            ("same second", question_after("asked", 0)),
            ("after", question_after("asked", 1)),
            ("there all along", question("asked")),
        ] {
            let store = Store::open(None).unwrap();
            snooze_through_handler(
                &store,
                &keyed_owner(&input(failing.clone())),
                "human:mba:local",
            )
            .await;
            assert!(
                !woken(
                    &store,
                    &keyed_owner(&input(failing.clone())),
                    "human:mba:local"
                )
                .await
            );
            let recovered = keyed_owner(&input(fleet_section("mini", Some(vec![asked]))));
            assert!(woken(&store, &recovered, "human:mba:local").await, "{name}");
        }
    }

    /// A host's queue is cut (reviews past the page): a snooze set then
    /// still wakes on a new ordinary question shown on that page, as on
    /// main; an unchanged cut page wakes nothing.
    #[tokio::test]
    async fn a_cut_page_never_hides_a_new_question() {
        let input = |items: Vec<Value>| BoardInput {
            hosts: Vec::new(),
            decisions: vec![json!({"alias": "mba", "local": true, "control": true,
                "covers": ["questions", "waiting agents", "review items"],
                "queue": {"items": items, "truncated": true}})],
            now: Some(OffsetDateTime::now_utc()),
            ..Default::default()
        };
        let store = Store::open(None).unwrap();
        snooze_through_handler(
            &store,
            &keyed_owner(&input(vec![question("first")])),
            "human:mba:first",
        )
        .await;
        assert!(
            !woken(
                &store,
                &keyed_owner(&input(vec![question("first")])),
                "human:mba:first"
            )
            .await
        );
        let added = keyed_owner(&input(vec![question("first"), question_after("second", 1)]));
        assert!(woken(&store, &added, "human:mba:first").await);
    }

    /// Main's project-snooze rule, as origin/main has it: each card's event
    /// is its identity, its revision as shown and its updates; a snooze
    /// wakes when a host shows an event its baseline lacks, or when a host
    /// read whole shows a different set.
    fn main_rule_wakes(baseline: &Value, current: &Value, project: &str) -> bool {
        use std::collections::{BTreeSet, HashSet};
        type Events = BTreeMap<String, BTreeSet<String>>;
        let events = |board: &Value| {
            let mut out: Events = BTreeMap::new();
            for lane in ["needs_you", "fyi"] {
                for card in cards(board, lane) {
                    if project_id(card) != Some(project) {
                        continue;
                    }
                    let host = str_of(card, "host")
                        .or_else(|| str_of(&card["focus"], "host"))
                        .or_else(|| card["host_aliases"].get(0)?.as_str())
                        .unwrap_or("")
                        .to_owned();
                    let event = public_id(
                        &json!([
                            identity(card),
                            legacy_revision(card),
                            card["entry"]["updates"]
                        ])
                        .to_string(),
                    );
                    out.entry(format!("{lane}:{host}"))
                        .or_default()
                        .insert(event);
                }
            }
            out
        };
        let partial: HashSet<String> = current["decision_hosts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|host| incomplete_decision_host(host))
            .filter_map(|host| str_of(host, "alias").map(str::to_owned))
            .collect();
        let (before, after) = (events(baseline), events(current));
        let blank = BTreeSet::new();
        before.keys().chain(after.keys()).any(|key| {
            let host = key.split_once(':').map_or("", |(_, host)| host);
            let old = before.get(key).unwrap_or(&blank);
            let new = after.get(key).unwrap_or(&blank);
            !new.is_subset(old) || (!partial.contains(host) && new != old)
        })
    }

    /// Without external participants and with every Fleet read normal, a
    /// project snooze wakes exactly when main's rule does, step by step.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one table of scenarios
    async fn without_external_participants_snoozes_wake_as_on_main() {
        // (local items, local agents, mini items or None for no mini host,
        // local truncated, mini an older relay, mini's read: 0 whole, 1
        // failed, 2 its questions failing)
        type Step = (
            Vec<Value>,
            Vec<(&'static str, &'static str)>,
            Option<Vec<Value>>,
            bool,
            bool,
            u8,
        );
        let waiting = |session: &str, since: &str| {
            json!({"kind": "agent_waiting", "session_id": session,
                "state": "waiting_input", "since": since})
        };
        let agent = |session: &str, since: &str| {
            json!({"agent_session_id": session, "kind": "codex", "pane": format!("%{session}"),
                "tmux_socket": "s", "state": "waiting_input", "state_entered_at": since})
        };
        let pane = |session: &str| {
            json!({"pane_id": format!("%{session}"), "socket": "s", "window_id": "@1",
                "current_path": "/w/tend", "workspace_id": "tend", "work_id": format!("w{session}")})
        };
        let early = "2026-12-14T00:00:00Z";
        let input = |step: &Step| {
            let (local, agents, mini, cut, older, read) = step;
            let mut items = local.clone();
            items.extend(agents.iter().map(|(s, at)| waiting(s, at)));
            let mut decisions = vec![json!({"alias": "mba", "local": true, "control": true,
                "covers": ["questions", "waiting agents", "review items"],
                "queue": {"items": items, "truncated": cut}})];
            if let Some(remote) = mini {
                decisions.push(if *read == 1 {
                    fleet_section("mini", None)
                } else if *read == 2 {
                    json!({"alias": "mini", "local": false, "control": true,
                        "covers": ["questions", "waiting agents", "review items"],
                        "unavailable": ["human requests: timed out"],
                        "queue": {"items": remote}})
                } else if *older {
                    json!({"alias": "mini", "local": false, "control": true,
                        "covers": ["questions", "waiting agents"],
                        "unavailable": ["review items: not read over Fleet"],
                        "queue": {"items": remote}})
                } else {
                    fleet_section("mini", Some(remote.clone()))
                });
            }
            BoardInput {
                hosts: vec![crate::home_board::BoardHost {
                    alias: "mba".into(),
                    node_id: None,
                    local: true,
                    state: "online".into(),
                    error: None,
                    mode: None,
                    tend_version: None,
                    agents: agents.iter().map(|(s, at)| agent(s, at)).collect(),
                    panes: agents.iter().map(|(s, _)| pane(s)).collect(),
                    projects: crate::home_board::ProjectObservation::default(),
                }],
                decisions,
                now: Some(OffsetDateTime::now_utc()),
                ..Default::default()
            }
        };
        let q = question;
        let base: Step = (vec![q("a"), q("b")], Vec::new(), None, false, false, 0);
        let with = |f: &dyn Fn(&mut Step)| {
            let mut step = base.clone();
            f(&mut step);
            step
        };
        let updated = {
            let mut asked = q("b");
            asked["updates"] = json!([{"sequence": 1, "body": "more", "at": early}]);
            asked
        };
        let cases: Vec<(&str, bool, Step, Vec<Step>)> = vec![
            (
                "unchanged",
                false,
                base.clone(),
                vec![base.clone(), base.clone()],
            ),
            (
                "question added",
                true,
                base.clone(),
                vec![with(&|s| s.0.push(q("c")))],
            ),
            (
                "question answered",
                true,
                base.clone(),
                vec![with(&|s| {
                    s.0.pop();
                })],
            ),
            (
                "question updated",
                true,
                base.clone(),
                vec![with(&|s| s.0[1] = updated.clone())],
            ),
            (
                "other project's question",
                false,
                base.clone(),
                vec![with(&|s| s.0.push(question_in("c", "site")))],
            ),
            (
                "answered on a cut page",
                false,
                with(&|s| s.3 = true),
                vec![with(&|s| {
                    s.3 = true;
                    s.0.pop();
                })],
            ),
            (
                "added on a cut page",
                true,
                with(&|s| s.3 = true),
                vec![with(&|s| {
                    s.3 = true;
                    s.0.push(question_after("c", 1));
                })],
            ),
            (
                "Fleet question added",
                true,
                with(&|s| s.2 = Some(vec![q("r")])),
                vec![with(&|s| s.2 = Some(vec![q("r"), q("s")]))],
            ),
            (
                "Fleet question answered",
                true,
                with(&|s| s.2 = Some(vec![q("r"), q("s")])),
                vec![with(&|s| s.2 = Some(vec![q("r")]))],
            ),
            (
                "older relay question answered",
                false,
                with(&|s| {
                    s.2 = Some(vec![q("r"), q("s")]);
                    s.4 = true;
                }),
                vec![with(&|s| {
                    s.2 = Some(vec![q("r")]);
                    s.4 = true;
                })],
            ),
            (
                "older relay question added",
                true,
                with(&|s| {
                    s.2 = Some(vec![q("r")]);
                    s.4 = true;
                }),
                vec![with(&|s| {
                    s.2 = Some(vec![q("r"), q("s")]);
                    s.4 = true;
                })],
            ),
            (
                "agent starts waiting",
                true,
                base.clone(),
                vec![with(&|s| s.1 = vec![("x", early)])],
            ),
            (
                "agent stops waiting",
                true,
                with(&|s| s.1 = vec![("x", early)]),
                vec![base.clone()],
            ),
            (
                "agent waits anew",
                true,
                with(&|s| s.1 = vec![("x", early)]),
                vec![with(&|s| s.1 = vec![("x", "2026-12-14T00:05:00Z")])],
            ),
            (
                "agent unchanged",
                false,
                with(&|s| s.1 = vec![("x", early)]),
                vec![with(&|s| s.1 = vec![("x", early)])],
            ),
            (
                "snoozed during a failure, recovered unchanged",
                true,
                with(&|s| {
                    s.2 = Some(vec![q("r")]);
                    s.5 = 1;
                }),
                vec![with(&|s| s.2 = Some(vec![q("r")]))],
            ),
            (
                "snoozed during a failure, a partial recovery shows a card",
                true,
                with(&|s| {
                    s.2 = Some(Vec::new());
                    s.5 = 1;
                }),
                vec![with(&|s| {
                    s.2 = Some(vec![q("r")]);
                    s.5 = 2;
                })],
            ),
            (
                "snoozed during a failure, a skewed clock's question on recovery",
                true,
                with(&|s| {
                    s.2 = Some(Vec::new());
                    s.5 = 1;
                }),
                vec![with(&|s| s.2 = Some(vec![question_after("r", -60)]))],
            ),
            (
                "snoozed during a failure, a same-second question on recovery",
                true,
                with(&|s| {
                    s.2 = Some(Vec::new());
                    s.5 = 1;
                }),
                vec![with(&|s| s.2 = Some(vec![question_after("r", 0)]))],
            ),
            (
                "snoozed during a failure, still failing",
                false,
                with(&|s| {
                    s.2 = Some(Vec::new());
                    s.5 = 1;
                }),
                vec![with(&|s| {
                    s.2 = Some(Vec::new());
                    s.5 = 1;
                })],
            ),
            (
                "a failure after the snooze, recovered unchanged",
                false,
                with(&|s| s.2 = Some(vec![q("r")])),
                vec![
                    with(&|s| {
                        s.2 = Some(vec![q("r")]);
                        s.5 = 1;
                    }),
                    with(&|s| s.2 = Some(vec![q("r")])),
                ],
            ),
            (
                "answered during a failure",
                true,
                with(&|s| s.2 = Some(vec![q("r"), q("s")])),
                vec![
                    with(&|s| {
                        s.2 = Some(vec![q("r"), q("s")]);
                        s.5 = 1;
                    }),
                    with(&|s| s.2 = Some(vec![q("r")])),
                ],
            ),
        ];
        for (name, expected, first, steps) in cases {
            let store = Store::open(None).unwrap();
            let snoozed = keyed_owner(&input(&first));
            snooze_through_handler(&store, &snoozed, "human:mba:a").await;
            let mut main_woken = false;
            for (i, step) in steps.iter().enumerate() {
                let board = keyed_owner(&input(step));
                main_woken |= main_rule_wakes(&snoozed, &board, "tend");
                let ours = woken(&store, &board, "human:mba:a").await;
                assert_eq!(ours, main_woken, "{name}, step {i}");
            }
            assert_eq!(main_woken, expected, "{name}: main's rule");
        }
    }

    /// A project whose only card is a unit with an agent on a Fleet host
    /// whose queue read failed: the snooze handler still snoozes it (the
    /// project has a revision). The host reads again unchanged: the snooze
    /// holds; the agent then waits anew and it wakes.
    #[tokio::test]
    async fn a_project_whose_unit_has_a_failing_agent_snoozes_and_holds() {
        let input = |read: bool, entered: &str| {
            let mut agent = json!({"agent_session_id": "b", "kind": "codex", "pane": "%2",
                "tmux_socket": "s", "state": "waiting_input", "state_entered_at": entered});
            agent["cwd"] = json!("/w/tend");
            let pane = json!({"pane_id": "%2", "socket": "s", "window_id": "@1",
                "current_path": "/w/tend", "workspace_id": "tend", "work_id": "w"});
            let waiting = json!({"kind": "agent_waiting", "session_id": "b",
                "state": "waiting_input", "since": entered});
            BoardInput {
                hosts: vec![crate::home_board::BoardHost {
                    alias: "mini".into(),
                    node_id: None,
                    local: false,
                    state: "online".into(),
                    error: None,
                    mode: None,
                    tend_version: None,
                    agents: vec![agent],
                    panes: vec![pane],
                    projects: crate::home_board::ProjectObservation::default(),
                }],
                decisions: vec![
                    json!({"alias": "mba", "local": true, "control": true,
                        "covers": ["questions", "waiting agents", "review items"],
                        "queue": {"items": []}}),
                    fleet_section("mini", read.then(|| vec![waiting])),
                ],
                now: Some(OffsetDateTime::now_utc()),
                ..Default::default()
            }
        };
        let first = "2026-12-14T00:00:00Z";
        let store = Store::open(None).unwrap();
        let failed = keyed_owner(&input(false, first));
        snooze_through_handler(&store, &failed, "work:tend/w").await;
        assert!(!woken(&store, &failed, "work:tend/w").await);
        let recovered = keyed_owner(&input(true, first));
        assert!(!woken(&store, &recovered, "work:tend/w").await);
        assert!(!woken(&store, &recovered, "work:tend/w").await);
        let changed = keyed_owner(&input(true, "2026-12-14T00:05:00Z"));
        assert!(woken(&store, &changed, "work:tend/w").await);
        // The agent waited anew during the failure (after the snooze): the
        // unit is not taken in, so the recovering read wakes it.
        let store = Store::open(None).unwrap();
        snooze_through_handler(&store, &keyed_owner(&input(false, first)), "work:tend/w").await;
        let later = (OffsetDateTime::now_utc() + Duration::minutes(1))
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        assert!(woken(&store, &keyed_owner(&input(true, &later)), "work:tend/w").await);
    }

    async fn snooze_card(store: &Store, input: &BoardInput, id: &str) {
        let raw = build(input);
        let visible = store.apply(raw.clone(), "alice", false, None).await;
        let target =
            serde_json::from_value(card(&visible, "needs_you", id)["triage"].clone()).unwrap();
        let receipts = store
            .snooze(&visible, "alice", vec![target], &raw, false)
            .await
            .unwrap();
        assert!(receipts[0].error.is_none());
    }

    fn one_host() -> BoardInput {
        let mut input = fleet_input(OffsetDateTime::now_utc());
        input.hosts.truncate(1);
        input.decisions.truncate(1);
        input
    }

    /// An ordinary decision wakes a snoozed card while only a paired device
    /// reads Home, and is answered before the operator's next read: the
    /// wake the device saw was saved, so the card stays returned.
    /// A review card as its host lists it after cards carry keys: on the
    /// operator's board with its stored summary, on a device's with the
    /// generic one, on both with the same keys, the legacy revision being
    /// the one Home gave the stored card before keys.
    fn keyed_review(id: &str, device: bool, revision: &str) -> Value {
        let stored = json!({"type": "decision", "id": id, "authority": id, "project_id": "p",
            "host": "h", "actionable": true,
            "entry": {"kind": "review", "id": id, "generation": 1, "status": "open",
                      "summary": "Check the parser"}});
        let legacy = shown_revision(&stored);
        let mut card = stored;
        if device {
            card["entry"]["summary"] = json!("Result for review");
        }
        card["entry"]["card_keys"] = json!({"revision": revision, "legacy_revision": legacy});
        card
    }

    fn one_lane_board(items: Vec<Value>) -> Value {
        json!({
            "generated_at": "2026-12-14T00:00:00Z",
            "decision_hosts": [{"alias": "h", "covers": ["questions", "waiting agents", "review items"]}],
            "lanes": {"needs_you": {"groups": [{"items": items}]}},
        })
    }

    /// Later and Dismiss seen marks saved before cards carried keys hold the
    /// revision of the card as stored. A device's read, the first after the
    /// upgrade and showing a generic summary, still honors them: the
    /// operator's board of the same reads, evaluated first, moves them to
    /// the keyed revision.
    #[tokio::test]
    async fn marks_saved_before_cards_carried_keys_move_on_a_devices_first_read() {
        let stored = |id: &str| {
            let mut card = keyed_review(id, false, "unused");
            card["entry"].as_object_mut().unwrap().remove("card_keys");
            card
        };
        let store = Store::open(None).unwrap();
        let later = Mark {
            revision: revision(&stored("later")),
            ..Mark::default()
        };
        let seen = Mark {
            revision: revision(&stored("seen")),
            batch: Some("b".into()),
            ..Mark::default()
        };
        store.operators.lock().await.insert(
            "owner".into(),
            HashMap::from([
                ("later".to_owned(), later),
                (seen::card_key(&public_id("seen")), seen),
            ]),
        );
        let device = || {
            one_lane_board(vec![
                keyed_review("later", true, "keyed-later"),
                keyed_review("seen", true, "keyed-seen"),
            ])
        };
        let owner = || {
            one_lane_board(vec![
                keyed_review("later", false, "keyed-later"),
                keyed_review("seen", false, "keyed-seen"),
            ])
        };
        assert_ne!(
            shown_revision(&keyed_review("later", true, "x")),
            revision(&stored("later"))
        );
        let lane = |shown: &Value, name: &str| -> Vec<String> {
            cards(shown, name)
                .filter_map(|card| card["id"].as_str().map(str::to_owned))
                .collect()
        };
        let shown = device_read(&store, owner(), device(), "owner").await;
        assert_eq!(lane(&shown, "deferred"), ["later"], "{shown}");
        assert!(lane(&shown, "needs_you").is_empty(), "{shown}");
        assert!(!shown.to_string().contains("legacy_revision"), "{shown}");
        let marks = store.operators.lock().await["owner"].clone();
        assert_eq!(marks["later"].revision, "keyed-later");
        assert_eq!(
            marks[&seen::card_key(&public_id("seen"))].revision,
            "keyed-seen"
        );
        let shown = store.view(device(), "owner", false, None).await;
        assert_eq!(lane(&shown, "deferred"), ["later"], "{shown}");
    }

    /// Later and Dismiss seen marks saved before cards carried keys, and the
    /// operator's read of the cards' host failed: nothing moved them to the
    /// keyed revision. A device's read that has the cards still honors them
    /// by the legacy revision the cards carry (the one Home gave each card
    /// as stored, not the device's generic words), and never shows it.
    #[tokio::test]
    async fn marks_saved_before_keys_hold_on_a_device_when_the_operators_read_failed() {
        let stored = |id: &str| {
            let mut card = keyed_review(id, false, "unused");
            card["entry"].as_object_mut().unwrap().remove("card_keys");
            card
        };
        let store = Store::open(None).unwrap();
        let later = Mark {
            revision: revision(&stored("later")),
            ..Mark::default()
        };
        let seen = Mark {
            revision: revision(&stored("seen")),
            batch: Some("b".into()),
            ..Mark::default()
        };
        store.operators.lock().await.insert(
            "owner".into(),
            HashMap::from([
                ("later".to_owned(), later),
                (seen::card_key(&public_id("seen")), seen),
            ]),
        );
        let device = one_lane_board(vec![
            keyed_review("later", true, "keyed-later"),
            keyed_review("seen", true, "keyed-seen"),
        ]);
        let mut failed = one_lane_board(Vec::new());
        failed["decision_hosts"][0]["unavailable"] = json!(["h: unreachable"]);
        let lane = |shown: &Value, name: &str| -> Vec<String> {
            cards(shown, name)
                .filter_map(|card| card["id"].as_str().map(str::to_owned))
                .collect()
        };
        let shown = device_read(&store, failed, device, "owner").await;
        assert_eq!(lane(&shown, "deferred"), ["later"], "{shown}");
        assert!(lane(&shown, "needs_you").is_empty(), "{shown}");
        assert!(!shown.to_string().contains("legacy_revision"), "{shown}");
        // Nothing moved them: the operator's board never had the cards.
        let marks = store.operators.lock().await["owner"].clone();
        assert_eq!(marks["later"].revision, revision(&stored("later")));
    }

    /// A snooze saved before cards carried keys: a device's read (evaluated
    /// on the operator's board) moves its baseline and compares as usual. Read alone it does not wake; a new ordinary
    /// decision a device reads wakes it, and that wake stays after the
    /// decision is answered, for the operator's read too.
    #[tokio::test]
    async fn a_snooze_saved_before_cards_carried_keys_wakes_on_a_devices_read() {
        let stored = {
            let mut card = keyed_review("r", false, "unused");
            card["entry"].as_object_mut().unwrap().remove("card_keys");
            card
        };
        let before = Activity::read(&one_lane_board(vec![stored]));
        let snooze = before.snooze("p");
        let key = format!("snooze:{}", public_id("r"));
        let store = Store::open(None).unwrap();
        store.operators.lock().await.insert(
            "owner".into(),
            HashMap::from([(
                key.clone(),
                Mark {
                    snooze: Some(snooze),
                    ..Mark::default()
                },
            )]),
        );
        let wake = |store: &Store| {
            let store = store.clone();
            let key = key.clone();
            async move {
                store.operators.lock().await["owner"][&key]
                    .snooze
                    .as_ref()
                    .unwrap()
                    .wake
                    .as_ref()
                    .map(|wake| wake.reason.clone())
            }
        };
        let review = |device| keyed_review("r", device, "k1");
        device_read(
            &store,
            one_lane_board(vec![review(false)]),
            one_lane_board(vec![review(true)]),
            "owner",
        )
        .await;
        assert_eq!(wake(&store).await, None);
        let mut asked = keyed_review("q", true, "kq");
        asked["entry"] = json!({"kind": "human_request", "request_id": "q",
            "from_session_id": "s", "body": "Merge it?",
            "card_keys": {"revision": "kq", "updates": "uq"}});
        device_read(
            &store,
            one_lane_board(vec![review(false), asked.clone()]),
            one_lane_board(vec![review(true), asked]),
            "owner",
        )
        .await;
        assert_eq!(wake(&store).await.as_deref(), Some("your_turn"));
        // Answered before the operator reads: the wake stays.
        let owner = store
            .apply(one_lane_board(vec![review(false)]), "owner", false, None)
            .await;
        assert_eq!(wake(&store).await.as_deref(), Some("your_turn"));
        assert!(owner.to_string().contains("snooze_wake"), "{owner}");
    }

    /// A released snooze over two Fleet hosts: a device's read (evaluated on
    /// the operator's board of the same reads) with one host offline moves
    /// part of it, a later one with the host back finishes it, and then an
    /// ordinary card's removal wakes it; the operator's read keeps that
    /// wake.
    #[tokio::test]
    async fn a_released_snooze_moved_over_device_reads_wakes_and_the_wake_stays() {
        let stored = |id: &str, host: &str| {
            json!({"type": "decision", "id": id, "authority": id, "project_id": "p",
                "host": host, "actionable": true,
                "entry": {"kind": "review", "id": id, "generation": 1, "status": "open",
                          "summary": "Check the parser"}})
        };
        let keyed = |id: &str, host: &str, device: bool| {
            let mut card = stored(id, host);
            let legacy = shown_revision(&card);
            if device {
                card["entry"]["summary"] = json!("Result for review");
            }
            card["entry"]["card_keys"] =
                json!({"revision": format!("k-{id}"), "legacy_revision": legacy});
            card
        };
        let board = |hosts: Value, items: Vec<Value>| {
            json!({
                "generated_at": "2026-12-14T00:00:00Z",
                "decision_hosts": hosts,
                "lanes": {"needs_you": {"groups": [{"items": items}]}},
            })
        };
        let both = json!([{"alias": "h1", "covers": ["questions", "waiting agents", "review items"]},
                          {"alias": "h2", "covers": ["questions", "waiting agents", "review items"]}]);
        let offline = json!([{"alias": "h1", "covers": ["questions", "waiting agents", "review items"]},
                             {"alias": "h2", "covers": [], "error": "offline"}]);
        let before = Activity::read(&board(
            both.clone(),
            vec![stored("a", "h1"), stored("b", "h2")],
        ));
        let snooze = before.snooze("p").released();
        let key = format!("snooze:{}", public_id("a"));
        let store = Store::open(None).unwrap();
        store.operators.lock().await.insert(
            "owner".into(),
            HashMap::from([(
                key.clone(),
                Mark {
                    snooze: Some(snooze),
                    ..Mark::default()
                },
            )]),
        );
        let wake = |store: &Store| {
            let store = store.clone();
            let key = key.clone();
            async move {
                store.operators.lock().await["owner"][&key]
                    .snooze
                    .as_ref()
                    .unwrap()
                    .wake
                    .as_ref()
                    .map(|wake| wake.reason.clone())
            }
        };
        device_read(
            &store,
            board(offline.clone(), vec![keyed("a", "h1", false)]),
            board(offline, vec![keyed("a", "h1", true)]),
            "owner",
        )
        .await;
        assert_eq!(wake(&store).await, None);
        device_read(
            &store,
            board(
                both.clone(),
                vec![keyed("a", "h1", false), keyed("b", "h2", false)],
            ),
            board(
                both.clone(),
                vec![keyed("a", "h1", true), keyed("b", "h2", true)],
            ),
            "owner",
        )
        .await;
        assert_eq!(wake(&store).await, None);
        device_read(
            &store,
            board(both.clone(), vec![keyed("a", "h1", false)]),
            board(both.clone(), vec![keyed("a", "h1", true)]),
            "owner",
        )
        .await;
        assert_eq!(wake(&store).await.as_deref(), Some("your_turn"));
        store
            .apply(
                board(both, vec![keyed("a", "h1", false)]),
                "owner",
                false,
                None,
            )
            .await;
        assert_eq!(wake(&store).await.as_deref(), Some("your_turn"));
    }

    /// A work or agent unit as a board lists it: the same structural fields
    /// on every view, the headline as that view has it (an older Fleet
    /// host's agent comes to a device without its notification).
    fn unit_card(id: &str, headline: &str) -> Value {
        json!({"type": "unit", "id": id, "authority": id, "project_id": "p",
            "lane": "needs_you", "headline": headline, "revision": format!("{id}|waiting|t1"),
            "last_turn": "2026-12-13T00:00:00Z",
            "focus": {"host": "h", "state": "waiting", "state_entered_at": "2026-12-13T00:00:00Z"}})
    }

    /// The operator's board and a device's for the same units: each built
    /// apart, both keyed by [`unit_keys`] of the units as they are (the
    /// operator's board here; beside a device's, the canonical board built
    /// from the same snapshot).
    fn keyed_unit_boards(owner_items: Vec<Value>, device_items: Vec<Value>) -> (Value, Value) {
        let mut owner = one_lane_board(owner_items);
        let mut device = one_lane_board(device_items);
        let keys = unit_keys(&owner, None, &HashMap::new(), &[9; 32]);
        attach_unit_keys(&mut owner, &keys, false);
        attach_unit_keys(&mut device, &keys, true);
        (owner, device)
    }

    /// The operator's board needs a device's copy rendered for its keys
    /// when a unit's card names an external row's id (a device receives it
    /// redacted), even though no projection rule hid anything; not for an
    /// ordinary board.
    #[test]
    fn a_card_a_device_receives_redacted_needs_its_copy() {
        let ordinary = one_lane_board(vec![unit_card("agent:h:a", "Waiting")]);
        assert!(!needs_device_copy(&ordinary, &HashMap::new()));
        let named = one_lane_board(vec![unit_card(
            "agent:h:a",
            "Waiting for xreq_0123456789abcdef_9_x",
        )]);
        assert!(needs_device_copy(&named, &HashMap::new()));
        let parts = HashMap::from([("agent:h:a".to_owned(), true)]);
        assert!(needs_device_copy(&ordinary, &parts));
    }

    /// A unit's keyed revision is bound to its id and host: two units whose
    /// other fields match never share one, nor the same unit on two hosts.
    #[test]
    fn a_units_key_is_bound_to_its_id_and_host() {
        let same = |id: &str, host: &str| {
            let mut card = unit_card(id, "Waiting");
            card["revision"] = json!("same|waiting|t1");
            card["focus"]["host"] = json!(host);
            card
        };
        let (board, _) = keyed_unit_boards(
            vec![same("agent:h:a", "h"), same("agent:h:b", "h")],
            Vec::new(),
        );
        let (elsewhere, _) = keyed_unit_boards(vec![same("agent:h:a", "g")], Vec::new());
        let revisions: Vec<String> = cards(&board, "needs_you")
            .chain(cards(&elsewhere, "needs_you"))
            .map(revision)
            .collect();
        assert_eq!(revisions.len(), 3);
        assert_ne!(revisions[0], revisions[1]);
        assert_ne!(revisions[0], revisions[2]);
    }

    /// For any change to a unit, its keyed revision changes exactly when the
    /// revision Home gave units before keys (origin/main's, copied here)
    /// changes.
    #[test]
    fn a_units_keyed_revision_changes_exactly_when_its_old_revision_did() {
        fn main_revision(card: &Value) -> String {
            let material = json!([
                card["focus"]["state"],
                card["focus"]["state_entered_at"],
                card["last_turn"],
                card["headline"],
                card["provider_approvals"],
                card["stages"],
            ]);
            format!("{:x}", Sha256::digest(material.to_string()))
        }
        let keyed = |card: &Value| {
            let (board, _) = keyed_unit_boards(vec![card.clone()], Vec::new());
            let first = cards(&board, "needs_you").next().unwrap().clone();
            revision(&first)
        };
        let mut base = unit_card("agent:h:s", "Which toast should I fix?");
        base["provider_approvals"] = json!([]);
        base["stages"] = json!([{"kind": "codex", "state": "needs_you"}]);
        base["title"] = json!("fix the toast");
        let edits: Vec<(&str, Value)> = vec![
            ("/headline", json!("Which colour should the toast be?")),
            ("/provider_approvals", json!([{"id": "permission"}])),
            ("/stages", json!([{"kind": "codex", "state": "running"}])),
            ("/focus/state", json!("waiting_choice")),
            ("/focus/state_entered_at", json!("2026-12-13T01:00:00Z")),
            ("/last_turn", json!("2026-12-13T02:00:00Z")),
            ("/title", json!("fix the other toast")),
            ("/since", json!("2026-12-13T03:00:00Z")),
            ("/recent", json!(false)),
            ("/review_key", json!("home:other")),
            ("/headline", json!("Which toast should I fix?")),
        ];
        let (mut changed, mut same) = (0, 0);
        for (field, value) in edits {
            let mut card = base.clone();
            match card.pointer_mut(field) {
                Some(slot) => *slot = value,
                None => card[field.trim_start_matches('/')] = value,
            }
            // The title too: the revision covers the card as rendered.
            let main_changed = main_revision(&card) != main_revision(&base) || field == "/title";
            assert_eq!(keyed(&card) != keyed(&base), main_changed, "{field}");
            if main_changed {
                changed += 1;
            } else {
                same += 1;
            }
        }
        assert_eq!((changed, same), (7, 4));
    }

    /// An agent unit from an older Fleet host: the operator's board shows a
    /// headline from its notification, a device's a fallback. Both carry the
    /// same keyed revision, so Later set on one side holds on the other and
    /// a snooze set on either side does not wake on the other while the
    /// agent is unchanged.
    #[tokio::test]
    async fn an_older_hosts_agent_unit_is_the_same_unit_on_both_boards() {
        let (owner, device) = keyed_unit_boards(
            vec![unit_card("agent:n1:s1", "Build finished: 3 warnings")],
            vec![unit_card("agent:n1:s1", "Codex on h")],
        );
        let owner_card = cards(&owner, "needs_you").next().unwrap();
        let device_card = cards(&device, "needs_you").next().unwrap();
        assert_ne!(shown_revision(owner_card), shown_revision(device_card));
        assert_eq!(revision(owner_card), revision(device_card));
        for owner_snoozes in [true, false] {
            let (first, second) = if owner_snoozes {
                (&owner, &device)
            } else {
                (&device, &owner)
            };
            let mut taken = first.clone();
            taken[projects::QUIET_SAMPLE] = owner_sample(&taken);
            let before = Activity::read(&taken);
            let mark = before.snooze("p");
            assert_eq!(Activity::read(second).wake_reason(&mark), None);
        }
        let store = Store::open(None).unwrap();
        store.operators.lock().await.insert(
            "owner".into(),
            HashMap::from([(
                "agent:n1:s1".to_owned(),
                Mark {
                    revision: revision(owner_card),
                    ..Mark::default()
                },
            )]),
        );
        let shown = store.view(device.clone(), "owner", false, None).await;
        assert_eq!(cards(&shown, "deferred").count(), 1, "{shown}");
        assert!(!shown.to_string().contains("legacy_revision"), "{shown}");
    }

    /// A released snooze over a question, a review, a waiting work unit and
    /// an agent unit, saved before cards carried keys: a device's read moves
    /// every event (the units by the operator board's legacy revisions, the
    /// agent unit's headline differing on the device), so it is compared
    /// whole; the review's later removal wakes it on a device's read and
    /// the operator's read keeps the wake.
    #[tokio::test]
    async fn a_mixed_released_snooze_moves_whole_and_wakes_when_the_review_goes() {
        let stored_review = {
            let mut card = keyed_review("r", false, "unused");
            card["entry"].as_object_mut().unwrap().remove("card_keys");
            card
        };
        let question = |keys: bool| {
            let mut card = json!({"type": "decision", "id": "q", "authority": "q",
                "project_id": "p", "host": "h", "actionable": true,
                "entry": {"kind": "human_request", "request_id": "q", "from_session_id": "s",
                          "body": "Merge it?", "generation": 1}});
            if keys {
                let legacy = shown_revision(&card);
                card["entry"]["card_keys"] =
                    json!({"revision": "kq", "updates": "uq", "legacy_revision": legacy});
            }
            card
        };
        let work = |headline: &str| unit_card("work:ws/w1", headline);
        let agent = |headline: &str| unit_card("agent:n1:s1", headline);
        let released = vec![
            question(false),
            stored_review,
            work("Waiting for review"),
            agent("Build finished: 3 warnings"),
        ];
        let before = Activity::read(&one_lane_board(released));
        let snooze = before.snooze("p").released();
        let key = format!("snooze:{}", public_id("q"));
        let store = Store::open(None).unwrap();
        store.operators.lock().await.insert(
            "owner".into(),
            HashMap::from([(
                key.clone(),
                Mark {
                    snooze: Some(snooze),
                    ..Mark::default()
                },
            )]),
        );
        let wake = |store: &Store| {
            let store = store.clone();
            let key = key.clone();
            async move {
                store.operators.lock().await["owner"][&key]
                    .snooze
                    .as_ref()
                    .unwrap()
                    .wake
                    .as_ref()
                    .map(|wake| wake.reason.clone())
            }
        };
        let boards = |with_review: bool| {
            let mut owner = vec![
                question(true),
                work("Waiting for review"),
                agent("Build finished: 3 warnings"),
            ];
            let mut device = vec![
                question(true),
                work("Waiting for review"),
                agent("Codex on h"),
            ];
            if with_review {
                owner.push(keyed_review("r", false, "k1"));
                device.push(keyed_review("r", true, "k1"));
            }
            keyed_unit_boards(owner, device)
        };
        let (owner, device) = boards(true);
        device_read(&store, owner, device, "owner").await;
        assert_eq!(wake(&store).await, None);
        let (owner, device) = boards(false);
        device_read(&store, owner, device, "owner").await;
        assert_eq!(wake(&store).await.as_deref(), Some("your_turn"));
        let (owner, _) = boards(false);
        store.apply(owner, "owner", false, None).await;
        assert_eq!(wake(&store).await.as_deref(), Some("your_turn"));
    }

    /// A paired device's read as the server runs it: every snooze evaluated
    /// on the operator's board of the same reads (`owner`), then the
    /// device's own view, which decides nothing.
    async fn device_read(store: &Store, owner: Value, device: Value, actor: &str) -> Value {
        store.apply(owner, actor, false, None).await;
        store.view(device, actor, false, None).await
    }

    #[tokio::test]
    async fn a_device_seen_ordinary_wake_survives_the_decision_being_answered() {
        let quiet = one_host();
        let store = Store::default();
        snooze_card(&store, &quiet, "q0-0").await;
        let mut changed = quiet.clone();
        changed.decisions[0]["queue"]["items"][3]["body"] = json!("ordinary change");
        let device = device_read(&store, build(&changed), build(&changed), "alice").await;
        assert_eq!(
            card(&device, "needs_you", "q0-0")["snooze_wake"]["reason"],
            "your_turn"
        );
        // Answered: the change is gone before the operator reads.
        let owner = store.apply(build(&quiet), "alice", false, None).await;
        assert_eq!(
            card(&owner, "needs_you", "q0-0")["snooze_wake"]["reason"],
            "your_turn"
        );
        let device = store.view(build(&quiet), "alice", false, None).await;
        assert_eq!(
            card(&device, "needs_you", "q0-0")["snooze_wake"]["reason"],
            "your_turn"
        );
    }

    /// With no external participants, a paired device's read does exactly
    /// what it did before external cards existed (the operator's projection
    /// read, saved): the same board and the same saved snoozes at each step.
    #[tokio::test]
    async fn without_external_participants_a_device_read_matches_the_operator_read() {
        let quiet = one_host();
        let mut changed = quiet.clone();
        changed.decisions[0]["queue"]["items"][3]["body"] = json!("ordinary change");
        let mut removed = quiet.clone();
        removed.decisions[0]["queue"]["items"]
            .as_array_mut()
            .unwrap()
            .remove(5);
        let device = Store::default();
        let operator = Store::default();
        snooze_card(&device, &quiet, "q0-0").await;
        snooze_card(&operator, &quiet, "q0-0").await;
        snooze_card(&device, &quiet, "q0-7").await;
        snooze_card(&operator, &quiet, "q0-7").await;
        let saved = |store: &Store| {
            let store = store.clone();
            async move {
                let marks = store.operators.lock().await;
                let mut snoozes: Vec<_> = marks
                    .get("alice")
                    .into_iter()
                    .flatten()
                    .map(|(key, mark)| {
                        let mut value = serde_json::to_value(mark).unwrap();
                        // Times are read or snooze times, which differ
                        // by microseconds between the two stores.
                        if let Some(wake) = value.pointer_mut("/snooze/wake/at") {
                            *wake = json!("at");
                        }
                        if let Some(observed) = value.pointer_mut("/snooze/observed") {
                            *observed = json!("observed");
                        }
                        if let Some(set) = value.pointer_mut("/snooze/set_at") {
                            *set = json!("set_at");
                        }
                        if let Some(until) = value.get_mut("until") {
                            if !until.is_null() {
                                *until = json!("until");
                            }
                        }
                        (key.clone(), value)
                    })
                    .collect();
                snoozes.sort_by(|a, b| a.0.cmp(&b.0));
                snoozes
            }
        };
        let strip = |mut board: Value| {
            for lane in ["needs_you", "deferred", "fyi"] {
                for group in board["lanes"][lane]["groups"]
                    .as_array_mut()
                    .into_iter()
                    .flatten()
                {
                    for item in group["items"].as_array_mut().into_iter().flatten() {
                        if let Some(at) = item.pointer_mut("/snooze_wake/at") {
                            *at = json!("at");
                        }
                        if let Some(until) = item.get_mut("deferred_until") {
                            if !until.is_null() {
                                *until = json!("until");
                            }
                        }
                    }
                }
            }
            board
        };
        for step in [&quiet, &changed, &removed, &quiet] {
            let raw = build(step);
            let shown = device_read(&device, raw.clone(), raw.clone(), "alice").await;
            let expected = operator.apply(raw, "alice", false, None).await;
            assert_eq!(strip(shown), strip(expected));
            assert_eq!(saved(&device).await, saved(&operator).await);
        }
    }

    /// The operator's board carries external participants' cards; a paired
    /// device's board never does. Both read and write the same snoozes.
    #[tokio::test]
    async fn external_cards_never_wake_or_seed_a_shared_snooze_in_either_view() {
        let external = json!({"kind":"human_request","request_id":"ext-1","generation":0,
            "body":"from outside","from_session_id":"external:p1:e1","action":"information",
            "workspace_id":"project","work_id":"work"});
        let base = || {
            let mut input = fleet_input(OffsetDateTime::now_utc());
            input.hosts.truncate(1);
            input.decisions.truncate(1);
            input
        };
        let with_external = |input: &BoardInput| {
            let mut input = input.clone();
            input.decisions[0]["queue"]["items"]
                .as_array_mut()
                .unwrap()
                .push(external.clone());
            input
        };

        // Operator snoozes; an external card arrives. Neither view wakes it.
        let quiet = base();
        let store = Store::default();
        snooze_card(&store, &quiet, "q0-0").await;
        let owner = store
            .apply(build(&with_external(&quiet)), "alice", false, None)
            .await;
        assert_eq!(card(&owner, "deferred", "q0-0")["snooze_wake"], Value::Null);
        assert!(cards(&owner, "needs_you").any(|c| c["entry"]["request_id"] == "ext-1"));
        let device = device_read(
            &store,
            build(&with_external(&quiet)),
            build(&quiet),
            "alice",
        )
        .await;
        assert_eq!(
            card(&device, "deferred", "q0-0")["snooze_wake"],
            Value::Null
        );
        // An ordinary change still wakes it, in both views.
        let mut changed = quiet.clone();
        changed.decisions[0]["queue"]["items"][3]["body"] = json!("ordinary change");
        let device = device_read(
            &store,
            build(&with_external(&changed)),
            build(&changed),
            "alice",
        )
        .await;
        assert_eq!(
            card(&device, "needs_you", "q0-0")["snooze_wake"]["reason"],
            "your_turn"
        );
        let owner = store
            .apply(build(&with_external(&changed)), "alice", false, None)
            .await;
        assert_eq!(
            card(&owner, "needs_you", "q0-0")["snooze_wake"]["reason"],
            "your_turn"
        );

        // A device snoozes while an external card is already on the
        // operator's board: the operator's next read does not wake it.
        let store = Store::default();
        let raw = build(&quiet);
        let shown = store.view(raw.clone(), "alice", false, None).await;
        let target =
            serde_json::from_value(card(&shown, "needs_you", "q0-0")["triage"].clone()).unwrap();
        let receipts = store
            .snooze(&shown, "alice", vec![target], &raw, true)
            .await
            .unwrap();
        assert!(receipts[0].error.is_none());
        let owner = store
            .apply(build(&with_external(&quiet)), "alice", false, None)
            .await;
        assert_eq!(card(&owner, "deferred", "q0-0")["snooze_wake"], Value::Null);
        let mut updated = with_external(&quiet);
        updated.decisions[0]["queue"]["items"][19]["body"] = json!("external edit");
        let owner = store.apply(build(&updated), "alice", false, None).await;
        assert_eq!(card(&owner, "deferred", "q0-0")["snooze_wake"], Value::Null);

        // The operator's own project_revision still covers every card it shows.
        let plain = store.view(build(&quiet), "bob", false, None).await;
        let full = store
            .view(build(&with_external(&quiet)), "bob", false, None)
            .await;
        assert_ne!(
            card(&plain, "needs_you", "q0-0")["triage"]["project_revision"],
            card(&full, "needs_you", "q0-0")["triage"]["project_revision"]
        );
    }

    #[tokio::test]
    async fn a_remote_backlog_or_schedule_change_independently_wakes_a_local_snooze() {
        for lane in ["backlog", "scheduled"] {
            let mut input = fleet_input(OffsetDateTime::now_utc());
            input.hosts.truncate(2);
            input.decisions.truncate(2);
            let remote = |state, revision| {
                let events = json!({"project": [format!("item:{revision}")]});
                let activity = if lane == "backlog" {
                    json!({"backlog": events, "scheduled": {"workspaces": {}}})
                } else {
                    json!({"backlog": {}, "scheduled": {"workspaces": events}})
                };
                host_from_snapshot(&json!({
                    "alias": "host-1", "node_id": "host-1", "state": state,
                    "remote": {"projects": activity}
                }))
            };
            for coverage in ["online", "offline", "legacy"] {
                input.hosts[1] = if coverage == "legacy" {
                    host_from_snapshot(
                        &json!({"alias": "host-1", "node_id": "host-1", "state": "online"}),
                    )
                } else {
                    remote(coverage, 1)
                };
                let store = Store::default();
                snooze_card(&store, &input, "q0-0").await;
                input.hosts[1] = remote("online", 1);
                let reconnected = store.apply(build(&input), "alice", false, None).await;
                assert_eq!(
                    card(&reconnected, "deferred", "q0-0")["snooze_wake"],
                    Value::Null,
                    "{coverage} {lane}"
                );
                input.hosts[1] = remote("offline", 1);
                let offline = store.apply(build(&input), "alice", false, None).await;
                assert_eq!(
                    card(&offline, "deferred", "q0-0")["snooze_wake"],
                    Value::Null
                );
                input.hosts[1] = remote("online", 2);
                let changed = store.apply(build(&input), "alice", false, None).await;
                assert_eq!(
                    card(&changed, "needs_you", "q0-0")["snooze_wake"]["reason"],
                    lane
                );
            }
        }
    }

    #[test]
    fn turn_summary_includes_project_keys_for_running_and_recent_workspace_less_work() {
        let unit = |work: &str, workspace: &str, key: &str| json!({"type": "unit", "id": work, "source": {"kind": "work", "workspace": workspace}, "project_id": key});
        let board = json!({"lanes": {
            "running": {"groups": [{"items": [unit("running", "", "checkout:a")]}]},
            "finished": {"groups": [{"items": [unit("recent", "", "checkout:a"), unit("named", "workspace", "workspace")]}]}
        }});
        let summary = turn_summary(&board, false);
        assert_eq!(summary["cards"], json!({}));
        assert_eq!(
            summary["work_project_ids"],
            json!({"running": "checkout:a", "recent": "checkout:a"})
        );
    }

    #[test]
    fn decision_coverage_is_complete_only_with_positive_evidence() {
        let whole = json!({"alias": "h", "truncated": false, "unavailable": [],
            "covers": ["questions", "waiting agents", "review items"]});
        let online = json!({"alias": "h", "local": false, "state": "online"});
        // What differs from an online host read whole, then the status and
        // the truncated and unavailable flags.
        let cases = json!([
            [{}, {}, "complete", false, false],
            [{"state": "degraded"}, {}, "complete", false, false],
            [{"local": true, "state": null}, {}, "complete", false, false],
            [{"state": "offline"}, {}, "unavailable", false, true],
            [{"state": "connecting"}, {}, "unavailable", false, true],
            [{"state": "unknown"}, {}, "unknown", false, false],
            [{"alias": null}, {}, "unknown", false, false],
            [{}, {"truncated": true}, "partial", true, false],
            [{}, {"truncated": null}, "unknown", false, false],
            [{}, {"unavailable": ["secret"]}, "partial", false, true],
            [{}, {"external_truncated": true}, "partial", true, false],
            [{}, {"external_unavailable": ["secret"]}, "partial", false, true],
            [{}, {"covers": ["questions", "waiting agents"]}, "partial", false, false],
            [{}, {"covers": ["questions", "questions", "questions"]}, "partial", false, false],
            [{}, {"covers": []}, "unavailable", false, true],
            [{}, {"covers": null}, "unknown", false, false],
            [{}, {"needs_update": true}, "partial", false, false],
        ]);
        let with = |base: &Value, changes: &Value| {
            let mut row = base.clone();
            for (field, value) in changes.as_object().unwrap() {
                row[field.as_str()] = value.clone();
            }
            row
        };
        for case in cases.as_array().unwrap() {
            let board = json!({"hosts": [with(&online, &case[0])],
                "decision_hosts": [with(&whole, &case[1])]});
            // The whole row: no error text or other field goes out.
            assert_eq!(
                turn_summary(&board, true)["decision_coverage"],
                json!([{"alias": "h", "status": case[2], "truncated": case[3],
                    "unavailable": case[4]}]),
                "{case}"
            );
        }
        // A host with no section is listed, never silently complete.
        let board = json!({"hosts": [online, {"alias": "off", "state": "offline"}],
            "decision_hosts": []});
        assert_eq!(
            turn_summary(&board, false)["decision_coverage"],
            json!([
                {"alias": "h", "status": "unknown", "truncated": false, "unavailable": false},
                {"alias": "off", "status": "unavailable", "truncated": false, "unavailable": true},
            ])
        );
        let empty = turn_summary(&json!({}), false);
        assert_eq!(empty["decision_coverage"], json!([]));
    }

    #[tokio::test]
    async fn decision_coverage_follows_a_built_board_and_keeps_partial_hosts() {
        let mut input = fleet_input(OffsetDateTime::now_utc());
        for section in &mut input.decisions {
            section["queue"]["truncated"] = json!(false);
        }
        input.decisions[1]["queue"]["truncated"] = json!(true);
        input.hosts[2].state = "offline".into();
        input.decisions[2]["covers"] = json!([]);
        input.decisions[2]["unavailable"] = json!(["host is offline"]);
        input.decisions.truncate(3);
        let board = Store::default()
            .apply(build(&input), "owner", false, None)
            .await;
        let summary = turn_summary(&board, false);
        assert_eq!(
            summary["decision_coverage"],
            json!([
                {"alias": "host-0", "status": "complete", "truncated": false, "unavailable": false},
                {"alias": "host-1", "status": "partial", "truncated": true, "unavailable": false},
                {"alias": "host-2", "status": "unavailable", "truncated": false, "unavailable": true},
                {"alias": "host-3", "status": "unknown", "truncated": false, "unavailable": false},
            ])
        );
        assert_eq!(summary["partial_hosts"], json!(["host-1", "host-2"]));
        assert_eq!(summary["local_partial"], false);
    }

    #[tokio::test]
    async fn same_basename_checkouts_neither_group_nor_wake_each_other() {
        let mut input = fleet_input(OffsetDateTime::now_utc());
        input.hosts.truncate(2);
        input.decisions.truncate(2);
        for (i, host) in input.hosts.iter_mut().enumerate() {
            host.agents.truncate(1);
            let root = format!("/scratch/{i}/app");
            let subdir = format!("{root}/src");
            host.agents[0]["cwd"] = json!(subdir);
            host.projects.roots.insert(subdir, root);
            let queue = input.decisions[i]["queue"]["items"].as_array_mut().unwrap();
            queue.truncate(1);
            queue[0].as_object_mut().unwrap().remove("workspace_id");
        }
        let raw = build(&input);
        let groups = raw["lanes"]["needs_you"]["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 2);
        assert!(groups.iter().all(|group| group["project"] == "app"));
        assert_ne!(groups[0]["project_id"], groups[1]["project_id"]);
        let store = Store::default();
        snooze_card(&store, &input, "q0-0").await;
        input.decisions[1]["queue"]["items"][0]["body"] = json!("Unrelated change");
        let unchanged = store.apply(build(&input), "alice", false, None).await;
        assert_eq!(
            card(&unchanged, "deferred", "q0-0")["snooze_wake"],
            Value::Null
        );
        input.decisions[0]["queue"]["items"][0]["body"] = json!("Same checkout change");
        let changed = store.apply(build(&input), "alice", false, None).await;
        assert_eq!(
            card(&changed, "needs_you", "q0-0")["snooze_wake"]["reason"],
            "your_turn"
        );
    }

    #[tokio::test]
    async fn scale_keeps_mine_small_and_wakes_only_the_selected_project() {
        let now = OffsetDateTime::now_utc();
        let mut input = fleet_input(now);
        let store = Store::default();
        let original = build(&input);
        let visible = store
            .apply(original.clone(), "alice", false, Some("alice"))
            .await;
        assert_eq!(visible["agent_count"], 208);
        assert_eq!(visible["counts"]["your_turn"], 73);
        let mine: Vec<_> = cards(&visible, "needs_you")
            .filter(|c| c["mine"] == true)
            .collect();
        assert_eq!(mine.len(), 5);
        assert!(mine.iter().any(|c| c["entry"]["action"] == "approval"));
        let targets: Vec<Target> = cards(&visible, "needs_you")
            .filter(|c| c["mine"] != true)
            .map(|c| serde_json::from_value(c["triage"].clone()).unwrap())
            .collect();
        let stale = vec![targets[0].clone()];
        let receipts = store
            .snooze(&visible, "alice", targets, &original, false)
            .await
            .unwrap();
        assert!(receipts.iter().all(|r| r.error.is_none()));
        let snoozed = store
            .apply(original.clone(), "alice", true, Some("alice"))
            .await;
        assert_eq!(snoozed["counts"]["your_turn"], 5);
        assert_eq!(snoozed["counts"]["deferred"], 68);
        assert!(cards(&snoozed, "needs_you").all(|c| c["mine"] == true));
        assert_eq!(
            store.apply(original, "bob", false, None).await["counts"]["your_turn"],
            73
        );
        input.hosts[3].state = "offline".into();
        input.decisions[3]["unavailable"] = json!(["offline"]);
        let outage = store
            .apply(build(&input), "alice", false, Some("alice"))
            .await;
        assert_eq!(outage["counts"]["coverage"], "partial");
        assert!(cards(&outage, "needs_you")
            .any(|c| c["mine"] == true && c["entry"]["action"] == "approval"));
        input.hosts[3].state = "online".into();
        input.decisions[3]["unavailable"] = json!([]);
        input.hosts[3].agents[45]["last_activity_at"] =
            json!(format_time(Some(now + Duration::minutes(1))));
        let unchanged = store.apply(build(&input), "alice", false, None).await;
        assert_eq!(unchanged["counts"]["deferred"], 68);
        let first = input.decisions[0]["queue"]["items"][0].clone();
        input.decisions[0]["queue"]["items"][0]["body"] = json!("Changed decision");
        let recovered = store.apply(build(&input), "alice", false, None).await;
        input.decisions[0]["queue"]["items"][0] = first;
        let reverted = store.apply(build(&input), "alice", false, None).await;
        assert_eq!(reverted["counts"]["deferred"], 0);
        assert_eq!(
            cards(&reverted, "needs_you")
                .filter(|c| c["snooze_wake"]["reason"] == "your_turn")
                .count(),
            68
        );
        assert_eq!(recovered["counts"]["coverage"], "complete");
        assert_eq!(recovered["counts"]["your_turn"], 73);
        assert!(store
            .snooze(&recovered, "alice", stale, &build(&input), false)
            .await
            .unwrap()[0]
            .error
            .is_some());
    }

    #[tokio::test]
    async fn deferral_persists_and_is_shared_with_the_same_operator_in_decide_scope() {
        let (board, _) = fixture();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("later.json");
        let store = Store::open(Some(path.clone())).unwrap();
        let ask = card(&board, "needs_you", "duplicate");
        let request = |revision, choice| LaterRequest {
            id: public_id(identity(ask).unwrap()),
            revision,
            choice,
            tomorrow: None,
        };
        assert!(store
            .record(
                &board,
                "alice",
                request("old revision".to_owned(), Some(LaterChoice::Hour)),
                true
            )
            .await
            .is_err());
        store
            .record(
                &board,
                "alice",
                request(revision(ask), Some(LaterChoice::UntilChange)),
                true,
            )
            .await
            .unwrap();
        let reopened = Store::open(Some(path)).unwrap();
        let operate = reopened.apply(board.clone(), "alice", false, None).await;
        let decide = reopened.apply(board.clone(), "alice", true, None).await;
        let other = reopened.apply(board.clone(), "bob", false, None).await;
        assert_eq!(operate["counts"]["your_turn"], 3);
        assert_eq!(decide["counts"]["your_turn"], 3);
        assert_eq!(other["counts"]["your_turn"], 4);
        assert_eq!(
            card(&decide, "deferred", "duplicate")["entry"]["body"],
            "Publish the benchmark?"
        );

        reopened
            .record(&board, "alice", request(revision(ask), None), true)
            .await
            .unwrap();
        assert_eq!(
            reopened.apply(board, "alice", false, None).await["counts"]["deferred"],
            0
        );
    }

    /// Dismiss seen folds Older cards and Unknown agents at the revision
    /// shown, Undo brings exactly that batch back, and a change brings a
    /// dismissed row back on its own.
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn dismiss_seen_folds_older_and_unknown_until_they_change_and_undo_restores() {
        use crate::home_board::dismiss::{Kind, Status, Target};
        let (board, _) = fixture();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("later.json");
        let store = Store::open(Some(path.clone())).unwrap();
        let shown = store.apply(board.clone(), "owner", false, None).await;
        let older = shown["counts"]["older"].as_u64().unwrap();
        assert!(older > 0, "{}", shown["counts"]);
        let now = OffsetDateTime::now_utc();
        let mut silent = crate::agent_locator::tests::agent("silent", None);
        silent.state_entered_at = now - Duration::hours(50);
        silent.last_activity_at = now - Duration::hours(50);
        silent.working_unverified_since = Some(now - Duration::hours(1));
        let busy = crate::agent_locator::tests::agent("busy", None);
        let agents = vec![silent.clone(), busy];

        let rows = seen_rows(&shown, Some(&agents), false);
        let preview = seen_preview(&rows, false);
        let mut targets = preview.eligible();
        assert_eq!(targets.len(), usize::try_from(older).unwrap() + 1);
        assert!(targets
            .iter()
            .any(|t| t.kind == Kind::Agent && t.id == "silent"));
        assert!(!targets.iter().any(|t| t.id == "busy"));
        // One row read before it changed is kept, with a reason.
        targets.push(Target {
            kind: Kind::Card,
            id: "gone".into(),
            revision: "r".into(),
        });
        let outcome = store
            .dismiss_seen(
                "owner",
                &rows,
                seen_current(&shown, Some(&agents)),
                targets.clone(),
                false,
            )
            .await
            .unwrap();
        assert_eq!(outcome.kept, 1);
        assert_eq!(outcome.dismissed, usize::try_from(older).unwrap() + 1);
        let batch = outcome.batch.clone().unwrap();
        assert!(outcome
            .items
            .iter()
            .filter(|item| item.status == Status::Dismissed)
            .all(|item| item.title.is_some()));
        // The same rows again (a second click, a second client): kept.
        let again = store
            .dismiss_seen(
                "owner",
                &rows,
                seen_current(&shown, Some(&agents)),
                targets,
                false,
            )
            .await
            .unwrap();
        assert_eq!(again.dismissed, 0);
        assert!(again.batch.is_none());
        assert!(again
            .items
            .iter()
            .filter(|item| item.target.id != "gone")
            .all(|item| item.reason.as_deref() == Some("already dismissed")));

        // Persisted, and only for this operator.
        let reopened = Store::open(Some(path)).unwrap();
        let folded = reopened.apply(board.clone(), "owner", false, None).await;
        assert_eq!(folded["counts"]["older"], 0);
        assert_eq!(folded["counts"]["dismissed"], older);
        assert_eq!(
            folded["counts"]["your_turn"].as_u64().unwrap() + older,
            shown["counts"]["your_turn"].as_u64().unwrap()
                + cards(&shown, "fyi").filter(|c| c["older"] == true).count() as u64
        );
        assert_eq!(
            folded["dismissed_agents"]["silent"],
            crate::home_board::dismiss::agent_revision(&silent)
        );
        let other = reopened.apply(board.clone(), "bob", false, None).await;
        assert_eq!(other["counts"]["older"], older);
        let summary = turn_summary(&folded, false);
        assert!(summary["cards"]
            .as_object()
            .unwrap()
            .values()
            .any(|card| card["lane"] == "dismissed" && card["counted"] == false));

        // New activity on a dismissed ask brings it back.
        let mut changed = board.clone();
        let target = cards(&shown, "needs_you")
            .find(|card| card["older"] == true)
            .unwrap()["entry"]["request_id"]
            .clone();
        for lane in ["needs_you", "fyi"] {
            for group in changed["lanes"][lane]["groups"]
                .as_array_mut()
                .into_iter()
                .flatten()
            {
                for item in group["items"].as_array_mut().into_iter().flatten() {
                    if item["entry"]["request_id"] == target {
                        item["entry"]["generation"] = json!(99);
                    }
                }
            }
        }
        let back = reopened.apply(changed, "owner", false, None).await;
        assert_eq!(back["counts"]["older"], 1);

        // Undo restores the batch, once; the row that changed is already
        // back and says so.
        let undone = reopened
            .undo_seen("owner", seen_current(&back, Some(&agents)), &batch, false)
            .await
            .unwrap();
        assert_eq!(undone.restored, outcome.dismissed - 1);
        assert_eq!(undone.kept, 1);
        assert!(undone
            .items
            .iter()
            .any(|item| item.reason.as_deref() == Some("changed since; already showing")));
        assert!(reopened
            .undo_seen("owner", seen_current(&back, Some(&agents)), &batch, false)
            .await
            .is_err());
        let restored = reopened.apply(board, "owner", false, None).await;
        assert_eq!(restored["counts"]["older"], older);
        assert_eq!(restored["counts"]["dismissed"], 0);
        assert_eq!(restored["dismissed_agents"], json!({}));
    }

    /// A second dismissal keeps the first one's folded rows, and each
    /// batch undoes only its own.
    #[tokio::test]
    async fn successive_dismissals_keep_each_other_and_undo_independently() {
        use crate::home_board::dismiss::Kind;
        let (board, _) = fixture();
        let store = Store::default();
        let now = OffsetDateTime::now_utc();
        let mut silent = crate::agent_locator::tests::agent("silent", None);
        silent.state_entered_at = now - Duration::hours(50);
        silent.last_activity_at = now - Duration::hours(50);
        silent.working_unverified_since = Some(now - Duration::hours(1));
        let agents = vec![silent];

        let shown = store.apply(board.clone(), "owner", false, None).await;
        let older = shown["counts"]["older"].clone();
        let rows = seen_rows(&shown, Some(&agents), false);
        let cards_only: Vec<_> = seen_preview(&rows, false)
            .eligible()
            .into_iter()
            .filter(|t| t.kind == Kind::Card)
            .collect();
        let first = store
            .dismiss_seen(
                "owner",
                &rows,
                seen_current(&shown, Some(&agents)),
                cards_only,
                false,
            )
            .await
            .unwrap();

        // The cards now sit in the dismissed lane, not in this read's rows.
        let folded = store.apply(board.clone(), "owner", false, None).await;
        let rows = seen_rows(&folded, Some(&agents), false);
        assert_eq!(rows.len(), 1, "only the agent is left to dismiss");
        let second = store
            .dismiss_seen(
                "owner",
                &rows,
                seen_current(&folded, Some(&agents)),
                seen_preview(&rows, false).eligible(),
                false,
            )
            .await
            .unwrap();
        assert_eq!(second.dismissed, 1);
        let both = store.apply(board.clone(), "owner", false, None).await;
        assert_eq!(both["counts"]["dismissed"], older);
        assert_eq!(both["counts"]["older"], 0);
        assert!(both["dismissed_agents"]["silent"].is_string());

        // Undo the first: the cards come back, the agent stays folded.
        let undone = store
            .undo_seen(
                "owner",
                seen_current(&both, Some(&agents)),
                first.batch.as_deref().unwrap(),
                false,
            )
            .await
            .unwrap();
        assert_eq!(undone.restored, first.dismissed);
        let after = store.apply(board, "owner", false, None).await;
        assert_eq!(after["counts"]["older"], older);
        assert!(after["dismissed_agents"]["silent"].is_string());
    }

    #[test]
    fn decide_scope_gets_the_waiting_card_without_its_work_or_pane_inventory() {
        let mut board = json!({ "counts": {}, "lanes": {"needs_you": {"groups": [{"items": [
            {"type": "unit", "id": "work:private", "authority": "work:private",
             "focus": {"host": "build", "local": false}, "agents": [{"pane": "%8"}],
             "scoped_waiting": {"kind": "agent_waiting", "session_id": "visible", "message": "Ready?"}},
            {"type": "unit", "id": "work:other", "authority": "work:other"},
            {"type": "unit", "id": "work:cap", "authority": "work:cap", "needs_account": true},
        ]}]}}});
        apply(
            &mut board,
            None,
            true,
            Some("alice"),
            OffsetDateTime::now_utc(),
        );
        assert_eq!(board["counts"]["your_turn"], 1);
        let card = cards(&board, "needs_you").next().unwrap();
        assert!(card.get("agents").is_none());
        assert_eq!(card["entry"]["session_id"], "visible");
    }

    #[test]
    fn decide_mine_uses_the_permission_actions_available_on_this_dashboard() {
        let mut board = json!({ "counts": {}, "lanes": {"needs_you": {"groups": [{"items": [
            {"type": "unit", "id": "local-wait", "focus": {"host": "here", "local": true},
             "scoped_waiting": {"kind": "agent_waiting", "session_id": "local-session",
                               "provider_approvals": [{"id": "permission"}]}},
            {"type": "decision", "id": "remote-approval", "host": "remote", "local": false,
             "actionable": true, "entry": {"kind": "human_request", "action": "approval"}},
        ]}]}}});
        apply(
            &mut board,
            None,
            true,
            Some("alice"),
            OffsetDateTime::now_utc(),
        );
        let rows = cards(&board, "needs_you").collect::<Vec<_>>();
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .any(|card| card["entry"]["session_id"] == "local-session" && card["mine"] == true));
        assert!(rows
            .iter()
            .any(|card| card["id"] == "remote-approval" && card["mine"] == false));
    }

    /// The marks an operator board's evaluation is skipped for are exactly
    /// the ones it leaves unchanged: with only those, evaluating on a board
    /// with a new card in the snoozed project, a keyed card of a dismissed
    /// agent's id and every pre-keys revision writes nothing. A waiting
    /// snooze, a Later or Dismiss seen card mark (which may hold a pre-keys
    /// revision) or an unknown key needs it.
    #[tokio::test]
    async fn an_evaluation_is_skipped_only_when_it_would_change_no_mark() {
        let stored = |id: &str| {
            let mut card = keyed_review(id, false, "unused");
            card["entry"].as_object_mut().unwrap().remove("card_keys");
            card
        };
        let before = Activity::read(&one_lane_board(vec![stored("r")]));
        let mut woke = before.snooze("p");
        woke.returned(Wake {
            reason: "your_turn".into(),
            at: OffsetDateTime::now_utc(),
        });
        let inert = || {
            HashMap::from([
                (
                    format!("snooze:{}", public_id("r")),
                    Mark {
                        snooze: Some(woke.clone()),
                        until: Some(OffsetDateTime::now_utc() - Duration::hours(1)),
                        ..Mark::default()
                    },
                ),
                (
                    "seen-agent:s".to_owned(),
                    Mark {
                        revision: revision(&stored("s")),
                        ..Mark::default()
                    },
                ),
                (
                    "suggest:older".to_owned(),
                    Mark {
                        until: Some(OffsetDateTime::now_utc() + Duration::days(1)),
                        ..Mark::default()
                    },
                ),
            ])
        };
        let store = Store::open(None).unwrap();
        assert!(!store.needs_evaluation("owner").await);
        store
            .operators
            .lock()
            .await
            .insert("owner".into(), Marks::new());
        assert!(!store.needs_evaluation("owner").await);
        store.operators.lock().await.insert("owner".into(), inert());
        assert!(!store.needs_evaluation("owner").await);
        let saved = |store: &Store| {
            let store = store.clone();
            async move { serde_json::to_value(&store.operators.lock().await["owner"]).unwrap() }
        };
        let kept = saved(&store).await;
        let mut asked = keyed_review("q", false, "kq");
        asked["entry"] = json!({"kind": "human_request", "request_id": "q",
            "from_session_id": "s", "body": "Merge it?",
            "card_keys": {"revision": "kq", "updates": "uq"}});
        let changed = one_lane_board(vec![
            keyed_review("r", false, "k-r"),
            keyed_review("s", false, "k-s"),
            asked,
        ]);
        store.apply(changed.clone(), "owner", false, None).await;
        assert_eq!(saved(&store).await, kept);

        // Each mark an evaluation may change needs one, and does change.
        let waiting = Mark {
            snooze: Some(before.snooze("p")),
            ..Mark::default()
        };
        let pre_keys = |id: &str| Mark {
            revision: revision(&stored(id)),
            ..Mark::default()
        };
        for (key, mark, moves) in [
            (format!("snooze:{}", public_id("r")), waiting.clone(), true),
            ("r".to_owned(), pre_keys("r"), true),
            (seen::card_key(&public_id("r")), pre_keys("r"), true),
            ("r".to_owned(), waiting, true),
            ("unknown".to_owned(), Mark::default(), false),
        ] {
            let store = Store::open(None).unwrap();
            let mut marks = inert();
            marks.insert(key.clone(), mark);
            store.operators.lock().await.insert("owner".into(), marks);
            assert!(store.needs_evaluation("owner").await, "{key}");
            assert!(!store.needs_evaluation("other").await, "{key}");
            let kept = saved(&store).await;
            store.apply(changed.clone(), "owner", false, None).await;
            assert_eq!(saved(&store).await != kept, moves, "{key}");
        }
    }
}

#[cfg(test)]
mod outside_tests {
    use super::*;
    #[tokio::test]
    async fn daily_suggestion_has_one_winner_and_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("later.json");
        let store = Store::open(Some(file.clone())).unwrap();
        let (mac, phone) = tokio::join!(
            store.claim_older_suggestion("owner"),
            store.claim_older_suggestion("owner")
        );
        assert_ne!(mac.unwrap(), phone.unwrap());
        let restarted = Store::open(Some(file)).unwrap();
        assert!(restarted.suggested_older("owner").await);
        assert!(!restarted.suggested_older("other").await);
    }
}
