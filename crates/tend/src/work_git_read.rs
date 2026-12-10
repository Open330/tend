//! Bounded Git reads for an operator opening a checkout on a Fleet host.
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};

use crate::work_control::{run_bounded, WorkCommandLimits};

pub const SUBCOMMAND: &str = "git-read";
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    cwd: PathBuf,
    args: Vec<String>,
}

#[derive(Serialize)]
pub struct Output {
    exit_code: i32,
    stdout_base64: String,
    stderr_base64: String,
}

const LIMITS: WorkCommandLimits = WorkCommandLimits {
    timeout: Duration::from_secs(8),
    max_output_bytes: 512 * 1024,
};

fn valid_ref(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1024
        && !value.starts_with('-')
        && !value.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn relative_file(value: &str) -> bool {
    !value.is_empty()
        && !value.contains('\0')
        && Path::new(value)
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn validate_diff(args: &[&str]) -> bool {
    let split = args
        .iter()
        .position(|value| *value == "--")
        .unwrap_or(args.len());
    let (options, paths) = args.split_at(split);
    let paths = paths.get(1..).unwrap_or_default();
    let mut revisions = 0;
    for value in options {
        if object_id(value) {
            revisions += 1;
        } else if !matches!(
            *value,
            "--cached"
                | "--no-index"
                | "--name-status"
                | "--numstat"
                | "-z"
                | "-M"
                | "--no-ext-diff"
                | "--no-textconv"
                | "--src-prefix=a/"
                | "--dst-prefix=b/"
                | "-U3"
        ) {
            return false;
        }
    }
    if options.contains(&"--no-index") {
        return revisions == 0 && matches!(paths, ["/dev/null", file] if relative_file(file));
    }
    revisions <= 2 && paths.iter().all(|path| relative_file(path))
}

fn validate_args(args: &[String]) -> Result<(), String> {
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let valid = match args.as_slice() {
        ["rev-parse", "--show-toplevel"]
        | ["status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all", "--ignore-submodules=dirty"]
        | ["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"]
        | ["hash-object", "-t", "tree", "/dev/null"] => true,
        ["rev-parse", "--verify", "--quiet", "--end-of-options", rev] => {
            rev.strip_suffix("^{commit}").is_some_and(valid_ref)
        }
        ["merge-base", head, base] => (*head == "HEAD" || object_id(head)) && valid_ref(base),
        ["diff", rest @ ..] => validate_diff(rest),
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err("unsupported Git checkout read".into())
    }
}

fn git(cwd: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("git");
    command.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command
        .current_dir(cwd)
        .envs([
            ("LC_ALL", "C"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_OPTIONAL_LOCKS", "0"),
            ("GIT_NO_LAZY_FETCH", "1"),
            ("GIT_ALLOW_PROTOCOL", ""),
            ("GIT_TERMINAL_PROMPT", "0"),
        ])
        .args(["--no-pager", "--literal-pathspecs"]);
    for setting in [
        "core.quotepath=off",
        "color.ui=false",
        "color.diff=false",
        "color.status=false",
        "core.fsmonitor=false",
        "core.hooksPath=/dev/null",
        "protocol.allow=never",
        "diff.mnemonicPrefix=false",
        "diff.noprefix=false",
        "diff.ignoreSubmodules=dirty",
    ] {
        command.args(["-c", setting]);
    }
    command
}

async fn run(
    command: tokio::process::Command,
    args: &[String],
) -> Result<crate::work_control::WorkCommandOutput, String> {
    run_bounded(command, args, None, LIMITS)
        .await
        .map_err(|error| error.to_string())
}

pub async fn read(input: &str) -> Result<Output, String> {
    if input.len() > MAX_REQUEST_BYTES {
        return Err("Git checkout read request is too large".into());
    }
    let request: Request = serde_json::from_str(input).map_err(|error| error.to_string())?;
    if !request.cwd.is_absolute() {
        return Err("checkout path must be absolute".into());
    }
    validate_args(&request.args)?;
    let mut command = git(&request.cwd);
    if matches!(request.args[0].as_str(), "status" | "diff") {
        // Status and working-tree diffs may invoke a repository's clean
        // filters. Remove executable filter settings before these reads.
        let config = [
            "config",
            "--null",
            "--name-only",
            "--get-regexp",
            "^filter\\.",
        ];
        let mut reader = git(&request.cwd);
        reader.args(config);
        let values: Vec<_> = config.into_iter().map(str::to_owned).collect();
        let filters = run(reader, &values).await?;
        if filters.exit_code != 0 && (filters.exit_code != 1 || !filters.stderr.is_empty()) {
            return Err(filters.stderr);
        }
        for key in filters.stdout.split('\0').filter(|key| !key.is_empty()) {
            if let Some((name, field)) = key.rsplit_once('.') {
                match field {
                    "clean" | "smudge" | "process" => {
                        command.args(["-c", &format!("{key}=")]);
                    }
                    "required" => {
                        command.args(["-c", &format!("{name}.required=false")]);
                    }
                    _ => {}
                }
            }
        }
    }
    if request.args.iter().any(|arg| arg == "--no-index") {
        let file = request.cwd.join(request.args.last().ok_or("missing file")?);
        let parent = file.parent().ok_or("missing file directory")?;
        let root = request
            .cwd
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let parent = parent.canonicalize().map_err(|error| error.to_string())?;
        if !parent.starts_with(root)
            || !std::fs::symlink_metadata(&file)
                .is_ok_and(|metadata| metadata.is_file() || metadata.file_type().is_symlink())
        {
            return Err("untracked path is not a file in this checkout".into());
        }
    }
    if let [operation, rest @ ..] = request.args.as_slice() {
        command.arg(operation);
        if operation == "diff" {
            command.args(["--no-ext-diff", "--no-textconv"]);
        }
        command.args(rest);
    }
    let output = run(command, &request.args).await?;
    Ok(Output {
        exit_code: output.exit_code,
        stdout_base64: STANDARD.encode(output.stdout),
        stderr_base64: STANDARD.encode(output.stderr),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_checkout_reads_are_accepted() {
        let validate = |args: &[&str]| {
            validate_args(
                &args
                    .iter()
                    .map(|value| value.to_string())
                    .collect::<Vec<_>>(),
            )
        };
        assert!(validate(&["diff", "--numstat", "-z", "--no-ext-diff", "--no-textconv"]).is_ok());
        assert!(validate(&["diff", "--no-index", "--", "/dev/null", "file name"]).is_ok());
        for args in [
            &["config", "alias.status", "bad"][..],
            &["diff", "--output=out"][..],
            &["diff", "--no-index", "--", "/dev/null", "../private"][..],
            &["merge-base", "HEAD", "--all"][..],
            &["hash-object", "-w", "/dev/null"][..],
        ] {
            assert!(validate(args).is_err(), "{args:?}");
        }
    }

    #[tokio::test]
    async fn working_tree_diff_reads_the_checkout_without_running_its_filter() {
        let checkout = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(checkout.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        let file = checkout.path().join("result.txt");
        std::fs::write(&file, "before\n").unwrap();
        git(&["add", "result.txt"]);
        std::fs::write(
            checkout.path().join(".git/info/attributes"),
            "result.txt filter=probe\n",
        )
        .unwrap();
        git(&["config", "filter.probe.clean", "touch filter-ran; cat"]);
        git(&["config", "filter.probe.required", "true"]);
        std::fs::write(&file, "after\n").unwrap();
        let request = serde_json::json!({
            "cwd": checkout.path(),
            "args": ["diff", "--no-ext-diff", "--no-textconv", "--", "result.txt"],
        });
        let output = read(&request.to_string()).await.unwrap();
        assert_eq!(output.exit_code, 0);
        let diff = String::from_utf8(STANDARD.decode(output.stdout_base64).unwrap()).unwrap();
        assert!(diff.contains("-before\n+after"), "{diff}");
        assert!(!checkout.path().join("filter-ran").exists());
    }
}
