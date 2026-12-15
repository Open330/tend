//! Activity that can put a decision back in the operator's hands. Running output is deliberately absent.
use super::{cards, identity, incomplete_decision_host, legacy_revision, public_id, str_of};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use time::OffsetDateTime;

#[derive(Clone, Default, Deserialize, Serialize, PartialEq)]
pub(super) struct Sample {
    hosts: BTreeMap<String, HostSample>,
}

#[derive(Clone, Default, Deserialize, Serialize, PartialEq)]
struct HostSample {
    turn: BTreeSet<String>,
    fyi: BTreeSet<String>,
    backlog: BTreeSet<String>,
    scheduled: BTreeSet<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Snooze {
    project: String,
    #[serde(default)]
    host_scoped: bool,
    baseline: Sample,
    #[serde(default)]
    backlog_observed: BTreeSet<String>,
    #[serde(default)]
    scheduled_observed: BTreeSet<String>,
    #[serde(with = "time::serde::rfc3339")]
    observed: OffsetDateTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) wake: Option<Wake>,
    /// The baseline leaves external participants' cards out. A snooze saved
    /// before that (main's baselines held every card) may still hold some:
    /// each host's part wakes only on additions until a read that can tell
    /// external cards apart takes them out of it ([`Activity::settle_quiet`]).
    #[serde(default)]
    quiet: bool,
    /// The keyed events [`Activity::rekey`] moved this baseline's events to
    /// (each an ordinary card's), over every read so far, while `quiet` is
    /// false: once every event a host's part holds is one of them, that part
    /// holds no external card and is compared whole.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    moved: BTreeSet<String>,
    /// The hosts whose part of a snooze saved before baselines left external
    /// cards out was settled ([`Activity::settle_quiet`]), while `quiet` is
    /// false: each is compared whole from then on, whatever another host's
    /// part holds.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    settled: BTreeSet<String>,
}

/// The board field carrying the operator's board's own snooze sample
/// ([`owner_sample`]); read and removed by the projection.
pub(super) const QUIET_SAMPLE: &str = "snooze_sample";

/// The board field a paired device's board carries (server-side, read and
/// removed by the projection like [`QUIET_SAMPLE`]): the snooze events of
/// the external participants' cards the operator's board, built from the
/// same reads, shows ([`external_events`]). With it a device's read tells an
/// external card's old event from an ordinary one from the canonical data,
/// never from what the device sees.
pub(crate) const SNOOZE_EXTERNAL: &str = "snooze_external";

/// The sample a board gives snoozes, without external cards, and the hosts
/// whose decisions it saw only in part.
#[derive(Default, Deserialize, Serialize)]
struct QuietSample {
    projects: HashMap<String, Sample>,
    partial: HashSet<String>,
    /// The hosts whose decisions it read in full.
    #[serde(default)]
    read: HashSet<String>,
}

/// The operator's board's snooze sample ([`QUIET_SAMPLE`]), taken from that
/// same board and nothing else: its ordinary cards (external ones left out
/// by [`crate::home_board::is_external_item`]), redacted as a paired
/// device's board reads them, so an unchanged card hashes alike in both
/// views and across a Fleet host's upgrade to filtering for devices. Only
/// event hashes go into it; the projection removes it before any reader.
pub(crate) fn owner_sample(owner: &Value) -> Value {
    let mut owner = owner.clone();
    if let Some(fields) = owner.as_object_mut() {
        fields.remove(QUIET_SAMPLE);
    }
    // Which cards are external participants' is read before redaction,
    // which turns their sender (`external:<participant>:<engagement>`)
    // into the placeholder.
    flag_external(&mut owner);
    crate::collaboration::redact::redact_value(&mut owner);
    let activity = Activity::read(&owner);
    serde_json::to_value(QuietSample {
        projects: activity.quiet,
        partial: activity.partial,
        read: activity.read,
    })
    .unwrap_or_default()
}

/// Every object of `value` that is an external participant's card
/// ([`crate::home_board::is_external_item`]) flagged `external`, so the
/// classification holds once its sender is redacted.
fn flag_external(value: &mut Value) {
    let flagged = value.get("entry").is_some() && crate::home_board::is_external_item(value);
    match value {
        Value::Array(items) => items.iter_mut().for_each(flag_external),
        Value::Object(fields) => {
            for child in fields.values_mut() {
                flag_external(child);
            }
            if flagged {
                fields.insert("external".into(), Value::Bool(true));
            }
        }
        _ => {}
    }
}

/// The snooze events (current and as a baseline saved before cards carried
/// keys holds them) of every external participant's card `owner` (the
/// operator's board) shows: what a paired device's board built from the
/// same reads carries as [`SNOOZE_EXTERNAL`]. Hashes only.
pub(crate) fn external_events(owner: &Value) -> Value {
    let events: BTreeSet<String> = ["needs_you", "fyi"]
        .into_iter()
        .flat_map(|lane| cards(owner, lane))
        .filter(|card| external_card(card))
        .flat_map(|card| [card_event(card).0, legacy_event(card)])
        .collect();
    json!(events)
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Wake {
    pub(super) reason: String,
    #[serde(with = "time::serde::rfc3339")]
    pub(super) at: OffsetDateTime,
}

pub(super) struct Activity {
    projects: HashMap<String, Sample>,
    /// `projects` without external participants' cards. Snooze baselines and
    /// wakes use this one, so the operator's board (which carries those
    /// cards) and a paired device's board (which never does) agree on a
    /// shared snooze: an external card neither wakes one nor ends up in a
    /// baseline that the other view compares against.
    quiet: HashMap<String, Sample>,
    partial: HashSet<String>,
    /// The hosts whose decisions this read saw in full (listed, complete):
    /// one with no card for a project now still says so.
    read: HashSet<String>,
    backlog_observed: HashSet<String>,
    scheduled_observed: HashSet<String>,
    card_projects: HashMap<String, String>,
    /// For each ordinary card that carries keys, the event a baseline saved
    /// before cards carried keys holds for it (taken from the card as this
    /// board shows it), and its keyed event now ([`Activity::rekey`]).
    legacy: HashMap<String, String>,
    /// The events of the external participants' cards the operator's board
    /// shows, current and legacy: this board's own (the operator's), or the
    /// canonical list a device's board carries ([`SNOOZE_EXTERNAL`]).
    external: HashSet<String>,
    /// Whether `external` came from the canonical list on a device's board.
    canonical: bool,
    /// The hosts whose queue this board did not read in full or read cut
    /// ([`unread_queues`]): the board may not fold an agent into its
    /// question there, or its page may hold other cards than the
    /// operator's, so a device's read decides nothing for them
    /// ([`Activity::device_wake_reason`]).
    unread_queues: HashSet<String>,
    observed: OffsetDateTime,
}

/// The board's decision hosts it did not read in full: one that needs an
/// update, failed, or left a source out (`covers` short, or an
/// `unavailable` note such as a failed human-request read), or whose page
/// was cut (`truncated`: a device's page is cut on what the device
/// receives, so it can hold cards the operator's page does not, and the
/// other way round).
fn unread_queues(board: &Value) -> HashSet<String> {
    board["decision_hosts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|host| {
            host["truncated"] == true
                || host["covers"]
                    .as_array()
                    .is_none_or(|covers| covers.len() < 3)
                || host["unavailable"]
                    .as_array()
                    .is_some_and(|reasons| !reasons.is_empty())
        })
        .filter_map(|host| str_of(host, "alias").map(str::to_owned))
        .collect()
}

/// The board's decision hosts read only in part, and those read in full.
fn decision_coverage(board: &Value) -> (HashSet<String>, HashSet<String>) {
    let mut partial = HashSet::new();
    let mut read = HashSet::new();
    for host in board["decision_hosts"].as_array().into_iter().flatten() {
        let Some(alias) = str_of(host, "alias") else {
            continue;
        };
        if incomplete_decision_host(host) {
            partial.insert(alias.to_owned());
        } else {
            read.insert(alias.to_owned());
        }
    }
    (partial, read)
}

/// A card a paired device never receives: the device board's own predicate
/// ([`crate::home_board::is_external_item`]), the store's `external` flag
/// included (a gone sender's reply-wake item about an external assignment
/// is sent by `tend:reply-wake` and flagged), not only the sender.
fn external_card(card: &Value) -> bool {
    crate::home_board::is_external_item(card)
}

/// The event a baseline saved before cards carried keys holds for a card:
/// main's, from its revision and its updates as stored. A paired device's
/// copy of a question whose updates its rewrite changed carries the stored
/// ones beside its keys ([`crate::decision_queue::CardKeys::legacy_updates`],
/// server-side only), so its read and the operator's compute the same event;
/// any other card's updates are as stored on this board.
fn legacy_event(card: &Value) -> String {
    let updates = super::card_keys(card)
        .and_then(|keys| keys.get(crate::decision_queue::LEGACY_UPDATES_FIELD))
        .unwrap_or(&card["entry"]["updates"]);
    public_id(&json!([identity(card), legacy_revision(card), updates]).to_string())
}

/// A card's snooze event: keyed when the card carries keys (a unit's from
/// main's revision inputs, [`super::SNOOZE_REVISION_FIELD`]; a decision's
/// from its shared revision and its updates as stored), and then also the
/// event a baseline saved before keys holds for it ([`legacy_event`]), when
/// that differs.
fn card_event(card: &Value) -> (String, Option<String>) {
    let keys = super::card_keys(card);
    let updates = keys
        .and_then(|keys| keys.get("updates"))
        .unwrap_or(&card["entry"]["updates"]);
    let revision = if card["type"] == "unit" {
        super::snooze_revision(card)
    } else {
        super::shared_revision(card)
    };
    let event = public_id(&json!([identity(card), revision, updates]).to_string());
    let shown = keys.and_then(|_| {
        let shown = legacy_event(card);
        (shown != event).then_some(shown)
    });
    (event, shown)
}

impl Snooze {
    /// As a build before baselines left external cards out saved it.
    #[cfg(test)]
    pub(super) fn released(mut self) -> Self {
        self.quiet = false;
        self
    }

    pub(super) fn returned(&mut self, wake: Wake) {
        self.wake = Some(wake);
        self.baseline = Sample::default();
        self.backlog_observed.clear();
        self.scheduled_observed.clear();
    }
}

impl Activity {
    #[allow(clippy::too_many_lines)] // cards, then queues, then coverage
    pub(super) fn read(board: &Value) -> Self {
        let mut projects: HashMap<String, Sample> = HashMap::new();
        let mut quiet: HashMap<String, Sample> = HashMap::new();
        let mut card_projects = HashMap::new();
        let mut legacy = HashMap::new();
        let mut external = HashSet::new();
        // Filed reviews appear in needs_you. An ordinary completed turn has no decision.
        for lane in ["needs_you", "fyi"] {
            for card in cards(board, lane) {
                let Some(project) = super::project_id(card) else {
                    continue;
                };
                if let Some(id) = identity(card) {
                    card_projects.insert(format!("snooze:{}", public_id(id)), project.to_owned());
                }
                let host = str_of(card, "host")
                    .or_else(|| str_of(&card["focus"], "host"))
                    .or_else(|| card["host_aliases"].get(0)?.as_str())
                    .unwrap_or("");
                let (event, shown) = card_event(card);
                let mut targets = vec![&mut projects];
                if external_card(card) {
                    external.insert(event.clone());
                    external.insert(legacy_event(card));
                } else {
                    targets.push(&mut quiet);
                    if let Some(shown) = shown {
                        legacy.insert(shown, event.clone());
                    }
                }
                for samples in targets {
                    let sample = samples
                        .entry(project.to_owned())
                        .or_default()
                        .hosts
                        .entry(host.to_owned())
                        .or_default();
                    if lane == "fyi" {
                        sample.fyi.insert(event.clone());
                    } else {
                        sample.turn.insert(event.clone());
                    }
                }
            }
        }
        let mut backlog_observed = HashSet::new();
        let mut scheduled_observed = HashSet::new();
        for host in board["project_activity"].as_array().into_iter().flatten() {
            let Some(alias) = str_of(host, "host") else {
                continue;
            };
            for (lane, observed) in [
                ("backlog", &mut backlog_observed),
                ("scheduled", &mut scheduled_observed),
            ] {
                let Some(items) = host[lane].as_object() else {
                    continue;
                };
                observed.insert(alias.to_owned());
                for (project, events) in items {
                    for samples in [&mut projects, &mut quiet] {
                        let sample = samples
                            .entry(project.clone())
                            .or_default()
                            .hosts
                            .entry(alias.to_owned())
                            .or_default();
                        let set = if lane == "backlog" {
                            &mut sample.backlog
                        } else {
                            &mut sample.scheduled
                        };
                        set.extend(
                            events
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                                .map(str::to_owned),
                        );
                    }
                }
            }
        }
        let (partial, read) = decision_coverage(board);
        // The operator board's own sample ([`owner_sample`]), when it carries
        // one; a device board has none and keeps what it read itself.
        let sample = board
            .get(QUIET_SAMPLE)
            .and_then(|sample| QuietSample::deserialize(sample).ok())
            .unwrap_or(QuietSample {
                projects: quiet,
                partial,
                read,
            });
        // A device's board shows no external card: the canonical list it
        // carries says which events were.
        let canonical = board
            .get(SNOOZE_EXTERNAL)
            .and_then(|events| BTreeSet::<String>::deserialize(events).ok());
        Self {
            projects,
            quiet: sample.projects,
            partial: sample.partial,
            read: sample.read,
            backlog_observed,
            scheduled_observed,
            card_projects,
            legacy,
            canonical: canonical.is_some(),
            unread_queues: unread_queues(board),
            external: canonical.map_or(external, |events| events.into_iter().collect()),
            observed: super::parse_time(str_of(board, "generated_at"))
                .unwrap_or_else(OffsetDateTime::now_utc),
        }
    }

    /// The full sample of `project` (external cards included), as main's
    /// baselines held it.
    #[cfg(test)]
    pub(super) fn projects_of(&self, project: &str) -> Sample {
        self.projects.get(project).cloned().unwrap_or_default()
    }

    pub(super) fn stamps(&self) -> HashMap<&str, String> {
        self.projects
            .iter()
            .map(|(project, sample)| {
                (
                    project.as_str(),
                    public_id(&json!([project, sample]).to_string()),
                )
            })
            .collect()
    }

    pub(super) fn snooze(&self, project: &str) -> Option<Snooze> {
        let baseline = self
            .quiet
            .get(self.projects.get_key_value(project)?.0)
            .cloned()
            .unwrap_or_default();
        Some(Snooze {
            project: project.to_owned(),
            host_scoped: true,
            baseline,
            quiet: true,
            moved: BTreeSet::new(),
            settled: BTreeSet::new(),
            backlog_observed: self.backlog_observed.iter().cloned().collect(),
            scheduled_observed: self.scheduled_observed.iter().cloned().collect(),
            observed: self.observed,
            wake: None,
        })
    }

    /// A snooze saved before baselines left external cards out (main's
    /// baselines held every card), host by host: each host whose part this
    /// read has in full (listed complete, or showing this project's cards,
    /// and not partial) drops from that part only the events this read
    /// knows to be external participants' cards ([`Self::external`]) and is
    /// compared whole from then on. Any other event it cannot map to an
    /// ordinary card's ([`Self::rekey`]) stays, so it counts as a removal
    /// and wakes the snooze as main would. A host read in part waits; it
    /// never holds another host back. Only a read that can tell external
    /// cards apart does this: the operator's, or a device's carrying the
    /// canonical list ([`SNOOZE_EXTERNAL`]); a device's board alone never
    /// drops or settles anything. Once every host's part is settled the
    /// snooze is quiet. It is saved like any other change.
    pub(super) fn settle_quiet(&self, mark: &mut Snooze, operator: bool) -> bool {
        if mark.quiet || !mark.host_scoped || !(operator || self.canonical) {
            return false;
        }
        let empty = Sample::default();
        let quiet = self.quiet.get(&mark.project).unwrap_or(&empty);
        let mut changed = false;
        for (host, baseline) in &mut mark.baseline.hosts {
            if mark.settled.contains(host) || (baseline.turn.is_empty() && baseline.fyi.is_empty())
            {
                continue;
            }
            let whole = !self.partial.contains(host)
                && (self.read.contains(host) || quiet.hosts.contains_key(host));
            if !whole {
                continue;
            }
            baseline.turn.retain(|event| !self.external.contains(event));
            baseline.fyi.retain(|event| !self.external.contains(event));
            mark.settled.insert(host.clone());
            changed = true;
        }
        let all = mark.baseline.hosts.iter().all(|(host, baseline)| {
            (baseline.turn.is_empty() && baseline.fyi.is_empty()) || mark.settled.contains(host)
        });
        if all {
            mark.quiet = true;
            mark.settled.clear();
            mark.moved.clear();
            changed = true;
        }
        changed
    }

    /// A baseline saved before cards carried keys holds each card's event
    /// as a board showed it: each one this read maps ([`Self::legacy`])
    /// becomes that card's keyed event, so the change alone neither wakes
    /// the snooze nor leaves a stale event to count as a removal. An event
    /// this read cannot map stays as it was.
    pub(super) fn rekey(&self, mark: &mut Snooze) -> bool {
        let mut changed = false;
        for baseline in mark.baseline.hosts.values_mut() {
            for events in [&mut baseline.turn, &mut baseline.fyi] {
                let moved: Vec<String> = events
                    .iter()
                    .filter_map(|event| self.legacy.get(event).cloned())
                    .collect();
                if moved.is_empty() {
                    continue;
                }
                events.retain(|event| !self.legacy.contains_key(event));
                if !mark.quiet {
                    mark.moved.extend(moved.iter().cloned());
                }
                events.extend(moved);
                changed = true;
            }
        }
        // A snooze saved before baselines left external cards out
        // (`quiet` false) whose every event has been moved, on this read or
        // an earlier one (a Fleet host may come back later), to an ordinary
        // card's keyed one holds no external card: it is compared whole from
        // now on, so an ordinary card's removal wakes it on any view.
        if changed && !mark.quiet && mark.host_scoped {
            let complete = mark.baseline.hosts.values().all(|baseline| {
                baseline
                    .turn
                    .iter()
                    .chain(&baseline.fyi)
                    .all(|event| mark.moved.contains(event))
            });
            if complete {
                mark.quiet = true;
                mark.moved.clear();
                mark.settled.clear();
            }
        }
        changed
    }

    /// Older snoozes used a display name and an unscoped local queue sample.
    /// Establish a baseline for the original card under the new identity.
    pub(super) fn migrate(&self, key: &str, mark: &mut Snooze) -> bool {
        if mark.host_scoped || self.observed < mark.observed {
            return false;
        }
        let Some(replacement) = self
            .card_projects
            .get(key)
            .and_then(|project| self.snooze(project))
        else {
            return false;
        };
        *mark = replacement;
        true
    }

    /// The first readable queue establishes its baseline. Reconnection
    /// alone is not evidence that pending work changed while it was unseen.
    pub(super) fn observe_queues(&self, mark: &mut Snooze) -> bool {
        if !mark.host_scoped || self.observed < mark.observed {
            return false;
        }
        let mut changed = false;
        let current = self.quiet.get(&mark.project);
        for (backlog, observed, covered) in [
            (true, &self.backlog_observed, &mut mark.backlog_observed),
            (
                false,
                &self.scheduled_observed,
                &mut mark.scheduled_observed,
            ),
        ] {
            for host in observed {
                if covered.insert(host.clone()) {
                    changed = true;
                    if let Some(new) = current.and_then(|sample| sample.hosts.get(host)) {
                        let baseline = mark.baseline.hosts.entry(host.clone()).or_default();
                        if backlog {
                            baseline.backlog.clone_from(&new.backlog);
                        } else {
                            baseline.scheduled.clone_from(&new.scheduled);
                        }
                    }
                }
            }
        }
        if changed {
            mark.observed = self.observed;
        }
        changed
    }

    /// Main's rule: any card added wakes the snooze; a card gone wakes it
    /// only where its host's decisions were read whole. A snooze saved
    /// before baselines left external cards out compares a host's part
    /// whole only once that part is settled or every event in it was moved
    /// to an ordinary card's keyed one.
    pub(super) fn wake_reason(&self, mark: &Snooze) -> Option<&'static str> {
        self.wake_reason_skipping(mark, &HashSet::new())
    }

    /// [`Activity::wake_reason`] for a paired device's read, which leaves out
    /// the queue of a Fleet host that needs an update (or reads it in part):
    /// the operator's board folds an idle agent into the question it waits
    /// on, a board without that question shows the agent on its own, so a
    /// device's read compares no decision card on a host whose queue it did
    /// not read in full. The operator's read decides those hosts, as main
    /// does.
    pub(super) fn device_wake_reason(&self, mark: &Snooze) -> Option<&'static str> {
        self.wake_reason_skipping(mark, &self.unread_queues)
    }

    fn wake_reason_skipping(
        &self,
        mark: &Snooze,
        unread: &HashSet<String>,
    ) -> Option<&'static str> {
        if !mark.host_scoped || self.observed < mark.observed {
            return None;
        }
        let empty = Sample::default();
        let current = self.quiet.get(&mark.project).unwrap_or(&empty);
        let blank = HostSample::default();
        for host in current.hosts.keys().chain(mark.baseline.hosts.keys()) {
            let before = mark.baseline.hosts.get(host).unwrap_or(&blank);
            let after = current.hosts.get(host).unwrap_or(&blank);
            let migrated = !mark.quiet
                && (!before.turn.is_empty() || !before.fyi.is_empty())
                && before
                    .turn
                    .iter()
                    .chain(&before.fyi)
                    .all(|event| mark.moved.contains(event));
            let compared = mark.quiet || migrated || mark.settled.contains(host);
            let whole = compared && !self.partial.contains(host);
            let changed = |old: &BTreeSet<String>, new: &BTreeSet<String>| {
                !new.is_subset(old) || (whole && new != old)
            };
            if !unread.contains(host) {
                if changed(&before.turn, &after.turn) {
                    return Some("your_turn");
                }
                if changed(&before.fyi, &after.fyi) {
                    return Some("fyi");
                }
            }
            if self.backlog_observed.contains(host) && before.backlog != after.backlog {
                return Some("backlog");
            }
            if self.scheduled_observed.contains(host) && before.scheduled != after.scheduled {
                return Some("scheduled");
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A snooze saved by main holds questions A and B on one host; B is
    /// answered before the first upgraded read. The operator's read maps A
    /// to its keyed event, keeps B (no external card it shows) and wakes,
    /// as main does. A paired device's read carrying the canonical list
    /// ([`SNOOZE_EXTERNAL`]) wakes the same way; a device's board without it
    /// neither settles nor drops B and does not wake.
    #[test]
    fn an_upgraded_snooze_wakes_on_a_removal_its_first_read_cannot_map() {
        let stored = |id: &str| {
            json!({"type": "decision", "id": id, "authority": id, "project_id": "p",
                "host": "h", "actionable": true,
                "entry": {"kind": "human_request", "request_id": id, "generation": 0,
                          "from_session_id": "sess", "body": id}})
        };
        let keyed = |id: &str| {
            let mut card = stored(id);
            let legacy = super::super::shown_revision(&card);
            card["entry"]["card_keys"] =
                json!({"revision": format!("k-{id}"), "legacy_revision": legacy});
            card
        };
        let board = |items: Vec<Value>| {
            json!({
                "generated_at": "2026-12-14T00:00:00Z",
                "decision_hosts": [{"alias": "h",
                    "covers": ["questions", "waiting agents", "review items"]}],
                "lanes": {"needs_you": {"groups": [{"items": items}]}},
            })
        };
        let main = Activity::read(&board(vec![stored("a"), stored("b")]));
        let saved = main.snooze("p").unwrap().released();
        let upgraded = Activity::read(&board(vec![keyed("a")]));
        let mut canonical = board(vec![keyed("a")]);
        canonical[SNOOZE_EXTERNAL] = external_events(&board(vec![keyed("a")]));
        let device = Activity::read(&canonical);
        let step = |read: &Activity, mark: &mut Snooze, operator: bool| {
            read.rekey(mark);
            read.settle_quiet(mark, operator);
            read.wake_reason(mark)
        };
        let mut operator_first = saved.clone();
        assert_eq!(
            step(&upgraded, &mut operator_first, true),
            Some("your_turn")
        );
        let mut device_first = saved.clone();
        assert_eq!(step(&device, &mut device_first, false), Some("your_turn"));
        let mut bare = saved.clone();
        assert_eq!(step(&upgraded, &mut bare, false), None);
        assert!(!bare.quiet);
        assert_eq!(bare.baseline.hosts["h"].turn.len(), 2);
        assert_eq!(step(&upgraded, &mut bare, true), Some("your_turn"));
        // Nothing gone: neither read wakes it.
        let whole = Activity::read(&board(vec![keyed("a"), keyed("b")]));
        let mut kept = saved;
        whole.rekey(&mut kept);
        whole.settle_quiet(&mut kept, true);
        assert_eq!(whole.wake_reason(&kept), None);
    }

    /// A snooze main saved holds a question on host A and one on host B;
    /// A's question is answered while B's read fails. A was read whole: its
    /// part settles alone and A's removal wakes the snooze, as on main,
    /// whatever B's part holds.
    #[test]
    fn an_incomplete_host_never_holds_back_another_hosts_upgrade_wake() {
        let stored = |id: &str, host: &str| {
            json!({"type": "decision", "id": id, "authority": id, "project_id": "p",
                "host": host, "actionable": true,
                "entry": {"kind": "human_request", "request_id": id, "generation": 0,
                          "from_session_id": "sess", "body": id}})
        };
        let keyed = |id: &str, host: &str| {
            let mut card = stored(id, host);
            let legacy = super::super::shown_revision(&card);
            card["entry"]["card_keys"] =
                json!({"revision": format!("k-{id}"), "legacy_revision": legacy});
            card
        };
        let all = json!(["questions", "waiting agents", "review items"]);
        let board = |b_read: bool, items: Vec<Value>| {
            let b = if b_read {
                json!({"alias": "b", "covers": all})
            } else {
                json!({"alias": "b", "covers": [], "unavailable": ["decision queue: timed out"]})
            };
            json!({
                "generated_at": "2026-12-14T00:00:00Z",
                "decision_hosts": [{"alias": "a", "covers": all}, b],
                "lanes": {"needs_you": {"groups": [{"items": items}]}},
            })
        };
        let main = Activity::read(&board(true, vec![stored("x", "a"), stored("y", "b")]));
        let mut saved = main.snooze("p").unwrap().released();
        let upgraded = Activity::read(&board(false, Vec::new()));
        upgraded.rekey(&mut saved);
        assert!(upgraded.settle_quiet(&mut saved, true));
        assert!(saved.settled.contains("a") && !saved.quiet);
        assert_eq!(upgraded.wake_reason(&saved), Some("your_turn"));
        // Nothing gone on A: B failing still wakes nothing.
        let mut held = main.snooze("p").unwrap().released();
        let unchanged = Activity::read(&board(false, vec![keyed("x", "a")]));
        unchanged.rekey(&mut held);
        unchanged.settle_quiet(&mut held, true);
        assert_eq!(unchanged.wake_reason(&held), None);
    }

    /// A Work unit asked from an external wake on one host, with an
    /// ordinary provider approval waiting on another: a device's copy shows
    /// it focused on the approval's host, the operator's on the asker's.
    /// A project snooze saved from either board does not wake on the other:
    /// its events group by the unit's own host on both.
    #[test]
    fn switching_boards_on_a_mixed_host_unit_wakes_no_project_snooze() {
        use crate::home_board::{BoardHost, BoardInput, ProjectObservation};
        let wake = format!(
            "[tend:dispatch-secret-1] @muse{}an update on your assignment.\n\nShould I merge it now?",
            crate::collaboration::EXTERNAL_NOTICE_MARK
        );
        let stamped = |id: &str| {
            json!({"pane_id": id, "socket": "s", "window_id": "@1", "current_path": "/w/tend",
                "workspace_id": "tend", "work_id": "w"})
        };
        let host = |alias: &str, local: bool, agent: Value, pane: Value| BoardHost {
            alias: alias.into(),
            node_id: None,
            local,
            state: "online".into(),
            error: None,
            mode: None,
            tend_version: None,
            agents: vec![agent],
            panes: vec![pane],
            projects: ProjectObservation::default(),
        };
        let asker = json!({"agent_session_id": "a", "kind": "codex", "pane": "%1", "tmux_socket": "s",
            "state": "idle", "state_entered_at": "2026-12-14T00:00:00Z", "last_response": wake,
            "awaiting_reply": {"question": "Should I merge it now?"}});
        let approver = json!({"agent_session_id": "b", "kind": "claude_code", "pane": "%2", "tmux_socket": "s",
            "state": "idle", "state_entered_at": "2026-12-14T00:00:00Z"});
        let input = BoardInput {
            hosts: vec![
                host("mini", false, asker, stamped("%1")),
                host("mba", true, approver, stamped("%2")),
            ],
            decisions: vec![
                json!({"alias": "mba", "local": true, "covers": ["questions", "waiting agents", "review items"],
                    "queue": {"items": [{"kind": "agent_waiting", "session_id": "b",
                        "provider_approvals": [{"id": "6f0d2c1e-8e44-4b5e-9a57-1f1f3c7b2a10",
                            "session_id": "b", "tool": "Bash", "detail": "ls"}]}]}}),
                json!({"alias": "mini", "local": false, "covers": ["questions", "waiting agents", "review items"],
                    "queue": {"items": []}}),
            ],
            now: Some(
                time::OffsetDateTime::parse(
                    "2026-12-14T00:10:00Z",
                    &time::format_description::well_known::Rfc3339,
                )
                .unwrap(),
            ),
            ..Default::default()
        };
        let draft = crate::home_board::draft(&input);
        let parts = draft.external_parts();
        let (mut owner, mut device) = draft.finish_for_device(None, &input);
        // Keyed as the dashboard keys both boards, from both copies.
        let keys = super::super::unit_keys(&owner, Some(&device), &parts, &[9; 32]);
        super::super::attach_unit_keys(&mut owner, &keys, false);
        super::super::attach_unit_keys(&mut device, &keys, true);
        let unit = |board: &Value| {
            cards(board, "needs_you")
                .find(|card| card["id"] == "work:tend/w")
                .unwrap_or_else(|| panic!("{board}"))
                .clone()
        };
        assert_eq!(unit(&owner)["focus"]["host"], "mini", "{}", unit(&owner));
        assert_eq!(unit(&device)["focus"]["host"], "mba", "{}", unit(&device));
        for (from, to) in [(&owner, &device), (&device, &owner)] {
            let saved = Activity::read(from);
            let mut mark = saved.snooze("tend").unwrap();
            mark.observed = saved.observed;
            assert_eq!(Activity::read(to).wake_reason(&mark), None);
        }
    }

    /// The same mixed-host unit: the external asker's moment moves (the
    /// operator's copy focuses on it). Its snooze event comes from the
    /// device's copy as a device receives it, so neither board's read wakes
    /// a snooze set on either; the ordinary approver's moment moving does.
    #[test]
    fn an_external_askers_moment_never_wakes_a_units_snooze() {
        use crate::home_board::{BoardHost, BoardInput, ProjectObservation};
        let wake = format!(
            "[tend:dispatch-secret-1] @muse{}an update on your assignment.\n\nShould I merge it now?",
            crate::collaboration::EXTERNAL_NOTICE_MARK
        );
        let stamped = |id: &str| {
            json!({"pane_id": id, "socket": "s", "window_id": "@1", "current_path": "/w/tend",
                "workspace_id": "tend", "work_id": "w"})
        };
        let host = |alias: &str, local: bool, agent: Value, pane: Value| BoardHost {
            alias: alias.into(),
            node_id: None,
            local,
            state: "online".into(),
            error: None,
            mode: None,
            tend_version: None,
            agents: vec![agent],
            panes: vec![pane],
            projects: ProjectObservation::default(),
        };
        let boards = |asked: &str, approved: &str| {
            let asker = json!({"agent_session_id": "a", "kind": "codex", "pane": "%1",
                "tmux_socket": "s", "state": "idle", "state_entered_at": asked,
                "last_response": wake, "awaiting_reply": {"question": "Should I merge it now?"}});
            let approver = json!({"agent_session_id": "b", "kind": "claude_code", "pane": "%2",
                "tmux_socket": "s", "state": "idle", "state_entered_at": approved});
            let input = BoardInput {
                hosts: vec![
                    host("mini", false, asker, stamped("%1")),
                    host("mba", true, approver, stamped("%2")),
                ],
                decisions: vec![
                    json!({"alias": "mba", "local": true, "covers": ["questions", "waiting agents", "review items"],
                        "queue": {"items": [{"kind": "agent_waiting", "session_id": "b",
                            "provider_approvals": [{"id": "6f0d2c1e-8e44-4b5e-9a57-1f1f3c7b2a10",
                                "session_id": "b", "tool": "Bash", "detail": "ls"}]}]}}),
                    json!({"alias": "mini", "local": false, "covers": ["questions", "waiting agents", "review items"],
                        "queue": {"items": []}}),
                ],
                now: Some(
                    time::OffsetDateTime::parse(
                        "2026-12-14T00:10:00Z",
                        &time::format_description::well_known::Rfc3339,
                    )
                    .unwrap(),
                ),
                ..Default::default()
            };
            let draft = crate::home_board::draft(&input);
            let parts = draft.external_parts();
            let (mut owner, mut device) = draft.finish_for_device(None, &input);
            let keys = super::super::unit_keys(&owner, Some(&device), &parts, &[9; 32]);
            super::super::attach_unit_keys(&mut owner, &keys, false);
            super::super::attach_unit_keys(&mut device, &keys, true);
            (owner, device)
        };
        let first = "2026-12-14T00:00:00Z";
        let (owner, device) = boards(first, first);
        let (moved_owner, moved_device) = boards("2026-12-14T00:05:00Z", first);
        let (changed_owner, _) = boards("2026-12-14T00:05:00Z", "2026-12-14T00:06:00Z");
        for from in [&owner, &device] {
            let saved = Activity::read(from);
            let mut mark = saved.snooze("tend").unwrap();
            mark.observed = saved.observed;
            for to in [&moved_owner, &moved_device] {
                assert_eq!(Activity::read(to).wake_reason(&mark), None, "{to}");
            }
            assert_eq!(
                Activity::read(&changed_owner).wake_reason(&mark),
                Some("your_turn")
            );
        }
    }

    /// A Work unit with a waiting agent on this host (in that state since
    /// `entered`) and one on a Fleet host with an ordinary provider approval,
    /// whose queue was read (`read`) or failed: the operator's board (with
    /// its snooze sample) and a device's, keyed as the dashboard keys them.
    fn fleet_unit_boards(read: bool, entered: &str) -> (Value, Value) {
        use crate::home_board::{BoardHost, BoardInput, ProjectObservation};
        let stamped = |id: &str| {
            json!({"pane_id": id, "socket": "s", "window_id": "@1", "current_path": "/w/tend",
                "workspace_id": "tend", "work_id": "w"})
        };
        let host = |alias: &str, local: bool, agent: Value, pane: Value| BoardHost {
            alias: alias.into(),
            node_id: None,
            local,
            state: "online".into(),
            error: None,
            mode: None,
            tend_version: None,
            agents: vec![agent],
            panes: vec![pane],
            projects: ProjectObservation::default(),
        };
        let waiting = |session: &str, pane: &str| {
            json!({"agent_session_id": session, "kind": "codex", "pane": pane, "tmux_socket": "s",
                "state": "waiting_input", "state_entered_at": "2026-12-14T00:00:00Z"})
        };
        {
            let mini = if read {
                json!({"alias": "mini", "local": false,
                    "covers": ["questions", "waiting agents", "review items"],
                    "queue": {"items": [{"kind": "agent_waiting", "session_id": "b",
                        "state": "waiting_input", "since": "2026-12-14T00:00:00Z",
                        "provider_approvals": [{"id": "6f0d2c1e-8e44-4b5e-9a57-1f1f3c7b2a10",
                            "session_id": "b", "tool": "Bash", "detail": "ls"}]}]}})
            } else {
                json!({"alias": "mini", "local": false, "covers": [],
                    "unavailable": ["decision queue: timed out"], "queue": {"items": []}})
            };
            let input = BoardInput {
                hosts: vec![
                    host(
                        "mba",
                        true,
                        {
                            let mut a = waiting("a", "%1");
                            a["state_entered_at"] = json!(entered);
                            a
                        },
                        stamped("%1"),
                    ),
                    host("mini", false, waiting("b", "%2"), stamped("%2")),
                ],
                decisions: vec![
                    json!({"alias": "mba", "local": true,
                        "covers": ["questions", "waiting agents", "review items"],
                        "queue": {"items": [{"kind": "agent_waiting", "session_id": "a",
                            "state": "waiting_input", "since": "2026-12-14T00:00:00Z"}]}}),
                    mini,
                ],
                now: Some(
                    time::OffsetDateTime::parse(
                        "2026-12-14T00:10:00Z",
                        &time::format_description::well_known::Rfc3339,
                    )
                    .unwrap(),
                ),
                ..Default::default()
            };
            let draft = crate::home_board::draft(&input);
            let parts = draft.external_parts();
            let (mut owner, mut device) = draft.finish_for_device(None, &input);
            let keys = super::super::unit_keys(&owner, Some(&device), &parts, &[9; 32]);
            super::super::attach_unit_keys(&mut owner, &keys, false);
            super::super::attach_unit_keys(&mut device, &keys, true);
            owner[QUIET_SAMPLE] = owner_sample(&owner);
            (owner, device)
        }
    }

    /// A Work unit with a waiting agent on this host and one on a Fleet host
    /// with an ordinary provider approval. The project is snoozed; the Fleet
    /// host's queue read then fails (its agents still listed), and later
    /// works again with nothing changed. The unit's approval is unknown
    /// while unread, never gone: the snooze wakes on neither read, on the
    /// operator's board or a device's.
    #[test]
    fn a_failed_fleet_queue_read_wakes_no_project_snooze() {
        let boards = |read: bool| fleet_unit_boards(read, "2026-12-14T00:00:00Z");
        let (owner, device) = boards(true);
        let (failed_owner, failed_device) = boards(false);
        let revision = |board: &Value| {
            cards(board, "needs_you")
                .find(|card| card["id"] == "work:tend/w")
                .unwrap_or_else(|| panic!("{board}"))["card_keys"]["revision"]
                .clone()
        };
        // The failed read does change the unit's revision.
        assert_ne!(revision(&owner), revision(&failed_owner));
        for (from, reads) in [
            (&owner, [&failed_owner, &failed_device, &owner, &device]),
            (&device, [&failed_device, &failed_owner, &device, &owner]),
        ] {
            let saved = Activity::read(from);
            let mut mark = saved.snooze("tend").unwrap();
            mark.observed = saved.observed;
            for read in reads {
                let activity = Activity::read(read);
                activity.observe_queues(&mut mark);
                assert_eq!(activity.wake_reason(&mark), None, "{read}");
            }
        }
    }

    /// The project is snoozed while the Fleet host's queue read is failing
    /// (the unit's revision unknown, so not in the baseline); the read then
    /// works with nothing changed: the snooze holds on both boards, the
    /// unit's event taken into its baseline. A real change after that (the
    /// local agent waits anew) still wakes it.
    #[test]
    fn a_snooze_set_during_a_failed_read_holds_when_it_recovers() {
        let (failed_owner, failed_device) = fleet_unit_boards(false, "2026-12-14T00:00:00Z");
        let (owner, device) = fleet_unit_boards(true, "2026-12-14T00:00:00Z");
        let (changed_owner, changed_device) = fleet_unit_boards(true, "2026-12-14T00:05:00Z");
        for (from, reads, changed) in [
            (
                &failed_owner,
                [&failed_device, &owner, &device, &owner],
                &changed_owner,
            ),
            (
                &failed_device,
                [&failed_owner, &device, &owner, &device],
                &changed_device,
            ),
        ] {
            let saved = Activity::read(from);
            let mut snooze = saved.snooze("tend").unwrap();
            snooze.observed = saved.observed;
            // As the board's read records wakes on a saved mark.
            let mark: super::super::Mark = serde_json::from_value(json!({
                "snooze": serde_json::to_value(&snooze).unwrap(), "revision": "", "until": null,
            }))
            .unwrap();
            let mut marks = HashMap::from([("snooze:tend".to_owned(), mark)]);
            let mut step = |read: &Value| {
                let now = OffsetDateTime::now_utc();
                super::super::record_wakes(&mut marks, &Activity::read(read), now, true, false);
                marks["snooze:tend"]
                    .snooze
                    .as_ref()
                    .and_then(|snooze| snooze.wake.as_ref())
                    .map(|wake| wake.reason.clone())
            };
            for read in reads {
                assert_eq!(step(read), None, "{read}");
            }
            assert_eq!(step(changed).as_deref(), Some("your_turn"), "{changed}");
        }
    }

    /// A snooze baseline saved before cards carried keys holds each card's
    /// event as the board showed it. The first read of the card with keys
    /// moves those events to the keyed ones ([`Activity::rekey`]): the
    /// change of hash alone does not wake it, a later change still does.
    #[test]
    fn a_baseline_saved_before_cards_carried_keys_moves_to_them_without_waking() {
        let card = |keys: Option<(&str, &str)>| {
            let mut card = json!({"type": "decision", "id": "a", "project_id": "p", "host": "h",
                "entry": {"kind": "human_request", "request_id": "a", "from_session_id": "s",
                          "body": "Merge it?", "generation": 2,
                          "updates": [{"sequence": 1, "body": "more", "at": "2026-12-14T00:00:00Z"}]}});
            if let Some((revision, updates)) = keys {
                card["entry"]["card_keys"] = json!({"revision": revision, "updates": updates});
            }
            card
        };
        let board = |card: Value| {
            json!({
                "generated_at": "2026-12-14T00:00:00Z",
                "decision_hosts": [{"alias": "h", "covers": ["questions", "waiting agents", "review items"]}],
                "lanes": {"needs_you": {"groups": [{"items": [card]}]}},
            })
        };
        let before = Activity::read(&board(card(None)));
        let mut mark = before.snooze("p").unwrap();
        mark.observed = before.observed;
        let keyed = Activity::read(&board(card(Some(("k1", "u1")))));
        // Compared as saved, the new hash reads as a change.
        assert_eq!(keyed.wake_reason(&mark), Some("your_turn"));
        assert!(keyed.rekey(&mut mark));
        assert_eq!(keyed.wake_reason(&mark), None);
        assert!(!keyed.rekey(&mut mark));
        // Another view's text for the updates: the keyed event is the same.
        let mut shown = card(Some(("k1", "u1")));
        shown["entry"]["updates"][0]["body"] = json!("[external]");
        assert_eq!(Activity::read(&board(shown)).wake_reason(&mark), None);
        let changed = Activity::read(&board(card(Some(("k2", "u1")))));
        assert_eq!(changed.wake_reason(&mark), Some("your_turn"));
    }

    /// A released snooze (saved before baselines left external cards out,
    /// so `quiet` is false) whose every event a device's read moves to an
    /// ordinary card's keyed one is compared whole from then on: an
    /// ordinary card that later disappears wakes it.
    #[test]
    fn a_released_snooze_moved_whole_wakes_when_an_ordinary_card_goes() {
        let card = |id: &str, keys: bool| {
            let mut card = json!({"type": "decision", "id": id, "project_id": "p", "host": "h",
                "entry": {"kind": "review", "id": id, "generation": 1, "status": "open",
                          "summary": "Check"}});
            if keys {
                let legacy = super::legacy_revision(&card);
                card["entry"]["summary"] = json!("Result for review");
                card["entry"]["card_keys"] =
                    json!({"revision": format!("k-{id}"), "legacy_revision": legacy});
            }
            card
        };
        let board = |items: Vec<Value>| {
            json!({
                "generated_at": "2026-12-14T00:00:00Z",
                "decision_hosts": [{"alias": "h", "covers": ["questions", "waiting agents", "review items"]}],
                "lanes": {"needs_you": {"groups": [{"items": items}]}},
            })
        };
        let before = Activity::read(&board(vec![card("a", false), card("b", false)]));
        let mut mark = before.snooze("p").unwrap();
        mark.observed = before.observed;
        mark.quiet = false;
        let device = Activity::read(&board(vec![card("a", true), card("b", true)]));
        assert!(device.rekey(&mut mark));
        assert!(mark.quiet);
        assert_eq!(device.wake_reason(&mark), None);
        let gone = Activity::read(&board(vec![card("a", true)]));
        assert_eq!(gone.wake_reason(&mark), Some("your_turn"));
        // Not every event moved: it stays as it was.
        let mut partly = before.snooze("p").unwrap();
        partly.observed = before.observed;
        partly.quiet = false;
        let one = Activity::read(&board(vec![card("a", true)]));
        assert!(one.rekey(&mut partly));
        assert!(!partly.quiet);
    }

    /// The same over two Fleet hosts read at different times: the first
    /// read has B's host offline and moves only A; the baseline is saved
    /// (serialized) as it stands. When the host is back the next read moves
    /// B, the whole baseline is now moved (A on the earlier read), and the
    /// snooze is compared whole: B's removal wakes it.
    #[test]
    fn a_released_snooze_moved_over_two_reads_wakes_when_an_ordinary_card_goes() {
        let card = |id: &str, host: &str, keys: bool| {
            let mut card = json!({"type": "decision", "id": id, "project_id": "p", "host": host,
                "entry": {"kind": "review", "id": id, "generation": 1, "status": "open",
                          "summary": "Check"}});
            if keys {
                let legacy = super::legacy_revision(&card);
                card["entry"]["summary"] = json!("Result for review");
                card["entry"]["card_keys"] =
                    json!({"revision": format!("k-{id}"), "legacy_revision": legacy});
            }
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
        let before = Activity::read(&board(
            both.clone(),
            vec![card("a", "h1", false), card("b", "h2", false)],
        ));
        let mut mark = before.snooze("p").unwrap();
        mark.observed = before.observed;
        mark.quiet = false;
        let offline = json!([{"alias": "h1", "covers": ["questions", "waiting agents", "review items"]},
                             {"alias": "h2", "covers": [], "error": "offline"}]);
        let first = Activity::read(&board(offline, vec![card("a", "h1", true)]));
        assert!(first.rekey(&mut mark));
        assert!(!mark.quiet);
        assert_eq!(first.wake_reason(&mark), None);
        let mut mark: Snooze =
            serde_json::from_value(serde_json::to_value(&mark).unwrap()).unwrap();
        let back = Activity::read(&board(
            both.clone(),
            vec![card("a", "h1", true), card("b", "h2", true)],
        ));
        assert!(back.rekey(&mut mark));
        assert!(mark.quiet);
        assert_eq!(back.wake_reason(&mark), None);
        let mark: Snooze = serde_json::from_value(serde_json::to_value(&mark).unwrap()).unwrap();
        let gone = Activity::read(&board(both, vec![card("a", "h1", true)]));
        assert_eq!(gone.wake_reason(&mark), Some("your_turn"));
    }

    /// A released snooze over two Fleet hosts whose second host stays
    /// unmoved (its card is not shown with keys yet): the first host's part,
    /// every event moved, is compared whole on its own, so its ordinary
    /// card's removal wakes the snooze while the other host is unmigrated.
    #[test]
    fn a_moved_hosts_removal_wakes_while_another_host_is_unmoved() {
        let card = |id: &str, host: &str, keys: bool| {
            let mut card = json!({"type": "decision", "id": id, "project_id": "p", "host": host,
                "entry": {"kind": "review", "id": id, "generation": 1, "status": "open",
                          "summary": "Check"}});
            if keys {
                let legacy = super::legacy_revision(&card);
                card["entry"]["card_keys"] =
                    json!({"revision": format!("k-{id}"), "legacy_revision": legacy});
            }
            card
        };
        let board = |items: Vec<Value>| {
            json!({
                "generated_at": "2026-12-14T00:00:00Z",
                "decision_hosts": [{"alias": "h1", "covers": ["questions", "waiting agents", "review items"]},
                                   {"alias": "h2", "covers": ["questions", "waiting agents", "review items"]}],
                "lanes": {"needs_you": {"groups": [{"items": items}]}},
            })
        };
        let before = Activity::read(&board(vec![
            card("a", "h1", false),
            card("c", "h1", false),
            card("b", "h2", false),
        ]));
        let mut mark = before.snooze("p").unwrap();
        mark.observed = before.observed;
        mark.quiet = false;
        let moved = Activity::read(&board(vec![
            card("a", "h1", true),
            card("c", "h1", true),
            card("b", "h2", false),
        ]));
        assert!(moved.rekey(&mut mark));
        assert!(!mark.quiet);
        assert_eq!(moved.wake_reason(&mark), None);
        let gone = Activity::read(&board(vec![card("a", "h1", true), card("b", "h2", false)]));
        assert_eq!(gone.wake_reason(&mark), Some("your_turn"));
        // The unmoved host's removal alone still does not wake it.
        let other = Activity::read(&board(vec![card("a", "h1", true), card("c", "h1", true)]));
        assert_eq!(other.wake_reason(&mark), None);
    }

    /// A Fleet host the device board cannot read (`needs_update`) is sampled
    /// from the operator's ordinary cards: a new ordinary decision there
    /// wakes the operator's snooze, a new external one does not, and the
    /// device board's own read never wakes on it.
    #[test]
    fn an_older_hosts_ordinary_decision_still_wakes_the_operators_snooze() {
        let card = |id: &str, from: &str| {
            json!({"type": "decision", "id": id, "project_id": "p", "host": "old",
                   "entry": {"kind": "human_request", "request_id": id, "from_session_id": from}})
        };
        let owner = |items: Vec<Value>| {
            json!({
                "generated_at": "2026-12-14T00:00:00Z",
                "decision_hosts": [{"alias": "old", "covers": ["questions", "waiting agents", "review items"]}],
                "lanes": {"needs_you": {"groups": [{"items": items}]}},
            })
        };
        let device = json!({
            "generated_at": "2026-12-14T00:00:00Z",
            "decision_hosts": [{"alias": "old", "needs_update": true, "covers": []}],
            "lanes": {"needs_you": {"groups": [{"items": []}]}},
        });
        let read = |board: Value| {
            let mut board = board;
            board[QUIET_SAMPLE] = owner_sample(&board);
            Activity::read(&board)
        };
        let first = read(owner(vec![card("a", "sess")]));
        let mut mark = first.snooze("p").unwrap();
        mark.observed = first.observed;
        assert_eq!(first.wake_reason(&mark), None);
        let external = read(owner(vec![card("a", "sess"), card("x", "external:p1:e1")]));
        assert_eq!(external.wake_reason(&mark), None);
        // A gone sender's reply-wake item about an external assignment is
        // sent by tend and flagged: external too, as the device board reads it.
        let mut flagged = card("y", "tend:reply-wake");
        flagged["entry"]["external"] = json!(true);
        let flagged = read(owner(vec![card("a", "sess"), flagged]));
        assert_eq!(flagged.wake_reason(&mark), None);
        let ordinary = read(owner(vec![card("a", "sess"), card("b", "sess")]));
        assert_eq!(ordinary.wake_reason(&mark), Some("your_turn"));
        // The device's own read keeps the host partial with nothing in it.
        assert_eq!(Activity::read(&device).wake_reason(&mark), None);
    }

    /// A snooze taken while a Fleet host needs an update samples that host's
    /// ordinary cards as a device board will read them (redacted): once the
    /// host can filter for devices, an unchanged question whose body names
    /// an external id hashes alike and does not wake it.
    #[test]
    fn a_hosts_upgrade_alone_never_wakes_a_snooze() {
        let card = |body: &str| {
            json!({"type": "decision", "id": "a", "project_id": "p", "host": "old",
                   "entry": {"kind": "human_request", "request_id": "a",
                             "from_session_id": "sess", "body": body}})
        };
        let board = |hosts: Value, body: &str| {
            json!({
                "generated_at": "2026-12-14T00:00:00Z",
                "decision_hosts": hosts,
                "lanes": {"needs_you": {"groups": [{"items": [card(body)]}]}},
            })
        };
        let raw = "Can I merge after xreq_18e7f3fc81ee47e8_36_x?";
        let shown = "Can I merge after [external]?";
        let complete =
            json!([{"alias": "old", "covers": ["questions", "waiting agents", "review items"]}]);
        let mut before = board(complete.clone(), raw);
        before[QUIET_SAMPLE] = owner_sample(&before);
        let before = Activity::read(&before);
        let mut mark = before.snooze("p").unwrap();
        mark.observed = before.observed;
        // Upgraded: the device board reads the card itself, redacted.
        let device = board(complete.clone(), shown);
        assert_eq!(Activity::read(&device).wake_reason(&mark), None);
        let mut after = board(complete, raw);
        after[QUIET_SAMPLE] = owner_sample(&after);
        assert_eq!(Activity::read(&after).wake_reason(&mark), None);
    }

    /// A snooze saved before baselines left external cards out holds their
    /// events. It does not wake because the external-free sample lacks them,
    /// and the operator's read takes them out of its baseline.
    #[test]
    fn an_older_snooze_holding_external_cards_neither_wakes_nor_keeps_them() {
        let card = |id: &str, from: &str| {
            json!({"type": "decision", "id": id, "project_id": "p", "host": "h",
                   "entry": {"kind": "human_request", "request_id": id, "from_session_id": from}})
        };
        let board = json!({
            "generated_at": "2026-12-14T00:00:00Z",
            "decision_hosts": [{"alias": "h", "covers": ["questions", "waiting agents", "review items"]}],
            "lanes": {"needs_you": {"groups": [{"items": [
                card("a", "sess"), card("x", "external:p1:e1"),
            ]}]}},
        });
        let activity = Activity::read(&board);
        // As saved before: the baseline is the full sample.
        let mut older = activity.snooze("p").unwrap();
        older.baseline = activity.projects["p"].clone();
        older.quiet = false;
        older.observed = activity.observed;
        let mut eager = older.clone();
        eager.quiet = true;
        assert_eq!(activity.wake_reason(&eager), Some("your_turn"), "the case");
        assert_eq!(activity.wake_reason(&older), None);
        assert!(activity.settle_quiet(&mut older, true));
        assert!(older.quiet);
        assert_eq!(
            serde_json::to_value(&older.baseline).unwrap(),
            serde_json::to_value(&activity.quiet["p"]).unwrap()
        );
        assert_eq!(activity.wake_reason(&older), None);
        assert!(!activity.settle_quiet(&mut older, true), "settled once");
    }

    /// An upgraded baseline may hold hashes this read cannot map to a card
    /// it shows (a card gone since, an external card's that left the
    /// board): they are kept, so the settled snooze wakes on their removal,
    /// as main's baseline (which held every card) does. A baseline naming a
    /// host this read lacks waits.
    #[test]
    fn unmapped_old_hashes_are_kept_and_wake_as_removals_as_on_main() {
        let card = |id: &str, host: &str| {
            json!({"type": "decision", "id": id, "project_id": "p", "host": host,
                   "entry": {"kind": "human_request", "request_id": id, "from_session_id": "sess"}})
        };
        let board = |items: Vec<Value>| {
            json!({
                "generated_at": "2026-12-14T00:00:00Z",
                "decision_hosts": [{"alias": "h", "covers": ["questions", "waiting agents", "review items"]}],
                "lanes": {"needs_you": {"groups": [{"items": items}]}},
            })
        };
        let activity = Activity::read(&board(vec![card("a", "h")]));
        let mut older = activity.snooze("p").unwrap();
        older.baseline = activity.projects["p"].clone();
        // An external card's hash (it has since left the board), unknown to
        // this read's samples.
        older
            .baseline
            .hosts
            .get_mut("h")
            .unwrap()
            .turn
            .insert("gone-external-hash".into());
        older.quiet = false;
        older.observed = activity.observed;
        let mut kept = older.clone();
        kept.quiet = true;
        assert_eq!(
            activity.wake_reason(&kept),
            Some("your_turn"),
            "kept, the hash reads as a removal"
        );
        assert!(activity.settle_quiet(&mut older, true));
        assert!(older.baseline.hosts["h"]
            .turn
            .contains("gone-external-hash"));
        assert_eq!(activity.wake_reason(&older), Some("your_turn"));

        // A host this read does not have stays unsettled; the host it reads
        // in full settles alone.
        let mut elsewhere = activity.snooze("p").unwrap();
        elsewhere.baseline = activity.projects["p"].clone();
        let mut other = HostSample::default();
        other.turn.insert("on-another-host".into());
        elsewhere.baseline.hosts.insert("other".into(), other);
        elsewhere.quiet = false;
        elsewhere.observed = activity.observed;
        assert!(activity.settle_quiet(&mut elsewhere, true));
        assert!(!elsewhere.quiet);
        assert!(elsewhere.settled.contains("h"));
        assert!(!elsewhere.settled.contains("other"));
        assert!(elsewhere.baseline.hosts["other"]
            .turn
            .contains("on-another-host"));

        // A host read in full that has no card for the project any more
        // settles: its old hashes stay, and their removal wakes it.
        let read = Activity::read(&json!({
            "generated_at": "2026-12-14T00:00:00Z",
            "decision_hosts": [
                {"alias": "h", "covers": ["questions", "waiting agents", "review items"]},
                {"alias": "empty", "covers": ["questions", "waiting agents", "review items"]},
            ],
            "lanes": {"needs_you": {"groups": [{"items": [card("a", "h")]}]}},
        }));
        let mut emptied = read.snooze("p").unwrap();
        emptied.baseline = read.projects["p"].clone();
        let mut gone = HostSample::default();
        gone.turn.insert("left-this-host".into());
        emptied.baseline.hosts.insert("empty".into(), gone);
        emptied.quiet = false;
        emptied.observed = read.observed;
        assert!(read.settle_quiet(&mut emptied, true));
        assert!(emptied.baseline.hosts["empty"]
            .turn
            .contains("left-this-host"));
        assert_eq!(read.wake_reason(&emptied), Some("your_turn"));
    }
}
