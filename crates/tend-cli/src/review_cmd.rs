//! `tend review` — explicit review items: claims that a result needs review,
//! kept visible until someone records a disposition.
//!
//! tend never creates an item from what it observes (a turn stopping, a
//! process exiting, a branch merging). Actors are declared, not
//! authenticated: `accept` records that someone said they accepted the
//! result, not that a person understood it.

use anyhow::{bail, Context, Result};
use std::fmt::Write as _;
use tend::collaboration::fyi::Attention;
use tend::collaboration::subject_check::{
    CloseItem, CloseOutcome, GoneCause as SubjectGoneCause, CLOSE_UNANSWERABLE_CAPABILITY,
    CLOSE_UNANSWERABLE_OFF, DECISION_ON_HOST_CAPABILITY, SUBJECT_CHECK_CAPABILITY,
};
use tend::collaboration::system_asks::{
    SystemAskCleanup, SystemAskCloseReason, SystemAskKind, SYSTEM_ASK_CLEANUP_CAPABILITY,
};
use tend::decision::{Decision, Evidence, REVIEW_DECISION_CAPABILITY};
use tend::decision_queue::{
    DecidedItem, DecisionHistory, HumanRequestEntry, PendingItem, PendingQueue,
    DECISION_QUEUE_CAPABILITY,
};
use tend::ipc::Client;
use tend::review::{
    ActorKind, DispositionKind, NewReview, ReviewActor, ReviewItem, ReviewQuery, ReviewTarget,
    REVIEW_CAPABILITY,
};
use time::OffsetDateTime;

mod ageing;
mod backlog;

#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum Actor {
    User,
    Agent,
}

impl From<Actor> for ActorKind {
    fn from(actor: Actor) -> Self {
        match actor {
            Actor::User => Self::User,
            Actor::Agent => Self::Agent,
        }
    }
}

#[derive(Debug, clap::Args)]
struct DisposeArgs {
    /// Review item id (`rv_…`), as `tend review list` prints it.
    id: String,
    /// One line on why, kept with the disposition.
    #[arg(long)]
    note: Option<String>,
    /// Who is declaring this disposition.
    #[arg(long = "as", value_enum, default_value_t = Actor::User)]
    actor: Actor,
    /// Display label for the declaring actor.
    #[arg(long)]
    label: Option<String>,
    #[arg(long)]
    json: bool,
}

/// Structured decision context for a review item (`review_decision_v1`).
#[derive(Debug, Default, clap::Args)]
pub(crate) struct DecisionArgs {
    /// Decision deadline as an RFC 3339 timestamp.
    #[arg(long, value_name = "TIMESTAMP")]
    pub deadline: Option<String>,
    /// The decision the person is asked to make.
    #[arg(long, value_name = "TEXT")]
    pub decision_needed: Option<String>,
    /// One choice on offer; repeat for each.
    #[arg(long = "option", value_name = "TEXT")]
    pub options: Vec<String>,
    /// What you would do, and why.
    #[arg(long, value_name = "TEXT")]
    pub recommend: Option<String>,
    /// Evidence: commit:SHA, pr:URL, diff:RANGE, test:CMD, test-pass:CMD,
    /// test-fail:CMD or path:PATH. Repeat for each.
    #[arg(long, value_name = "KIND:VALUE")]
    pub evidence: Vec<String>,
    /// Git checkout that commit: and diff: evidence lives in. Defaults to
    /// the current directory's checkout when it has one.
    #[arg(long, value_name = "DIR")]
    pub repo: Option<std::path::PathBuf>,
}

impl DecisionArgs {
    /// `None` when no decision flag was given.
    pub(crate) fn build(self) -> Result<Option<Decision>> {
        let needs_repo = self
            .evidence
            .iter()
            .any(|spec| spec.starts_with("commit:") || spec.starts_with("diff:"));
        let repo = match self.repo {
            Some(repo) => Some(
                std::path::absolute(&repo)
                    .with_context(|| format!("resolving --repo {}", repo.display()))?,
            ),
            None if needs_repo => current_checkout(),
            None => None,
        };
        let repo = repo.map(|repo| repo.to_string_lossy().into_owned());
        let evidence = self
            .evidence
            .iter()
            .map(|spec| Evidence::parse(spec, repo.as_deref()).map_err(anyhow::Error::msg))
            .collect::<Result<Vec<_>>>()?;
        let deadline = self
            .deadline
            .map(|at| {
                time::OffsetDateTime::parse(&at, &time::format_description::well_known::Rfc3339)
            })
            .transpose()
            .context("invalid decision deadline")?;
        let decision = Decision {
            deadline,
            needed: self.decision_needed,
            options: self.options,
            recommendation: self.recommend,
            evidence,
        };
        decision.validate().map_err(anyhow::Error::msg)?;
        Ok(decision.into_option())
    }
}

/// The result record `tend work done` files: what was done, and what the
/// person needs to decide about it.
#[derive(Debug, Default, clap::Args)]
pub(crate) struct ResultRecordArgs {
    /// One paragraph on what you finished. Files a review item for the
    /// person; every other record flag needs it.
    #[arg(long, value_name = "TEXT")]
    pub summary: Option<String>,
    /// A commit that holds the result (same as --evidence commit:SHA).
    #[arg(long = "commit", value_name = "SHA")]
    pub commits: Vec<String>,
    #[command(flatten)]
    pub decision: DecisionArgs,
}

impl ResultRecordArgs {
    fn is_empty(&self) -> bool {
        let d = &self.decision;
        self.summary.is_none()
            && self.commits.is_empty()
            && d.deadline.is_none()
            && d.decision_needed.is_none()
            && d.options.is_empty()
            && d.recommend.is_none()
            && d.evidence.is_empty()
            && d.repo.is_none()
    }

    /// The review item for one completed pipeline alias, or `None` when no
    /// record flag was given. Keyed by alias and generation, so reporting
    /// the same completion again returns the same item.
    pub(crate) fn into_review(
        self,
        identity: &tend::work::WorkIdentity,
        alias: &str,
        generation: u64,
    ) -> Result<Option<NewReview>> {
        if self.is_empty() {
            return Ok(None);
        }
        let Some(summary) = self.summary else {
            bail!("a result record needs --summary");
        };
        let mut decision = self.decision;
        let commits = self.commits.into_iter().map(|sha| format!("commit:{sha}"));
        decision.evidence.splice(0..0, commits);
        Ok(Some(NewReview {
            target: ReviewTarget::Work {
                workspace: identity.workspace_id.clone(),
                work: identity.work_id.clone(),
                alias: Some(alias.to_owned()),
                pipeline_generation: Some(generation),
            },
            summary,
            anchor: None,
            idempotency_key: Some(result_key(
                &identity.workspace_id,
                &identity.work_id,
                alias,
                generation,
            )),
            requested_by: ReviewActor {
                kind: ActorKind::Agent,
                label: Some(alias.to_owned()),
            },
            decision: decision.build()?,
        }))
    }
}

/// A bounded idempotency key for a completion: `work-done:` and a digest
/// of the JSON tuple, so no component can shift into another (names may
/// contain `/`) and long Work names stay within the key limit.
pub(crate) fn result_key(workspace: &str, work: &str, alias: &str, generation: u64) -> String {
    use sha2::Digest as _;
    let tuple = serde_json::to_string(&(workspace, work, alias, generation)).unwrap_or_default();
    let digest = sha2::Sha256::digest(tuple.as_bytes());
    let mut key = String::from("work-done:");
    for byte in &digest[..16] {
        let _ = write!(key, "{byte:02x}");
    }
    key
}

/// File `review` after checking the daemon serves what it carries.
pub(crate) async fn file(client: &Client, review: &NewReview) -> Result<ReviewItem> {
    require_filing(client, review).await?;
    Ok(client.review_create(review).await?)
}

/// Refuse before sending when the daemon cannot store `review` as given.
pub(crate) async fn require_filing(client: &Client, review: &NewReview) -> Result<()> {
    require_capability(client).await?;
    if review.decision.is_some() {
        require_decision_capability(client).await?;
    }
    Ok(())
}

/// Top of the git checkout holding the current directory, if any.
fn current_checkout() -> Option<std::path::PathBuf> {
    checkout_of(std::path::Path::new("."))
}

/// Top of the git checkout holding `dir`, if any.
pub(crate) fn checkout_of(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let top = String::from_utf8(output.stdout).ok()?;
    let top = top.trim();
    (output.status.success() && !top.is_empty()).then(|| top.into())
}

/// Refuse decision fields a daemon would reject as unknown, with the fix.
pub(crate) async fn require_decision_capability(client: &Client) -> Result<()> {
    let hello = client
        .hello(std::time::Duration::from_secs(3))
        .await
        .context("asking tendd what it supports")?;
    if !hello
        .capabilities
        .iter()
        .any(|c| c == REVIEW_DECISION_CAPABILITY)
    {
        bail!("this tendd does not store decision fields ({REVIEW_DECISION_CAPABILITY}); restart it with the same tend build");
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum LaterWhen {
    #[value(name = "1h")]
    Hour,
    Tomorrow,
    Change,
    Clear,
}

#[derive(Debug, clap::Subcommand)]
#[allow(clippy::large_enum_variant)] // parsed once per invocation
enum Action {
    /// Ask for review of one result. Exactly one target: --session, --work
    /// or --request.
    Request {
        /// What to inspect, in your words.
        #[arg(long)]
        summary: String,
        /// An agent session id (for agents without Work).
        #[arg(long, conflicts_with_all = ["work", "request"])]
        session: Option<String>,
        /// Provider of --session (claude, codex, …).
        #[arg(long, requires = "session")]
        provider: Option<String>,
        /// A Work, as WORKSPACE/WORK.
        #[arg(long, conflicts_with_all = ["session", "request"])]
        work: Option<String>,
        /// Pipeline alias within --work.
        #[arg(long, requires = "work")]
        alias: Option<String>,
        /// A collaboration request id whose result needs review.
        #[arg(long, conflicts_with_all = ["session", "work"])]
        request: Option<String>,
        /// Pointer to the evidence (commit, log path, locator). Recorded,
        /// never opened.
        #[arg(long)]
        anchor: Option<String>,
        /// Retry key: the same key returns the same item instead of a new one.
        #[arg(long)]
        key: Option<String>,
        #[command(flatten)]
        decision: DecisionArgs,
        /// Who is asking.
        #[arg(long = "as", value_enum, default_value_t = Actor::User)]
        actor: Actor,
        /// Display label for the asking actor.
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Open review items, newest first.
    List {
        /// Include accepted, returned and withdrawn items.
        #[arg(long)]
        all: bool,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Skip this many items (continue a listing that had more).
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// Oldest first, which is where the status-line age comes from.
        #[arg(long)]
        oldest: bool,
        #[arg(long)]
        json: bool,
    },
    /// Everything waiting on you, in one list: agents' questions, agents
    /// blocked in their pane, open review items, then the items tend opened
    /// itself (peer recovery, replies for a gone sender), oldest first in
    /// each.
    Queue(QueueArgs),
    /// What in that list has waited a week or more, by age (7-14, 14-30 and
    /// 30+ days) and by what moves it: approvals, questions, results, FYIs,
    /// questions nobody can answer, and tend's own items cleanup would
    /// close. Each group comes with its next command. Changes nothing, and
    /// never treats an item as closable for its age.
    Aging(ageing::AgeingArgs),
    /// Read-only triage of what has sat too long: open review results and
    /// requests a recipient claimed but never answered, oldest first, each
    /// with its id, age, the commands that act on it and, where this host
    /// can tell, a missing-recipient signal. Bounded and body-free; changes
    /// nothing.
    Backlog(backlog::BacklogArgs),
    /// What was decided: review dispositions, answered human requests and
    /// the items tend closed itself, newest first, with their notes,
    /// answers and reasons.
    History {
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        json: bool,
        /// With --json, also list the items tend closed itself
        /// (`"kind": "closed_by_tend"`). The text listing always shows them.
        #[arg(long)]
        closures: bool,
    },
    /// Close the items tend opened itself (peer recovery, replies for a gone
    /// sender) that can no longer matter: duplicates about the same session
    /// are merged into one, and items whose original request finished or
    /// moved on, or whose condition is over a week old with nobody left to
    /// act on it, are closed with the reason recorded. tendd does the same
    /// every hour; this shows it now. Agents' own questions are never
    /// touched. Prints what it would close; --apply closes it.
    ///
    /// Also lists the questions nobody can answer any more (their asker or
    /// subject established gone), which are never closed for age;
    /// --questions --apply closes exactly the ones listed, each with the
    /// reply Dismiss sends, when `[review] close_unanswerable` is on.
    Cleanup {
        /// Close them. Without it, nothing changes.
        #[arg(long)]
        apply: bool,
        /// With --apply, also close the unanswerable questions listed.
        /// Without --apply it only lists them, as a dry run always does.
        #[arg(long)]
        questions: bool,
        #[arg(long)]
        json: bool,
    },
    /// Keep one unanswerable question in your turn: it stays listed until
    /// its subject is seen alive and then gone again.
    Keep {
        /// The request id, as `tend review queue` prints it.
        id: String,
        /// The Fleet host the question is on, kept over Fleet under that
        /// host's rules. Only from your own terminal: an agent is refused.
        #[arg(long)]
        host: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Mark one FYI seen: it leaves your turn's FYI list on every device.
    /// Its sender is not woken. A decision is refused: answer it instead.
    Seen {
        /// The request id, as `tend review queue` prints it.
        id: String,
        /// The Fleet host the FYI is on. Only from your own terminal.
        #[arg(long)]
        host: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Close one question that can't be answered, as Close all would close
    /// it: its asker gets the declined reply, and it is recorded as closed
    /// by you. Only while it is folded and not kept.
    Close {
        /// The request id, as `tend review queue` prints it.
        id: String,
        /// The Fleet host the question is on, closed over Fleet under that
        /// host's rules. Only from your own terminal: an agent is refused.
        #[arg(long)]
        host: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Decline open questions on this host, whether or not their asker is
    /// still live, as the dashboard's Decline does: each asker gets the
    /// declined reply, recorded as yours. Prints what it would decline;
    /// changes nothing without --yes. Only from your own terminal: an agent
    /// is refused.
    Decline {
        /// Request ids, as `tend review queue` prints them. ID@GENERATION,
        /// as the preview prints it, declines it only if it has not changed
        /// since.
        #[arg(
            value_name = "ID[@GENERATION]",
            required_unless_present = "older_than",
            conflicts_with = "older_than"
        )]
        ids: Vec<String>,
        /// Every open question asked longer ago than this (7d, 12h, 30m).
        /// FYIs and tend's own items are left out.
        #[arg(long, value_name = "DUR", value_parser = crate::review_decline::parse_age)]
        older_than: Option<time::Duration>,
        /// What each asker reads. Default: that you declined it without
        /// answering and it should not wait for an answer.
        #[arg(long)]
        note: Option<String>,
        /// Decline them. Without it, nothing changes.
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        json: bool,
    },
    /// Preview Older questions by host and confirm the exact generations.
    CloseOlder {
        /// Print the preview without prompting or changing the queue.
        #[arg(long, conflicts_with = "confirm")]
        preview: bool,
        /// Confirm the eligible questions in a previously saved JSON preview.
        #[arg(long, value_name = "PREVIEW_FILE")]
        confirm: Option<std::path::PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// One review item in full, with the command that opens each piece of
    /// evidence (git in its recorded checkout, gh for a pull request).
    Show {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Triage specific card IDs or every currently listed card in a project/host group.
    Triage(crate::turn_batch::Args),
    /// Show Stale cards in Your turn and the decisions available for them.
    Stale {
        /// Preview dismissal of these exact ID@REVISION selections.
        #[arg(long, num_args = 1.., conflicts_with = "confirm", value_name = "ID@REVISION")]
        close: Vec<String>,
        /// Confirm the eligible cards in a previously saved signed JSON preview.
        #[arg(long, value_name = "PREVIEW_FILE")]
        confirm: Option<std::path::PathBuf>,
        /// Print the list, signed preview, or receipts as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Mark a question as waiting on you outside Tend, or return it now.
    Waiting {
        /// Request ID or full Home card ID (from status --all).
        id: String,
        /// Re-check instant, for example 2026-12-10T09:00:00+09:00.
        #[arg(long, required_unless_present = "clear", conflicts_with = "clear")]
        recheck: Option<String>,
        #[arg(long, requires = "recheck")]
        note: Option<String>,
        #[arg(long)]
        clear: bool,
    },
    /// Put a Your turn card aside, or bring it back.
    Later {
        /// Request ID, review ID, or the card ID shown in status --all.
        id: String,
        /// When the card should return.
        when: LaterWhen,
    },
    /// Record that the result was looked at and accepted.
    Accept {
        #[command(flatten)]
        args: DisposeArgs,
        /// Accept an incomplete task patch and allow a confirmed PR preview.
        #[arg(long)]
        without_complete_patch: bool,
    },
    /// Record that the result was sent back for more work.
    Return(DisposeArgs),
    /// Record that the item no longer needs review.
    Withdraw(DisposeArgs),
}

#[allow(clippy::too_many_lines)] // Direct dispatch for the review subcommands.
pub(crate) async fn run(args: Args, client: &Client) -> Result<()> {
    require_capability(client).await?;
    match args.action {
        Action::Triage(args) => crate::turn_batch::run(client, args).await,
        Action::Stale {
            close,
            confirm,
            json,
        } => stale(client, &close, confirm, json).await,
        Action::Later { id, when } => later(client, &id, when).await,
        Action::Request {
            summary,
            session,
            provider,
            work,
            alias,
            request,
            anchor,
            key,
            decision,
            actor,
            label,
            json,
        } => {
            let target = target(session, provider, work, alias, request)?;
            let decision = decision.build()?;
            if decision.is_some() {
                require_decision_capability(client).await?;
            }
            let item = client
                .review_create(&NewReview {
                    target,
                    summary,
                    anchor,
                    idempotency_key: key,
                    requested_by: ReviewActor {
                        kind: actor.into(),
                        label,
                    },
                    decision,
                })
                .await?;
            print_item(&item, json)
        }
        Action::List {
            all,
            limit,
            offset,
            oldest,
            json,
        } => {
            let page = client
                .review_list(&ReviewQuery {
                    open_only: !all,
                    oldest_first: oldest,
                    limit,
                    offset,
                })
                .await?;
            if json {
                println!("{}", serde_json::to_string(&page)?);
            } else {
                print!("{}", render_list(&page.items, OffsetDateTime::now_utc()));
                if page.has_more {
                    println!(
                        "… more: --offset {}{}",
                        offset + page.items.len(),
                        if oldest { " --oldest" } else { "" }
                    );
                }
            }
            Ok(())
        }
        Action::Waiting {
            id,
            recheck,
            note,
            clear: _,
        } => {
            let board = client.home_turn().await?;
            let (_, card) = find_card(&board, &id)?;
            let waiting = recheck
                .map(|date| {
                    time::OffsetDateTime::parse(
                        &date,
                        &time::format_description::well_known::Rfc3339,
                    )
                })
                .transpose()?
                .map(|recheck_at| tend::collaboration::outside::Plan { recheck_at, note });
            client
                .home_outside(&tend::collaboration::outside::Change {
                    authority: card["authority"]
                        .as_str()
                        .context("upgrade tendd to set waiting status")?
                        .into(),
                    generation: card["generation"]
                        .as_u64()
                        .context("the question has no generation")?,
                    waiting,
                })
                .await?;
            println!("Waiting status updated.");
            Ok(())
        }
        Action::Queue(args) => show_queue(client, args).await,
        Action::Aging(args) => ageing::run(client, args).await,
        Action::Backlog(args) => backlog::run(client, args).await,
        Action::History {
            limit,
            json,
            closures,
        } => history(client, limit, json, closures).await,
        Action::Cleanup {
            apply,
            questions,
            json,
        } => cleanup(client, apply, questions, json).await,
        Action::Keep { id, host, json } => match host {
            Some(host) => keep_on_host(client, &host, &id, json).await,
            None => keep(client, &id, json).await,
        },
        Action::Seen { id, host, json } => seen(client, host.as_deref(), &id, json).await,
        Action::Close { id, host, json } => close(client, host.as_deref(), &id, json).await,
        Action::Decline {
            ids,
            older_than,
            note,
            yes,
            json,
        } => {
            let selection = match older_than {
                Some(age) => crate::review_decline::Selection::OlderThan(age),
                None => crate::review_decline::Selection::Ids(ids),
            };
            crate::review_decline::run(client, selection, note.as_deref(), yes, json).await
        }
        Action::CloseOlder {
            preview,
            confirm,
            json,
        } => {
            close_older(
                client,
                preview,
                confirm,
                json,
                &tend::collaboration::older::Request::Preview { selection: None },
            )
            .await
        }
        Action::Show { id, json } => show(client, &id, json).await,
        Action::Accept {
            args,
            without_complete_patch,
        } => {
            let action = if without_complete_patch {
                tend::review::ReviewAction::AcceptWithoutCompletePatch
            } else {
                tend::review::ReviewAction::Accepted
            };
            dispose(client, action, args).await
        }
        Action::Return(a) => dispose(client, DispositionKind::Returned, a).await,
        Action::Withdraw(a) => dispose(client, DispositionKind::Withdrawn, a).await,
    }
}

async fn stale(
    client: &Client,
    close: &[String],
    confirm: Option<std::path::PathBuf>,
    json: bool,
) -> Result<()> {
    use tend::collaboration::older::Request;
    if close.is_empty() && confirm.is_none() {
        return crate::turn_batch::show_stale(&client.home_turn_details().await?, json);
    }
    let cards = if close.is_empty() {
        Vec::new()
    } else {
        crate::turn_batch::stale_close_selection(&client.home_turn().await?, close)?
    };
    close_older(
        client,
        false,
        confirm,
        json,
        &Request::PreviewStale { cards },
    )
    .await
}

/// Review by host before sending the exact generations back to Tend.
async fn close_older(
    client: &Client,
    preview_only: bool,
    confirm: Option<std::path::PathBuf>,
    json: bool,
    request: &tend::collaboration::older::Request,
) -> Result<()> {
    use std::io::{IsTerminal as _, Write as _};
    use tend::collaboration::older::{Outcome, Request, Status};

    let from_file = confirm.is_some();
    let preview: Outcome = match confirm {
        Some(path) => serde_json::from_reader(std::fs::File::open(path)?)?,
        None => client.home_older(request).await?,
    };
    if !from_file {
        emit_older(&preview, json)?;
    }
    let items = preview.eligible();
    if preview_only || items.is_empty() {
        return if from_file {
            emit_older(&preview, json)
        } else {
            Ok(())
        };
    }
    if !from_file {
        if json || !std::io::stdin().is_terminal() {
            return Ok(());
        }
        let label = if matches!(request, Request::PreviewStale { .. }) {
            "Stale"
        } else {
            "Older"
        };
        print!(
            "Close or mark reviewed {} {label} items? [y/N] ",
            items.len()
        );
        std::io::stdout().flush()?;
        let mut reply = String::new();
        std::io::stdin().read_line(&mut reply)?;
        if !matches!(reply.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            return Ok(());
        }
    }
    let confirmation = preview
        .confirmation
        .context("Older preview is missing its confirmation. Preview the items again.")?;
    let confirmed = client
        .home_older(&Request::Confirm {
            items,
            confirmation,
        })
        .await?;
    let mut hosts: std::collections::BTreeMap<_, Vec<_>> = confirmed
        .hosts
        .into_iter()
        .map(|host| ((host.host, host.node_id), host.items))
        .collect();
    for host in preview.hosts {
        hosts.entry((host.host, host.node_id)).or_default().extend(
            host.items
                .into_iter()
                .filter(|receipt| receipt.status == Status::Kept),
        );
    }
    let outcome = Outcome::new(
        hosts
            .into_iter()
            .map(
                |((host, node_id), items)| tend::collaboration::older::HostReceipt {
                    host,
                    node_id,
                    items,
                },
            )
            .collect(),
    );
    emit_older(&outcome, json)
}

fn emit_older(outcome: &tend::collaboration::older::Outcome, json: bool) -> Result<()> {
    use tend::collaboration::older::Status;
    if json {
        println!("{}", serde_json::to_string(outcome)?);
        return Ok(());
    }
    for host in &outcome.hosts {
        let mut categories = std::collections::BTreeMap::new();
        for receipt in &host.items {
            *categories.entry(receipt.item.kind).or_insert(0) += 1;
        }
        let counts = categories
            .into_iter()
            .map(|(kind, n)| format!("{} ({n})", kind.label()))
            .collect::<Vec<_>>();
        println!(
            "{} · {}",
            tend::fleet::sanitize_terminal_text(&host.host),
            counts.join(" · ")
        );
        for receipt in &host.items {
            let status = match receipt.status {
                Status::Eligible => "eligible",
                Status::Removed => "removed",
                Status::Kept => "kept",
                Status::Unconfirmed => "unconfirmed",
            };
            let detail = receipt
                .reason
                .as_deref()
                .or(receipt.title.as_deref())
                .unwrap_or("");
            let detail =
                tend::fleet::sanitize_terminal_text(detail).replace(['\n', '\r', '\t'], " ");
            let id = tend::fleet::sanitize_terminal_text(&receipt.item.id)
                .replace(['\n', '\r', '\t'], " ");
            println!("  {}  {id}  {status}  {detail}", receipt.item.kind.label());
        }
    }
    println!(
        "{} removed · {} kept · {} unconfirmed",
        outcome.removed, outcome.kept, outcome.unconfirmed
    );
    if let Some(hint) = live_asker_hint(outcome) {
        println!("{hint}");
    }
    Ok(())
}

/// Older keeps a question whose asker is still live; only the person can
/// close it then. Say how, so a kept list is not a dead end.
fn live_asker_hint(outcome: &tend::collaboration::older::Outcome) -> Option<String> {
    use tend::collaboration::older::{Status, ASKER_LIVE};
    let live: Vec<String> = outcome
        .hosts
        .iter()
        .flat_map(|host| &host.items)
        .filter(|receipt| {
            receipt.status == Status::Kept && receipt.reason.as_deref() == Some(ASKER_LIVE)
        })
        .map(|receipt| {
            tend::fleet::sanitize_terminal_text(&format!(
                "{}@{}",
                receipt.item.id, receipt.item.generation
            ))
            .replace(['\n', '\r', '\t'], " ")
        })
        .collect();
    if live.is_empty() {
        return None;
    }
    Some(format!(
        "{n} kept because the asker is still live. To close {them} anyway, decline {them} on {its} host \
         (the asker gets the declined reply):\n  tend review decline {ids}\n  \
         or every question older than an age: tend review decline --older-than 3d",
        n = live.len(),
        them = if live.len() == 1 { "it" } else { "them" },
        its = if live.len() == 1 { "its" } else { "their" },
        ids = live.join(" "),
    ))
}

/// Decided items, newest first, with tend's own closures from a daemon that
/// can list them (for `--json`, only with `--closures`).
async fn history(client: &Client, limit: usize, json: bool, closures: bool) -> Result<()> {
    require_queue_capability(client).await?;
    // JSON keeps the shape scripts already parse unless they ask.
    let wanted = closures || !json;
    let closures = wanted
        && client
            .hello(std::time::Duration::from_secs(3))
            .await
            .is_ok_and(|hello| {
                hello
                    .capabilities
                    .iter()
                    .any(|c| c == tend::decision_queue::DECISION_HISTORY_CLOSURES_CAPABILITY)
            });
    let history = client
        .decision_history_with(&tend::decision_queue::operator_origin(), limit, closures)
        .await?;
    if json {
        println!("{}", serde_json::to_string(&history)?);
    } else {
        print!("{}", render_history(&history, OffsetDateTime::now_utc()));
    }
    Ok(())
}

/// One item in full, then the command that opens each piece of evidence.
async fn show(client: &Client, id: &str, json: bool) -> Result<()> {
    let item = client.review_get(id).await?;
    print_item(&item, json)?;
    if !json {
        let evidence = crate::review_evidence::evidence_of(&item);
        print!("{}", crate::review_evidence::render_open(&evidence));
    }
    Ok(())
}

async fn require_capability(client: &Client) -> Result<()> {
    let hello = client
        .hello(std::time::Duration::from_secs(3))
        .await
        .context("asking tendd what it supports")?;
    if !hello.capabilities.iter().any(|c| c == REVIEW_CAPABILITY) {
        bail!("this tendd does not serve review items ({REVIEW_CAPABILITY}); restart it with the same tend build");
    }
    Ok(())
}

async fn require_queue_capability(client: &Client) -> Result<()> {
    if !queue_supported(client).await {
        bail!("this tendd does not serve the decision queue ({DECISION_QUEUE_CAPABILITY}); restart it with the same tend build");
    }
    Ok(())
}

/// Whether the daemon serves `decision_queue_v1`.
pub(crate) async fn queue_supported(client: &Client) -> bool {
    client
        .hello(std::time::Duration::from_secs(3))
        .await
        .is_ok_and(|hello| {
            hello
                .capabilities
                .iter()
                .any(|c| c == DECISION_QUEUE_CAPABILITY)
        })
}

pub(crate) fn first_line(text: &str) -> &str {
    text.lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim()
}

pub(crate) fn asker(entry: &HumanRequestEntry) -> String {
    let who = entry
        .from_alias
        .as_ref()
        .map_or_else(|| entry.from_pane.clone(), |alias| format!("@{alias}"));
    match (&entry.workspace_id, &entry.work_id) {
        (Some(workspace), Some(work)) => format!("{who} {workspace}/{work}"),
        _ => who,
    }
}

/// One line per human request: id, age, who asked, the question, and the
/// options with the recommendation when the request carries them.
pub(crate) fn render_human_request(entry: &HumanRequestEntry, now: OffsetDateTime) -> String {
    let mut line = format!(
        "{}  {:>4}  {}  {}",
        entry.request_id,
        crate::attend::humanize_since(entry.created_at, now),
        asker(entry),
        first_line(&entry.body),
    );
    if let Some(decision) = &entry.decision {
        if !decision.options.is_empty() {
            let _ = write!(line, "  [{}]", decision.options.join(" | "));
        }
        if let Some(recommendation) = &decision.recommendation {
            let _ = write!(line, " → {}", first_line(recommendation));
        }
    }
    line
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum TurnFilter {
    Questions,
    Approvals,
    Results,
}

pub(crate) fn turn_title() -> &'static str {
    use crate::onboarding::{Language, UiLanguage};
    match Language::Auto.resolve() {
        UiLanguage::En => "Your turn",
        UiLanguage::Ko => "내 차례",
    }
}

impl TurnFilter {
    pub(crate) fn label(self) -> &'static str {
        use crate::onboarding::{Language, UiLanguage};
        match (self, Language::Auto.resolve()) {
            (Self::Questions, UiLanguage::En) => "Questions",
            (Self::Questions, UiLanguage::Ko) => "질문",
            (Self::Approvals, UiLanguage::En) => "Approvals",
            (Self::Approvals, UiLanguage::Ko) => "승인",
            (Self::Results, UiLanguage::En) => "Results",
            (Self::Results, UiLanguage::Ko) => "결과",
        }
    }

    pub(crate) fn human(entry: &HumanRequestEntry) -> Self {
        if entry.action == Some(tend::collaboration::HumanAction::Approval) {
            Self::Approvals
        } else {
            Self::Questions
        }
    }

    pub(crate) fn waiting(has_approval: bool) -> Self {
        if has_approval {
            Self::Approvals
        } else {
            Self::Questions
        }
    }

    fn matches(self, item: &PendingItem) -> bool {
        self == match item {
            PendingItem::HumanRequest(entry) => Self::human(entry),
            PendingItem::AgentWaiting(agent) => Self::waiting(!agent.provider_approvals.is_empty()),
            PendingItem::Review(_) => Self::Results,
        } && !matches!(item, PendingItem::HumanRequest(entry)
            if entry.unanswerable.is_some() || entry.attention.is_some_and(Attention::is_fyi))
    }
}

#[derive(Debug, clap::Args)]
pub(crate) struct QueueArgs {
    #[arg(long, default_value_t = 50)]
    limit: usize,
    #[arg(long)]
    json: bool,
    /// Show only questions, approvals, or results.
    #[arg(long, value_enum)]
    filter: Option<TurnFilter>,
}

pub(crate) async fn show_queue(client: &Client, args: QueueArgs) -> Result<()> {
    require_queue_capability(client).await?;
    let fetch_limit = if args.filter.is_some() {
        tend::decision_queue::MAX_QUEUE_LIMIT
    } else {
        args.limit
    };
    let mut queue = client
        .decision_queue(&tend::decision_queue::operator_origin(), fetch_limit)
        .await?;
    if let Some(filter) = args.filter {
        queue.items.retain(|item| filter.matches(item));
        let limit = args.limit.clamp(1, tend::decision_queue::MAX_QUEUE_LIMIT);
        queue.truncated |= queue.items.len() > limit;
        queue.items.truncate(limit);
        queue.unanswerable_count = 0;
    }
    if args.json {
        println!("{}", serde_json::to_string(&queue)?);
    } else {
        println!("{}", turn_title());
        if let Some(filter) = args.filter {
            println!("{}", filter.label());
        }
        print!("{}", render_queue(&queue, OffsetDateTime::now_utc()));
        if args.filter.is_none() {
            print!("{}", ageing::hint(client, &queue, args.limit).await);
        }
    }
    Ok(())
}

/// The person said this question waits on something outside Tend, and
/// neither its re-check time nor its deadline has come.
fn waits_outside(entry: &HumanRequestEntry, now: OffsetDateTime) -> bool {
    entry
        .waiting_on_you
        .as_ref()
        .is_some_and(|plan| plan.recheck_at > now)
        && entry
            .decision
            .as_ref()
            .and_then(|decision| decision.deadline)
            .is_none_or(|due| due > now)
}

fn render_waiting_groups(
    out: &mut String,
    waiting: &[&PendingItem],
    fyi: &[&PendingItem],
    now: OffsetDateTime,
) {
    if !waiting.is_empty() {
        let _ = writeln!(out, "Waiting on you ({})", waiting.len());
        for item in waiting {
            if let PendingItem::HumanRequest(entry) = item {
                let mut line = render_human_request(entry, now);
                if let Some(date) = entry.waiting_on_you.as_ref().and_then(|plan| {
                    plan.recheck_at
                        .format(&time::format_description::well_known::Rfc3339)
                        .ok()
                }) {
                    let _ = write!(line, " · re-check {date}");
                }
                let _ = writeln!(out, "  {line}");
            }
        }
    }
    if !fyi.is_empty() {
        let _ = writeln!(
            out,
            "FYI ({}): not your turn; `tend review seen ID` clears one",
            fyi.len()
        );
        for item in fyi {
            if let PendingItem::HumanRequest(entry) = item {
                let _ = writeln!(out, "  i fyi     {}", render_human_request(entry, now));
            }
        }
    }
}

fn render_queue(queue: &PendingQueue, now: OffsetDateTime) -> String {
    let mut out = String::new();
    let folded = queue
        .items
        .iter()
        .filter(
            |item| matches!(item, PendingItem::HumanRequest(entry) if entry.unanswerable.is_some()),
        )
        .count();
    let is_fyi = |item: &PendingItem| {
        matches!(item, PendingItem::HumanRequest(entry)
            if entry.unanswerable.is_none() && entry.attention.is_some_and(Attention::is_fyi))
    };
    let fyi: Vec<&PendingItem> = queue.items.iter().filter(|item| is_fyi(item)).collect();
    let is_waiting = |item: &PendingItem| {
        matches!(item, PendingItem::HumanRequest(q) if q.unanswerable.is_none() && !is_fyi(item)
            && waits_outside(q, now))
    };
    let waiting: Vec<_> = queue.items.iter().filter(|item| is_waiting(item)).collect();
    let live = queue.items.len() - folded - fyi.len() - waiting.len();
    if live == 0 {
        out.push_str("nothing is waiting on you\n");
    } else {
        let _ = writeln!(out, "{live} waiting on you:");
    }
    let mut group = false;
    for item in queue
        .items
        .iter()
        .filter(|item| !is_fyi(item) && !is_waiting(item))
    {
        match item {
            PendingItem::HumanRequest(entry) if entry.unanswerable.is_some() => {
                if !group {
                    group = true;
                    let _ = writeln!(
                        out,
                        "can't be answered ({}): subject gone; `tend review cleanup` lists them",
                        queue.unanswerable_count.max(folded),
                    );
                }
                let _ = writeln!(out, "  ✕ gone    {}", render_unanswerable(entry, now));
            }
            PendingItem::HumanRequest(entry) if entry.system => {
                let _ = writeln!(out, "  · tend    {}", render_human_request(entry, now));
            }
            PendingItem::HumanRequest(entry) => {
                let _ = writeln!(out, "  ? ask     {}", render_human_request(entry, now));
            }
            PendingItem::AgentWaiting(agent) => {
                let state = match agent.state {
                    tend::AgentState::Error => "error",
                    tend::AgentState::WaitingChoice => "choice",
                    tend::AgentState::WaitingInput => "input",
                    _ => "asked",
                };
                let _ = writeln!(
                    out,
                    "  ! agent   {}  {:>4}  {} {state}  {}",
                    agent.pane.as_deref().unwrap_or(&agent.session_id),
                    crate::attend::humanize_since(agent.since, now),
                    agent.agent_kind,
                    agent.message.as_deref().unwrap_or(""),
                );
            }
            PendingItem::Review(item) => {
                let what = item
                    .decision
                    .as_ref()
                    .and_then(|d| d.needed.as_deref())
                    .unwrap_or(&item.summary);
                // What tend checked comes before the agent's own words.
                let checked = item
                    .verification
                    .as_ref()
                    .map_or_else(String::new, |v| format!("[{}]  ", v.headline()));
                let _ = writeln!(
                    out,
                    "  ◇ review  {}  {:>4}  {}  {checked}{}",
                    item.id,
                    crate::attend::humanize_since(item.requested_at, now),
                    describe_target(&item.target),
                    first_line(what),
                );
            }
        }
    }
    render_waiting_groups(&mut out, &waiting, &fyi, now);
    if queue.truncated {
        out.push_str("… more than shown: --limit N\n");
    }
    for source in &queue.unavailable {
        let _ = writeln!(out, "unavailable: {source}");
    }
    out
}

/// What `tend review cleanup` reports: tend's own items as before, plus the
/// questions nobody can answer, and what `--questions --apply` did to them.
#[derive(Debug, serde::Serialize)]
struct CleanupReport {
    #[serde(flatten)]
    tend_items: SystemAskCleanup,
    /// Unanswerable questions, each with its episode, oldest first.
    questions: Vec<HumanRequestEntry>,
    /// All of them, even past what was read.
    unanswerable_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    questions_closed: Option<CloseOutcome>,
}

async fn cleanup(client: &Client, apply: bool, questions: bool, json: bool) -> Result<()> {
    let hello = client
        .hello(std::time::Duration::from_secs(3))
        .await
        .context("asking tendd what it supports")?;
    let has = |cap: &str| hello.capabilities.iter().any(|c| c == cap);
    if !has(SYSTEM_ASK_CLEANUP_CAPABILITY) {
        bail!("this tendd cannot clean up its own items ({SYSTEM_ASK_CLEANUP_CAPABILITY}); restart it with the same tend build");
    }
    let close_questions = questions && apply;
    if close_questions && !has(SUBJECT_CHECK_CAPABILITY) {
        bail!("this tendd does not judge questions' subjects ({SUBJECT_CHECK_CAPABILITY}); restart it with the same tend build");
    }
    if close_questions && !has(CLOSE_UNANSWERABLE_CAPABILITY) {
        bail!("{CLOSE_UNANSWERABLE_OFF}");
    }
    // The list is read first: --questions --apply closes exactly it.
    let (mut listed, mut unanswerable_count) = if has(SUBJECT_CHECK_CAPABILITY) {
        let queue = client
            .decision_queue(
                &tend::decision_queue::operator_origin(),
                tend::decision_queue::MAX_QUEUE_LIMIT,
            )
            .await?;
        (unanswerable_entries(&queue), queue.unanswerable_count)
    } else {
        (Vec::new(), 0)
    };
    let cleanup = client.system_ask_cleanup(apply).await?;
    // tend's own items it closes (or would) because their subject is gone
    // are listed once, there.
    let before = listed.len();
    listed.retain(|entry| {
        !cleanup
            .closed
            .iter()
            .any(|closed| closed.request_id == entry.request_id)
    });
    unanswerable_count = unanswerable_count.saturating_sub(before - listed.len());
    let questions_closed = if close_questions && !listed.is_empty() {
        let pairs: Vec<CloseItem> = listed
            .iter()
            .filter_map(|entry| {
                entry.unanswerable.as_ref().map(|u| CloseItem {
                    request_id: entry.request_id.clone(),
                    episode: u.episode.clone(),
                })
            })
            .collect();
        Some(client.decision_close_unanswerable(&pairs, "cli").await?)
    } else {
        None
    };
    let report = CleanupReport {
        tend_items: cleanup,
        questions: listed,
        unanswerable_count,
        questions_closed,
    };
    if json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        let now = OffsetDateTime::now_utc();
        print!("{}", render_cleanup(&report.tend_items, now));
        print!("{}", render_questions(&report, now));
    }
    Ok(())
}

/// The queue's unanswerable questions, in queue order.
fn unanswerable_entries(queue: &PendingQueue) -> Vec<HumanRequestEntry> {
    queue
        .items
        .iter()
        .filter_map(|item| match item {
            PendingItem::HumanRequest(entry) if entry.unanswerable.is_some() => Some(entry.clone()),
            _ => None,
        })
        .collect()
}

fn action_label(entry: &HumanRequestEntry) -> String {
    entry.action.map_or_else(
        || "question".to_owned(),
        |action| {
            serde_json::to_value(action)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| "question".into())
        },
    )
}

/// One line per unanswerable question: id, age, what it asks for, why
/// nobody can answer it and since when, and who asked.
fn render_unanswerable(entry: &HumanRequestEntry, now: OffsetDateTime) -> String {
    let Some(gone) = &entry.unanswerable else {
        return String::new();
    };
    let since = gone
        .since
        .format(&time::macros::format_description!("[year]-[month]-[day]"))
        .unwrap_or_default();
    let what = match &gone.pane {
        Some(pane) if gone.cause != SubjectGoneCause::Ended => {
            format!("{} {pane}", gone.cause.as_str())
        }
        _ => gone.cause.as_str().to_owned(),
    };
    format!(
        "{}  {:>4}  {}  {what} since {since}  ({})",
        entry.request_id,
        crate::attend::humanize_since(entry.created_at, now),
        action_label(entry),
        asker(entry),
    )
}

fn render_questions(report: &CleanupReport, now: OffsetDateTime) -> String {
    let mut out = String::new();
    if report.unanswerable_count == 0 {
        return out;
    }
    let n = report.unanswerable_count;
    let plural = if n == 1 { "question" } else { "questions" };
    if let Some(closed) = &report.questions_closed {
        let _ = writeln!(
                out,
                "closed {} of {n} {plural} that can't be answered (subject gone); each asker got the reply Dismiss sends",
                closed.closed.len(),
            );
        for skipped in &closed.skipped {
            let _ = writeln!(out, "  skipped {}: {}", skipped.request_id, skipped.reason);
        }
    } else {
        let _ = writeln!(
            out,
            "{n} {plural} can't be answered (subject gone); not closed:"
        );
        for entry in &report.questions {
            let _ = writeln!(out, "  {}", render_unanswerable(entry, now));
        }
        if report.questions.len() < n {
            let _ = writeln!(out, "  … and {} more", n - report.questions.len());
        }
        let _ = writeln!(
                out,
                "add --questions --apply to close these {} (each asker gets a declined reply), or `tend review keep <id>` to keep one",
                report.questions.len(),
            );
    }
    out
}

/// `tend review keep <id>`: keep the question through its current episode.
async fn seen(client: &Client, host: Option<&str>, id: &str, json: bool) -> Result<()> {
    crate::require_capability(client, tend::collaboration::fyi::FYI_CAPABILITY, "Seen").await?;
    let seen = match host {
        Some(host) => client.decision_seen_on_host(host, id).await?,
        None => client.decision_seen(id, "cli").await?,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&seen)?);
    } else if seen.replay {
        println!("{id} was already seen ({})", seen.seen.surface);
    } else {
        println!("seen  {id}");
    }
    Ok(())
}

pub(crate) fn find_card<'a>(
    board: &'a serde_json::Value,
    id: &str,
) -> Result<(&'a String, &'a serde_json::Value)> {
    let cards = board["cards"]
        .as_object()
        .context("tendd sent no Home cards")?;
    Ok(if let Some(found) = cards.get_key_value(id) {
        found
    } else {
        let mut matches = cards
            .iter()
            .filter(|(_, card)| card["request_id"] == id || card["review_id"] == id);
        let found = matches
            .next()
            .context("this card is no longer in the queue")?;
        if matches.next().is_some() {
            bail!("more than one host has that ID; use its full card ID from tend status --all");
        }
        found
    })
}

async fn later(client: &Client, id: &str, when: LaterWhen) -> Result<()> {
    let board = client
        .home_turn()
        .await
        .context("reading Your turn from tendd")?;
    let (id, card) = find_card(&board, id)?;
    let revision = card["revision"]
        .as_str()
        .context("tendd sent no card revision")?;
    let choice = match when {
        LaterWhen::Hour => Some("hour"),
        LaterWhen::Tomorrow => Some("tomorrow"),
        LaterWhen::Change => Some("until_change"),
        LaterWhen::Clear => None,
    };
    let tomorrow = if matches!(when, LaterWhen::Tomorrow) {
        let now =
            time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
        let date = now.date().next_day().context("invalid date")?;
        let at = date.with_time(time::macros::time!(9:00));
        let offset = time::UtcOffset::local_offset_at(at.assume_offset(now.offset()))
            .unwrap_or(now.offset());
        Some(
            at.assume_offset(offset)
                .format(&time::format_description::well_known::Rfc3339)?,
        )
    } else {
        None
    };
    client
        .home_later(id, revision, choice, tomorrow.as_deref())
        .await?;
    if choice.is_some() {
        println!("Put aside {id}");
    } else {
        println!("Returned {id}");
    }
    Ok(())
}

async fn keep(client: &Client, id: &str, json: bool) -> Result<()> {
    require_queue_capability(client).await?;
    let hello = client
        .hello(std::time::Duration::from_secs(3))
        .await
        .context("asking tendd what it supports")?;
    if !hello
        .capabilities
        .iter()
        .any(|c| c == SUBJECT_CHECK_CAPABILITY)
    {
        bail!("this tendd does not judge questions' subjects ({SUBJECT_CHECK_CAPABILITY}); restart it with the same tend build");
    }
    let queue = client
        .decision_queue(
            &tend::decision_queue::operator_origin(),
            tend::decision_queue::MAX_QUEUE_LIMIT,
        )
        .await?;
    let Some(episode) = unanswerable_entries(&queue)
        .into_iter()
        .find(|entry| entry.request_id == id)
        .and_then(|entry| entry.unanswerable.map(|u| u.episode))
    else {
        bail!("{id} is not listed as a question that can't be answered; nothing to keep");
    };
    let kept = client.decision_keep(id, &episode).await?;
    if json {
        println!("{}", serde_json::to_string(&kept)?);
    } else {
        println!(
            "kept {}: it stays in your turn until its subject comes back and goes again",
            kept.request_id
        );
    }
    Ok(())
}

/// Fail unless this tendd sends Keep and Close to other Fleet hosts.
async fn require_on_host(client: &Client) -> Result<()> {
    let hello = client
        .hello(std::time::Duration::from_secs(3))
        .await
        .context("asking tendd what it supports")?;
    if !hello
        .capabilities
        .iter()
        .any(|c| c == DECISION_ON_HOST_CAPABILITY)
    {
        bail!("this tendd cannot keep or close another host's questions ({DECISION_ON_HOST_CAPABILITY}); restart it with the same tend build");
    }
    Ok(())
}

/// `tend review keep <id> --host <h>`.
async fn keep_on_host(client: &Client, host: &str, id: &str, json: bool) -> Result<()> {
    require_on_host(client).await?;
    let kept = client.decision_keep_on_host(host, id, None).await?;
    if json {
        println!("{}", serde_json::to_string(&kept)?);
    } else {
        println!(
            "kept {} on {host}: it stays in your turn until its subject comes back and goes again",
            kept.request_id
        );
    }
    Ok(())
}

/// `tend review close <id> [--host <h>]`: exactly this one question.
async fn close(client: &Client, host: Option<&str>, id: &str, json: bool) -> Result<()> {
    let outcome = if let Some(host) = host {
        require_on_host(client).await?;
        client.decision_close_on_host(host, id, None).await?
    } else {
        close_here(client, id).await?
    };
    if json {
        println!("{}", serde_json::to_string(&outcome)?);
        return Ok(());
    }
    let place = host.map(|host| format!(" on {host}")).unwrap_or_default();
    if outcome.closed.iter().any(|closed| closed == id) {
        println!("closed {id}{place}: its asker gets the declined reply");
        return Ok(());
    }
    let reason = outcome
        .skipped
        .iter()
        .find(|skip| skip.request_id == id)
        .map_or("no reason given", |skip| skip.reason.as_str());
    bail!("{id}{place} was not closed: {reason}");
}

/// Close `id` on this host, in the episode the queue lists it in.
async fn close_here(client: &Client, id: &str) -> Result<CloseOutcome> {
    require_queue_capability(client).await?;
    let hello = client
        .hello(std::time::Duration::from_secs(3))
        .await
        .context("asking tendd what it supports")?;
    let has = |cap: &str| hello.capabilities.iter().any(|c| c == cap);
    if !has(SUBJECT_CHECK_CAPABILITY) {
        bail!("this tendd does not judge questions' subjects ({SUBJECT_CHECK_CAPABILITY}); restart it with the same tend build");
    }
    if !has(CLOSE_UNANSWERABLE_CAPABILITY) {
        bail!("{CLOSE_UNANSWERABLE_OFF}");
    }
    let queue = client
        .decision_queue(
            &tend::decision_queue::operator_origin(),
            tend::decision_queue::MAX_QUEUE_LIMIT,
        )
        .await?;
    let Some(episode) = unanswerable_entries(&queue)
        .into_iter()
        .find(|entry| entry.request_id == id)
        .and_then(|entry| entry.unanswerable.map(|u| u.episode))
    else {
        bail!("{id} is not listed as a question that can't be answered; nothing to close");
    };
    client
        .decision_close_unanswerable(
            &[CloseItem {
                request_id: id.to_owned(),
                episode,
            }],
            "cli",
        )
        .await
        .map_err(Into::into)
}

fn render_cleanup(cleanup: &SystemAskCleanup, now: OffsetDateTime) -> String {
    let mut out = String::new();
    let verb = if cleanup.dry_run {
        "would close"
    } else {
        "closed"
    };
    let _ = writeln!(
        out,
        "{verb} {} of tend's own items; {} would stay open, with {} from agents untouched",
        cleanup.closed.len(),
        cleanup.open_after,
        cleanup.agent_asks_open,
    );
    for ask in &cleanup.closed {
        let kind = match ask.kind {
            SystemAskKind::Recovery => "recovery",
            SystemAskKind::ReplyWake => "reply",
            SystemAskKind::ReviewHandoff => "review handoff",
        };
        let why = match (ask.reason, &ask.into) {
            (SystemAskCloseReason::Collapsed, Some(into)) => format!("merged into {into}"),
            (reason, _) => ask.subject_gone.map_or_else(
                || reason.as_str().to_owned(),
                |cause| {
                    format!(
                        "{}: the session it is about is gone ({})",
                        reason.as_str(),
                        cause.as_str()
                    )
                },
            ),
        };
        let session: String = ask.subject_session.chars().take(8).collect();
        let _ = writeln!(
            out,
            "  {}  {:>4}  {kind:<8}  session {session}  {why}  (about {})",
            ask.request_id,
            crate::attend::humanize_since(ask.created_at, now),
            ask.parents.join(", "),
        );
    }
    if cleanup.dry_run && !cleanup.closed.is_empty() {
        out.push_str("nothing changed; run again with --apply to close them\n");
    }
    out
}

fn render_history(history: &DecisionHistory, now: OffsetDateTime) -> String {
    let mut out = String::new();
    if history.items.is_empty() {
        out.push_str("no decisions recorded\n");
    }
    for item in &history.items {
        let ago = crate::attend::humanize_since(item.decided_at(), now);
        match item {
            DecidedItem::Review(review) => {
                let Some(d) = &review.disposition else {
                    continue;
                };
                let _ = write!(
                    out,
                    "{ago:>4}  {:<9} {}  {}  {}",
                    disposition_label(d.kind),
                    review.id,
                    describe_target(&review.target),
                    first_line(&review.summary),
                );
                if let Some(note) = &d.note {
                    let _ = write!(out, "  — {}", first_line(note));
                }
                out.push('\n');
            }
            DecidedItem::HumanAnswer(answer) => {
                let label = match answer.status {
                    tend::collaboration::RequestStatus::Completed => "answered",
                    tend::collaboration::RequestStatus::Declined => "declined",
                    tend::collaboration::RequestStatus::Failed => "failed",
                    tend::collaboration::RequestStatus::Blocked => "blocked",
                    _ => "closed",
                };
                // tend's own close says why instead of the reply it sent.
                let (label, said) = match answer.closure.as_ref().filter(|c| c.by == "tend") {
                    Some(closure) => (
                        "closed",
                        format!(
                            "closed by tend: asker gone ({}) {}",
                            closure.cause.as_str(),
                            closure
                                .after
                                .as_deref()
                                .map_or_else(String::new, |after| format!("past {after}")),
                        )
                        .trim_end()
                        .to_owned(),
                    ),
                    None => match &answer.request.seen {
                        // Seen answered it: who saw it, from where.
                        Some(seen) => ("seen", format!("seen from {}", seen.surface)),
                        None => (label, first_line(&answer.answer).to_owned()),
                    },
                };
                let _ = writeln!(
                    out,
                    "{ago:>4}  {label:<9} {}  {}  {}  → {said}",
                    answer.request.request_id,
                    asker(&answer.request),
                    first_line(&answer.request.body),
                );
            }
            DecidedItem::ClosedByTend(closed) => {
                let why = match &closed.into {
                    Some(into) => format!("merged into {into}"),
                    None => closed.reason_text.clone(),
                };
                let _ = writeln!(
                    out,
                    "{ago:>4}  {:<9} {}  {}  {}  ({why})",
                    "closed",
                    closed.request.request_id,
                    asker(&closed.request),
                    first_line(&closed.request.body),
                );
            }
        }
    }
    if history.truncated {
        out.push_str("… older decisions: --limit N\n");
    }
    for source in &history.unavailable {
        let _ = writeln!(out, "unavailable: {source}");
    }
    out
}

fn target(
    session: Option<String>,
    provider: Option<String>,
    work: Option<String>,
    alias: Option<String>,
    request: Option<String>,
) -> Result<ReviewTarget> {
    if let Some(session_id) = session {
        return Ok(ReviewTarget::Session {
            provider,
            session_id,
        });
    }
    if let Some(work) = work {
        let Some((workspace, work)) = work.split_once('/') else {
            bail!("--work takes WORKSPACE/WORK");
        };
        return Ok(ReviewTarget::Work {
            workspace: workspace.into(),
            work: work.into(),
            alias,
            pipeline_generation: None,
        });
    }
    if let Some(request_id) = request {
        return Ok(ReviewTarget::Request {
            request_id,
            attempt_id: None,
        });
    }
    bail!("name what to review: --session, --work or --request")
}

async fn dispose(
    client: &Client,
    kind: impl Into<tend::review::ReviewAction>,
    args: DisposeArgs,
) -> Result<()> {
    let by = ReviewActor {
        kind: args.actor.into(),
        label: args.label,
    };
    let item = client
        .review_dispose(&args.id, kind, &by, args.note.as_deref())
        .await?;
    print_item(&item, args.json)
}

fn print_item(item: &ReviewItem, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string(item)?);
    } else {
        print!("{}", render_item(item, OffsetDateTime::now_utc()));
    }
    Ok(())
}

fn describe_target(target: &ReviewTarget) -> String {
    match target {
        ReviewTarget::Session {
            provider,
            session_id,
        } => match provider {
            Some(p) => format!("session {p}:{session_id}"),
            None => format!("session {session_id}"),
        },
        ReviewTarget::Work {
            workspace,
            work,
            alias,
            pipeline_generation,
        } => {
            let mut out = format!("work {workspace}/{work}");
            if let Some(alias) = alias {
                let _ = write!(out, " @{alias}");
            }
            if let Some(generation) = pipeline_generation {
                let _ = write!(out, " gen {generation}");
            }
            out
        }
        ReviewTarget::Request {
            request_id,
            attempt_id,
        } => match attempt_id {
            Some(a) => format!("request {request_id} attempt {a}"),
            None => format!("request {request_id}"),
        },
    }
}

fn actor_label(actor: &ReviewActor) -> String {
    let kind = match actor.kind {
        ActorKind::User => "user",
        ActorKind::Agent => "agent",
        ActorKind::Policy => "policy",
    };
    match &actor.label {
        Some(label) => format!("{kind} ({label})"),
        None => kind.to_owned(),
    }
}

fn disposition_label(kind: DispositionKind) -> &'static str {
    match kind {
        DispositionKind::Accepted => "accepted",
        DispositionKind::Returned => "returned",
        DispositionKind::Withdrawn => "withdrawn",
    }
}

fn render_list(items: &[ReviewItem], now: OffsetDateTime) -> String {
    if items.is_empty() {
        return "no review items\n".into();
    }
    let mut out = String::new();
    for item in items {
        let state = item
            .disposition
            .as_ref()
            .map_or("open", |d| disposition_label(d.kind));
        let summary = item.summary.lines().next().unwrap_or("");
        let _ = writeln!(
            out,
            "{}  {:<9} {:>4}  {}  {summary}",
            item.id,
            state,
            crate::attend::humanize_since(item.requested_at, now),
            describe_target(&item.target),
        );
    }
    out
}

fn render_item(item: &ReviewItem, now: OffsetDateTime) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{}  (generation {})", item.id, item.generation);
    let _ = writeln!(out, "target:     {}", describe_target(&item.target));
    let _ = writeln!(
        out,
        "requested:  {} ago by {}",
        crate::attend::humanize_since(item.requested_at, now),
        actor_label(&item.requested_by)
    );
    if let Some(anchor) = &item.anchor {
        let _ = writeln!(out, "anchor:     {anchor}");
    }
    match &item.disposition {
        None => {
            let _ = writeln!(out, "state:      open");
        }
        Some(d) => {
            let _ = writeln!(
                out,
                "state:      {} {} ago by {} (declared)",
                disposition_label(d.kind),
                crate::attend::humanize_since(d.at, now),
                actor_label(&d.by)
            );
            if let Some(note) = &d.note {
                let _ = writeln!(out, "note:       {note}");
            }
        }
    }
    if let Some(close) = &item.work_close {
        let line = match (close.state, &close.reason) {
            (tend::review::WorkCloseState::Done, _) => {
                "done (closed by this acceptance)".to_owned()
            }
            (tend::review::WorkCloseState::Pending, _) => "closing".to_owned(),
            (tend::review::WorkCloseState::LeftOpen, Some(reason)) => {
                format!("left open: {reason}")
            }
            (tend::review::WorkCloseState::LeftOpen, None) => "left open".to_owned(),
        };
        let _ = writeln!(out, "task:       {line}");
    }
    if let Some(issue) = &item.patch_incomplete {
        let _ = writeln!(out, "{issue}");
    }
    if let Some(receipt) = item
        .disposition
        .as_ref()
        .and_then(|d| d.accepted_patch.as_ref())
    {
        let state = receipt
            .digest
            .as_deref()
            .unwrap_or("accepted without a complete patch");
        let _ = writeln!(
            out,
            "patch:      {state} (generation {})",
            receipt.generation
        );
    }
    if let Some(verification) = &item.verification {
        render_verification(&mut out, verification, now);
        out.push_str("\nthe agent's account:\n");
    }
    let _ = writeln!(out, "\n{}", item.summary);
    if let Some(decision) = &item.decision {
        render_decision(&mut out, decision);
    }
    out
}

/// What tend ran itself, ahead of anything the agent says.
fn render_verification(
    out: &mut String,
    verification: &tend::work_verify::Verification,
    now: OffsetDateTime,
) {
    let _ = writeln!(
        out,
        "\nchecked by tend: {} ({} ago)",
        verification.headline(),
        crate::attend::humanize_since(verification.ran_at, now)
    );
    for check in &verification.checks {
        for line in check.report().lines() {
            let _ = writeln!(out, "  {line}");
        }
    }
}

/// The decision block of `tend review show`: question, options,
/// recommendation, evidence, in that order.
pub(crate) fn render_decision(out: &mut String, decision: &Decision) {
    if let Some(deadline) = decision.deadline {
        let _ = writeln!(out, "  Deadline: {deadline}");
    }
    if let Some(needed) = &decision.needed {
        let _ = writeln!(out, "\ndecision needed:\n  {}", indent(needed));
    }
    if !decision.options.is_empty() {
        let _ = writeln!(out, "\noptions:");
        for (n, option) in decision.options.iter().enumerate() {
            let _ = writeln!(out, "  {}. {option}", n + 1);
        }
    }
    if let Some(recommendation) = &decision.recommendation {
        let _ = writeln!(out, "\nrecommendation:\n  {}", indent(recommendation));
    }
    if !decision.evidence.is_empty() {
        let _ = writeln!(out, "\nevidence:");
        for evidence in &decision.evidence {
            let _ = writeln!(out, "  - {}", evidence.describe());
            if let Evidence::Test {
                tail: Some(tail), ..
            } = evidence
            {
                for line in tail.lines() {
                    let _ = writeln!(out, "      {line}");
                }
            }
        }
    }
}

fn indent(text: &str) -> String {
    text.replace('\n', "\n  ")
}

/// tmux status segment for open review items: empty when there are none.
/// Uses a basic Geometric Shapes glyph (U+25C7) so terminals never resize it
/// through font fallback.
pub(crate) fn review_segment(summary: &tend::review::ReviewSummary, now: OffsetDateTime) -> String {
    if summary.open == 0 {
        return String::new();
    }
    let age = summary
        .oldest_requested_at
        .map(|at| format!(" · {}", crate::attend::humanize_since(at, now)))
        .unwrap_or_default();
    format!("#[fg=yellow]◇ {} to review{age}#[default]", summary.open)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tend::review::ReviewSummary;
    use time::macros::datetime;

    /// Absolute on this platform: `/src/tend` has no drive on Windows, so it
    /// would be resolved against the current one.
    const REPO: &str = if cfg!(windows) {
        r"C:\src\tend"
    } else {
        "/src/tend"
    };

    #[test]
    fn segment_is_empty_with_nothing_open() {
        let now = datetime!(2026-11-06 12:00 UTC);
        assert_eq!(review_segment(&ReviewSummary::default(), now), "");
    }

    #[test]
    fn segment_shows_count_and_oldest_age() {
        let now = datetime!(2026-11-06 12:00 UTC);
        let summary = ReviewSummary {
            open: 4,
            oldest_requested_at: Some(datetime!(2026-11-06 09:00 UTC)),
        };
        assert_eq!(
            review_segment(&summary, now),
            "#[fg=yellow]◇ 4 to review · 3h#[default]"
        );
    }

    #[test]
    fn decision_flags_build_a_validated_decision() {
        assert!(DecisionArgs::default().build().unwrap().is_none());
        let decision = DecisionArgs {
            deadline: None,
            decision_needed: Some("merge?".into()),
            options: vec!["merge".into(), "hold".into()],
            recommend: Some("merge".into()),
            evidence: vec!["commit:abc123".into(), "test-pass:cargo test".into()],
            repo: Some(REPO.into()),
        }
        .build()
        .unwrap()
        .unwrap();
        assert_eq!(
            decision.evidence[0],
            Evidence::Commit {
                sha: "abc123".into(),
                repo: Some(REPO.into())
            }
        );
        let mut out = String::new();
        render_decision(&mut out, &decision);
        assert!(out.contains("  1. merge\n  2. hold"), "{out}");
        assert!(out.contains("test passed: cargo test"), "{out}");
        let bad = DecisionArgs {
            evidence: vec!["commit:--exec".into()],
            repo: Some(REPO.into()),
            ..DecisionArgs::default()
        };
        assert!(bad.build().is_err());
    }

    #[test]
    fn work_done_files_a_keyed_record_only_with_a_summary() {
        let identity = tend::work::WorkIdentity::new("tend", "storage");
        assert!(ResultRecordArgs::default()
            .into_review(&identity, "impl", 3)
            .unwrap()
            .is_none());
        let without_summary = ResultRecordArgs {
            commits: vec!["abc123".into()],
            ..ResultRecordArgs::default()
        };
        assert!(without_summary.into_review(&identity, "impl", 3).is_err());
        let record = |generation| {
            ResultRecordArgs {
                summary: Some("done".into()),
                commits: vec!["abc123".into()],
                decision: DecisionArgs {
                    repo: Some(REPO.into()),
                    evidence: vec!["test-pass:cargo test".into()],
                    ..DecisionArgs::default()
                },
            }
            .into_review(&identity, "impl", generation)
            .unwrap()
            .unwrap()
        };
        let first = record(3);
        assert_eq!(first.idempotency_key, record(3).idempotency_key);
        assert_ne!(first.idempotency_key, record(4).idempotency_key);
        assert!(first.idempotency_key.as_ref().unwrap().len() <= 128);
        assert_eq!(
            describe_target(&first.target),
            "work tend/storage @impl gen 3"
        );
        assert_ne!(
            result_key("tend", "STORAGE/1", "impl", 3),
            result_key("tend", "STORAGE", "1/impl", 3),
            "components cannot shift into each other"
        );
        let decision = first.decision.unwrap();
        assert!(matches!(&decision.evidence[0], Evidence::Commit { sha, .. } if sha == "abc123"));
        assert_eq!(decision.evidence.len(), 2);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn queue_and_history_render_one_line_per_item() {
        let now = datetime!(2026-11-12 12:00 UTC);
        let entry = HumanRequestEntry {
            attention: None,
            seen: None,
            waiting_on_you: None,
            source_wait_since: None,
            card_keys: None,
            request_id: "rq_1".into(),
            action: None,
            body: "Merge #12?\nmore".into(),
            decision: Some(Decision {
                options: vec!["merge".into(), "hold".into()],
                recommendation: Some("merge".into()),
                ..Decision::default()
            }),
            from_session_id: "s".into(),
            from_socket: None,
            from_pane: "%3".into(),
            from_alias: Some("impl".into()),
            workspace_id: Some("tend".into()),
            work_id: Some("storage".into()),
            created_at: datetime!(2026-11-12 11:00 UTC),
            generation: None,
            updates: Vec::new(),
            system: false,
            external: false,
            unanswerable: None,
        };
        let queue = PendingQueue {
            items: vec![PendingItem::HumanRequest(entry.clone())],
            truncated: true,
            unavailable: vec!["review items: closed".into()],
            unanswerable_count: 0,
            turn_people: std::collections::BTreeMap::new(),
        };
        let out = render_queue(&queue, now);
        assert!(out.contains("1 waiting on you:"), "{out}");
        let mut waiting = entry.clone();
        waiting.waiting_on_you = Some(Box::new(tend::collaboration::outside::Plan {
            note: None,
            recheck_at: datetime!(2026-11-13 12:00 UTC),
        }));
        let outside = render_queue(
            &PendingQueue {
                items: vec![PendingItem::HumanRequest(waiting)],
                ..PendingQueue::default()
            },
            now,
        );
        assert!(outside.contains("Waiting on you (1)"));
        assert!(
            outside.contains("re-check 2026-11-13T12:00:00Z"),
            "{outside}"
        );
        // An FYI is listed apart and never counted as waiting on you.
        let mut note = entry.clone();
        note.request_id = "rq_fyi".into();
        note.body = "Deployed 1.2 to staging.".into();
        note.decision = None;
        note.attention = Some(Attention::Fyi);
        let with_fyi = PendingQueue {
            items: vec![
                PendingItem::HumanRequest(entry.clone()),
                PendingItem::HumanRequest(note),
            ],
            ..PendingQueue::default()
        };
        let fyi_out = render_queue(&with_fyi, now);
        assert!(fyi_out.contains("1 waiting on you:"), "{fyi_out}");
        assert!(
            fyi_out.contains(
                "FYI (1): not your turn; `tend review seen ID` clears one\n  i fyi     rq_fyi"
            ),
            "{fyi_out}"
        );
        assert!(
            out.contains("rq_1    1h  @impl tend/storage  Merge #12?  [merge | hold] → merge"),
            "{out}"
        );
        assert!(out.contains("unavailable: review items: closed"), "{out}");
        assert_eq!(
            render_queue(&PendingQueue::default(), now),
            "nothing is waiting on you\n"
        );
        let history = DecisionHistory {
            items: vec![DecidedItem::HumanAnswer(Box::new(
                tend::decision_queue::HumanAnswerEntry {
                    request: entry,
                    status: tend::collaboration::RequestStatus::Completed,
                    answer: "merge it".into(),
                    answered_at: datetime!(2026-11-12 11:30 UTC),
                    closure: None,
                    verified_by: None,
                },
            ))],
            ..DecisionHistory::default()
        };
        let out = render_history(&history, now);
        assert!(
            out.contains("answered  rq_1  @impl tend/storage  Merge #12?  → merge it"),
            "{out}"
        );
    }

    #[test]
    fn work_target_requires_workspace_and_work() {
        assert!(target(None, None, Some("nowork".into()), None, None).is_err());
        assert!(target(None, None, None, None, None).is_err());
        let t = target(
            None,
            None,
            Some("tend/review".into()),
            Some("impl".into()),
            None,
        )
        .unwrap();
        assert_eq!(describe_target(&t), "work tend/review @impl");
    }

    #[test]
    fn close_older_points_a_live_askers_question_to_decline() {
        use tend::collaboration::older::{
            Fence, HostReceipt, Kind, Outcome, Receipt, Status, ASKER_LIVE,
        };
        let fence = |id: &str| Fence {
            id: id.into(),
            kind: Kind::Question,
            generation: 4,
        };
        let removed = Receipt {
            status: Status::Removed,
            ..Receipt::kept(fence("rq_gone"), "")
        };
        let outcome = |items| {
            Outcome::new(vec![HostReceipt {
                host: "this host".into(),
                node_id: None,
                items,
            }])
        };
        assert_eq!(live_asker_hint(&outcome(vec![removed.clone()])), None);
        let changed = Receipt::kept(fence("rq_changed"), "question changed after it was read");
        assert_eq!(live_asker_hint(&outcome(vec![changed.clone()])), None);
        let hint = live_asker_hint(&outcome(vec![
            removed,
            changed,
            Receipt::kept(fence("rq_live"), ASKER_LIVE),
        ]))
        .unwrap();
        assert!(hint.contains("tend review decline rq_live@4\n"), "{hint}");
        assert!(
            hint.starts_with("1 kept because the asker is still live"),
            "{hint}"
        );
    }

    fn gone_entry(id: &str) -> HumanRequestEntry {
        serde_json::from_value(serde_json::json!({
            "request_id": id, "action": "information", "body": "Which branch?",
            "from_session_id": "s", "from_pane": "%42", "from_alias": "otpeek",
            "created_at": "2026-11-10T12:00:00Z",
            "unanswerable": {"cause": "pane_gone", "episode": "ep_1",
                             "since": "2026-11-16T03:00:00Z", "pane": "%42"}
        }))
        .unwrap()
    }

    #[test]
    fn unanswerable_questions_are_folded_last_and_listed_by_cleanup() {
        let now = datetime!(2026-11-19 00:00 UTC);
        let queue = PendingQueue {
            items: vec![PendingItem::HumanRequest(gone_entry("rq_gone"))],
            unanswerable_count: 3,
            ..PendingQueue::default()
        };
        let out = render_queue(&queue, now);
        assert!(out.starts_with("nothing is waiting on you\n"), "{out}");
        assert!(out.contains("can't be answered (3)"), "{out}");
        assert!(
            out.contains(
                "✕ gone    rq_gone    8d  information  pane gone %42 since 2026-11-16  (@otpeek)"
            ),
            "{out}"
        );
        let report = CleanupReport {
            tend_items: SystemAskCleanup {
                dry_run: true,
                ..SystemAskCleanup::default()
            },
            questions: vec![gone_entry("rq_gone")],
            unanswerable_count: 1,
            questions_closed: None,
        };
        let out = render_questions(&report, now);
        assert!(
            out.starts_with("1 question can't be answered (subject gone); not closed:\n"),
            "{out}"
        );
        assert!(out.contains("add --questions --apply"), "{out}");
        // --json: tend's items as before, plus the questions.
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["dry_run"], true);
        assert_eq!(json["questions"][0]["unanswerable"]["episode"], "ep_1");
        assert_eq!(json["unanswerable_count"], 1);
        let closed = CleanupReport {
            questions_closed: Some(CloseOutcome {
                closed: vec!["rq_gone".into()],
                skipped: vec![tend::collaboration::subject_check::SkippedClose {
                    request_id: "rq_b".into(),
                    reason: "kept".into(),
                }],
            }),
            unanswerable_count: 2,
            ..report
        };
        let out = render_questions(&closed, now);
        assert!(out.contains("closed 1 of 2 questions"), "{out}");
        assert!(out.contains("skipped rq_b: kept"), "{out}");
    }

    #[test]
    fn tends_checks_are_shown_before_the_agents_account() {
        let now = OffsetDateTime::now_utc();
        let item: ReviewItem = serde_json::from_value(serde_json::json!({
            "id": "rv_1", "generation": 1, "summary": "I fixed it",
            "target": {"kind": "work", "workspace": "web", "work": "ENG-1"},
            "requested_at": "2026-11-12T11:00:00Z", "requested_by": {"kind": "agent"},
            "verification": {
                "passed": true, "ran_at": "2026-11-12T11:00:00Z",
                "checks": [{"command": "cargo test", "passed": true, "exit_code": 0, "tail": "ok"}]
            }
        }))
        .unwrap();
        let text = render_item(&item, now);
        let checked = text.find("checked by tend: 1/1 check passed").expect(&text);
        assert!(text.contains("PASS cargo test (exit 0)"), "{text}");
        assert!(checked < text.find("I fixed it").unwrap(), "{text}");
        let queue = PendingQueue {
            items: vec![PendingItem::Review(Box::new(item))],
            ..PendingQueue::default()
        };
        assert!(render_queue(&queue, now).contains("[1/1 check passed]  I fixed it"));
    }
}
