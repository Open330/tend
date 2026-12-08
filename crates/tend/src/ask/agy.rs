//! The Antigravity CLI's non-interactive print protocol.

use super::AskAnswer;
use serde::Deserialize;
use std::path::PathBuf;

pub(super) fn argv(
    prompt: &str,
    resume: Option<&str>,
    additional_dirs: &[PathBuf],
    model: Option<&str>,
) -> Vec<String> {
    // agy can default to auto mode, which can approve file edits and
    // commands. Pin its more restrictive planning mode for every Ask,
    // including when tend's global setting allows other engines to bypass.
    let mut args = vec![
        "--output-format=json".into(),
        "--mode=plan".into(),
        "--sandbox".into(),
        r#"--settings={"toolPermission":"request-review"}"#.into(),
        "--disable-slash-commands".into(),
    ];
    args.extend(
        additional_dirs
            .iter()
            .map(|dir| format!("--add-dir={}", dir.display())),
    );
    if let Some(model) = model {
        args.push(format!("--model={model}"));
    }
    if let Some(id) = resume {
        args.push(format!("--conversation={id}"));
    }
    // Keep provider- and user-supplied text bound to the value of its flag.
    args.push(format!("--print={prompt}"));
    args
}

#[derive(Deserialize)]
struct ResultEnvelope {
    status: String,
    conversation_id: Option<String>,
    response: Option<String>,
    error: Option<String>,
}

impl ResultEnvelope {
    fn parse(stdout: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(stdout)
    }

    fn failure(&self) -> Option<String> {
        (self.status != "SUCCESS").then(|| {
            self.error
                .as_deref()
                .map(str::trim)
                .filter(|error| !error.is_empty())
                .map_or_else(|| format!("agy reported {}", self.status), str::to_owned)
        })
    }
}

/// agy reports failures in the JSON envelope as well as via its exit status.
pub(super) fn failure_detail(stdout: &str) -> Option<String> {
    ResultEnvelope::parse(stdout).ok()?.failure()
}

pub(super) fn parse_answer(stdout: &str, resume: Option<&str>) -> Result<AskAnswer, String> {
    let result = ResultEnvelope::parse(stdout).map_err(|err| format!("parsing agy JSON: {err}"))?;
    if let Some(error) = result.failure() {
        return Err(error);
    }
    let text = result
        .response
        .filter(|text| !text.trim().is_empty())
        .ok_or("agy JSON has no response text")?;
    let id = result
        .conversation_id
        .filter(|id| !id.trim().is_empty())
        .ok_or("agy JSON has no conversation id")?;
    if resume.is_some_and(|resume| id != resume) {
        return Err("agy returned a different conversation id from the one requested".into());
    }
    Ok(AskAnswer {
        text,
        session_id: Some(id),
        cost_usd: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_a_successful_result_with_the_expected_conversation() {
        let success =
            r#"{"status":"SUCCESS","response":"An answer","conversation_id":"test-thread"}"#;
        let answer = parse_answer(success, Some("test-thread")).unwrap();
        assert_eq!(answer.text, "An answer");
        assert_eq!(answer.session_id.as_deref(), Some("test-thread"));
        assert!(parse_answer(success, Some("unrelated")).is_err());
        assert!(parse_answer(r#"{"status":"SUCCESS","response":"An answer"}"#, None).is_err());
        assert!(parse_answer(
            r#"{"status":"SUCCESS","response":"   ","conversation_id":"test-thread"}"#,
            None,
        )
        .is_err());
        assert!(parse_answer(r#"{"status":"WAITING"}"#, None).is_err());
        assert_eq!(
            failure_detail(r#"{"status":"ERROR","error":"authentication required"}"#).as_deref(),
            Some("authentication required")
        );
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn ask_store_runs_a_fake_agy_in_plan_mode_and_resumes_the_exact_thread() {
        use crate::ask::{AskOptions, AskStatus, AskStore};
        use crate::config::{AskPermissionMode, AskProviderConfig};
        use std::collections::BTreeMap;
        use std::sync::Arc;
        use std::time::Duration;

        let directory = tempfile::tempdir().unwrap();
        let fake = directory.path().join("agy-fake");
        crate::test_support::write_executable(
            &fake,
            r#"#!/bin/sh
set -eu
test "$TEND_ASK" = 1
test "$1" = --output-format=json
test "$2" = --mode=plan
test "$3" = --sandbox
test "$4" = '--settings={"toolPermission":"request-review"}'
test "$5" = --disable-slash-commands
test "$6" = "--add-dir=$PWD"
test "$7" = --model=chosen-model
shift 7
if test "$#" = 1; then
    case "$1" in
        --print=*first) printf '%s' '{"status":"SUCCESS","conversation_id":"thread-1","response":"first answer"}' ;;
        *) exit 88 ;;
    esac
else
    test "$#" = 2
    test "$1" = --conversation=thread-1
    case "$2" in
        --print=--continue) printf '%s' '{"status":"SUCCESS","conversation_id":"thread-1","response":"resumed answer"}' ;;
        --print=fail) printf '%s' '{"status":"ERROR","error":"authentication required"}'; exit 3 ;;
        *) exit 89 ;;
    esac
fi
"#,
            0o755,
        );
        let store = AskStore::in_memory(AskOptions {
            enabled: true,
            agent: "agy".into(),
            cwd: directory.path().canonicalize().unwrap(),
            permission_mode: AskPermissionMode::Bypass,
            additional_dirs: vec![directory.path().canonicalize().unwrap()],
            providers: BTreeMap::from([(
                "agy".to_string(),
                AskProviderConfig {
                    executable: Some(fake.display().to_string()),
                    model: Some("chosen-model".into()),
                    ..AskProviderConfig::default()
                },
            )]),
            ..AskOptions::default()
        });
        let provider = store
            .providers()
            .await
            .into_iter()
            .find(|provider| provider.id == "agy")
            .unwrap();
        assert_eq!(provider.engine, "agy");
        assert!(provider.credential_env.is_empty());
        assert!(!provider.credential_required);

        let finished = |id: String| {
            let store = Arc::clone(&store);
            async move {
                tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        let entry = store
                            .list()
                            .await
                            .into_iter()
                            .find(|entry| entry.id == id)
                            .unwrap();
                        if entry.status != AskStatus::Running {
                            return entry;
                        }
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                })
                .await
                .unwrap()
            }
        };
        let first = finished(store.ask("first").await.unwrap().id).await;
        assert_eq!(first.status, AskStatus::Answered, "{:?}", first.error);
        assert_eq!(first.answer, "first answer");
        assert_eq!(first.agent_session_id.as_deref(), Some("thread-1"));

        let resumed = finished(store.ask("--continue").await.unwrap().id).await;
        assert_eq!(resumed.status, AskStatus::Answered, "{:?}", resumed.error);
        assert_eq!(resumed.answer, "resumed answer");
        assert_eq!(resumed.conversation_id, first.conversation_id);

        let failed = finished(store.ask("fail").await.unwrap().id).await;
        assert_eq!(failed.status, AskStatus::Failed);
        assert!(failed.error.unwrap().contains("authentication required"));
    }
}
