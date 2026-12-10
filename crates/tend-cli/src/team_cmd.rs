use std::io::{BufRead, IsTerminal, Read};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Args as ClapArgs, Parser, Subcommand};
use tend::ipc::Client;
use tend::review::{ActorKind, DispositionKind, ReviewActor, ReviewItem, ReviewTarget};
use tend::team::review::{Decision, LocalReviewSource, NewReview, WorkReview};
use tend::team::share::ShareableWorkFields;
use uuid::Uuid;

#[derive(Debug, Parser)]
pub(crate) struct Args {
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Request review of an explicitly selected local result.
    RequestReview {
        #[command(flatten)]
        target: ReviewTargetArgs,
        #[arg(long)]
        local_review: String,
        #[arg(long)]
        reviewer: String,
        /// Reuse this ID for a retry of the same request.
        #[arg(long)]
        request_id: Uuid,
        /// Share this text instead of sending the local result summary verbatim.
        #[arg(long)]
        summary: Option<String>,
        /// Confirm sharing the selected summary and local result reference.
        #[arg(long)]
        yes: bool,
    },
    /// Read team decisions, optionally compare or apply one to a local review.
    Decisions {
        #[command(flatten)]
        target: ReviewTargetArgs,
        #[arg(long)]
        local_review: Option<String>,
        /// Explicitly apply this team review decision to --local-review.
        #[arg(long, requires = "local_review")]
        apply: Option<Uuid>,
    },
    /// Print the shareable fields of a durable local Work as JSON.
    Preview {
        /// Local Work in WORK or WORKSPACE/WORK form.
        work: String,
        /// Local workspace for an unqualified Work key.
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Publish a local Work to a team workspace using its scoped CLI token.
    Publish {
        /// Local Work in WORK or WORKSPACE/WORK form.
        work: String,
        /// Local workspace for an unqualified Work key.
        #[arg(long)]
        workspace: Option<String>,
        /// Team service origin.
        #[arg(long)]
        service: String,
        /// Destination workspace ID shown in the team board.
        #[arg(long)]
        team_workspace: String,
        /// Read the bearer token from this owner-only file. Otherwise, read it from stdin.
        #[arg(long)]
        token_file: Option<PathBuf>,
        /// Create a separate team record if the local key was reused.
        #[arg(long, conflicts_with = "attach_to")]
        create_new: bool,
        /// Attach a reused local key to an existing team Work ID.
        #[arg(long)]
        attach_to: Option<Uuid>,
        /// Confirm the fields shown by `tend team preview` should be shared.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, ClapArgs)]
struct ReviewTargetArgs {
    /// ID returned by team publish.
    work: Uuid,
    #[arg(long)]
    service: String,
    #[arg(long)]
    team_workspace: String,
    #[arg(long)]
    token_file: Option<PathBuf>,
}

impl ReviewTargetArgs {
    fn request(&self, method: reqwest::Method) -> Result<reqwest::RequestBuilder> {
        let base = publish_url(&self.service, &self.team_workspace)?;
        let endpoint = base.join(&format!("work/{}/reviews", self.work))?;
        let token = read_token(self.token_file.as_deref())?;
        Ok(http_client()?.request(method, endpoint).bearer_auth(token))
    }
}

pub(crate) async fn run(args: Args, client: &Client) -> Result<()> {
    let cwd = std::env::current_dir().context("reading the current directory")?;
    match args.action {
        Action::RequestReview {
            target,
            local_review,
            reviewer,
            request_id,
            summary,
            yes,
        } => {
            request_review(
                client,
                target,
                &local_review,
                reviewer,
                request_id,
                summary,
                yes,
            )
            .await?;
        }
        Action::Decisions {
            target,
            local_review,
            apply,
        } => {
            decisions(client, target, local_review.as_deref(), apply).await?;
        }
        Action::Preview { work, workspace } => {
            let identity = crate::work_backlog::identity(&work, workspace.as_deref(), &cwd)?;
            let record = client
                .work_record_show_newest(&identity, Some(1))
                .await?
                .record
                .with_context(|| format!("{} has no durable local Work record", identity.key()))?;
            let preview = serde_json::json!({
                "work": record.identity.key(),
                "fields": ShareableWorkFields::from_local(&record, None),
            });
            println!("{}", serde_json::to_string_pretty(&preview)?);
        }
        Action::Publish {
            work,
            workspace,
            service,
            team_workspace,
            token_file,
            create_new,
            attach_to,
            yes,
        } => {
            if !yes {
                bail!("review `tend team preview {work}` and pass --yes to publish");
            }
            let endpoint = publish_url(&service, &team_workspace)?;
            let identity = crate::work_backlog::identity(&work, workspace.as_deref(), &cwd)?;
            let preview = client
                .team_work_preview(&identity)
                .await?
                .context("the running tendd does not support team publication")?;
            let token = read_token(token_file.as_deref())?;
            let http = http_client()?;
            let response = http
                .post(endpoint)
                .bearer_auth(token)
                .json(&serde_json::json!({
                    "work": preview,
                    "create_new": create_new,
                    "attach_to": attach_to,
                }))
                .send()
                .await
                .context("publishing Work to Tend Team")?;
            if response.status() == reqwest::StatusCode::CONFLICT {
                bail!(
                    "this local Work key was reused. Pass --create-new or --attach-to TEAM_WORK_ID"
                );
            }
            if !response.status().is_success() {
                bail!("team service refused publication ({})", response.status());
            }
            let published: serde_json::Value = response.json().await?;
            let id = published["id"]
                .as_str()
                .context("team service did not return a Work ID")?;
            println!("{}", Uuid::parse_str(id)?);
        }
    }
    Ok(())
}

fn http_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()?)
}

async fn request_review(
    client: &Client,
    target: ReviewTargetArgs,
    id: &str,
    reviewer: String,
    request_id: Uuid,
    summary: Option<String>,
    yes: bool,
) -> Result<()> {
    let item = client.review_get(id).await?;
    let ReviewTarget::Work {
        workspace, work, ..
    } = &item.target
    else {
        bail!("select a local result attached to a Work");
    };
    let identity = tend::work::WorkIdentity::new(workspace, work);
    let source = client
        .team_work_preview(&identity)
        .await?
        .context("the running tendd does not support team publication")?
        .source;
    let input = NewReview {
        id: request_id,
        reviewer,
        summary: summary.unwrap_or(item.summary),
        evidence: None,
        local_review: Some(LocalReviewSource {
            id: item.id,
            generation: item.generation,
        }),
    };
    let payload = serde_json::json!({"source": source, "review": input});
    if !yes {
        println!("{}", serde_json::to_string_pretty(&payload)?);
        bail!("pass --yes to publish this review request");
    }
    let response = target
        .request(reqwest::Method::POST)?
        .json(&payload)
        .send()
        .await?
        .error_for_status()?;
    let value: serde_json::Value = response.json().await?;
    let id = value["id"]
        .as_str()
        .context("team service did not return a review ID")?;
    println!("{}", Uuid::parse_str(id)?);
    Ok(())
}

async fn decisions(
    client: &Client,
    target: ReviewTargetArgs,
    local_review: Option<&str>,
    apply: Option<Uuid>,
) -> Result<()> {
    let reviews: Vec<WorkReview> = target
        .request(reqwest::Method::GET)?
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let local = match local_review {
        Some(id) => Some(client.review_get(id).await?),
        None => None,
    };
    if let Some(id) = apply {
        let local = local
            .as_ref()
            .context("specify --local-review to apply the decision")?;
        ensure_work_result(local)?;
        let review = reviews
            .iter()
            .find(|review| review.id == id)
            .context("team review not found")?;
        let source = review
            .local_review
            .as_ref()
            .context("team review has no linked local result")?;
        if source.id != local.id || source.generation != local.generation {
            bail!("team review refers to a different local result generation");
        }
        let kind = match review.decision.context("team review is still pending")? {
            Decision::Approved => DispositionKind::Accepted,
            Decision::ChangesRequested => DispositionKind::Returned,
        };
        let reviewer = review
            .decided_by
            .as_deref()
            .context("team decision has no reviewer")?;
        if reviewer.len() > 64
            || !reviewer
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            bail!("invalid team reviewer ID");
        }
        let by = ReviewActor {
            kind: ActorKind::User,
            label: None,
        };
        let note = format!("Team decision {id} by {reviewer}");
        let applied = client
            .review_dispose(&local.id, kind, &by, Some(&note))
            .await?;
        if !applied.decided_as(kind, Some(&note)) {
            bail!("the local review already has a different decision or note");
        }
        println!("{}", serde_json::to_string_pretty(&applied.disposition)?);
    } else {
        let local = local.map(|item| serde_json::json!({"id": item.id, "generation": item.generation, "disposition": item.disposition}));
        println!(
            "{}",
            serde_json::to_string_pretty(
                &serde_json::json!({"team_reviews": reviews, "local_review": local})
            )?
        );
    }
    Ok(())
}

fn ensure_work_result(item: &ReviewItem) -> Result<()> {
    if !matches!(item.target, ReviewTarget::Work { .. }) {
        bail!("select a local result attached to a Work");
    }
    Ok(())
}

fn publish_url(service: &str, workspace: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(service).context("invalid team service origin")?;
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
    if (url.scheme() != "https" && !(url.scheme() == "http" && loopback))
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("team service requires a bare HTTPS origin, or HTTP on loopback");
    }
    if workspace.is_empty()
        || workspace.len() > 64
        || !workspace
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        bail!("invalid team workspace ID");
    }
    Ok(url.join(&format!("/api/cli/workspaces/{workspace}/work"))?)
}

fn read_token(path: Option<&std::path::Path>) -> Result<String> {
    let mut token = String::new();
    if let Some(path) = path {
        let file = std::fs::File::open(path).context("opening team token file")?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            bail!("team token path must be a regular file");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                bail!("team token file must be owner-only");
            }
        }
        file.take(128).read_to_string(&mut token)?;
    } else {
        if std::io::stdin().is_terminal() {
            bail!("supply the team token via stdin or --token-file");
        }
        std::io::stdin().lock().take(128).read_line(&mut token)?;
    }
    let value = token.trim();
    if !value.strip_prefix("tend_team_").is_some_and(|secret| {
        secret.len() == 64 && secret.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) {
        bail!("invalid Tend Team CLI token");
    }
    Ok(value.to_owned())
}
