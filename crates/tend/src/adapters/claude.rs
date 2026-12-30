//! Claude Code adapter — reads hook JSON on stdin, emits `AgentEvent`.
//!
//! Wire up in `~/.claude/settings.json`:
//!
//! ```json
//! "hooks": {
//!   "SessionStart":     [{ "hooks": [{ "type":"command", "command":"tend hook claude --event session_start"      }]}],
//!   "UserPromptSubmit": [{ "hooks": [{ "type":"command", "command":"tend hook claude --event user_prompt_submit" }]}],
//!   "PreToolUse":       [{ "hooks": [{ "type":"command", "command":"tend hook claude --event pre_tool_use"       }]}],
//!   "PostToolUse":      [{ "hooks": [{ "type":"command", "command":"tend hook claude --event post_tool_use"      }]}],
//!   "Notification":     [{ "hooks": [{ "type":"command", "command":"tend hook claude --event notification"       }]}],
//!   "Stop":             [{ "hooks": [{ "type":"command", "command":"tend hook claude --event stop"               }]}],
//!   "StopFailure":      [{ "hooks": [{ "type":"command", "command":"tend hook claude --event stop_failure"       }]}],
//!   "SessionEnd":       [{ "hooks": [{ "type":"command", "command":"tend hook claude --event session_end"        }]}]
//! }
//! ```

use super::hook::{truncate, AdapterError, HookAdapter};
use super::transcript;
use crate::event::{
    AgentEvent, AgentId, AgentKind, NotificationLevel, RateLimitScope, RateLimitSource,
    SubagentSpec,
};
use crate::screen::SCREEN_QUESTION;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use time::OffsetDateTime;

/// (Claude event name in settings.json, hook flag passed to tend)
pub const HOOK_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "session_start"),
    ("UserPromptSubmit", "user_prompt_submit"),
    ("PreToolUse", "pre_tool_use"),
    ("PostToolUse", "post_tool_use"),
    ("Notification", "notification"),
    // Notify only (C7-C): the dialog reaches Your turn as it opens, and
    // `Notification` stays as the fallback for a Claude without this event.
    ("PermissionRequest", "permission_notice"),
    ("Stop", "stop"),
    ("SessionEnd", "session_end"),
];

/// What every hook command of ours starts with.
pub const HOOK_CMD_PREFIX: &str = "tend hook claude";

/// The settings entry that reports `flag` to tend. The notify-only
/// `PermissionRequest` carries a Claude-side timeout (seconds): it returns
/// at once, and Claude's dialog must never wait on a slow daemon for longer.
#[must_use]
pub fn hook_entry(flag: &str) -> serde_json::Value {
    let mut hook = serde_json::json!({
        "type": "command",
        "command": format!("{HOOK_CMD_PREFIX} --event {flag}"),
    });
    if flag == "permission_notice" {
        hook["timeout"] = serde_json::json!(5);
    }
    serde_json::json!({ "hooks": [hook] })
}

/// Settings for one session that carry only tend's hooks (`claude
/// --settings FILE`), for a Claude whose own settings do not have them.
/// Claude runs a command named by both once.
#[must_use]
pub fn session_hook_settings() -> serde_json::Value {
    let hooks: serde_json::Map<String, serde_json::Value> = HOOK_EVENTS
        .iter()
        .map(|(event, flag)| ((*event).to_owned(), serde_json::json!([hook_entry(flag)])))
        .collect();
    serde_json::json!({ "hooks": hooks })
}

/// Holds a managed task's permission dialog until its card is answered.
#[must_use]
pub fn permission_card_hook() -> serde_json::Value {
    serde_json::json!({"hooks": [{
        "type": "command", "command": "tend hook claude --event permission_request", "timeout": 85,
    }]})
}

const SESSION_HOOKS: &str = "claude-session-hooks.json";
const TASK_HOOKS: &str = "claude-task-hooks.json";

/// Write the settings file such sessions share, only when it differs.
/// `cards`: with the hook of a managed task's permission card.
///
/// # Errors
/// The directory or the file cannot be written.
pub fn write_session_hooks(directory: &Path, cards: bool) -> std::io::Result<PathBuf> {
    let mut settings = session_hook_settings();
    if cards {
        if let Some(hooks) = settings["hooks"]["PermissionRequest"].as_array_mut() {
            hooks.push(permission_card_hook());
        }
    }
    let path = directory.join(if cards { TASK_HOOKS } else { SESSION_HOOKS });
    let mut text = serde_json::to_string_pretty(&settings)?;
    text.push('\n');
    if std::fs::read_to_string(&path).is_ok_and(|current| current == text) {
        return Ok(path);
    }
    std::fs::create_dir_all(directory)?;
    // Renamed into place: a Claude starting now never reads half of it.
    let partial = directory.join(format!(".claude-hooks.{}", uuid::Uuid::new_v4()));
    if let Err(error) =
        std::fs::write(&partial, text).and_then(|()| std::fs::rename(&partial, &path))
    {
        let _ = std::fs::remove_file(&partial);
        return Err(error);
    }
    Ok(path)
}

/// Before a session is started again with the arguments it had: write the
/// file of ours they name if it is gone, as Claude does not start without
/// it. A path of the person's own is left alone.
pub fn restore_session_hooks(argv: &[String]) {
    if let Some(root) = crate::paths::data_dir() {
        restore_session_hooks_in(&root.join("tend"), argv);
    }
}

fn restore_session_hooks_in(directory: &Path, argv: &[String]) {
    for pair in argv.windows(2).filter(|pair| pair[0] == "--settings") {
        for (name, cards) in [(SESSION_HOOKS, false), (TASK_HOOKS, true)] {
            let path = directory.join(name);
            if Path::new(&pair[1]) == path && !path.exists() {
                if let Err(error) = write_session_hooks(directory, cards) {
                    tracing::warn!(%error, "cannot write a session's hooks again");
                }
            }
        }
    }
}

/// Key hints of a running turn or an open dialog.
const NOT_IDLE_HINTS: &[&str] = &[
    "esc to interrupt",
    "esc to cancel",
    "esc to exit",
    "enter to choose",
    "enter to confirm",
    "enter to select",
    "tab to amend",
];

/// Positive evidence that a resolved built-in dialog returned to the normal
/// composer. History alone and a bare prompt without the normal footer do not
/// qualify; active/permission overlays retain hook authority.
pub fn idle_composer_from_capture(raw: &str) -> bool {
    let text = crate::screen::prepare_capture(raw, 20);
    let lines: Vec<_> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let Some(prompt) = lines.iter().rposition(|line| *line == "❯") else {
        return false;
    };
    let separator = |line: &str| line.chars().count() >= 8 && line.chars().all(|c| c == '─');
    if prompt == 0
        || prompt + 1 >= lines.len()
        || !separator(lines[prompt - 1])
        || !separator(lines[prompt + 1])
    {
        return false;
    }
    let footer = lines.last().copied().unwrap_or_default().to_lowercase();
    if lines[prompt + 2..].iter().any(|line| {
        let trimmed = line.trim_start_matches(['❯', '›', '>']).trim_start();
        trimmed.chars().next().is_some_and(|c| c.is_ascii_digit())
            && (line.starts_with('❯') || line.starts_with('›') || line.starts_with('>'))
    }) {
        return false;
    }
    let lower = text.to_lowercase();
    if NOT_IDLE_HINTS.iter().any(|s| lower.contains(s)) || crate::agent_tui::live_turn(&text) {
        return false;
    }
    [
        "auto mode on",
        "bypass permissions on",
        "accept edits on",
        "plan mode on",
        "? for shortcuts",
    ]
    .iter()
    .any(|mode| footer.contains(mode))
}

/// Positive evidence that the person closed a dialog with "No" or Esc and
/// Claude is back at an empty composer. None of the hooks Tend handles reports that.
///
/// The interruption line must be the last thing in the transcript, directly
/// above the composer: a turn that went on, or a new dialog, draws below it.
/// So an answered menu further up is ignored, and a narrow pane that cuts
/// the footer's `esc to interrupt` still cannot pass while a turn runs.
pub fn interrupted_composer_from_capture(raw: &str) -> bool {
    const INTERRUPTED: &str = "⎿Interrupted·WhatshouldClaudedoinstead?";
    let text = crate::screen::prepare_capture(raw, 40);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let is_rule = |line: &str| {
        let line = line.trim();
        line.chars().count() >= 8 && line.chars().all(|c| c == '─')
    };
    let Some(prompt) = lines.iter().rposition(|line| line.trim() == "❯") else {
        return false;
    };
    let (Some((top, transcript)), Some((bottom, footer))) = (
        lines[..prompt].split_last(),
        lines[prompt + 1..].split_first(),
    ) else {
        return false;
    };
    if !is_rule(top) || !is_rule(bottom) {
        return false;
    }

    // Compared without whitespace: a narrow pane wraps the line.
    let ends_interrupted = |rows: &[&str]| {
        rows.iter()
            .rposition(|row| row.trim_start().starts_with('⎿'))
            .is_some_and(|at| {
                rows[at..]
                    .concat()
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .eq(INTERRUPTED.chars())
            })
    };
    // Claude right-aligns one notice above the composer ("✔ Update
    // installed · Restart to update"); a spinner or message is never indented
    // that far.
    let interrupted = ends_interrupted(transcript)
        || transcript
            .split_last()
            .is_some_and(|(notice, rows)| notice.starts_with("   ") && ends_interrupted(rows));

    let mode_line = footer
        .iter()
        .any(|row| row.trim_start().starts_with(['⏵', '⏸']) || row.contains("? for shortcuts"));
    let menu_cursor = footer
        .iter()
        .any(|row| row.trim_start().starts_with(['❯', '›', '>']));
    let hints = footer
        .iter()
        .flat_map(|row| row.split_whitespace())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    interrupted
        && mode_line
        && !menu_cursor
        && !NOT_IDLE_HINTS.iter().any(|hint| hints.contains(hint))
        // A narrow pane cuts the footer's hint and can hide the spinner.
        && !crate::agent_tui::live_turn(&text)
}

/// Whether `message` is the row's notification for a dialog that "No" or Esc
/// closes by interrupting the turn: a permission prompt, a question or a plan.
/// A held cross-session message is not one.
pub fn interruptible_choice(message: &str) -> bool {
    message
        .strip_prefix(APPROVAL_NOTIFICATION_PREFIX)
        .is_some_and(|rest| rest.starts_with("Claude needs your permission"))
        || message
            .strip_prefix("waiting on ")
            .is_some_and(is_user_blocking_tool)
        || message.starts_with(SCREEN_QUESTION)
}

/// Whether `message` says the row waits on a question Claude put to the
/// person ([`question_notice`], or one read off its screen).
#[must_use]
pub fn is_question(message: &str) -> bool {
    message.starts_with(SCREEN_QUESTION)
        || message.strip_prefix("waiting on ") == Some(ASK_USER_QUESTION)
}

/// Whether `message` says again, without its words, that the question the row
/// already shows (`shown`) is open: Claude's own notice, seconds after the
/// tool call, or the note of the launch that watched the dialog come up.
pub(crate) fn repeats_question(shown: Option<&str>, message: &str) -> bool {
    let launch_note = || {
        message
            .strip_prefix(crate::provider_approval::OPEN_AGENT)
            .is_some_and(|rest| rest.starts_with(": a dialog is waiting for an answer"))
    };
    shown.is_some_and(is_question)
        && (launch_note()
            || message
                .strip_prefix(APPROVAL_NOTIFICATION_PREFIX)
                .is_some_and(|rest| {
                    matches!(
                        rest,
                        "Claude needs your permission"
                            | "Claude needs your permission to use AskUserQuestion"
                    )
                }))
}

/// The notice for a question Claude puts to the person: its words, from the
/// tool's input, worded as when they are read off the screen
/// ([`crate::screen::claude_question`]).
#[must_use]
pub fn question_notice(tool_input: Option<&serde_json::Value>) -> String {
    let questions = tool_input
        .and_then(|input| input.get("questions"))
        .and_then(serde_json::Value::as_array);
    let first = questions
        .and_then(|questions| questions.first()?.get("question")?.as_str())
        // Judged whole and as written: a cut excerpt or a joined line can lose
        // the mark that keeps an external participant's words off paired
        // devices.
        .filter(|question| !crate::collaboration::stale_external_text(question))
        .map(|question| question.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|question| {
            !question.is_empty() && !crate::collaboration::stale_external_text(question)
        });
    let Some(first) = first else {
        return format!("waiting on {ASK_USER_QUESTION}");
    };
    let more = match questions.map_or(0, Vec::len) {
        0 | 1 => String::new(),
        n => format!(" (1 of {n})"),
    };
    format!("{SCREEN_QUESTION}{}{more}", truncate(first, 200))
}

pub struct ClaudeAdapter;

pub const APPROVAL_NOTIFICATION_PREFIX: &str = "Claude approval required: ";

#[derive(Debug, Deserialize)]
pub struct Input {
    pub session_id: String,
    pub cwd: Option<String>,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub notification_type: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    /// Path to the JSONL session transcript. Provided by Claude Code on
    /// every hook event; we read it on `Stop` for the recap, the title, a
    /// rate limit, and the response when the payload carries none.
    #[serde(default)]
    pub transcript_path: Option<PathBuf>,
    /// `StopFailure` hook only: which API error class triggered the
    /// failure. Documented values include `rate_limit`,
    /// `authentication_failed`, `billing_error`, `invalid_request`,
    /// `server_error`, `max_output_tokens`, `unknown`.
    #[serde(default)]
    pub error: Option<String>,
    /// `StopFailure` hook only: free-form details from the upstream
    /// API response (e.g., `"429 Too Many Requests"`).
    #[serde(default)]
    pub error_details: Option<String>,
    /// `Stop` and `StopFailure`: the text of the turn's last assistant
    /// message (on `StopFailure`, e.g. `"You've hit your limit · resets …"`).
    /// Echoes content the transcript also captures, but the hook can run
    /// before Claude Code flushes the final message to the JSONL, so the
    /// transcript tail may still end on the turn's previous text.
    #[serde(default)]
    pub last_assistant_message: Option<String>,
    /// `Stop` only: the tasks in flight when the turn ended, and the
    /// session's own scheduled prompts. Kept raw, so a shape this build does
    /// not know never costs the stop itself ([`background_work`]).
    #[serde(default)]
    pub background_tasks: Option<serde_json::Value>,
    #[serde(default)]
    pub session_crons: Option<serde_json::Value>,
    /// `PreToolUse` only: the tool's input object. We read only the `Task`
    /// fields (`subagent_type`, `description`) to surface subagents; every
    /// other tool's input is ignored.
    #[serde(default)]
    pub tool_input: Option<ToolInput>,
    /// `PostToolUse` only: the tool's result. Only the `status` of a
    /// subagent call is read ([`launched_in_background`]).
    #[serde(default)]
    pub tool_response: Option<serde_json::Value>,
}

/// Whether `tool` is the one Claude spawns a subagent with: `Agent`, which
/// older versions named `Task`.
pub(crate) fn is_subagent_tool(tool: &str) -> bool {
    matches!(tool, "Agent" | "Task")
}

/// The tool name reported when a subagent call returned but its subagent
/// goes on in the background, so the return does not read as its end.
pub(crate) const SUBAGENT_LAUNCHED: &str = "Agent launched";

/// Whether a subagent call returned at launch. Claude Code 2.1.358 answers
/// so before the subagent starts, with or without `run_in_background`.
fn launched_in_background(tool: &str, response: Option<&serde_json::Value>) -> bool {
    is_subagent_tool(tool)
        && response
            .and_then(|response| response.get("status"))
            .and_then(serde_json::Value::as_str)
            == Some("async_launched")
}

/// What a `Stop` payload says is still running or scheduled, as counts.
/// None when it carries neither list (an older Claude Code), or one in a
/// shape this build cannot read: "nothing left" is never a guess.
fn background_work(
    tasks: Option<&serde_json::Value>,
    crons: Option<&serde_json::Value>,
) -> Option<crate::state::BackgroundWork> {
    let scheduled = match crons {
        Some(crons) => u32::try_from(crons.as_array()?.len()).unwrap_or(u32::MAX),
        None => 0,
    };
    if tasks.is_none() && scheduled == 0 {
        return None;
    }
    let mut work = crate::state::BackgroundWork {
        scheduled,
        ..Default::default()
    };
    let tasks = match tasks {
        Some(tasks) => tasks.as_array()?.as_slice(),
        None => &[],
    };
    for task in tasks {
        let kind = match task.get("type").and_then(serde_json::Value::as_str) {
            Some("shell") => &mut work.shells,
            Some("subagent" | "teammate" | "workflow" | "cloud session") => &mut work.agents,
            _ => &mut work.others,
        };
        *kind = kind.saturating_add(1);
    }
    Some(work)
}

/// Narrow view of a tool's input — just the `Task` fields tend needs to
/// identify a spawned subagent. Deserialization ignores all other keys.
#[derive(Debug, Deserialize)]
pub struct ToolInput {
    #[serde(default)]
    pub subagent_type: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// `Bash` only: the shell command about to run. Approval rules compare
    /// it with the command shown in the permission dialog.
    #[serde(default)]
    pub command: Option<String>,
    /// `AskUserQuestion` only. Any shape is accepted: another tool may use
    /// the same key for something else.
    #[serde(default)]
    pub questions: Option<serde_json::Value>,
}

impl ToolInput {
    fn question_notice(input: Option<&Self>) -> String {
        let questions = input.and_then(|input| input.questions.as_ref());
        question_notice(
            questions
                .map(|questions| serde_json::json!({ "questions": questions }))
                .as_ref(),
        )
    }
}

/// Claude's tool for putting a question with choices to the person.
pub const ASK_USER_QUESTION: &str = "AskUserQuestion";

#[derive(Debug, Clone, Copy)]
pub enum Event {
    SessionStart,
    UserPromptSubmit,
    PreToolUse,
    PostToolUse,
    Notification,
    /// `PermissionRequest`, notify only: Claude opened its permission
    /// dialog. Fires as the dialog opens, where `Notification` comes some
    /// seconds later (C7-C: 8 s to Your turn). Returns nothing, so Claude
    /// shows its own dialog as usual; the deciding handler
    /// (`permission_request`) stays with Tend-launched tasks.
    PermissionNotice,
    Stop,
    StopFailure,
    SessionEnd,
}

impl HookAdapter for ClaudeAdapter {
    type Event = Event;
    type Input = Input;
    const KIND: AgentKind = AgentKind::ClaudeCode;

    fn parse_event(flag: &str) -> Result<Event, AdapterError> {
        Ok(match flag {
            "session_start" => Event::SessionStart,
            "user_prompt_submit" => Event::UserPromptSubmit,
            "pre_tool_use" => Event::PreToolUse,
            "post_tool_use" => Event::PostToolUse,
            "notification" => Event::Notification,
            "permission_notice" => Event::PermissionNotice,
            "stop" => Event::Stop,
            "stop_failure" => Event::StopFailure,
            "session_end" => Event::SessionEnd,
            other => return Err(AdapterError::UnknownEvent(other.into())),
        })
    }

    #[allow(clippy::too_many_lines)] // per-hook-event dispatch; splitting the match only scatters it
    fn normalize(event: Event, input: Input, pane: Option<String>) -> AgentEvent {
        let id = AgentId {
            kind: AgentKind::ClaudeCode,
            session_id: input.session_id,
            surface: None,
            pane,
            tmux_socket: None,
            cwd: input.cwd,
        };
        let at = OffsetDateTime::now_utc();

        match event {
            Event::SessionStart => AgentEvent::Started { id, at },
            Event::UserPromptSubmit => AgentEvent::PromptSubmitted {
                id,
                prompt: truncate(input.prompt.unwrap_or_default(), 4_000),
                at,
            },
            Event::PreToolUse => pre_tool_event(id, input.tool_name, input.tool_input, at),
            Event::PostToolUse => {
                let tool = input.tool_name.unwrap_or_else(|| "unknown".into());
                let launched = launched_in_background(&tool, input.tool_response.as_ref());
                AgentEvent::ToolCompleted {
                    id,
                    tool: if launched {
                        SUBAGENT_LAUNCHED.into()
                    } else {
                        tool
                    },
                    success: true,
                    at,
                }
            }
            Event::Notification => {
                let kind = input.notification_type.unwrap_or_default();
                let level = match kind.as_str() {
                    "permission_prompt" | "cross_session_message_held" => {
                        NotificationLevel::NeedsChoice
                    }
                    "elicitation_dialog" => NotificationLevel::NeedsInput,
                    _ => NotificationLevel::Info,
                };
                let message = input.message.unwrap_or(kind);
                let message = if level == NotificationLevel::NeedsChoice {
                    format!("{APPROVAL_NOTIFICATION_PREFIX}{message}")
                } else {
                    message
                };
                AgentEvent::NotificationFired {
                    id,
                    level,
                    message,
                    at,
                }
            }
            Event::PermissionNotice => AgentEvent::NotificationFired {
                id,
                level: NotificationLevel::NeedsChoice,
                // Claude's own `Notification` wording for the same dialog.
                message: if input.tool_name.as_deref() == Some(ASK_USER_QUESTION) {
                    ToolInput::question_notice(input.tool_input.as_ref())
                } else {
                    format!(
                        "{APPROVAL_NOTIFICATION_PREFIX}Claude needs your permission to use {}",
                        input.tool_name.as_deref().unwrap_or("a tool")
                    )
                },
                at,
            },
            Event::Stop => {
                // Walk the transcript tail. If the last recognizable
                // entry is a rate-limit synthetic, treat the Stop hook
                // as a rate-limit signal (fallback for installs that
                // don't have the StopFailure hook wired). Otherwise
                // emit a normal `TurnStopped` with the assistant text.
                // The same transcript also carries the session recap
                // (`※ recap: …`, a `system`/`away_summary` record) and the
                // rolling `ai-title`. Neither is in any hook payload or the
                // statusline JSON, so this scan is the only stable read
                // path — do it once here and ride along on `TurnStopped`.
                let summary = input
                    .transcript_path
                    .as_deref()
                    .map(transcript::last_session_summary)
                    .unwrap_or_default();
                let recap = summary.recap.map(|r| truncate(r, 2_000));
                let last_input = summary.last_input;
                let background = background_work(
                    input.background_tasks.as_ref(),
                    input.session_crons.as_ref(),
                );
                let ai_title = summary.ai_title.map(|t| truncate(t, 200));
                let outcome = input
                    .transcript_path
                    .as_deref()
                    .and_then(transcript::last_turn_outcome);
                match stop_outcome(input.last_assistant_message, outcome) {
                    Some(transcript::TurnOutcome::RateLimited(text)) => {
                        rate_limited(id, RateLimitSource::Transcript, Some(text), at)
                    }
                    Some(transcript::TurnOutcome::Response(text)) => AgentEvent::TurnStopped {
                        id,
                        response: Some(super::hook::truncate_response(text)),
                        recap,
                        ai_title,
                        last_input,
                        background,
                        idle_confirmed: false,
                        at,
                    },
                    None => AgentEvent::TurnStopped {
                        id,
                        response: None,
                        recap,
                        ai_title,
                        last_input,
                        background,
                        idle_confirmed: false,
                        at,
                    },
                }
            }
            Event::StopFailure => {
                let error_kind = input.error.as_deref().unwrap_or("unknown");
                if error_kind == "rate_limit" {
                    rate_limited(
                        id,
                        RateLimitSource::StopFailure,
                        failure_limit_message(
                            input.last_assistant_message,
                            input.error_details,
                            at,
                        ),
                        at,
                    )
                } else {
                    // Non-rate-limit StopFailures (auth, billing, server
                    // error, …) flip the row to Error so the user can't
                    // miss the dead session. Surface the human-readable
                    // message when one is provided.
                    let message = input
                        .last_assistant_message
                        .or(input.error_details)
                        .unwrap_or_else(|| format!("StopFailure: {error_kind}"));
                    AgentEvent::NotificationFired {
                        id,
                        level: NotificationLevel::Error,
                        message: truncate(message, 4_000),
                        at,
                    }
                }
            }
            Event::SessionEnd => AgentEvent::SessionEnded { id, at },
        }
    }
}

/// Map a `PreToolUse` hook to the right `AgentEvent`. Most tools
/// emit `ToolStarted` (state → Working); a small closed-set of
/// user-blocking tools route through `NotificationFired { NeedsChoice }`
/// so the row reads `WaitingChoice` while the menu is up — both
/// `AskUserQuestion` and `ExitPlanMode` present numbered/menu UIs,
/// distinct from a free-text `Notification` prompt. The matching
/// `PostToolUse` → `ToolCompleted` recovers the row back to Working
/// via `state::mutate_for_event`.
fn pre_tool_event(
    id: AgentId,
    tool_name: Option<String>,
    tool_input: Option<ToolInput>,
    at: OffsetDateTime,
) -> AgentEvent {
    let tool_name = tool_name.unwrap_or_else(|| "unknown".into());
    if is_user_blocking_tool(&tool_name) {
        AgentEvent::NotificationFired {
            id,
            level: NotificationLevel::NeedsChoice,
            message: if tool_name == ASK_USER_QUESTION {
                ToolInput::question_notice(tool_input.as_ref())
            } else {
                format!("waiting on {tool_name}")
            },
            at,
        }
    } else {
        // Claude's `Agent` (once `Task`) tool spawns a subagent; carry its
        // identity so the store can track it as an in-flight subagent. Every
        // other tool carries `None`.
        let (kind, description, command) = tool_input.map_or((None, None, None), |ti| {
            (ti.subagent_type, ti.description, ti.command)
        });
        let subagent = is_subagent_tool(&tool_name).then(|| SubagentSpec {
            kind: kind.unwrap_or_else(|| "subagent".into()),
            description,
        });
        let command = if tool_name == "Bash" { command } else { None };
        AgentEvent::ToolStarted {
            id,
            tool: tool_name,
            subagent,
            command,
            at,
        }
    }
}

/// Tools whose `PreToolUse` semantically means "block on the user
/// for input" rather than "agent is doing work". Routing them
/// through `NotificationFired { NeedsInput }` flips the row to
/// `WaitingInput` while the menu is up, so the operator's mental
/// model ("yellow = needs me") matches reality.
///
/// Add new entries here when Claude Code (or upstreams that share
/// this hook surface) ship more user-blocking tools. The list is
/// closed-set on purpose: an unknown tool default-routes to the
/// "agent is working" path so we don't accidentally over-flip.
fn is_user_blocking_tool(name: &str) -> bool {
    matches!(name, ASK_USER_QUESTION | "ExitPlanMode")
}

// ---------------------------------------------------------------------------
// Status line (not a HookAdapter — it reads a different payload and emits a
// Heartbeat rather than a hook-triggered event).

#[derive(Debug, Deserialize)]
pub struct StatusLineInput {
    pub session_id: String,
    pub cwd: Option<String>,
    #[serde(default)]
    pub model: Option<StatusModel>,
    #[serde(default)]
    pub context_window: Option<StatusContext>,
    #[serde(default)]
    pub cost: Option<StatusCost>,
    /// Pro/Max usage windows. Documented schema (CC 2.1.80+):
    /// `rate_limits.{five_hour,seven_day}.{used_percentage,resets_at}`.
    /// Always optional — API-key sessions don't populate it.
    #[serde(default)]
    pub rate_limits: Option<StatusRateLimits>,
}

#[derive(Debug, Deserialize)]
pub struct StatusModel {
    pub display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct StatusContext {
    pub used_percentage: Option<f32>,
}

#[derive(Debug, Deserialize)]
pub struct StatusCost {
    pub total_cost_usd: Option<f64>,
}

/// `rate_limits` object emitted by Claude Code's statusline JSON.
#[derive(Debug, Deserialize, Default)]
pub struct StatusRateLimits {
    #[serde(default)]
    pub five_hour: Option<StatusRateLimitWindow>,
    #[serde(default)]
    pub seven_day: Option<StatusRateLimitWindow>,
}

#[derive(Debug, Deserialize, Default)]
pub struct StatusRateLimitWindow {
    /// 0..100 — Claude Code documents this as a percentage.
    #[serde(default)]
    pub used_percentage: Option<f32>,
    /// Unix epoch *seconds*. Optional even when `used_percentage` is
    /// known — the documented schema lets the two fields move
    /// independently.
    #[serde(default)]
    pub resets_at: Option<i64>,
}

/// Parse the Claude Code status-line JSON from stdin and build a Heartbeat.
pub fn parse_statusline<R: std::io::Read>(r: &mut R) -> Result<StatusLineInput, AdapterError> {
    let mut buf = String::new();
    r.read_to_string(&mut buf)?;
    Ok(serde_json::from_str(&buf)?)
}

pub fn statusline_heartbeat(input: StatusLineInput, pane: Option<String>) -> AgentEvent {
    fn extract(window: Option<&StatusRateLimitWindow>) -> (Option<f32>, Option<OffsetDateTime>) {
        let pct = window.and_then(|w| w.used_percentage);
        let reset = window
            .and_then(|w| w.resets_at)
            .and_then(|s| OffsetDateTime::from_unix_timestamp(s).ok());
        (pct, reset)
    }
    let (five_hour_pct, five_hour_reset) = extract(
        input
            .rate_limits
            .as_ref()
            .and_then(|rl| rl.five_hour.as_ref()),
    );
    let (seven_day_pct, seven_day_reset) = extract(
        input
            .rate_limits
            .as_ref()
            .and_then(|rl| rl.seven_day.as_ref()),
    );
    AgentEvent::Heartbeat {
        id: AgentId {
            kind: AgentKind::ClaudeCode,
            session_id: input.session_id,
            surface: None,
            pane,
            tmux_socket: None,
            cwd: input.cwd,
        },
        model: input.model.and_then(|m| m.display_name),
        context_used_pct: input.context_window.and_then(|c| c.used_percentage),
        cost_usd: input.cost.and_then(|c| c.total_cost_usd),
        rate_limit_5h_pct: five_hour_pct,
        rate_limit_5h_resets_at: five_hour_reset,
        rate_limit_7d_pct: seven_day_pct,
        rate_limit_7d_resets_at: seven_day_reset,
        at: OffsetDateTime::now_utc(),
    }
}

fn rate_limited(
    id: AgentId,
    source: RateLimitSource,
    message: Option<String>,
    at: OffsetDateTime,
) -> AgentEvent {
    let resets_at = message
        .as_deref()
        .and_then(|message| crate::claude_limit::reset_at(message, at));
    let scope = if message
        .as_deref()
        .is_some_and(crate::claude_limit::is_weekly)
    {
        RateLimitScope::SevenDay
    } else {
        RateLimitScope::Unknown
    };
    AgentEvent::RateLimited {
        id,
        scope,
        source,
        resets_at,
        message: message.map(|message| truncate(message, 4_000)),
        at,
    }
}

fn failure_limit_message(
    assistant: Option<String>,
    details: Option<String>,
    at: OffsetDateTime,
) -> Option<String> {
    if details
        .as_deref()
        .is_some_and(crate::claude_limit::is_weekly)
        && assistant
            .as_deref()
            .and_then(|text| crate::claude_limit::reset_at(text, at))
            .is_none()
    {
        details
    } else {
        assistant.or(details)
    }
}

/// The outcome a `Stop` hook reports. The payload's
/// `last_assistant_message` is the turn's final text; the transcript tail
/// can lag behind it (the hook may run before Claude Code flushes the last
/// message), and then ends on an earlier text of the same turn, such as
/// "I'll ask you two questions" written before an `AskUserQuestion` call.
/// The transcript still decides a rate limit when its synthetic message is
/// the payload's text, and stands in when the payload has no text (older
/// Claude Code, or a turn that ended on a tool call).
fn stop_outcome(
    last_assistant_message: Option<String>,
    transcript: Option<transcript::TurnOutcome>,
) -> Option<transcript::TurnOutcome> {
    let Some(message) = last_assistant_message.filter(|m| !m.trim().is_empty()) else {
        return transcript;
    };
    match transcript {
        Some(transcript::TurnOutcome::RateLimited(text)) if text.trim() == message.trim() => {
            Some(transcript::TurnOutcome::RateLimited(text))
        }
        _ => Some(transcript::TurnOutcome::Response(message)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;
    use time::macros::datetime;

    #[test]
    fn weekly_stop_failure_prefers_the_notice_over_generic_assistant_text() {
        let at = datetime!(2026-11-26 11:00 +09:00);
        let message = failure_limit_message(
            Some("Usage limit reached again".into()),
            Some("You've hit your weekly limit · resets 4pm (Asia/Seoul)".into()),
            at,
        );
        let event = rate_limited(
            AgentId {
                kind: AgentKind::ClaudeCode,
                session_id: "weekly-fixture".into(),
                surface: None,
                pane: None,
                tmux_socket: None,
                cwd: None,
            },
            RateLimitSource::StopFailure,
            message,
            at,
        );
        assert!(
            matches!(event, AgentEvent::RateLimited { scope: RateLimitScope::SevenDay, resets_at: Some(reset), .. } if reset == datetime!(2026-11-26 07:00 UTC))
        );
    }

    #[test]
    fn bash_pre_tool_use_carries_its_command() {
        let mut input = pretool_input("Bash");
        input.tool_input = Some(ToolInput {
            subagent_type: None,
            description: Some("Run tests".into()),
            command: Some("npm test".into()),
            questions: None,
        });
        match ClaudeAdapter::normalize(Event::PreToolUse, input, None) {
            AgentEvent::ToolStarted { command, .. } => {
                assert_eq!(command.as_deref(), Some("npm test"));
            }
            other => panic!("expected ToolStarted, got {other:?}"),
        }
        let mut edit = pretool_input("Edit");
        edit.tool_input = Some(ToolInput {
            subagent_type: None,
            description: None,
            command: Some("not a shell".into()),
            questions: None,
        });
        match ClaudeAdapter::normalize(Event::PreToolUse, edit, None) {
            AgentEvent::ToolStarted { command, .. } => assert_eq!(command, None),
            other => panic!("expected ToolStarted, got {other:?}"),
        }
    }

    fn pretool_input(tool_name: &str) -> Input {
        Input {
            session_id: "s".into(),
            cwd: None,
            tool_name: Some(tool_name.into()),
            notification_type: None,
            message: None,
            prompt: None,
            transcript_path: None,
            error: None,
            error_details: None,
            last_assistant_message: None,
            tool_input: None,
            background_tasks: None,
            session_crons: None,
            tool_response: None,
        }
    }

    #[test]
    fn pre_tool_use_for_ask_user_question_emits_needs_choice_notification() {
        // The numbered-menu case: AskUserQuestion presents a menu, so
        // the row should land in WaitingChoice (via NeedsChoice), not
        // free-text WaitingInput.
        let ev =
            ClaudeAdapter::normalize(Event::PreToolUse, pretool_input("AskUserQuestion"), None);
        match ev {
            AgentEvent::NotificationFired { level, .. } => {
                assert!(matches!(level, NotificationLevel::NeedsChoice));
            }
            other => panic!("expected NotificationFired, got {other:?}"),
        }
    }

    #[test]
    fn a_question_is_quoted_from_its_tool_call() {
        let asked = |event, questions: serde_json::Value| {
            let raw = serde_json::json!({
                "session_id": "s", "tool_name": "AskUserQuestion",
                "tool_input": {"questions": questions},
            });
            let input: Input = serde_json::from_value(raw).unwrap();
            match ClaudeAdapter::normalize(event, input, None) {
                AgentEvent::NotificationFired { level, message, .. } => {
                    assert_eq!(level, NotificationLevel::NeedsChoice);
                    assert!(interruptible_choice(&message), "{message}");
                    message
                }
                other => panic!("expected NotificationFired, got {other:?}"),
            }
        };
        for event in [Event::PreToolUse, Event::PermissionNotice] {
            assert_eq!(
                asked(
                    event,
                    serde_json::json!([{"question": "Which\n database?"}])
                ),
                "Claude asks: Which database?"
            );
            assert_eq!(
                asked(
                    event,
                    serde_json::json!([{"question": "Which?"}, {"question": "When?"}])
                ),
                "Claude asks: Which? (1 of 2)"
            );
            for odd in [
                serde_json::json!("text"),
                serde_json::json!([]),
                serde_json::json!([{"question": " "}]),
                serde_json::json!([{"question": 3}]),
            ] {
                assert_eq!(asked(event, odd), "waiting on AskUserQuestion");
            }
        }
        // An external participant's words are not quoted: past the cut, or
        // marked only by where their line starts.
        for posted in [
            format!("{} xreq_0123456789abcdef", "word ".repeat(60)),
            "Proceed?\n1234abcd_x".into(),
        ] {
            assert_eq!(
                asked(
                    Event::PreToolUse,
                    serde_json::json!([{ "question": posted }])
                ),
                "waiting on AskUserQuestion"
            );
        }
        // Another tool's own `questions` never fails the hook.
        let other = serde_json::json!({
            "session_id": "s", "tool_name": "Bash", "tool_input": {"questions": 4},
        });
        assert!(serde_json::from_value::<Input>(other).is_ok());
    }

    #[test]
    fn pre_tool_use_for_exit_plan_mode_also_blocks() {
        let ev = ClaudeAdapter::normalize(Event::PreToolUse, pretool_input("ExitPlanMode"), None);
        assert!(matches!(
            ev,
            AgentEvent::NotificationFired {
                level: NotificationLevel::NeedsChoice,
                ..
            }
        ));
    }

    #[test]
    fn pre_tool_use_for_regular_tool_emits_tool_started() {
        // Sanity: non-blocking tools must still go through the
        // ToolStarted path — we don't want every pre-tool hook to
        // read as WaitingInput.
        let ev = ClaudeAdapter::normalize(Event::PreToolUse, pretool_input("Bash"), None);
        match ev {
            AgentEvent::ToolStarted { tool, subagent, .. } => {
                assert_eq!(tool, "Bash");
                assert!(subagent.is_none(), "non-Task tools carry no subagent");
            }
            other => panic!("expected ToolStarted, got {other:?}"),
        }
    }

    #[test]
    fn pre_tool_use_for_task_carries_subagent_identity() {
        // The `Task` tool spawns a subagent; the adapter lifts its
        // `subagent_type` + `description` onto ToolStarted so the store can
        // track it as an in-flight subagent.
        let mut input = pretool_input("Task");
        input.tool_input = Some(ToolInput {
            subagent_type: Some("Explore".into()),
            description: Some("map the codebase".into()),
            command: None,
            questions: None,
        });
        let ev = ClaudeAdapter::normalize(Event::PreToolUse, input, None);
        match ev {
            AgentEvent::ToolStarted { tool, subagent, .. } => {
                assert_eq!(tool, "Task");
                let s = subagent.expect("Task must carry a subagent spec");
                assert_eq!(s.kind, "Explore");
                assert_eq!(s.description.as_deref(), Some("map the codebase"));
            }
            other => panic!("expected ToolStarted, got {other:?}"),
        }
    }

    /// Payload shapes as Claude Code 2.1.358 sent them to a hook.
    #[test]
    fn an_agent_call_that_returns_at_launch_is_not_the_subagents_end() {
        let event = |event, raw: &str| {
            ClaudeAdapter::normalize(event, serde_json::from_str(raw).unwrap(), None)
        };
        let started = event(
            Event::PreToolUse,
            r#"{"session_id":"s","tool_name":"Agent","tool_input":{"description":"probe","prompt":"p","subagent_type":"general-purpose"}}"#,
        );
        assert!(matches!(
            started,
            AgentEvent::ToolStarted { subagent: Some(spec), .. } if spec.kind == "general-purpose"
        ));
        for (response, tool) in [
            (r#"{"status":"async_launched"}"#, SUBAGENT_LAUNCHED),
            (r#"{"status":"completed"}"#, "Agent"),
            (r#""text""#, "Agent"),
        ] {
            let done = event(
                Event::PostToolUse,
                &format!(r#"{{"session_id":"s","tool_name":"Agent","tool_response":{response}}}"#),
            );
            assert!(
                matches!(&done, AgentEvent::ToolCompleted { tool: got, .. } if got == tool),
                "{done:?}"
            );
        }
        // Another tool's own status says nothing about a subagent.
        let other = event(
            Event::PostToolUse,
            r#"{"session_id":"s","tool_name":"Bash","tool_response":{"status":"async_launched"}}"#,
        );
        assert!(matches!(other, AgentEvent::ToolCompleted { tool, .. } if tool == "Bash"));
    }

    #[test]
    fn pre_tool_use_for_task_without_subagent_type_defaults() {
        // A `Task` call whose input we couldn't parse still registers a
        // subagent, just with a generic kind.
        let ev = ClaudeAdapter::normalize(Event::PreToolUse, pretool_input("Task"), None);
        match ev {
            AgentEvent::ToolStarted { subagent, .. } => {
                assert_eq!(subagent.expect("Task carries a subagent").kind, "subagent");
            }
            other => panic!("expected ToolStarted, got {other:?}"),
        }
    }

    fn notification_input(notification_type: &str) -> Input {
        Input {
            session_id: "s".into(),
            cwd: None,
            tool_name: None,
            notification_type: Some(notification_type.into()),
            message: Some(format!("notification: {notification_type}")),
            prompt: None,
            transcript_path: None,
            error: None,
            error_details: None,
            last_assistant_message: None,
            tool_input: None,
            background_tasks: None,
            session_crons: None,
            tool_response: None,
        }
    }

    #[test]
    fn idle_prompt_notification_stays_informational() {
        let ev =
            ClaudeAdapter::normalize(Event::Notification, notification_input("idle_prompt"), None);
        match ev {
            AgentEvent::NotificationFired { level, message, .. } => {
                assert_eq!(level, NotificationLevel::Info);
                assert_eq!(message, "notification: idle_prompt");
            }
            other => panic!("expected NotificationFired, got {other:?}"),
        }
    }

    #[test]
    fn user_blocking_notifications_distinguish_approval_from_free_text() {
        for (notification_type, expected) in [
            ("permission_prompt", NotificationLevel::NeedsChoice),
            ("cross_session_message_held", NotificationLevel::NeedsChoice),
            ("elicitation_dialog", NotificationLevel::NeedsInput),
        ] {
            let ev = ClaudeAdapter::normalize(
                Event::Notification,
                notification_input(notification_type),
                None,
            );
            match ev {
                AgentEvent::NotificationFired { level, .. } => {
                    assert_eq!(level, expected);
                }
                other => panic!("expected NotificationFired, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_missing_file_of_ours_is_written_again_before_a_relaunch() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_session_hooks(dir.path(), true).unwrap();
        let first = std::fs::read_to_string(&path).unwrap();
        assert!(first.contains("--event permission_request"));
        std::fs::remove_file(&path).unwrap();
        let argv = |value: &str| ["claude".to_owned(), "--settings".into(), value.into()];
        restore_session_hooks_in(dir.path(), &argv("/mine.json"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        restore_session_hooks_in(dir.path(), &argv(&path.to_string_lossy()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), first);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_permission_notice_is_an_approval_as_the_dialog_opens() {
        assert!(matches!(
            ClaudeAdapter::parse_event("permission_notice"),
            Ok(Event::PermissionNotice)
        ));
        match ClaudeAdapter::normalize(Event::PermissionNotice, pretool_input("Bash"), None) {
            AgentEvent::NotificationFired { level, message, .. } => {
                assert_eq!(level, NotificationLevel::NeedsChoice);
                // The prefix collaboration recovery reads as an approval.
                assert_eq!(
                    message,
                    format!(
                        "{APPROVAL_NOTIFICATION_PREFIX}Claude needs your permission to use Bash"
                    )
                );
            }
            other => panic!("expected NotificationFired, got {other:?}"),
        }
    }

    fn stop_input(transcript_path: Option<PathBuf>) -> Input {
        Input {
            session_id: "s".into(),
            cwd: None,
            tool_name: None,
            notification_type: None,
            message: None,
            prompt: None,
            transcript_path,
            error: None,
            error_details: None,
            last_assistant_message: None,
            tool_input: None,
            background_tasks: None,
            session_crons: None,
            tool_response: None,
        }
    }

    fn stop_failure_input(error: &str, last_assistant_message: Option<&str>) -> Input {
        Input {
            session_id: "s".into(),
            cwd: None,
            tool_name: None,
            notification_type: None,
            message: None,
            prompt: None,
            transcript_path: None,
            error: Some(error.into()),
            error_details: Some(format!("{error} details")),
            last_assistant_message: last_assistant_message.map(Into::into),
            tool_input: None,
            background_tasks: None,
            session_crons: None,
            tool_response: None,
        }
    }

    #[test]
    fn stop_failure_rate_limit_emits_rate_limited_event() {
        let ev = ClaudeAdapter::normalize(
            Event::StopFailure,
            stop_failure_input(
                "rate_limit",
                Some("You've hit your limit · resets 9:30pm (Asia/Seoul)"),
            ),
            None,
        );
        match ev {
            AgentEvent::RateLimited {
                scope,
                source,
                resets_at,
                message,
                ..
            } => {
                assert_eq!(scope, RateLimitScope::Unknown);
                assert_eq!(source, RateLimitSource::StopFailure);
                // StopFailure carries no reset timestamp by design.
                assert!(resets_at.is_none());
                assert_eq!(
                    message.as_deref(),
                    Some("You've hit your limit · resets 9:30pm (Asia/Seoul)")
                );
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }
    }

    #[test]
    fn stop_failure_non_rate_limit_emits_error_notification() {
        let ev = ClaudeAdapter::normalize(
            Event::StopFailure,
            stop_failure_input("server_error", Some("upstream 502")),
            None,
        );
        match ev {
            AgentEvent::NotificationFired { level, message, .. } => {
                assert_eq!(level, NotificationLevel::Error);
                assert_eq!(message, "upstream 502");
            }
            other => panic!("expected NotificationFired, got {other:?}"),
        }
    }

    #[test]
    fn stop_failure_unknown_error_falls_back_to_kind_label() {
        // No `last_assistant_message` and no `error_details` — the
        // adapter should still surface a meaningful notification.
        let mut input = stop_failure_input("billing_error", None);
        input.error_details = None;
        let ev = ClaudeAdapter::normalize(Event::StopFailure, input, None);
        match ev {
            AgentEvent::NotificationFired { level, message, .. } => {
                assert_eq!(level, NotificationLevel::Error);
                assert!(
                    message.contains("billing_error"),
                    "fallback message should name the error kind, got {message:?}",
                );
            }
            other => panic!("expected NotificationFired, got {other:?}"),
        }
    }

    #[test]
    fn statusline_passes_through_rate_limits() {
        let json = r#"{
            "session_id": "s1",
            "rate_limits": {
                "five_hour":  { "used_percentage": 84.0, "resets_at": 1745948400 },
                "seven_day":  { "used_percentage": 31.5, "resets_at": 1746466800 }
            }
        }"#;
        let mut cur = std::io::Cursor::new(json);
        let parsed = parse_statusline(&mut cur).unwrap();
        let ev = statusline_heartbeat(parsed, None);
        match ev {
            AgentEvent::Heartbeat {
                rate_limit_5h_pct,
                rate_limit_5h_resets_at,
                rate_limit_7d_pct,
                rate_limit_7d_resets_at,
                ..
            } => {
                assert!((rate_limit_5h_pct.unwrap() - 84.0).abs() < f32::EPSILON);
                assert!((rate_limit_7d_pct.unwrap() - 31.5).abs() < f32::EPSILON);
                assert_eq!(
                    rate_limit_5h_resets_at.unwrap().unix_timestamp(),
                    1_745_948_400
                );
                assert_eq!(
                    rate_limit_7d_resets_at.unwrap().unix_timestamp(),
                    1_746_466_800
                );
            }
            _ => panic!("expected Heartbeat"),
        }
    }

    #[test]
    fn statusline_without_rate_limits_emits_none() {
        let json = r#"{ "session_id": "s1" }"#;
        let mut cur = std::io::Cursor::new(json);
        let parsed = parse_statusline(&mut cur).unwrap();
        let ev = statusline_heartbeat(parsed, None);
        match ev {
            AgentEvent::Heartbeat {
                rate_limit_5h_pct,
                rate_limit_5h_resets_at,
                rate_limit_7d_pct,
                rate_limit_7d_resets_at,
                ..
            } => {
                assert!(rate_limit_5h_pct.is_none());
                assert!(rate_limit_5h_resets_at.is_none());
                assert!(rate_limit_7d_pct.is_none());
                assert!(rate_limit_7d_resets_at.is_none());
            }
            _ => panic!("expected Heartbeat"),
        }
    }

    #[test]
    fn statusline_partial_rate_limits_each_field_independent() {
        // 5h has only the percentage, 7d has only the timestamp — both
        // legal per the documented schema.
        let json = r#"{
            "session_id": "s1",
            "rate_limits": {
                "five_hour":  { "used_percentage": 12.0 },
                "seven_day":  { "resets_at": 1746466800 }
            }
        }"#;
        let mut cur = std::io::Cursor::new(json);
        let parsed = parse_statusline(&mut cur).unwrap();
        let ev = statusline_heartbeat(parsed, None);
        match ev {
            AgentEvent::Heartbeat {
                rate_limit_5h_pct,
                rate_limit_5h_resets_at,
                rate_limit_7d_pct,
                rate_limit_7d_resets_at,
                ..
            } => {
                assert!(rate_limit_5h_pct.is_some());
                assert!(rate_limit_5h_resets_at.is_none());
                assert!(rate_limit_7d_pct.is_none());
                assert!(rate_limit_7d_resets_at.is_some());
            }
            _ => panic!("expected Heartbeat"),
        }
    }

    #[test]
    fn stop_without_transcript_path_emits_none_response() {
        let ev = ClaudeAdapter::normalize(Event::Stop, stop_input(None), None);
        match ev {
            AgentEvent::TurnStopped { response, .. } => assert!(response.is_none()),
            _ => panic!("expected TurnStopped"),
        }
    }

    #[test]
    fn stop_with_transcript_path_pulls_last_assistant_text() {
        let mut f = NamedTempFile::new().unwrap();
        writeln!(
            f,
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"hello from the model"}}]}}}}"#
        )
        .unwrap();
        let ev = ClaudeAdapter::normalize(Event::Stop, stop_input(Some(f.path().into())), None);
        match ev {
            AgentEvent::TurnStopped { response, .. } => {
                assert_eq!(response.as_deref(), Some("hello from the model"));
            }
            _ => panic!("expected TurnStopped"),
        }
    }

    /// The payload Claude Code 2.1.358 sent, captured from its hook, and
    /// the kinds its documentation names.
    #[test]
    fn stop_counts_the_work_it_left_running() {
        let background = |extra: serde_json::Value| {
            let mut payload = serde_json::json!({"session_id": "s", "cwd": "/repo"});
            payload
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let input: Input = serde_json::from_value(payload).unwrap();
            match ClaudeAdapter::normalize(Event::Stop, input, None) {
                AgentEvent::TurnStopped { background, .. } => background,
                other => panic!("expected TurnStopped, got {other:?}"),
            }
        };
        let work = |shells, agents, others, scheduled| {
            Some(crate::state::BackgroundWork {
                shells,
                agents,
                others,
                scheduled,
                at: None,
            })
        };
        assert_eq!(
            background(serde_json::json!({
                "background_tasks": [{"id": "b1", "type": "shell", "status": "running",
                    "description": "Sleep in background", "command": "sleep 12"}],
                "session_crons": [],
            })),
            work(1, 0, 0, 0)
        );
        assert_eq!(
            background(serde_json::json!({
                "background_tasks": [{"type": "subagent"}, {"type": "workflow"},
                    {"type": "monitor"}, {"type": "new kind"}, 7],
                "session_crons": [{"id": "c", "schedule": "0 9 * * *", "recurring": true}],
            })),
            work(0, 2, 3, 1)
        );
        assert_eq!(
            background(serde_json::json!({"background_tasks": [], "session_crons": []})),
            work(0, 0, 0, 0)
        );
        // An older Claude Code, or a shape this build cannot read: unknown.
        assert_eq!(background(serde_json::json!({})), None);
        assert_eq!(
            background(serde_json::json!({"background_tasks": "many"})),
            None
        );
        assert_eq!(
            background(serde_json::json!({"background_tasks": [], "session_crons": "bad"})),
            None
        );
        assert_eq!(
            background(serde_json::json!({"session_crons": [{"id": "c"}]})),
            work(0, 0, 0, 1)
        );
    }

    #[test]
    fn stop_carries_the_last_input() {
        let f = transcript_with(&[
            r#"{"type":"assistant","timestamp":"2026-12-25T01:00:00Z","message":{"model":"claude-opus-5-6","content":[{"type":"text","text":"done"}],"usage":{"input_tokens":2,"cache_creation_input_tokens":10,"cache_read_input_tokens":88,"cache_creation":{"ephemeral_1h_input_tokens":10}}}}"#,
        ]);
        let input = stop_input(Some(f.path().to_path_buf()));
        match ClaudeAdapter::normalize(Event::Stop, input, None) {
            AgentEvent::TurnStopped { last_input, .. } => {
                let last = last_input.expect("the transcript has a request");
                assert_eq!((last.tokens, last.cache_ttl_secs), (100, Some(3_600)));
            }
            other => panic!("expected TurnStopped, got {other:?}"),
        }
    }

    #[test]
    fn stop_with_long_response_truncates_to_4kb() {
        let mut f = NamedTempFile::new().unwrap();
        let huge = "x".repeat(10_000);
        // Embed the long string in a JSON-safe way.
        let line = format!(
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"{huge}"}}]}}}}"#
        );
        writeln!(f, "{line}").unwrap();
        let ev = ClaudeAdapter::normalize(Event::Stop, stop_input(Some(f.path().into())), None);
        match ev {
            AgentEvent::TurnStopped { response, .. } => {
                let text = response.expect("response present");
                // truncate_response() keeps ~4 KB from both ends around an
                // elided middle — anything larger means the bound isn't
                // running.
                assert!(text.len() <= 4_000 + 8, "got {} bytes", text.len());
                assert!(text.contains("\n\n…\n\n"));
                assert!(text.ends_with('x'));
            }
            _ => panic!("expected TurnStopped"),
        }
    }

    #[test]
    fn stop_with_transcript_rate_limit_emits_rate_limited_event() {
        let mut f = NamedTempFile::new().unwrap();
        writeln!(
            f,
            r#"{{"type":"assistant","message":{{"model":"<synthetic>","role":"assistant","content":[{{"type":"text","text":"You've hit your limit · resets 2:40pm (Asia/Seoul)"}}]}},"error":"rate_limit","isApiErrorMessage":true,"apiErrorStatus":429}}"#
        )
        .unwrap();
        let ev = ClaudeAdapter::normalize(Event::Stop, stop_input(Some(f.path().into())), None);
        match ev {
            AgentEvent::RateLimited {
                source, message, ..
            } => {
                assert_eq!(source, RateLimitSource::Transcript);
                assert!(message.unwrap().contains("You've hit your limit"));
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }
    }

    fn stop_input_with_message(transcript_path: Option<PathBuf>, message: &str) -> Input {
        Input {
            last_assistant_message: Some(message.into()),
            ..stop_input(transcript_path)
        }
    }

    fn transcript_with(lines: &[&str]) -> NamedTempFile {
        let mut f = NamedTempFile::new().unwrap();
        for line in lines {
            writeln!(f, "{line}").unwrap();
        }
        f
    }

    const RATE_LIMIT_LINE: &str = r#"{"type":"assistant","message":{"model":"<synthetic>","role":"assistant","content":[{"type":"text","text":"You've hit your limit · resets 2:40pm (Asia/Seoul)"}]},"error":"rate_limit","isApiErrorMessage":true,"apiErrorStatus":429}"#;

    #[test]
    fn stop_prefers_the_payload_message_over_a_transcript_that_lags() {
        // The hook ran before the final message reached the JSONL: the tail
        // still ends on the text written before an AskUserQuestion call.
        let f = transcript_with(&[
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"I'll ask you two questions."}]}}"#,
        ]);
        let ev = ClaudeAdapter::normalize(
            Event::Stop,
            stop_input_with_message(Some(f.path().into()), "Both approved jobs are running."),
            None,
        );
        match ev {
            AgentEvent::TurnStopped { response, .. } => {
                assert_eq!(response.as_deref(), Some("Both approved jobs are running."));
            }
            other => panic!("expected TurnStopped, got {other:?}"),
        }
    }

    #[test]
    fn stop_reports_a_rate_limit_only_when_it_is_the_payload_message() {
        let f = transcript_with(&[RATE_LIMIT_LINE]);
        let limited = ClaudeAdapter::normalize(
            Event::Stop,
            stop_input_with_message(
                Some(f.path().into()),
                "You've hit your limit · resets 2:40pm (Asia/Seoul)",
            ),
            None,
        );
        assert!(
            matches!(limited, AgentEvent::RateLimited { .. }),
            "got {limited:?}"
        );

        // A limit from an earlier turn, with this turn's text not flushed yet.
        let answered = ClaudeAdapter::normalize(
            Event::Stop,
            stop_input_with_message(Some(f.path().into()), "Done after the reset."),
            None,
        );
        match answered {
            AgentEvent::TurnStopped { response, .. } => {
                assert_eq!(response.as_deref(), Some("Done after the reset."));
            }
            other => panic!("expected TurnStopped, got {other:?}"),
        }
    }

    #[test]
    fn stop_with_a_blank_payload_message_falls_back_to_the_transcript() {
        let f = transcript_with(&[
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"from the transcript"}]}}"#,
        ]);
        let ev = ClaudeAdapter::normalize(
            Event::Stop,
            stop_input_with_message(Some(f.path().into()), "  "),
            None,
        );
        match ev {
            AgentEvent::TurnStopped { response, .. } => {
                assert_eq!(response.as_deref(), Some("from the transcript"));
            }
            other => panic!("expected TurnStopped, got {other:?}"),
        }
        let limited = ClaudeAdapter::normalize(
            Event::Stop,
            stop_input_with_message(Some(transcript_with(&[RATE_LIMIT_LINE]).path().into()), ""),
            None,
        );
        assert!(
            matches!(limited, AgentEvent::RateLimited { .. }),
            "got {limited:?}"
        );
    }

    #[test]
    fn stop_without_a_transcript_uses_the_payload_message() {
        let ev = ClaudeAdapter::normalize(Event::Stop, stop_input_with_message(None, "hi"), None);
        match ev {
            AgentEvent::TurnStopped { response, .. } => assert_eq!(response.as_deref(), Some("hi")),
            other => panic!("expected TurnStopped, got {other:?}"),
        }
    }

    #[test]
    fn stop_with_unreadable_path_emits_none_response() {
        let path = PathBuf::from("/tmp/no-such-transcript-zzz.jsonl");
        let ev = ClaudeAdapter::normalize(Event::Stop, stop_input(Some(path)), None);
        match ev {
            AgentEvent::TurnStopped { response, .. } => assert!(response.is_none()),
            _ => panic!("expected TurnStopped"),
        }
    }
}

#[cfg(test)]
mod idle_composer_tests {
    use super::*;
    #[test]
    fn resolved_auto_mode_dialog_is_idle_but_modals_running_and_unknown_screens_are_not() {
        let idle="❯ /auto-mode-setup\n● Saved to settings.json (environment).\n────────────────────\n❯ \n────────────────────\n ~/w/project Opus 5.5\n ⏵⏵ auto mode on (shift+tab to cycle)\n";
        assert!(idle_composer_from_capture(idle));
        for screen in [
            idle.replace("❯ \n", "❯ continue\n"),
            idle.replace("auto mode on", "Enter to confirm · Esc to cancel"),
            format!("✻ Thinking (esc to interrupt)\n{idle}"),
            // A narrow pane cuts the hint in the footer.
            idle.replace("(shift+tab to cycle)", "· 1 shell · esc to…"),
            "Permission request\n❯ 1. Yes\n  2. No\nEnter to select".into(),
            "❯\n auto mode on".into(),
            "ordinary shell prompt".into(),
        ] {
            assert!(!idle_composer_from_capture(&screen), "{screen}");
        }
    }

    /// Layout of Claude Code 2.1.358 panes, 60 columns wide.
    const REFUSED: &str = "\
⏺ Bash(make demo)
  ⎿ \u{a0}Interrupted · What should Claude do instead?

                    ✔ Update installed · Restart to update
────────────────────────────────────────────────────────────
❯\u{a0}
────────────────────────────────────────────────────────────
   ~/project  Opus 5.6  10%  20000  300
  ⏵⏵ accept edits on (shift+tab to cycle) · ← 2 agents
";
    const MENU: &str = "\
────────────────────────────────────────────────────────────
 Bash command

   make demo

 Do you want to proceed?
 ❯ 1. Yes
   2. Yes, and don't ask again for: make demo
   3. No

 Esc to cancel · Tab to amend
";

    #[test]
    fn a_refused_prompt_is_an_empty_composer_below_the_interruption() {
        assert!(interrupted_composer_from_capture(REFUSED));
        for footer in ["⏸ manual mode on", "? for shortcuts"] {
            let screen = REFUSED.replace("⏵⏵ accept edits on (shift+tab to cycle)", footer);
            assert!(interrupted_composer_from_capture(&screen), "{screen}");
        }
        // The answered menu is still in the scrollback above the box.
        let old_menu = format!("{MENU}\n{REFUSED}");
        assert!(interrupted_composer_from_capture(&old_menu), "{old_menu}");
    }

    #[test]
    fn a_refused_prompt_is_read_in_a_narrow_pane() {
        let narrow = "  ⎿ \u{a0}Interrupted ·\n     What should\n     Claude do\n     instead?\n\n   \
            ✔ Update in…\n─────────────────\n❯\u{a0}\n─────────────────\n   ~/project …\n  ⏵⏵ bypass\n";
        assert!(interrupted_composer_from_capture(narrow));
        // The cut footer cannot say a turn runs; the spinner still does.
        let running = narrow.replace("\n\n   ✔ Update in…", "\n\n● Baking… (4s)\n   ✔ Update in…");
        assert_ne!(running, narrow);
        assert!(!interrupted_composer_from_capture(&running));
    }

    #[test]
    fn an_open_menu_a_draft_or_a_running_turn_is_not_a_refused_prompt() {
        let interruption = "  ⎿ \u{a0}Interrupted · What should Claude do instead?\n\n";
        for screen in [
            MENU.to_owned(),
            format!("{interruption}{MENU}"),
            format!("{interruption}❯ try again\n\n{MENU}"),
            // Even with an old composer drawn above the open menu.
            format!("{REFUSED}{MENU}"),
            REFUSED.replace("❯\u{a0}\n", "❯\u{a0}use the other\n"),
            REFUSED.replace("❯\u{a0}\n", "❯\u{a0}\n  second line\n"),
            REFUSED.replace("· ← 2 agents", "· esc to interrupt"),
            // The same hint cut at a narrow pane's edge, no spinner in view.
            REFUSED.replace("· ← 2 agents", "· 1 shell · esc to…"),
            REFUSED.replace("\n\n  ", "\n\n❯ try again\n\n● Baking… (4s)\n  "),
            REFUSED.replace("Interrupted · What should Claude do instead?", "Done"),
            REFUSED.replace("  ⏵⏵ accept", "  Press Ctrl-C again to exit; accept"),
            interruption.to_owned(),
        ] {
            assert_ne!(screen, REFUSED);
            assert!(!interrupted_composer_from_capture(&screen), "{screen}");
        }
    }

    #[test]
    fn only_a_dialog_the_interruption_closes_is_interruptible() {
        assert!(interruptible_choice(
            "Claude approval required: Claude needs your permission to use Bash"
        ));
        assert!(interruptible_choice("waiting on ExitPlanMode"));
        assert!(!interruptible_choice(
            "Claude approval required: A message from another session needs your approval"
        ));
        assert!(!interruptible_choice("Claude is waiting for your input"));
    }
}
