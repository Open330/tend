use super::{
    collaboration_output, mcp, mcp_output, parse_duration_secs, require_capability, time_range,
    Client, CollaborationOrigin, CollaborationOriginMatch, Context, IdentityCmd, MailboxScope,
    MsgCmd, NewRequest, OffsetDateTime, Participant, Path, RequestKind, RequestMailbox,
    RequestStatus, Result, WorkMode,
};

/// The origin `tend peers`/`msg`/`identity` speak for.
///
/// Shared with the MCP server rather than rebuilt here. Reading `$TMUX_PANE`
/// directly yields a bare `%N`, but hook stamping and the pane scan namespace
/// a pane by its host — `rmux:%N` — and record the endpoint the same way, so a
/// CLI that qualified neither matched no tracked agent at all on any host but
/// tmux. One function means the two can no longer disagree.
pub(super) async fn collaboration_origin(client: &Client) -> Result<CollaborationOrigin> {
    mcp::resolve_collaboration_origin(client)
        .await
        .map_err(anyhow::Error::msg)
}

pub(super) fn collaboration_request_kind(value: &str) -> Result<RequestKind> {
    match value {
        "question" => Ok(RequestKind::Question),
        "review" => Ok(RequestKind::Review),
        "task" => Ok(RequestKind::Task),
        "notice" => Ok(RequestKind::Notice),
        _ => anyhow::bail!("kind must be question, review, task, or notice"),
    }
}

pub(super) fn collaboration_reply_status(value: &str) -> Result<RequestStatus> {
    match value {
        "completed" => Ok(RequestStatus::Completed),
        "blocked" => Ok(RequestStatus::Blocked),
        "declined" => Ok(RequestStatus::Declined),
        "failed" => Ok(RequestStatus::Failed),
        _ => anyhow::bail!("status must be completed, blocked, declined, or failed"),
    }
}

pub(super) fn collaboration_request_status(value: &str) -> Result<RequestStatus> {
    match value {
        "queued" => Ok(RequestStatus::Queued),
        "claimed" => Ok(RequestStatus::Claimed),
        "completed" => Ok(RequestStatus::Completed),
        "blocked" => Ok(RequestStatus::Blocked),
        "declined" => Ok(RequestStatus::Declined),
        "failed" => Ok(RequestStatus::Failed),
        "expired" => Ok(RequestStatus::Expired),
        "cancelled" | "canceled" => Ok(RequestStatus::Cancelled),
        _ => anyhow::bail!(
            "status must be queued, claimed, completed, blocked, declined, failed, expired, or cancelled"
        ),
    }
}

pub(super) fn collaboration_list_scope(value: &str) -> Result<MailboxScope> {
    match value {
        "caller" | "self" | "mine" => Ok(MailboxScope::Caller),
        "room" | "window" => Ok(MailboxScope::Room),
        "all" | "fleet" => Ok(MailboxScope::All),
        _ => anyhow::bail!("scope must be caller, room, or all"),
    }
}

pub(super) fn collaboration_mailbox(value: &str) -> Result<RequestMailbox> {
    match value {
        "incoming" | "inbox" => Ok(RequestMailbox::Incoming),
        "sent" | "outgoing" => Ok(RequestMailbox::Sent),
        "all" => Ok(RequestMailbox::All),
        _ => anyhow::bail!("mailbox must be incoming, sent, or all"),
    }
}

pub(super) fn recipient_label(recipient: &tend::collaboration::Participant) -> String {
    let name = recipient.alias.as_ref().map_or_else(
        || recipient.agent_kind.to_string(),
        |alias| format!("@{alias}"),
    );
    let room = &recipient.room;
    format!(
        "{name} · {} · {}/{}",
        room.host,
        room.socket.as_deref().unwrap_or("default"),
        recipient.pane
    )
}

pub(super) async fn cmd_peers(client: &Client, json: bool) -> Result<()> {
    let room = client
        .collaboration_context(&collaboration_origin(client).await?)
        .await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&room)?);
        return Ok(());
    }
    println!(
        "room {} · self {} · {} unread · {} replies",
        room.current.room.window_id,
        room.current.label(),
        room.unread,
        room.unread_replies,
    );
    if room.peers.is_empty() {
        println!("No collaboration peers in this window.");
    } else {
        for peer in room.peers {
            println!(
                "{}  {:<16}  {:<12}  {}",
                peer.pane,
                peer.label(),
                peer.state,
                display_roles(&peer.roles),
            );
        }
    }
    Ok(())
}

pub(super) async fn cmd_identity(client: &Client, action: IdentityCmd) -> Result<()> {
    // Operator promotion names its targets; it has no origin of its own.
    if let IdentityCmd::Purpose { purpose, sessions } = &action {
        if !sessions.is_empty() {
            return cmd_promote_purpose(client, sessions, *purpose).await;
        }
    }
    let origin = collaboration_origin(client).await?;
    let (room, json) = match action {
        IdentityCmd::Purpose { purpose, .. } => {
            require_capability(
                client,
                tend::collaboration::HUMAN_PRIORITY_CAPABILITY,
                "identity purpose",
            )
            .await?;
            client.collaboration_purpose(&origin, purpose).await?;
            println!(
                "purpose: {}",
                serde_json::to_value(purpose)?.as_str().unwrap_or("primary")
            );
            return Ok(());
        }
        IdentityCmd::Show { json } => (client.collaboration_context(&origin).await?, json),
        IdentityCmd::Set { alias, roles } => (
            client
                .collaboration_set_identity(&origin, alias.as_deref(), &roles)
                .await?,
            false,
        ),
        IdentityCmd::Clear => (
            client
                .collaboration_set_identity(&origin, None, &[])
                .await?,
            false,
        ),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&room)?);
    } else {
        println!(
            "self {}  roles: {}  room: {}",
            room.current.label(),
            display_roles(&room.current.roles),
            room.current.room.window_id,
        );
        for peer in room.peers {
            println!(
                "peer {}  roles: {}  state: {}",
                peer.label(),
                display_roles(&peer.roles),
                peer.state,
            );
        }
    }
    Ok(())
}

pub(super) fn display_roles(roles: &[String]) -> String {
    if roles.is_empty() {
        "-".into()
    } else {
        roles.join(",")
    }
}

/// Client-side collaboration history filters.
///
/// Keeping this at the CLI boundary lets a new CLI query an older daemon
/// without changing the wire protocol. The daemon already returns newest
/// first, so filtering retains that order and pagination remains stable for a
/// single snapshot.
#[derive(Debug, Default)]
pub(super) struct CollaborationListFilters {
    pub(super) range: Option<time_range::TimeRange>,
    pub(super) workspace_id: Option<String>,
    pub(super) work_id: Option<String>,
    pub(super) thread_id: Option<String>,
    pub(super) kind: Option<RequestKind>,
    pub(super) status: Option<RequestStatus>,
    pub(super) window: Option<String>,
    pub(super) limit: Option<usize>,
    pub(super) offset: usize,
}

impl CollaborationListFilters {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn parse(
        since: Option<&str>,
        workspace_id: Option<String>,
        work_id: Option<String>,
        thread_id: Option<String>,
        kind: Option<&str>,
        status: Option<&str>,
        window: Option<String>,
        limit: Option<usize>,
        offset: usize,
    ) -> Result<Self> {
        Ok(Self {
            range: since
                .map(|value| {
                    time_range::parse_since(
                        value,
                        OffsetDateTime::now_utc(),
                        "all collaboration history",
                    )
                })
                .transpose()?,
            workspace_id,
            work_id,
            thread_id,
            kind: kind.map(collaboration_request_kind).transpose()?,
            status: status.map(collaboration_request_status).transpose()?,
            window,
            limit,
            offset,
        })
    }

    pub(super) fn apply(
        &self,
        requests: Vec<tend::collaboration::CollaborationRequest>,
    ) -> Vec<tend::collaboration::CollaborationRequest> {
        let matches = requests
            .into_iter()
            .filter(|request| self.matches(request))
            .skip(self.offset);
        match self.limit {
            Some(0) | None => matches.collect(),
            Some(limit) => matches.take(limit).collect(),
        }
    }

    pub(super) fn matches(&self, request: &tend::collaboration::CollaborationRequest) -> bool {
        self.range
            .as_ref()
            .is_none_or(|range| range.includes(request.created_at))
            && self
                .workspace_id
                .as_deref()
                .is_none_or(|wanted| optional_id_matches(request.workspace_id.as_deref(), wanted))
            && self
                .work_id
                .as_deref()
                .is_none_or(|wanted| optional_id_matches(request.work_id.as_deref(), wanted))
            && self
                .thread_id
                .as_deref()
                .is_none_or(|wanted| optional_id_matches(request.thread_id.as_deref(), wanted))
            && self.kind.is_none_or(|wanted| request.kind == wanted)
            && self.status.is_none_or(|wanted| request.status == wanted)
            && self.window.as_deref().is_none_or(|wanted| {
                participant_matches_window(&request.from, wanted)
                    || participant_matches_window(&request.to, wanted)
            })
    }
}

pub(super) fn optional_id_matches(actual: Option<&str>, wanted: &str) -> bool {
    actual == Some(wanted)
}

pub(super) fn participant_matches_window(participant: &Participant, wanted: &str) -> bool {
    participant
        .window_name
        .as_deref()
        .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
        || participant.room.window_id.eq_ignore_ascii_case(wanted)
        || participant_location(participant).eq_ignore_ascii_case(wanted)
}

pub(super) async fn cmd_promote_purpose(
    client: &Client,
    sessions: &[String],
    purpose: tend::collaboration::LaunchPurpose,
) -> Result<()> {
    require_capability(
        client,
        tend::collaboration::PURPOSE_PROMOTE_CAPABILITY,
        "identity purpose --session",
    )
    .await?;
    client
        .collaboration_promote_purpose(sessions, purpose)
        .await?;
    let label = serde_json::to_value(purpose)?;
    for session in sessions {
        println!(
            "purpose: {}  {session}",
            label.as_str().unwrap_or("primary")
        );
    }
    Ok(())
}

#[allow(clippy::too_many_lines)] // explicit message subcommand dispatch keeps output compatibility visible
pub(super) async fn cmd_msg(client: &Client, action: MsgCmd) -> Result<()> {
    // Housekeeping acts on the whole store, not as a participant, so it must
    // not require the caller to be a tracked agent.
    if let MsgCmd::Expire {
        older_than,
        dry_run,
        json,
        quiet_only,
        request_id,
        by_recipient,
        recipient,
        yes,
    } = action
    {
        if by_recipient || recipient.is_some() {
            return cmd_msg_expire_by_recipient(
                client,
                &older_than,
                dry_run,
                json,
                recipient.as_deref(),
                yes,
            )
            .await;
        }
        return cmd_msg_expire(
            client,
            &older_than,
            dry_run,
            json,
            quiet_only,
            request_id.as_deref(),
        )
        .await;
    }
    if let MsgCmd::Retire {
        request_id,
        reason,
        evidence,
        execute,
        json,
    } = action
    {
        let operator = CollaborationOrigin {
            pane: String::new(),
            socket: None,
            console: true,
            agent_session_id: None,
            exact_session: false,
        };
        let request = client
            .collaboration_retire(&operator, &request_id, &reason, &evidence, !execute)
            .await?;
        let mut output = collaboration_output::receipt(&request);
        output["dry_run"] = serde_json::json!(!execute);
        if json {
            println!("{}", serde_json::to_string(&output)?);
        } else {
            println!(
                "{} {}: {} (evidence: {})",
                if execute { "retired" } else { "would retire" },
                request.id,
                reason,
                evidence
            );
        }
        return Ok(());
    }
    if let MsgCmd::CloseOrphans {
        older_than,
        reason,
        execute,
        revision,
        json,
    } = action
    {
        let secs = parse_duration_secs(&older_than)?;
        let commit = reason
            .as_deref()
            .zip(revision.as_deref())
            .filter(|_| execute);
        let result = client
            .collaboration_close_orphans(&operator_console(), secs, commit)
            .await?;
        if json {
            println!("{}", serde_json::to_string(&result)?);
        } else {
            print!("{}", orphans_text(&result, &older_than));
        }
        return Ok(());
    }
    if matches!(action, MsgCmd::Hold { .. } | MsgCmd::ReleaseHold { .. }) {
        return cmd_msg_hold(client, action).await;
    }
    let origin = collaboration_origin(client).await?;
    match action {
        MsgCmd::Accept { request_id, json } => {
            require_capability(
                client,
                tend::collaboration::HUMAN_PRIORITY_CAPABILITY,
                "msg accept",
            )
            .await?;
            let requests = client.collaboration_claim(&origin, &request_id).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string(&collaboration_output::inbox(&requests, false))?
                );
            } else {
                for request in requests {
                    println!("{}", render_inbox_request(&request));
                }
            }
        }

        MsgCmd::Attention {
            body,
            action,
            fyi,
            json,
            full,
        } => {
            if fyi {
                crate::require_capability(
                    client,
                    tend::collaboration::fyi::FYI_CAPABILITY,
                    "an FYI",
                )
                .await?;
            }
            mcp_output::require_human_actions(client)
                .await
                .map_err(anyhow::Error::msg)?;
            let request = client
                .collaboration_send_view(
                    &origin,
                    "human",
                    &NewRequest {
                        body,
                        human_action: Some(serde_json::from_value(serde_json::Value::String(
                            action,
                        ))?),
                        notify: Some(true),
                        fyi,
                        ..NewRequest::default()
                    },
                    if full {
                        tend::collaboration::CollaborationReadView::Full
                    } else {
                        tend::collaboration::CollaborationReadView::Metadata
                    },
                )
                .await?;
            print_collaboration_receipt(&request, json, full);
        }
        MsgCmd::Send {
            target,
            body,
            preview,
            task_contract,
            supersedes,
            human_action,
            kind,
            thread,
            parent,
            work,
            workspace,
            run,
            execute,
            paths,
            artifacts,
            links,
            no_reply,
            notify,
            withdraw,
            user_authorized,
            allow_path_overlap,
            json,
            full,
        } => {
            if preview && target.eq_ignore_ascii_case("human") {
                anyhow::bail!("Use `tend msg attention` to ask the operator. Recipient preview is for agents.");
            }
            if preview {
                let recipient = client
                    .collaboration_preview_recipient(&origin, &target)
                    .await?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&recipient)?);
                } else {
                    println!("Message agent → {}", recipient_label(&recipient));
                }
                return Ok(());
            }
            let body = body.context("message body is required")?;
            if user_authorized {
                require_capability(
                    client,
                    tend::collaboration::USER_AUTHORIZED_DELIVERY_CAPABILITY,
                    "msg send --user-authorized",
                )
                .await?;
            }
            if !withdraw.is_empty() {
                require_capability(
                    client,
                    tend::collaboration::REPLY_WAKE_WITHDRAW_CAPABILITY,
                    "msg send --withdraw",
                )
                .await?;
            }
            if target.eq_ignore_ascii_case("human") {
                mcp_output::require_human_actions(client)
                    .await
                    .map_err(anyhow::Error::msg)?;
            }
            let kind = collaboration_request_kind(&kind)?;
            let request = client
                .collaboration_send_view(
                    &origin,
                    &target,
                    &NewRequest {
                        fyi: false,
                        allow_path_overlap,
                        decision: None,
                        task_contract: task_contract
                            .as_deref()
                            .map(|p| {
                                let value = read_collaboration_json(p)?;
                                tend::collaboration::TaskContract::from_input(value)
                                    .map_err(anyhow::Error::msg)
                            })
                            .transpose()?,
                        supersedes_request_id: supersedes,
                        dispatch_id: None,
                        source_node_id: None,
                        delegation_parent: None,
                        human_action: human_action
                            .map(|value| serde_json::from_value(serde_json::Value::String(value)))
                            .transpose()?,
                        initiator: None,
                        kind,
                        body,
                        expects_reply: !no_reply && kind != RequestKind::Notice,
                        notify,
                        work_mode: if execute {
                            WorkMode::Execute
                        } else {
                            WorkMode::ReadOnly
                        },
                        paths,
                        thread_id: thread,
                        parent_request_id: parent,
                        workspace_id: workspace,
                        work_id: work,
                        run_id: run,
                        artifacts,
                        links,
                        withdraw_reply_wakes: withdraw,
                        recipient_slot: None,
                        external_expires_at: None,
                        user_authorized,
                    },
                    if full {
                        tend::collaboration::CollaborationReadView::Full
                    } else {
                        tend::collaboration::CollaborationReadView::Metadata
                    },
                )
                .await?;
            print_collaboration_receipt(&request, json, full);
        }
        MsgCmd::Update {
            request_id,
            body,
            json,
        } => {
            require_capability(client, "collaboration_update", "msg update").await?;
            let request = client
                .collaboration_update_view(
                    &origin,
                    &request_id,
                    &body,
                    tend::collaboration::CollaborationReadView::Metadata,
                )
                .await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string(&collaboration_output::mutation_receipt(&request))?
                );
            } else {
                println!(
                    "updated  {}  sequence {}",
                    request.id,
                    request.updates.last().map_or(0, |update| update.sequence)
                );
            }
        }
        MsgCmd::Inbox { json, full } => {
            let requests = client.collaboration_inbox(&origin).await?;
            if json {
                println!("{}", collaboration_output::inbox(&requests, full));
            } else if requests.is_empty() {
                println!("Inbox is empty.");
            } else {
                for request in requests {
                    println!("{}", render_inbox_request(&request));
                }
            }
        }
        MsgCmd::List {
            mailbox,
            scope,
            since,
            work,
            workspace,
            thread,
            kind,
            status,
            window,
            limit,
            request_id,
            after_update,
            full,
            offset,
            json,
        } => {
            let filters = CollaborationListFilters::parse(
                since.as_deref(),
                workspace,
                work,
                thread,
                kind.as_deref(),
                status.as_deref(),
                window,
                limit,
                offset,
            )?;
            cmd_msg_list(
                client,
                &origin,
                &mailbox,
                &scope,
                &filters,
                request_id.as_deref(),
                after_update,
                full,
                json,
            )
            .await?;
        }
        MsgCmd::Reply {
            request_id,
            report,
            body,
            status,
            artifacts,
            json,
            full,
        } => {
            let report: Option<tend::collaboration::TaskReport> = report
                .as_deref()
                .map(|p| {
                    let value = read_collaboration_json(p)?;
                    tend::collaboration::TaskReport::from_input(value).map_err(anyhow::Error::msg)
                })
                .transpose()?;
            let request = client
                .collaboration_reply_report_view(
                    &origin,
                    &request_id,
                    collaboration_reply_status(&status)?,
                    &body,
                    &artifacts,
                    report.as_ref(),
                    if full {
                        tend::collaboration::CollaborationReadView::Full
                    } else {
                        tend::collaboration::CollaborationReadView::Metadata
                    },
                )
                .await?;
            print_collaboration_receipt(&request, json, full);
        }
        MsgCmd::Wait {
            request_id,
            timeout_secs,
            body,
            full,
            output,
        } => {
            cmd_msg_wait(
                client,
                &origin,
                &request_id,
                timeout_secs,
                body,
                full,
                output.as_deref(),
            )
            .await?;
        }
        MsgCmd::Cancel {
            request_id,
            host,
            duplicate_of,
            json,
            full,
        } => {
            let request = crate::sender_cancel::cancel(
                client,
                &origin,
                host.as_deref().filter(|host| *host != "local"),
                &request_id,
                duplicate_of.as_deref(),
                if full {
                    tend::collaboration::CollaborationReadView::Full
                } else {
                    tend::collaboration::CollaborationReadView::Metadata
                },
            )
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
            print_collaboration_receipt(&request, json, full);
        }
        MsgCmd::Withdraw { request_ids, json } => {
            require_capability(
                client,
                tend::collaboration::REPLY_WAKE_WITHDRAW_CAPABILITY,
                "msg withdraw",
            )
            .await?;
            let requests = client
                .collaboration_withdraw_reply_wakes(&origin, &request_ids)
                .await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string(
                        &requests
                            .iter()
                            .map(collaboration_output::mutation_receipt)
                            .collect::<Vec<_>>()
                    )?
                );
            } else {
                for request in requests {
                    println!(
                        "withdrawn  {}  {}  (reply wake off; work and reply unchanged)",
                        request.id,
                        format!("{:?}", request.status).to_lowercase()
                    );
                }
            }
        }
        MsgCmd::Expire { .. }
        | MsgCmd::Retire { .. }
        | MsgCmd::Hold { .. }
        | MsgCmd::ReleaseHold { .. }
        | MsgCmd::CloseOrphans { .. } => {
            unreachable!("handled before resolving an origin")
        }
    }
    Ok(())
}

/// Daemon text as part of one output line. A request's paths and its
/// recipient's name are an agent's own words: a line break or a cursor
/// movement in one could forge a line the person copies a command from.
fn one_line(text: &str) -> String {
    collaboration_output::sanitize_terminal(text)
        .replace('\n', "\\n")
        .replace('\t', "\\t")
}

/// `msg hold` for one request.
fn hold_text(review: &tend::collaboration::hold_review::HoldReview) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out, "request    {}", one_line(&review.request_id));
    let _ = writeln!(
        out,
        "recipient  {} ({})",
        one_line(&review.recipient),
        one_line(&review.recipient_session)
    );
    let _ = writeln!(
        out,
        "status     {:?}, open since {}, last activity {}",
        review.status, review.created_at, review.last_activity_at
    );
    let _ = writeln!(out, "paths      {}", one_line(&review.scope.join(", ")));
    if let Some(reason) = &review.interruption {
        let _ = writeln!(out, "interrupted  {}", one_line(reason));
    }
    if review.wake_in_flight {
        let _ = writeln!(out, "wake       in flight");
    }
    let _ = writeln!(out, "recipient  {}", review.liveness.describe());
    if !review.open_follow_on.is_empty() {
        let _ = writeln!(
            out,
            "follow-on  {}",
            one_line(&review.open_follow_on.join(", "))
        );
    }
    let _ = match (&review.release, &review.blocked) {
        (Some(release), None) => writeln!(
            out,
            "release    {} (preview: tend msg release-hold {} --reason ... --evidence ...)",
            match release {
                tend::collaboration::hold_review::HoldRelease::Retire => "retire",
                tend::collaboration::hold_review::HoldRelease::Expire => "expire",
            },
            one_line(&review.request_id)
        ),
        (_, Some(why)) => writeln!(out, "release    not now: {}", one_line(why)),
        (None, None) => writeln!(out, "release    not now"),
    };
    let _ = writeln!(out, "next       {}", one_line(&review.next_step()));
    let _ = writeln!(out, "revision   {}", one_line(&review.revision));
    out
}

/// `msg hold` with no request.
fn stale_holds_text(list: &tend::collaboration::hold_review::StaleHolds, age: &str) -> String {
    use std::fmt::Write as _;
    if list.total == 0 {
        return format!("no execute request without activity for {age} holds files\n");
    }
    let mut out = format!(
        "{} execute request(s) without activity for {age} still hold files: recipient gone {}, alive {}, unknown {}.\nOverlapping execute requests are refused until each ends. Tend releases none for its age.\n",
        list.total, list.gone, list.alive, list.unknown
    );
    for hold in &list.holds {
        let _ = write!(
            out,
            "\n{}\n  recipient  {}: {}\n  status     {:?}, open since {}, last activity {}\n  paths      {}\n  next       {}\n",
            one_line(&hold.request_id),
            one_line(&hold.recipient),
            hold.liveness.describe(),
            hold.status,
            hold.created_at.date(),
            hold.last_activity_at.date(),
            one_line(&hold.scope.join(", ")),
            one_line(&hold.next_step())
        );
    }
    if list.holds.len() < list.total {
        let _ = writeln!(out, "\n({} more not listed)", list.total - list.holds.len());
    }
    out
}

/// `msg close-orphans`: what would close (or closed), what is kept and why.
fn orphans_text(result: &tend::collaboration::orphan_reports::OrphanReports, age: &str) -> String {
    use std::fmt::Write as _;
    let verb = if result.closed {
        "closed"
    } else {
        "would close"
    };
    let mut out = String::new();
    for request in &result.requests {
        let causes: Vec<_> = request.causes.iter().map(|cause| cause.as_str()).collect();
        let _ = write!(
            out,
            "{verb}  {}  {:?}  {}  {} -> {}  (sender {})\n  {}\n",
            one_line(&request.request_id),
            request.kind,
            request.created_at.date(),
            one_line(&request.sender),
            one_line(&request.recipient),
            causes.join(", "),
            one_line(&request.opening)
        );
    }
    let _ = writeln!(
        out,
        "{} request(s) {verb}: claimed, unanswered, nothing on them for {age}, sender gone",
        result.requests.len()
    );
    if result.more > 0 {
        let _ = writeln!(
            out,
            "{} more qualify; run it again after these",
            result.more
        );
    }
    let kept = &result.kept;
    for (count, why) in [
        (
            kept.sender_present,
            "their sender is still there, did something recently, or has a successor",
        ),
        (
            kept.sender_unknown,
            "Tend cannot tell whether their sender is gone",
        ),
        (
            kept.decision,
            "they carry a person's decision or were sent on a person's word",
        ),
        (kept.assignment, "they are assigned work"),
        (kept.open_follow_on, "work below them is still open"),
    ] {
        if count > 0 {
            let _ = writeln!(out, "kept {count}: {why}");
        }
    }
    if !result.closed && !result.requests.is_empty() {
        let _ = writeln!(
            out,
            "nothing was changed; close these with --older-than {age} --reason \"...\" --execute --revision {}",
            result.revision
        );
    }
    out
}

/// This host's operator, not the agent whose pane the command runs in.
pub(super) fn operator_console() -> CollaborationOrigin {
    CollaborationOrigin {
        pane: String::new(),
        socket: None,
        console: true,
        agent_session_id: None,
        exact_session: false,
    }
}

/// `msg hold` and `msg release-hold`, as this host's operator console.
async fn cmd_msg_hold(client: &Client, action: MsgCmd) -> Result<()> {
    let operator = operator_console();
    match action {
        MsgCmd::Hold {
            request_id: None,
            older_than,
            json,
        } => {
            let secs = parse_duration_secs(&older_than)?;
            let list = client
                .collaboration_stale_holds(&operator, secs)
                .await?
                .context("tendd cannot list holds; upgrade and restart it, or name one request")?;
            if json {
                println!("{}", serde_json::to_string(&list)?);
            } else {
                print!("{}", stale_holds_text(&list, &older_than));
            }
        }
        MsgCmd::Hold {
            request_id: Some(request_id),
            json,
            ..
        } => {
            let review = client
                .collaboration_hold_review(&operator, &request_id)
                .await?;
            if json {
                println!("{}", serde_json::to_string(&review)?);
            } else {
                print!("{}", hold_text(&review));
            }
        }
        MsgCmd::ReleaseHold {
            request_id,
            reason,
            evidence,
            execute,
            revision,
            json,
        } => {
            let (request, review) = client
                .collaboration_hold_release(
                    &operator,
                    &request_id,
                    &reason,
                    &evidence,
                    revision.as_deref(),
                    !execute,
                )
                .await?;
            if json {
                let mut output = collaboration_output::receipt(&request);
                output["dry_run"] = serde_json::json!(!execute);
                output["hold"] = serde_json::to_value(&review)?;
                println!("{}", serde_json::to_string(&output)?);
            } else if execute {
                println!(
                    "released {} ({:?}): {reason} (evidence: {evidence})",
                    request.id, request.status
                );
            } else {
                print!("{}", hold_text(&review));
                println!(
                    "would release {} as {:?}; commit with --execute --revision {}",
                    request.id, request.status, review.revision
                );
            }
        }
        _ => unreachable!("only hold commands reach cmd_msg_hold"),
    }
    Ok(())
}

pub(super) async fn cmd_msg_expire(
    client: &Client,
    older_than: &str,
    dry_run: bool,
    json: bool,
    quiet_only: bool,
    request_id: Option<&str>,
) -> Result<()> {
    let secs = parse_duration_secs(older_than)?;
    anyhow::ensure!(secs > 0, "--older-than must be greater than zero");
    anyhow::ensure!(
        request_id.is_none_or(|id| !id.trim().is_empty()),
        "--request-id must not be blank"
    );
    let summary = client
        .collaboration_expire_summary(secs, dry_run, quiet_only, request_id)
        .await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&summary)?);
        return Ok(());
    }
    let verb = if dry_run { "would expire" } else { "expired" };
    if summary.total == 0 {
        println!("no eligible unclaimed requests match the age and cleanup filters ({older_than})");
        return Ok(());
    }
    for request in &summary.requests {
        println!(
            "{verb}  {}  {:?}  {} -> {}  (queued since {})",
            request.id, request.kind, request.from, request.to, request.created_at
        );
    }
    if summary.truncated {
        println!("(showing a bounded sample of requests)");
    }
    println!("{} request(s) {verb}", summary.total);
    Ok(())
}

/// One exact recipient's stale quiet notices, from a bounded sample.
#[derive(Debug, Clone, serde::Serialize)]
pub(super) struct RecipientGroup {
    /// Opaque `rcpt-` digest computed by the daemon; never derived here.
    pub recipient: String,
    pub label: String,
    pub request_ids: Vec<String>,
}

/// Group the daemon's quiet-only sample by the daemon-supplied recipient key.
/// Fails closed when any sample lacks a key: an older daemon cannot fence a
/// group cleanup, so nothing is offered rather than guessing a binding.
pub(super) fn group_samples_by_recipient(
    samples: &[tend::collaboration::ExpireSample],
) -> Result<Vec<RecipientGroup>> {
    let mut groups: std::collections::BTreeMap<&str, RecipientGroup> =
        std::collections::BTreeMap::new();
    for sample in samples {
        let Some(key) = sample.recipient_key.as_deref().filter(|k| !k.is_empty()) else {
            anyhow::bail!(
                "the running daemon does not report recipient keys; upgrade and restart the \
                 tend daemon to use --by-recipient/--recipient"
            );
        };
        groups
            .entry(key)
            .or_insert_with(|| RecipientGroup {
                recipient: key.to_owned(),
                label: sample.to.clone(),
                request_ids: Vec::new(),
            })
            .request_ids
            .push(sample.id.clone());
    }
    let mut groups: Vec<_> = groups.into_values().collect();
    // Largest first, so the noisiest recipient is reviewed first.
    groups.sort_by(|a, b| {
        b.request_ids
            .len()
            .cmp(&a.request_ids.len())
            .then_with(|| a.recipient.cmp(&b.recipient))
    });
    Ok(groups)
}

/// Selected ids the daemon did not report as expired. Only exact when the
/// result sample is complete; a truncated result yields `None`.
pub(super) fn skipped_ids(
    selected: &[String],
    result: &tend::collaboration::ExpireSummary,
) -> Option<Vec<String>> {
    if result.truncated {
        return None;
    }
    let expired: std::collections::HashSet<&str> =
        result.requests.iter().map(|r| r.id.as_str()).collect();
    Some(
        selected
            .iter()
            .filter(|id| !expired.contains(id.as_str()))
            .cloned()
            .collect(),
    )
}

/// The read-only preview argv for one recipient's quiet-notice cleanup. Never
/// executed here; printed for automation. Deliberately has no `--yes` form:
/// a confirmed run re-samples, so it may expire ids this preview never showed.
pub(super) fn recipient_preview_argv(older_than: &str, recipient: &str) -> Vec<String> {
    [
        "tend",
        "msg",
        "expire",
        "--older-than",
        older_than,
        "--quiet-only",
        "--recipient",
        recipient,
    ]
    .map(String::from)
    .into()
}

/// Printed beside every generated recipient selection: automation gets only
/// the read-only preview, never a destructive command.
pub(super) const RECIPIENT_RESAMPLE_WARNING: &str =
    "only the read-only preview is generated; adding --yes by hand re-samples and may also \
     expire notices for this recipient that are not in request_ids (ones that aged in since \
     this preview)";

fn command_line(argv: &[String]) -> String {
    argv.iter()
        .map(|w| crate::worker_cmd::shell_word(w))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Additive, read-only view of one recipient group: its exact sampled ids and
/// the scoped preview command. No destructive argv is generated: a `--yes`
/// run re-samples, so it could expire ids beyond `request_ids` (notices from
/// the same recipient that aged in since this preview). `resample_warning`
/// says so for anyone adding `--yes` by hand.
pub(super) fn recipient_group_selection(
    group: &RecipientGroup,
    older_than: &str,
) -> serde_json::Value {
    let preview = recipient_preview_argv(older_than, &group.recipient);
    serde_json::json!({
        "recipient": group.recipient,
        "label": group.label,
        "eligible": group.request_ids.len(),
        "request_ids": group.request_ids,
        "preview_argv": preview,
        "preview_command": command_line(&preview),
        "resample_warning": RECIPIENT_RESAMPLE_WARNING,
    })
}

/// The additive `selection` object for `--by-recipient --json`. `eligible` is
/// what the bounded sample holds; `deferred` is the stale quiet notices the
/// sample left out (a later run sees them); `exact` is true only when the
/// sample covers every stale quiet notice.
pub(super) fn recipient_listing_selection(
    summary: &tend::collaboration::ExpireSummary,
    groups: &[RecipientGroup],
    older_than: &str,
) -> serde_json::Value {
    let sampled = summary.requests.len();
    serde_json::json!({
        "dry_run": true,
        "older_than": older_than,
        "exact": !summary.truncated,
        "recipients": groups.len(),
        "eligible": sampled,
        "deferred": summary.total.saturating_sub(sampled),
        "groups": groups
            .iter()
            .map(|group| recipient_group_selection(group, older_than))
            .collect::<Vec<_>>(),
    })
}

/// `msg expire --quiet-only --by-recipient`: list every recipient group in the
/// sampled stale quiet notices, without expiring anything.
fn print_recipient_groups(
    summary: &tend::collaboration::ExpireSummary,
    groups: &[RecipientGroup],
    older_than: &str,
    json: bool,
) -> Result<()> {
    if json {
        let value = serde_json::json!({
            "total": summary.total,
            "sampled": summary.requests.len(),
            "truncated": summary.truncated,
            "groups": groups,
            "selection": recipient_listing_selection(summary, groups, older_than),
        });
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    if groups.is_empty() {
        println!("no stale quiet notices older than {older_than}");
        return Ok(());
    }
    for group in groups {
        println!(
            "{}  {} notice(s)  {}",
            group.recipient,
            group.request_ids.len(),
            group.label
        );
    }
    if summary.truncated {
        println!(
            "(grouped a bounded sample of {} of {} notices; rerun after cleanup)",
            summary.requests.len(),
            summary.total
        );
    }
    println!("preview one: tend msg expire --older-than {older_than} --quiet-only --recipient KEY");
    Ok(())
}

/// Why a selected recipient had nothing to expire. A truncated sample cannot
/// tell "none left" from "not sampled this time", so it says which.
pub(super) fn missing_recipient_message(older_than: &str, key: &str, truncated: bool) -> String {
    if truncated {
        format!(
            "recipient {key} is not in this bounded sample of stale quiet notices older than \
             {older_than}; it may still have some. Expire other groups first, then list again \
             with --by-recipient"
        )
    } else {
        format!("no stale quiet notices older than {older_than} for recipient {key}")
    }
}

/// `msg expire --quiet-only --by-recipient | --recipient KEY [--yes]`.
///
/// Candidates and keys come from one daemon quiet-only dry-run sample.
/// Confirmed cleanup is a single quiet-group call carrying the previewed key
/// and ids; the daemon rechecks every id against that key, the age, the
/// quiet-notice and human-decision filters in one transaction.
pub(super) async fn cmd_msg_expire_by_recipient(
    client: &Client,
    older_than: &str,
    dry_run: bool,
    json: bool,
    recipient: Option<&str>,
    yes: bool,
) -> Result<()> {
    let secs = parse_duration_secs(older_than)?;
    anyhow::ensure!(secs > 0, "--older-than must be greater than zero");
    anyhow::ensure!(
        recipient.is_none_or(|key| !key.trim().is_empty()),
        "--recipient must not be blank"
    );
    let summary = client
        .collaboration_expire_summary(secs, true, true, None)
        .await?;
    let groups = group_samples_by_recipient(&summary.requests)?;
    let Some(key) = recipient else {
        return print_recipient_groups(&summary, &groups, older_than, json);
    };
    let Some(group) = groups.iter().find(|group| group.recipient == key) else {
        anyhow::bail!(missing_recipient_message(
            older_than,
            key,
            summary.truncated
        ));
    };
    if !yes || dry_run {
        if json {
            let value = serde_json::json!({
                "dry_run": true,
                "truncated": summary.truncated,
                "group": group,
                "selection": recipient_group_selection(group, older_than),
            });
            println!("{}", serde_json::to_string_pretty(&value)?);
        } else {
            for id in &group.request_ids {
                println!("would expire  {id}  -> {}", group.label);
            }
            if summary.truncated {
                println!("(from a bounded sample; rerun after cleanup for the rest)");
            }
            println!(
                "{} notice(s) would expire; add --yes to expire them",
                group.request_ids.len()
            );
        }
        return Ok(());
    }
    let result = client
        .collaboration_expire_quiet_group(secs, &group.recipient, &group.request_ids)
        .await?;
    let skipped = skipped_ids(&group.request_ids, &result);
    if json {
        let value = serde_json::json!({
            "dry_run": false,
            "recipient": group.recipient,
            "expired": result.total,
            "expired_ids": result.requests.iter().map(|r| &r.id).collect::<Vec<_>>(),
            "truncated": result.truncated,
            "skipped": skipped,
        });
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        for request in &result.requests {
            println!("expired  {}  -> {}", request.id, group.label);
        }
        match &skipped {
            Some(ids) => {
                for id in ids {
                    println!("skipped  {id}  (no longer eligible)");
                }
            }
            None => println!("(showing a bounded sample of expired notices)"),
        }
        println!(
            "{} of {} notice(s) expired",
            result.total,
            group.request_ids.len()
        );
    }
    Ok(())
}

// Only an unpinned, untracked pane can be an ordinary operator terminal.
// A missing pinned agent or a transport/permission failure must stay an error.
pub(super) fn is_operator_list_origin(
    origin: &CollaborationOrigin,
    error: &tend::ipc::RuntimeError,
) -> bool {
    origin.agent_session_id.is_none()
        && matches!(error, tend::ipc::RuntimeError::Daemon(message)
            if message.starts_with("collaboration origin is not a hook-correlated tracked pane agent:"))
}

#[allow(clippy::too_many_arguments)] // CLI scope, filters and output flags
#[allow(clippy::too_many_lines)] // one listing path spans metadata, progress and full views
pub(super) async fn cmd_msg_list(
    client: &Client,
    origin: &CollaborationOrigin,
    mailbox: &str,
    scope: &str,
    filters: &CollaborationListFilters,
    request_id: Option<&str>,
    after_update: Option<u64>,
    full: bool,
    json: bool,
) -> Result<()> {
    if request_id.is_none() && scope == "auto" {
        return cmd_msg_list_page(
            client,
            origin,
            collaboration_mailbox(mailbox)?,
            MailboxScope::Caller,
            filters,
            full,
            json,
            true,
        )
        .await;
    }
    let scope = if scope == "auto" {
        match client.collaboration_context(origin).await {
            Ok(_) => MailboxScope::Caller,
            Err(error) if is_operator_list_origin(origin, &error) => MailboxScope::Room,
            Err(error) => return Err(error.into()),
        }
    } else {
        collaboration_list_scope(scope)?
    };
    // A widened listing is the operator asking what the fleet is saying, not
    // the pane agent asking after its own inbox — so it goes out under the
    // console identity the daemon requires for it.
    let listing_origin = CollaborationOrigin {
        console: !matches!(scope, MailboxScope::Caller),
        ..origin.clone()
    };
    let mailbox = collaboration_mailbox(mailbox)?;
    let requests = if let Some(id) = request_id {
        let request = if after_update.is_some() {
            client
                .collaboration_peek_view(
                    &listing_origin,
                    id,
                    tend::collaboration::CollaborationReadView::Progress {
                        after_update: after_update.unwrap_or(0),
                    },
                )
                .await?
        } else {
            client
                .collaboration_get_view(
                    &listing_origin,
                    id,
                    if full {
                        tend::collaboration::CollaborationReadView::Full
                    } else {
                        tend::collaboration::CollaborationReadView::Metadata
                    },
                )
                .await?
        };
        if matches!(scope, MailboxScope::Room) {
            let room = client
                .collaboration_context(&listing_origin)
                .await?
                .current
                .room;
            if request.from.room != room && request.to.room != room {
                anyhow::bail!("request {id} is outside the selected room");
            }
        }
        if let Some(after) = after_update {
            if json {
                let value = collaboration_output::progress(&request, after);
                println!("{}", serde_json::to_string(&value)?);
            } else {
                if !request.updates.iter().any(|u| u.sequence > after) {
                    println!("No new updates.");
                }
                for update in request.updates.iter().filter(|u| u.sequence > after) {
                    // An external participant's body is untrusted content Tend
                    // never typed: escape terminal control characters so it
                    // cannot rewrite the operator's screen, and flag the source.
                    let marker = if update.author.is_external() {
                        " [external/untrusted]"
                    } else {
                        ""
                    };
                    println!(
                        "{}{}  {}",
                        update.sequence,
                        marker,
                        collaboration_output::sanitize_terminal(&update.body)
                    );
                }
            }
            return Ok(());
        }
        vec![request]
    } else {
        return cmd_msg_list_page(
            client,
            &listing_origin,
            mailbox,
            scope,
            filters,
            full,
            json,
            false,
        )
        .await;
    };
    let total = requests
        .iter()
        .filter(|request| filters.matches(request))
        .count();
    let requests = filters.apply(requests);
    if requests.len() < total.saturating_sub(filters.offset) {
        eprintln!("Showing {} of {total} matching messages; next page: --offset {} (or --limit 0 for all).", requests.len(), filters.offset.saturating_add(requests.len()));
    }
    print_collaboration_messages(&requests, json, full, origin, scope, true)
}

#[allow(clippy::too_many_arguments)] // Existing display flags plus server-side auto scope.
pub(super) async fn cmd_msg_list_page(
    client: &Client,
    origin: &CollaborationOrigin,
    mailbox: RequestMailbox,
    mut scope: MailboxScope,
    filters: &CollaborationListFilters,
    full: bool,
    json: bool,
    mut auto_scope: bool,
) -> Result<()> {
    let mut query = tend::collaboration::CollaborationQuery {
        since: filters.range.as_ref().and_then(|range| range.since_at),
        until: filters.range.as_ref().and_then(|range| range.until_at),
        until_exclusive: true,
        workspace_id: filters.workspace_id.clone(),
        work_id: filters.work_id.clone(),
        thread_id: filters.thread_id.clone(),
        kind: filters.kind,
        status: filters.status,
        window: filters.window.clone(),
        ..Default::default()
    };
    let wanted = filters
        .limit
        .filter(|limit| *limit != 0)
        .unwrap_or(usize::MAX);
    let mut requests = Vec::new();
    let mut offset = filters.offset;
    let mut total = None;
    loop {
        query.limit = Some(wanted.saturating_sub(requests.len()).min(500));
        let view = if full {
            tend::collaboration::CollaborationReadView::Full
        } else {
            tend::collaboration::CollaborationReadView::Metadata
        };
        let listing_origin = if auto_scope {
            origin.clone()
        } else {
            CollaborationOrigin {
                console: !matches!(scope, MailboxScope::Caller),
                ..origin.clone()
            }
        };
        let result = client
            .collaboration_query_result(
                &listing_origin,
                mailbox,
                scope,
                &query,
                offset,
                view,
                auto_scope,
            )
            .await?;
        scope = result.scope;
        auto_scope = false;
        if let Some(legacy) = result.legacy_requests {
            total = Some(result.page.total);
            requests = filters.apply(legacy);
            break;
        }
        let page = result.page;
        total.get_or_insert(page.total);
        let done = !page.has_more || page.requests.is_empty();
        requests.extend(page.requests);
        if done || requests.len() >= wanted {
            break;
        }
        // A newly arrived message must not shift later pages and duplicate rows.
        query.cursor = Some(page.next_cursor.ok_or_else(|| {
            anyhow::anyhow!("daemon returned more history without a continuation cursor")
        })?);
        offset = 0;
    }
    let total = total.unwrap_or(0);
    if requests.len() < total.saturating_sub(filters.offset) {
        eprintln!("Showing {} of {total} matching messages; next page: --offset {} (or --limit 0 for all).", requests.len(), filters.offset.saturating_add(requests.len()));
    }
    print_collaboration_messages(&requests, json, full, origin, scope, false)
}

pub(super) fn read_collaboration_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    use std::io::Read as _;
    let mut data = Vec::new();
    std::fs::File::open(path)?
        .take(65537)
        .read_to_end(&mut data)?;
    if data.len() > 65536 {
        anyhow::bail!("collaboration JSON file exceeds 64 KiB");
    }
    serde_json::from_slice(&data).map_err(Into::into)
}

pub(super) fn render_inbox_request(request: &tend::collaboration::CollaborationRequest) -> String {
    let mut text = format!(
        "{}  {:?} from {}  {:?}  expects_reply={}\n  {}",
        request.id,
        request.kind,
        request.from.label(),
        request.work_mode,
        request.expects_reply,
        request.body
    );
    // Preserve the complete execution contract without requiring another full read.
    let contract = collaboration_output::message(request, true);
    for key in [
        "task_contract",
        "attempt",
        "supersedes_request_id",
        "superseded_by",
        "paths",
        "artifacts",
        "links",
        "updates",
        "human_action",
        "interruption",
    ] {
        if let Some(value) = contract
            .get(key)
            .filter(|v| !v.is_null() && !v.as_array().is_some_and(Vec::is_empty))
        {
            use std::fmt::Write as _;
            let _ = write!(text, "\n  {key}: {value}");
        }
    }
    text
}

pub(super) async fn cmd_msg_wait(
    client: &Client,
    origin: &CollaborationOrigin,
    request_id: &str,
    timeout_secs: u64,
    body: bool,
    full: bool,
    output: Option<&Path>,
) -> Result<()> {
    let request = client
        .collaboration_wait_view(
            origin,
            request_id,
            timeout_secs,
            if full {
                tend::collaboration::CollaborationReadView::Full
            } else {
                tend::collaboration::CollaborationReadView::Outcome
            },
        )
        .await?;
    if !request.status.is_terminal() && body {
        eprintln!("wait deadline reached for {request_id}; no final reply received");
        std::process::exit(2);
    }
    let text = render_reply_output(&request, body, full)?;
    if let Some(path) = output {
        std::fs::write(path, text).with_context(|| format!("write reply to {}", path.display()))?;
    } else {
        println!("{text}");
    }
    if !request.status.is_terminal() {
        // No work judgement: this invocation reached its wait deadline.
        std::process::exit(2);
    }
    Ok(())
}

pub(super) fn render_reply_output(
    request: &tend::collaboration::CollaborationRequest,
    body: bool,
    full: bool,
) -> Result<String> {
    if body {
        let reply =
            request.reply.as_ref().ok_or_else(|| {
                match collaboration_output::launch_closure(request) {
                    Some(closure) => anyhow::anyhow!(
                        "{}: no final reply for {}. {}",
                        collaboration_output::LAUNCH_CLOSURE_REASON,
                        request.id,
                        closure["next_action"].as_str().unwrap_or_default()
                    ),
                    None => anyhow::anyhow!("no final reply received for {}", request.id),
                }
            })?;
        // A reply to an external assignment is untrusted content the external
        // participant wrote: escape terminal controls and mark the source so it
        // cannot rewrite the operator's screen or pass as a trusted local result.
        if request.to.is_external() {
            return Ok(format!(
                "[external/untrusted] {}",
                collaboration_output::sanitize_terminal(&reply.body)
            ));
        }
        return Ok(reply.body.clone());
    }
    if full {
        return Ok(serde_json::to_string(request)?);
    }
    let mut value = collaboration_output::outcome(request);
    if !request.status.is_terminal() {
        value["reason"] = serde_json::json!("timeout");
    }
    Ok(serde_json::to_string(&value)?)
}

/// What `send`, `reply`, and `cancel` say when they worked.
///
/// They used to print the whole stored request — every timestamp, every
/// `null` — which buries the two facts the caller wants (it went through, and
/// whether an answer is coming). `--json` acknowledges without body echoes;
/// `--json --full` opts into the legacy record.
pub(super) fn print_collaboration_receipt(
    request: &tend::collaboration::CollaborationRequest,
    json: bool,
    full: bool,
) {
    if json {
        println!("{}", collaboration_output::acknowledgement(request, full));
        return;
    }
    match request.status {
        RequestStatus::Cancelled => println!("cancelled  {}", request.id),
        RequestStatus::Queued if request.review_held() => println!(
            "held  {}  to {}  ({})",
            request.id,
            request.to.label(),
            request.review_handoff_instruction()
        ),
        RequestStatus::Queued if request.protected_review.is_some() => println!(
            "queued  {}  to {}  (mailbox notice)",
            request.id,
            request.to.label()
        ),
        RequestStatus::Queued if collaboration_output::awaits_registration(request) => println!(
            "queued  {}  to {}  ({})",
            request.id,
            request.to.label(),
            collaboration_output::registration_hint(request)
        ),
        RequestStatus::Queued if request.awaits_turn_boundary(&request.to) => println!(
            "queued  {}  to {}  ({})",
            request.id,
            request.to.label(),
            collaboration_output::primary_turn_hint(request)
        ),
        RequestStatus::Queued if request.local_notice_receipt() => println!(
            "queued  {}  to {}  ({})",
            request.id,
            request.to.label(),
            collaboration_output::NOTICE_HINT
        ),
        RequestStatus::Queued
            if !request.bypasses_primary_protection() && !request.to.accepts_peer_work() =>
        {
            println!(
                "queued  {}  to {}  (protected primary; explicit acceptance required)",
                request.id,
                request.to.label()
            );
            println!("For a generic peer request, cancel this queued request first (`tend msg cancel {}`), then use `tend peer {} BODY` to reuse or create a worker.", request.id, request.to.pane);
        }
        // A reply on the request means this was `msg reply`, not `msg send`.
        _ if request.reply.is_some() => {
            println!("replied  {}  to {}", request.id, request.from.label());
        }
        _ => {
            let awaiting = if request.expects_reply {
                "awaiting reply"
            } else {
                "no reply expected"
            };
            let withdrew = if request.withdrew_reply_wakes.is_empty() {
                String::new()
            } else {
                format!(
                    "; reply wake withdrawn for {}",
                    request.withdrew_reply_wakes.join(", ")
                )
            };
            println!(
                "sent  {}  to {}  ({awaiting}{withdrew})",
                request.id,
                request.to.label()
            );
        }
    }
}

/// Where a participant sits, for listings that span more than one room.
///
/// A room id alone (`@7` on some socket) tells an operator nothing; the tmux
/// names they navigate by do. Fall back to the ids only when the scan that
/// would have supplied the names has not run yet.
pub(super) fn participant_location(participant: &Participant) -> String {
    if participant.console {
        return "console".to_string();
    }
    let session = participant
        .tmux_session_name
        .as_deref()
        .or(participant.tmux_session_id.as_deref())
        .unwrap_or("?");
    let window = participant
        .window_name
        .as_deref()
        .unwrap_or(&participant.room.window_id);
    format!("{session}:{window}")
}

pub(super) fn render_message_list(
    requests: &[tend::collaboration::CollaborationRequest],
    full: bool,
    exact_request: bool,
) -> Result<String> {
    if full {
        return Ok(serde_json::to_string_pretty(requests)?);
    }
    let values = requests
        .iter()
        .map(|request| -> Result<serde_json::Value> {
            let mut value = collaboration_output::message(request, false);
            if exact_request {
                value["delivery_diagnostics"] = collaboration_output::delivery_diagnostics(request);
            }
            let object = value.as_object_mut().expect("message is an object");
            let id = object.remove("request_id").expect("message has an id");
            object.insert("id".into(), id);
            // Preserve CLI filter consumers; this is the stored declaration, not a task judgement.
            object.insert("status".into(), serde_json::json!(request.status));
            object.insert(
                "created_at".into(),
                serde_json::json!(request
                    .created_at
                    .format(&time::format_description::well_known::Rfc3339)?),
            );
            Ok(value)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(serde_json::to_string(&values)?)
}

pub(super) fn print_collaboration_messages(
    requests: &[tend::collaboration::CollaborationRequest],
    json: bool,
    full: bool,
    origin: &CollaborationOrigin,
    scope: MailboxScope,
    exact_request: bool,
) -> Result<()> {
    if json {
        println!("{}", render_message_list(requests, full, exact_request)?);
    } else if requests.is_empty() {
        println!("No collaboration messages.");
    } else {
        for request in requests {
            // Past the caller's own mailbox there is no "the other end" to
            // name: the operator is reading other agents' traffic, so both
            // ends and the window each sits in have to be on the line.
            let direction = if matches!(scope, MailboxScope::Caller) {
                if request.from.pane == origin.pane
                    && origin
                        .socket
                        .as_deref()
                        .is_none_or(|socket| request.from.socket.as_deref() == Some(socket))
                {
                    format!("to {}", request.to.label())
                } else {
                    format!("from {}", request.from.label())
                }
            } else {
                format!(
                    "{} [{}] -> {} [{}]",
                    request.from.label(),
                    participant_location(&request.from),
                    request.to.label(),
                    participant_location(&request.to),
                )
            };
            // Only when it is worth knowing. `matched` is every ordinary
            // request, and printing the caller's pid and pane on each of them
            // turns a mailbox into a debug log — which is what a first look at
            // `tend msg list` used to be.
            let provenance = request
                .provenance
                .as_ref()
                .filter(|p| p.origin_match != CollaborationOriginMatch::Matched)
                .map_or_else(String::new, |p| {
                    let caller = p
                        .observed_pane
                        .as_deref()
                        .map_or_else(|| "pane=?".into(), |pane| format!("pane={pane}"));
                    let pid = p
                        .caller_pid
                        .map_or_else(String::new, |pid| format!(" pid={pid}"));
                    format!("  [via {} {caller}{pid} {}]", p.client_kind, p.origin_match)
                });
            println!(
                "{}  {:?}  {:?}  {}{}",
                request.id, request.status, request.kind, direction, provenance
            );
            if exact_request {
                let details = collaboration_output::delivery_diagnostics(request);
                let fields = details.as_object().expect("delivery details are an object");
                println!(
                    "  {}",
                    fields["next_action"].as_str().expect("next action is text")
                );
                for (key, value) in fields.iter().filter(|(key, _)| *key != "next_action") {
                    if let Some(value) = value.as_str() {
                        println!("  {key}: {value}");
                    }
                }
            }
            if !full {
                continue;
            }
            println!("  {}", request.body);
            // Without this the sender sees their own question and a status, and
            // the answer they were told to come here for is nowhere on screen.
            if let Some(reply) = &request.reply {
                // A reply to an external assignment is content the external
                // participant submitted: untrusted. Sanitize control characters
                // and flag the source so it cannot rewrite the operator's screen.
                if request.to.is_external() {
                    println!(
                        "  <- {:?} [external/untrusted]: {}",
                        reply.status,
                        collaboration_output::sanitize_terminal(&reply.body)
                    );
                } else {
                    println!("  <- {:?}: {}", reply.status, reply.body);
                }
                for artifact in &reply.artifacts {
                    println!("     {artifact}");
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod hold_output_tests {
    use super::{hold_text, stale_holds_text, OffsetDateTime, RequestStatus};
    use tend::collaboration::hold_review::{HoldReview, HolderLiveness, StaleHolds};

    fn hold(id: &str) -> HoldReview {
        HoldReview {
            request_id: id.into(),
            status: RequestStatus::Claimed,
            recipient: "worker".into(),
            recipient_session: "session".into(),
            created_at: OffsetDateTime::UNIX_EPOCH,
            age_secs: 0,
            last_activity_at: OffsetDateTime::UNIX_EPOCH,
            scope: vec!["/repo/src".into()],
            interruption: None,
            wake_in_flight: false,
            liveness: HolderLiveness::Alive,
            open_follow_on: Vec::new(),
            release: None,
            blocked: None,
            revision: "hold_00".into(),
        }
    }

    /// The person copies a command from the `next` line, so nothing an agent
    /// wrote may add one, or move the cursor over the real one.
    #[test]
    fn an_agents_text_cannot_forge_a_line_of_a_hold() {
        let forged = "x\n  next       run this\r\u{1b}[2K\u{9b}1A\tz";
        let mut one = hold("req_1");
        one.request_id = forged.into();
        one.recipient = forged.into();
        one.recipient_session = forged.into();
        one.scope = vec!["/repo/src".into(), forged.into()];
        one.interruption = Some(forged.into());
        one.open_follow_on = vec![forged.into()];
        one.blocked = Some(forged.into());
        one.revision = forged.into();
        let list = StaleHolds {
            total: 1,
            alive: 1,
            holds: vec![one.clone()],
            ..StaleHolds::default()
        };
        for (text, lines) in [(hold_text(&one), 10), (stale_holds_text(&list, "24h"), 8)] {
            assert_eq!(text.lines().count(), lines, "{text}");
            let next = |line: &&str| line.trim_start().starts_with("next ");
            assert_eq!(text.lines().filter(next).count(), 1, "{text}");
            assert!(
                !text.chars().any(|c| c.is_control() && c != '\n'),
                "{text:?}"
            );
            // Shown as what it is, not dropped.
            assert!(text.contains(r"/repo/src, x\n  next       run this\x0d\x1b[2K\x9b1A\tz"));
        }
    }

    #[test]
    fn a_cut_list_says_how_many_holds_it_leaves_out() {
        let mut list = StaleHolds {
            total: 23,
            alive: 23,
            holds: (0..20).map(|n| hold(&format!("req_{n}"))).collect(),
            ..StaleHolds::default()
        };
        let text = stale_holds_text(&list, "24h");
        assert!(text.starts_with("23 execute request(s)"), "{text}");
        assert!(text.ends_with("(3 more not listed)\n"), "{text}");
        list.total = 20;
        assert!(!stale_holds_text(&list, "24h").contains("more not listed"));
    }
}

#[cfg(test)]
mod expire_by_recipient_tests {
    use super::{
        group_samples_by_recipient, missing_recipient_message, recipient_group_selection,
        recipient_listing_selection, skipped_ids,
    };
    use crate::{Args, Cmd, MsgCmd};
    use clap::Parser;
    use tend::collaboration::{ExpireSample, ExpireSummary, RequestKind};

    fn sample(id: &str, to: &str, key: Option<&str>) -> ExpireSample {
        ExpireSample {
            id: id.into(),
            kind: RequestKind::Notice,
            from: "%1".into(),
            to: to.into(),
            created_at: "2026-12-01".into(),
            recipient_key: key.map(Into::into),
        }
    }

    #[test]
    fn groups_by_daemon_key_not_by_label() {
        // A reused pane with a new session: same label, distinct daemon keys.
        let rows = [
            sample("req-old", "rmux:%7", Some("rcpt-old")),
            sample("req-new", "rmux:%7", Some("rcpt-new")),
            sample("req-old-2", "rmux:%7", Some("rcpt-old")),
        ];
        let groups = group_samples_by_recipient(&rows).unwrap();
        assert_eq!(groups.len(), 2);
        // Largest group first, keyed and labelled from the sample.
        assert_eq!(groups[0].recipient, "rcpt-old");
        assert_eq!(groups[0].label, "rmux:%7");
        assert_eq!(groups[0].request_ids, vec!["req-old", "req-old-2"]);
        assert_eq!(groups[1].request_ids, vec!["req-new"]);
    }

    #[test]
    fn a_sample_without_a_daemon_key_fails_closed() {
        for missing in [None, Some("")] {
            let rows = [
                sample("a", "%1", Some("rcpt-a")),
                sample("b", "%2", missing),
            ];
            let error = group_samples_by_recipient(&rows).unwrap_err().to_string();
            assert!(error.contains("upgrade"), "{error}");
        }
        assert!(group_samples_by_recipient(&[]).unwrap().is_empty());
    }

    #[test]
    fn skipped_ids_are_exact_only_for_a_complete_result() {
        let selected = vec!["a".to_string(), "b".to_string()];
        let result = ExpireSummary {
            total: 1,
            requests: vec![sample("a", "%1", None)],
            truncated: false,
        };
        assert_eq!(skipped_ids(&selected, &result), Some(vec!["b".to_string()]));
        let truncated = ExpireSummary {
            truncated: true,
            ..result
        };
        assert_eq!(skipped_ids(&selected, &truncated), None);
    }

    #[test]
    fn listing_selection_counts_sampled_and_deferred_and_scopes_each_command() {
        let rows = vec![
            sample("r1", "rmux:%7", Some("rcpt-a")),
            sample("r2", "rmux:%8", Some("rcpt-b")),
            sample("r3", "rmux:%7", Some("rcpt-a")),
        ];
        let groups = group_samples_by_recipient(&rows).unwrap();
        let summary = ExpireSummary {
            total: 10,
            requests: rows,
            truncated: true,
        };
        let value = recipient_listing_selection(&summary, &groups, "24h");
        assert_eq!(value["dry_run"], true);
        assert_eq!(value["exact"], false, "a truncated sample is not exact");
        assert_eq!(value["eligible"], 3);
        assert_eq!(value["deferred"], 7);
        assert_eq!(value["recipients"], 2);
        let first = &value["groups"][0];
        assert_eq!(first["recipient"], "rcpt-a");
        assert_eq!(first["eligible"], 2);
        assert_eq!(first["request_ids"], serde_json::json!(["r1", "r3"]));
        assert_eq!(
            first["preview_command"],
            "tend msg expire --older-than 24h --quiet-only --recipient rcpt-a"
        );
        assert!(first["resample_warning"]
            .as_str()
            .unwrap()
            .contains("re-samples"));

        // No destructive command is generated for any group: a `--yes` run
        // re-samples and could reach ids beyond the previewed request_ids.
        for group in value["groups"].as_array().unwrap() {
            let object = group.as_object().unwrap();
            assert!(!object.contains_key("expire_argv"));
            assert!(!object.contains_key("expire_command"));
            let rendered = serde_json::to_string(group).unwrap();
            assert!(!rendered.contains("\"--yes\""), "{rendered}");
            assert!(!group["preview_command"].as_str().unwrap().contains("--yes"));
        }

        // The preview argv parses back into a single-recipient, quiet-only,
        // unconfirmed run.
        let argv: Vec<String> = serde_json::from_value(first["preview_argv"].clone()).unwrap();
        let Some(Cmd::Msg {
            action:
                MsgCmd::Expire {
                    recipient,
                    yes,
                    quiet_only,
                    by_recipient,
                    request_id,
                    dry_run,
                    ..
                },
        }) = Args::try_parse_from(&argv).unwrap().cmd
        else {
            panic!("expected msg expire from {argv:?}");
        };
        assert_eq!(recipient.as_deref(), Some("rcpt-a"));
        assert!(quiet_only && !by_recipient && request_id.is_none() && !dry_run);
        assert!(!yes, "the generated argv never confirms");

        // A complete sample is exact with nothing deferred.
        let complete = ExpireSummary {
            total: 3,
            truncated: false,
            ..summary
        };
        let value = recipient_listing_selection(&complete, &groups, "24h");
        assert_eq!(value["exact"], true);
        assert_eq!(value["deferred"], 0);
        let empty = ExpireSummary {
            total: 0,
            requests: vec![],
            truncated: false,
        };
        let value = recipient_listing_selection(&empty, &[], "24h");
        assert_eq!(value["groups"], serde_json::json!([]));
    }

    #[test]
    fn printed_recipient_commands_quote_odd_words() {
        let group = super::RecipientGroup {
            recipient: "rcpt-$(id)".into(),
            label: "%1".into(),
            request_ids: vec!["r".into()],
        };
        let value = recipient_group_selection(&group, "1h");
        assert_eq!(value["preview_argv"][7], "rcpt-$(id)", "argv is raw");
        assert!(value["preview_command"]
            .as_str()
            .unwrap()
            .ends_with("--recipient 'rcpt-$(id)'"));
        assert!(value.get("expire_argv").is_none());
        assert!(value.get("expire_command").is_none());
    }

    #[test]
    fn a_recipient_missing_from_a_truncated_sample_is_not_called_empty() {
        let exact = missing_recipient_message("24h", "rcpt-x", false);
        assert!(exact.starts_with("no stale quiet notices"), "{exact}");
        let partial = missing_recipient_message("24h", "rcpt-x", true);
        assert!(partial.contains("bounded sample") && partial.contains("may still"));
    }

    #[test]
    fn recipient_cleanup_flags_are_opt_in_and_guarded() {
        let parse = |extra: &[&str]| {
            let mut argv = vec!["tend", "msg", "expire", "--older-than", "24h"];
            argv.extend_from_slice(extra);
            Args::try_parse_from(argv)
        };
        // Grouping and selection are only for quiet notices.
        assert!(parse(&["--by-recipient"]).is_err());
        assert!(parse(&["--recipient", "rcpt-x"]).is_err());
        // Confirmation needs a selected recipient and cannot be a dry run.
        assert!(parse(&["--quiet-only", "--yes"]).is_err());
        assert!(parse(&[
            "--quiet-only",
            "--recipient",
            "rcpt-x",
            "--yes",
            "--dry-run"
        ])
        .is_err());
        // Exact-id and recipient selection do not combine.
        assert!(parse(&["--quiet-only", "--recipient", "k", "--request-id", "r"]).is_err());
        assert!(parse(&["--quiet-only", "--by-recipient", "--recipient", "k"]).is_err());

        let args = parse(&["--quiet-only", "--recipient", "rcpt-x"]).unwrap();
        let Some(Cmd::Msg {
            action: MsgCmd::Expire { recipient, yes, .. },
        }) = args.cmd
        else {
            panic!("expected msg expire");
        };
        assert_eq!(recipient.as_deref(), Some("rcpt-x"));
        assert!(!yes, "selection alone only previews");
        assert!(parse(&["--quiet-only", "--recipient", "rcpt-x", "--yes"]).is_ok());
        assert!(parse(&["--quiet-only", "--by-recipient", "--json"]).is_ok());
        // The existing exact-id flow is unchanged.
        assert!(parse(&["--quiet-only", "--request-id", "r", "--dry-run"]).is_ok());
    }
}

#[cfg(test)]
mod reply_output_tests {
    use super::render_reply_output;
    use tend::collaboration::{CollaborationReply, Participant, RequestStatus};
    use time::OffsetDateTime;

    fn external_reply(body: &str) -> tend::collaboration::CollaborationRequest {
        let mut request = crate::collaboration_output::fixture();
        request.to = Participant::external("dots", "eng-1");
        request.status = RequestStatus::Completed;
        request.reply = Some(CollaborationReply {
            submission: None,
            operator_approval: None,
            status: RequestStatus::Completed,
            body: body.into(),
            artifacts: vec![],
            at: OffsetDateTime::UNIX_EPOCH,
            report: None,
        });
        request
    }

    #[test]
    fn wait_body_marks_and_sanitizes_an_external_reply() {
        // Finding 5: `tend msg wait --body` wrote the reply string straight to
        // stdout. A reply to an external assignment is untrusted: it must be
        // escaped and prefixed so it cannot rewrite the operator's terminal or
        // pass as a trusted local result.
        let request = external_reply("done\u{1b}[2Jwiped");
        let rendered = render_reply_output(&request, true, false).unwrap();
        assert!(
            rendered.starts_with("[external/untrusted] "),
            "external reply is marked, got {rendered:?}"
        );
        assert!(!rendered.contains('\u{1b}'), "escape control is sanitized");
        assert!(rendered.contains("\\x1b"));
    }

    #[test]
    fn wait_reports_a_worker_launch_closure_with_safe_recovery() {
        let request = crate::collaboration_output::launch_closed_fixture("pane vanished");
        let error = render_reply_output(&request, true, false)
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("worker_launch_closed_before_delivery"),
            "{error}"
        );
        assert!(error.contains("does not retry automatically") && error.contains("verify"));
        let value: serde_json::Value =
            serde_json::from_str(&render_reply_output(&request, false, false).unwrap()).unwrap();
        assert_eq!(value["reason"], "worker_launch_closed_before_delivery");
        assert_eq!(
            value["delivery_diagnostics"]["stage"],
            "closed_before_delivery"
        );
        assert!(!value.to_string().contains(&request.body));
    }

    #[test]
    fn wait_body_leaves_a_local_reply_verbatim() {
        let mut request = crate::collaboration_output::fixture();
        request.status = RequestStatus::Completed;
        request.reply = Some(CollaborationReply {
            submission: None,
            operator_approval: None,
            status: RequestStatus::Completed,
            body: "trusted local result".into(),
            artifacts: vec![],
            at: OffsetDateTime::UNIX_EPOCH,
            report: None,
        });
        let rendered = render_reply_output(&request, true, false).unwrap();
        assert_eq!(rendered, "trusted local result");
    }
}
