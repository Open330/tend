use std::{path::PathBuf, sync::Arc};

use clap::ValueEnum as _;
use tend::{
    config::Config,
    dashboard::{TaskAgent, TaskAgents, TaskLauncher, TaskReceipt, TaskRunError},
    ipc::Client,
};
use tend_work::{
    agent_launch::AgentProgram,
    task_start::{self, CheckoutChoice, TaskStartRequest},
};

pub(super) fn launcher(config: Arc<Config>, socket: PathBuf) -> TaskLauncher {
    let agent_config = config.clone();
    let client = Client::new(socket);
    TaskLauncher {
        agents: Arc::new(move || TaskAgents {
            agents: AgentProgram::value_variants()
                .iter()
                .copied()
                .filter_map(|agent| {
                    task_start::resolve_agent(Some(agent), &agent_config).ok()?;
                    let label = match agent {
                        AgentProgram::Claude => "Claude",
                        AgentProgram::Codex => "Codex",
                        AgentProgram::Antigravity => "Antigravity",
                        AgentProgram::Opencode => "OpenCode",
                    };
                    Some(TaskAgent {
                        id: agent.label().into(),
                        label: label.into(),
                    })
                })
                .collect(),
            default_agent: task_start::resolve_agent(None, &agent_config)
                .ok()
                .map(|agent| agent.label().into()),
        }),
        mint_id: task_start::mint_id,
        run: Arc::new(move |input, work_id| {
            let client = client.clone();
            let config = config.clone();
            Box::pin(async move {
                let request = TaskStartRequest {
                    prompt: input.request,
                    selected: input.project.into(),
                    agent: Some(AgentProgram::parse(&input.agent).map_err(TaskRunError::refused)?),
                    checkout: if input.worktree {
                        CheckoutChoice::Worktree
                    } else {
                        CheckoutChoice::Here
                    },
                    shared_checkout: input.shared_checkout,
                    // The dashboard start forms do not ask for bypass consent.
                    bypass_permissions: false,
                    work_id,
                    expect_head: input.expect_head,
                };
                if request.work_id.is_none() {
                    let preview = task_start::preview(&request, &client, &config)
                        .await
                        .map_err(|err| TaskRunError::refused(format!("{err:#}")))?;
                    return serde_json::to_value(preview)
                        .map_err(|err| TaskRunError::refused(err.to_string()));
                }
                let result = task_start::start(request, &client, &config)
                    .await
                    .map_err(|err| TaskRunError {
                        message: err.message,
                        saved: err.identity.map(|id| TaskReceipt {
                            workspace_id: id.workspace_id,
                            needs_you: false,
                        }),
                    })?;
                // Pass the public receipt fields only. The runner's worktree
                // and execution details stay on the host.
                Ok(serde_json::json!({
                    "identity": result.identity,
                    "needs_you": result.needs_you,
                }))
            })
        }),
    }
}
