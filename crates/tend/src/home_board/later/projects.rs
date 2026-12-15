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
    /// before that may still hold some: it wakes only on additions until the
    /// operator's next read takes them out ([`Activity::settle_quiet`]).
    #[serde(default)]
    quiet: bool,
    /// The keyed events [`Activity::rekey`] moved this baseline's events to
    /// (each an ordinary card's), over every read so far, while `quiet` is
    /// false: once every event the baseline holds is one of them, it holds
    /// no external card and is compared whole.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    moved: BTreeSet<String>,
    /// Per host, the decision sources (questions, waiting agents, review
    /// items) the board it was set on had not read ([`Activity::sources`]:
    /// not covered, or a reported error naming the source, or the whole
    /// read failing): the baseline may lack cards of them. While a source
    /// is unknown, and on the read that first reads it, that host's cards
    /// of it for the project from no later than the snooze join the
    /// baseline without a wake ([`Activity::adopt`]); any other card shown
    /// there wakes it, as on any host.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    unknown_sources: BTreeMap<String, BTreeSet<String>>,
    /// The project's units that were left out when the snooze was set (an
    /// agent of theirs on a failed host, [`super::UNREAD_FIELD`]), by card
    /// id, with the host their event groups by (it may be a host that was
    /// read): the first read that has one takes its event alone into the
    /// baseline, without a wake.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    unread: BTreeMap<String, String>,
    /// When the snooze was set (the board's time then; `observed` moves on
    /// with later reads). A card [`Activity::adopt`] takes in must be
    /// known to be from no later than this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    set_at: Option<i64>,
}

/// An ordinary card's snooze event, where it groups: what
/// [`Activity::adopt`] takes into a baseline for a unit left out before.
#[derive(Clone, Deserialize, Serialize)]
struct CardEvent {
    project: String,
    host: String,
    fyi: bool,
    event: String,
}

/// The board field carrying the operator's board's own snooze sample
/// ([`owner_sample`]); read and removed by the projection.
pub(super) const QUIET_SAMPLE: &str = "snooze_sample";

/// The sample a board gives snoozes, without external cards, and the hosts
/// whose decisions it saw only in part.
#[derive(Default, Deserialize, Serialize)]
struct QuietSample {
    projects: HashMap<String, Sample>,
    partial: HashSet<String>,
    /// The hosts whose decisions it read in full.
    #[serde(default)]
    read: HashSet<String>,
    #[serde(default)]
    sources: HashMap<String, BTreeSet<String>>,
    #[serde(default)]
    event_sources: HashMap<String, String>,
    #[serde(default)]
    event_times: HashMap<String, i64>,
    #[serde(default)]
    unread_hosts: HashMap<String, HashSet<String>>,
    #[serde(default)]
    unread: HashMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    cards: HashMap<String, CardEvent>,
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
    crate::collaboration::redact::redact_value(&mut owner);
    let activity = Activity::read(&owner);
    serde_json::to_value(QuietSample {
        projects: activity.quiet,
        partial: activity.partial,
        read: activity.read,
        sources: activity.sources,
        event_sources: activity.event_sources,
        event_times: activity.event_times,
        unread_hosts: activity.unread_hosts,
        unread: activity.unread,
        cards: activity.cards,
    })
    .unwrap_or_default()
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
    /// Per listed decision host, the sources this read read: covered, with
    /// no reported error naming them or the whole read. Only these are
    /// taken into a snooze's baseline ([`Self::adopt`]).
    sources: HashMap<String, BTreeSet<String>>,
    /// The source of each ordinary card's event ([`card_source`]).
    event_sources: HashMap<String, String>,
    /// The latest moment each ordinary card's event shows ([`card_time`]),
    /// in Unix seconds: a card without one is never taken in.
    event_times: HashMap<String, i64>,
    /// The events, current and as a baseline saved before cards carried
    /// keys holds them, of the external participants' cards this board
    /// shows: all [`Activity::settle_quiet`] may drop from such a baseline.
    external_events: HashSet<String>,
    /// Per project, the hosts a unit of it left out for a failed read
    /// ([`super::UNREAD_FIELD`]) groups by: that project's part there is
    /// read in part (no removal there is evidence), no other project's.
    unread_hosts: HashMap<String, HashSet<String>>,
    /// Per project, the units left out for a failed read
    /// ([`super::UNREAD_FIELD`]), by card id, with their event's host.
    unread: HashMap<String, BTreeMap<String, String>>,
    /// Every ordinary card's event, by card id.
    cards: HashMap<String, CardEvent>,
    /// For each ordinary card that carries keys, the event a baseline saved
    /// before cards carried keys holds for it (taken from the card as this
    /// board shows it), and its keyed event now ([`Activity::rekey`]).
    legacy: HashMap<String, String>,
    observed: OffsetDateTime,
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

/// The decision sources a board's queue read covers, as `covers` names them.
const SOURCES: [&str; 3] = ["questions", "waiting agents", "review items"];

/// The source a reported read error names (`unavailable`), or `None` for an
/// error of the whole read (a failed queue read, an offline host, one a
/// paired device's board needs an update to read, anything unnamed).
fn note_source(note: &str) -> Option<&'static str> {
    if ["human requests", "questions", "older questions"]
        .iter()
        .any(|name| note.starts_with(name))
    {
        Some("questions")
    } else if note.starts_with("review items") {
        Some("review items")
    } else if note.starts_with("waiting agents") {
        Some("waiting agents")
    } else {
        None
    }
}

/// Per listed decision host, the sources the board read: covered, and no
/// reported error names them or the whole read. Positive evidence only.
fn sources_read(board: &Value) -> HashMap<String, BTreeSet<String>> {
    let mut out = HashMap::new();
    for host in board["decision_hosts"].as_array().into_iter().flatten() {
        let Some(alias) = str_of(host, "alias") else {
            continue;
        };
        let notes: Vec<Option<&str>> = host["unavailable"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(note_source)
            .collect();
        let read: BTreeSet<String> =
            if host["truncated"] == true || notes.iter().any(Option::is_none) {
                BTreeSet::new()
            } else {
                host["covers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter(|source| SOURCES.contains(source))
                    .filter(|source| !notes.contains(&Some(*source)))
                    .map(str::to_owned)
                    .collect()
            };
        out.insert(alias.to_owned(), read);
    }
    out
}

/// The latest moment a card shows, in Unix seconds: when it began waiting
/// or was asked, its last change and each update it lists; `None` when it
/// shows none.
fn card_time(card: &Value) -> Option<i64> {
    let entry = &card["entry"];
    let updates = entry["updates"].as_array().into_iter().flatten();
    [
        &card["since"],
        &card["last_change"],
        &entry["created_at"],
        &entry["since"],
    ]
    .into_iter()
    .chain(updates.map(|update| &update["at"]))
    .filter_map(|at| super::parse_time(at.as_str()))
    .map(OffsetDateTime::unix_timestamp)
    .max()
}

/// The decision source a card comes from: a unit's and a waiting agent's
/// from waiting agents, a review's from review items, any other from
/// questions.
fn card_source(card: &Value) -> &'static str {
    if card["type"] == "unit" {
        return "waiting agents";
    }
    match card["entry"]["kind"].as_str() {
        Some("review") => "review items",
        Some("agent_waiting") => "waiting agents",
        _ => "questions",
    }
}

/// A card a paired device never receives: the device board's own predicate
/// ([`crate::home_board::is_external_item`]), the store's `external` flag
/// included (a gone sender's reply-wake item about an external assignment
/// is sent by `tend:reply-wake` and flagged), not only the sender.
fn external_card(card: &Value) -> bool {
    crate::home_board::is_external_item(card)
}

/// A card's snooze event: keyed when the card carries keys (its updates
/// as stored too), and then also the event a baseline saved before keys
/// holds for it (its host's revision of the card as stored, with the
/// updates as this board shows them), when that differs.
/// The event a baseline saved before cards carried keys holds for a card:
/// its revision as stored, with its updates as this board shows them.
fn legacy_event(card: &Value) -> String {
    public_id(
        &json!([
            identity(card),
            legacy_revision(card),
            card["entry"]["updates"]
        ])
        .to_string(),
    )
}

fn card_event(card: &Value) -> (String, Option<String>) {
    let keys = super::card_keys(card);
    let updates = keys
        .and_then(|keys| keys.get("updates"))
        .unwrap_or(&card["entry"]["updates"]);
    let event =
        public_id(&json!([identity(card), super::shared_revision(card), updates]).to_string());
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
        self.unknown_sources.clear();
        self.unread.clear();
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
        let mut unread_hosts: HashMap<String, HashSet<String>> = HashMap::new();
        let mut event_sources = HashMap::new();
        let mut event_times = HashMap::new();
        let mut external_events = HashSet::new();
        let mut unread_cards: HashMap<String, BTreeMap<String, String>> = HashMap::new();
        let mut card_events = HashMap::new();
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
                // A unit whose revision a failed queue read changed (an
                // agent's host's waiting agents not listed) is no evidence
                // either way: left out, its host read only in part.
                if super::card_keys(card).is_some_and(|keys| keys[super::UNREAD_FIELD] == true) {
                    unread_hosts
                        .entry(project.to_owned())
                        .or_default()
                        .insert(host.to_owned());
                    // The project is still there (its revision says so,
                    // and it can be snoozed), its host unknown.
                    if let Some(id) = identity(card) {
                        unread_cards
                            .entry(project.to_owned())
                            .or_default()
                            .insert(public_id(id), host.to_owned());
                        projects
                            .entry(project.to_owned())
                            .or_default()
                            .hosts
                            .entry(host.to_owned())
                            .or_default()
                            .turn
                            .insert(format!("unknown:{}", public_id(id)));
                    }
                    continue;
                }
                let (event, shown) = card_event(card);
                let mut targets = vec![&mut projects];
                if external_card(card) {
                    external_events.insert(event.clone());
                    external_events.insert(legacy_event(card));
                } else {
                    event_sources.insert(event.clone(), card_source(card).to_owned());
                    if let Some(at) = card_time(card) {
                        event_times.insert(event.clone(), at);
                    }
                    if let Some(id) = identity(card) {
                        card_events.insert(
                            public_id(id),
                            CardEvent {
                                project: project.to_owned(),
                                host: host.to_owned(),
                                fyi: lane == "fyi",
                                event: event.clone(),
                            },
                        );
                    }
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
            .unwrap_or_else(|| QuietSample {
                projects: quiet,
                partial,
                read,
                sources: sources_read(board),
                event_sources,
                event_times,
                unread_hosts,
                unread: unread_cards,
                cards: card_events,
            });
        Self {
            projects,
            quiet: sample.projects,
            partial: sample.partial,
            read: sample.read,
            sources: sample.sources,
            event_sources: sample.event_sources,
            event_times: sample.event_times,
            external_events,
            unread_hosts: sample.unread_hosts,
            unread: sample.unread,
            cards: sample.cards,
            backlog_observed,
            scheduled_observed,
            card_projects,
            legacy,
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
            set_at: Some(self.observed.unix_timestamp()),
            quiet: true,
            moved: BTreeSet::new(),
            unknown_sources: self
                .sources
                .iter()
                .filter_map(|(host, read)| {
                    let missing: BTreeSet<String> = SOURCES
                        .iter()
                        .filter(|source| !read.contains(**source))
                        .map(|source| (*source).to_owned())
                        .collect();
                    (!missing.is_empty()).then(|| (host.clone(), missing))
                })
                .collect(),
            unread: self.unread.get(project).cloned().unwrap_or_default(),
            backlog_observed: self.backlog_observed.iter().cloned().collect(),
            scheduled_observed: self.scheduled_observed.iter().cloned().collect(),
            observed: self.observed,
            wake: None,
        })
    }

    /// A snooze saved before baselines left external cards out (main's
    /// baselines held every card): drop from its baseline only the events
    /// this read shows to be external participants' cards
    /// ([`Self::external_events`]). Any other event this read cannot map to
    /// an ordinary card's ([`Self::rekey`]) stays, so it counts as a
    /// removal and wakes the snooze as main would. Only once every host its
    /// baseline names is read in full here; until then it stays as it is
    /// (waking only on additions). Only the operator's read does this (a
    /// device's board shows no external card, so it can tell none apart);
    /// it is saved like any other change.
    pub(super) fn settle_quiet(&self, mark: &mut Snooze) -> bool {
        if mark.quiet || !mark.host_scoped {
            return false;
        }
        let empty = Sample::default();
        let quiet = self.quiet.get(&mark.project).unwrap_or(&empty);
        // Read in full: listed complete, or showing this project's cards,
        // and not partial. A complete host with none of them now settles.
        let unreadable = mark.baseline.hosts.iter().any(|(host, baseline)| {
            (!baseline.turn.is_empty() || !baseline.fyi.is_empty())
                && (self.partial_for(&mark.project, host)
                    || !(self.read.contains(host) || quiet.hosts.contains_key(host)))
        });
        if unreadable {
            return false;
        }
        for baseline in mark.baseline.hosts.values_mut() {
            baseline
                .turn
                .retain(|event| !self.external_events.contains(event));
            baseline
                .fyi
                .retain(|event| !self.external_events.contains(event));
        }
        mark.quiet = true;
        true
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
            }
        }
        changed
    }

    /// Whether `project`'s part on `host` was read only in part: the host's
    /// read was (cut, a source not covered or failing), or a unit of the
    /// project left out for a failed read groups by it. Another project's
    /// left-out unit never makes it so.
    fn partial_for(&self, project: &str, host: &str) -> bool {
        self.partial.contains(host)
            || self
                .unread_hosts
                .get(project)
                .is_some_and(|hosts| hosts.contains(host))
    }

    /// Whether this read shows `event` to be from no later than the
    /// snooze: a card with no moment, or an older snooze with none, never is.
    fn predates(&self, mark: &Snooze, event: &str) -> bool {
        mark.set_at
            .zip(self.event_times.get(event))
            .is_some_and(|(set, at)| *at <= set)
    }

    /// A snooze's board may have lacked a host's cards of a source it had
    /// not read ([`Snooze::unknown_sources`]): each card of the project
    /// this read shows there, of a source still unknown, that is from no
    /// later than the snooze joins the baseline; a source this read read is
    /// then known. Each unit left out then ([`Snooze::unread`]) that this
    /// read has, from no later than the snooze, has its event alone join
    /// it. Neither wakes the snooze. A card from after the snooze, or of
    /// unknown moment, is never taken in: it wakes the snooze, as main's
    /// rule does for any card added.
    pub(super) fn adopt(&self, mark: &mut Snooze) -> bool {
        if (mark.unknown_sources.is_empty() && mark.unread.is_empty())
            || self.observed < mark.observed
        {
            return false;
        }
        let empty = Sample::default();
        let current = self.quiet.get(&mark.project).unwrap_or(&empty);
        let before = (
            mark.unknown_sources.clone(),
            mark.unread.clone(),
            mark.baseline.clone(),
        );
        let mut adopted: Vec<(String, bool, String)> = Vec::new();
        for (host, unknown) in &mark.unknown_sources {
            let Some(now) = current.hosts.get(host) else {
                continue;
            };
            for (fyi, events) in [(false, &now.turn), (true, &now.fyi)] {
                for event in events {
                    let unknown_source = self
                        .event_sources
                        .get(event)
                        .is_some_and(|source| unknown.contains(source));
                    if unknown_source && self.predates(mark, event) {
                        adopted.push((host.clone(), fyi, event.clone()));
                    }
                }
            }
        }
        let project = mark.project.clone();
        let unread = std::mem::take(&mut mark.unread);
        for (id, host) in unread {
            if let Some(card) = self.cards.get(&id).filter(|card| card.project == project) {
                if self.predates(mark, &card.event) {
                    adopted.push((card.host.clone(), card.fyi, card.event.clone()));
                }
            } else if self.partial_for(&project, &host) {
                // Not read here: still left out (that part is then read in
                // part), or no longer shown.
                mark.unread.insert(id, host);
            }
        }
        for (host, fyi, event) in adopted {
            let sample = mark.baseline.hosts.entry(host).or_default();
            if fyi {
                sample.fyi.insert(event);
            } else {
                sample.turn.insert(event);
            }
        }
        mark.unknown_sources.retain(|host, unknown| {
            if let Some(read) = self.sources.get(host) {
                unknown.retain(|source| !read.contains(source));
            }
            !unknown.is_empty()
        });
        (
            mark.unknown_sources.clone(),
            mark.unread.clone(),
            mark.baseline.clone(),
        ) != before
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

    pub(super) fn wake_reason(&self, mark: &Snooze) -> Option<&'static str> {
        if !mark.host_scoped || self.observed < mark.observed {
            return None;
        }
        let empty = Sample::default();
        let current = self.quiet.get(&mark.project).unwrap_or(&empty);
        let blank = HostSample::default();
        for host in current.hosts.keys().chain(mark.baseline.hosts.keys()) {
            let before = mark.baseline.hosts.get(host).unwrap_or(&blank);
            let after = current.hosts.get(host).unwrap_or(&blank);
            // Missing rows aren't evidence of activity when coverage is
            // partial, nor against a baseline that may hold external cards:
            // a host's part of a snooze saved before baselines left them out
            // is compared whole once every event it holds was moved to an
            // ordinary card's keyed one, whatever another host's part holds.
            let migrated = !mark.quiet
                && (!before.turn.is_empty() || !before.fyi.is_empty())
                && before
                    .turn
                    .iter()
                    .chain(&before.fyi)
                    .all(|event| mark.moved.contains(event));
            // Main's rule: any card added wakes it; a card gone wakes it
            // only where the host's decisions were read whole (and, here,
            // no unit of this project there was left out for a failed read).
            let whole = (mark.quiet || migrated) && !self.partial_for(&mark.project, host);
            let changed = |old: &BTreeSet<String>, new: &BTreeSet<String>| {
                !new.is_subset(old) || (whole && new != old)
            };
            if changed(&before.turn, &after.turn) {
                return Some("your_turn");
            }
            if changed(&before.fyi, &after.fyi) {
                return Some("fyi");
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
    /// as main does. A paired device's read first maps A but neither
    /// settles nor drops B (it cannot tell an external card apart) and
    /// does not wake; the operator's read after it wakes.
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
        let step = |mark: &mut Snooze, operator: bool| {
            upgraded.rekey(mark);
            if operator {
                upgraded.settle_quiet(mark);
            }
            upgraded.adopt(mark);
            upgraded.wake_reason(mark)
        };
        let mut operator_first = saved.clone();
        assert_eq!(step(&mut operator_first, true), Some("your_turn"));
        let mut device_first = saved.clone();
        assert_eq!(step(&mut device_first, false), None);
        assert!(!device_first.quiet);
        assert_eq!(device_first.baseline.hosts["h"].turn.len(), 2);
        assert_eq!(step(&mut device_first, true), Some("your_turn"));
        // Nothing gone: neither read wakes it.
        let whole = Activity::read(&board(vec![keyed("a"), keyed("b")]));
        let mut kept = saved;
        whole.rekey(&mut kept);
        whole.settle_quiet(&mut kept);
        assert_eq!(whole.wake_reason(&kept), None);
    }

    /// A card's moment is the latest it shows; none, no moment.
    #[test]
    fn a_cards_moment_is_the_latest_it_shows() {
        let card = json!({"since": "2026-12-14T00:00:00Z",
            "entry": {"created_at": "2026-12-14T00:01:00Z",
                      "updates": [{"at": "2026-12-14T00:03:00Z"}]}});
        let at = |text: &str| {
            OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
                .unwrap()
                .unix_timestamp()
        };
        assert_eq!(card_time(&card), Some(at("2026-12-14T00:03:00Z")));
        let unit = json!({"type": "unit", "since": "2026-12-14T00:00:00Z",
            "last_change": "2026-12-14T00:02:00Z"});
        assert_eq!(card_time(&unit), Some(at("2026-12-14T00:02:00Z")));
        assert_eq!(
            card_time(&json!({"entry": {"kind": "human_request"}})),
            None
        );
    }

    /// A source counts as read only on positive evidence: covered, with no
    /// reported error naming it or the whole read, on a page not cut.
    #[test]
    fn a_source_is_read_only_when_covered_and_not_failing() {
        let all = json!(["questions", "waiting agents", "review items"]);
        let board = json!({"decision_hosts": [
            {"alias": "whole", "covers": all},
            {"alias": "human", "covers": all, "unavailable": ["human requests: x"]},
            {"alias": "older", "covers": ["questions", "waiting agents"],
                "unavailable": ["review items: not read over Fleet"]},
            {"alias": "unnamed", "covers": all, "unavailable": ["decision queue: x"]},
            {"alias": "cut", "covers": all, "truncated": true},
            {"alias": "failed", "covers": [], "unavailable": ["host is offline"]},
        ]});
        let read = sources_read(&board);
        let names = |host: &str| read[host].iter().map(String::as_str).collect::<Vec<_>>();
        assert_eq!(
            names("whole"),
            ["questions", "review items", "waiting agents"]
        );
        assert_eq!(names("human"), ["review items", "waiting agents"]);
        assert_eq!(names("older"), ["questions", "waiting agents"]);
        assert!(names("unnamed").is_empty());
        assert!(names("cut").is_empty());
        assert!(names("failed").is_empty());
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
                super::super::record_wakes(&mut marks, &Activity::read(read), now, true);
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
        assert!(activity.settle_quiet(&mut older));
        assert!(older.quiet);
        assert_eq!(
            serde_json::to_value(&older.baseline).unwrap(),
            serde_json::to_value(&activity.quiet["p"]).unwrap()
        );
        assert_eq!(activity.wake_reason(&older), None);
        assert!(!activity.settle_quiet(&mut older), "settled once");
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
        assert!(activity.settle_quiet(&mut older));
        assert!(older.baseline.hosts["h"]
            .turn
            .contains("gone-external-hash"));
        assert_eq!(activity.wake_reason(&older), Some("your_turn"));

        // A baseline naming a host this read does not have stays unsettled.
        let mut elsewhere = activity.snooze("p").unwrap();
        elsewhere.baseline = activity.projects["p"].clone();
        let mut other = HostSample::default();
        other.turn.insert("on-another-host".into());
        elsewhere.baseline.hosts.insert("other".into(), other);
        elsewhere.quiet = false;
        elsewhere.observed = activity.observed;
        assert!(!activity.settle_quiet(&mut elsewhere));
        assert!(!elsewhere.quiet);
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
        assert!(read.settle_quiet(&mut emptied));
        assert!(emptied.baseline.hosts["empty"]
            .turn
            .contains("left-this-host"));
        assert_eq!(read.wake_reason(&emptied), Some("your_turn"));
    }
}
