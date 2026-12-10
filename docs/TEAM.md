# Tend Team pilot

Tend Team lets an Owner invite members to a workspace and share selected durable local Work on a web board. Tend runs the team service in its own process, `tend-teamd`. Local Tend continues to run with its existing configuration.

## Start a team service

Build `tend-teamd` and `tend` from the same checkout. Create a private service data directory owned by the account running `tend-teamd`. Use a dedicated HTTPS hostname and OIDC client for the team service. Register `https://team.example.com/auth/callback` as the callback and use an issuer that returns `email` and `email_verified` claims. The initial Owner is identified by their exact subject at that issuer.

```sh
cargo build --locked -p tendd --bin tend-teamd -p tend-cli --bin tend
umask 077
install -d -m 700 "$HOME/tend-team-data"
target/debug/tend-teamd \
  --bind 127.0.0.1:7880 \
  --public-url https://team.example.com \
  --issuer https://login.example.com \
  --client-id tend-team \
  --client-secret-env TEND_TEAM_OIDC_SECRET \
  --owner-subject OWNER_OIDC_SUBJECT \
  --database "$HOME/tend-team-data/team.sqlite3"
```

Configure the team HTTPS reverse proxy to forward to `127.0.0.1:7880` and preserve the public `Host` header. The service accepts a plain HTTP origin on loopback for development. Back up the dedicated database using SQLite's backup facility. Restarting the process ends its browser sessions.

## Invite and publish

1. Sign in as the initial Owner and create a workspace. On the workspace page, generate an invitation for the teammate's verified OIDC email. Give the teammate the key. They sign in and paste the key into **Accept invitation** on their team home page. An invitation expires in 24 hours and an Owner can revoke it before acceptance.
2. Open the destination workspace and issue a CLI token. The service displays it once, and it expires in 24 hours. Store it in an owner-only file dedicated to the team token, or pass it to the CLI on stdin. The workspace page shows the destination ID. The token holder or an Owner can revoke the token by ID. Removing its holder from the workspace revokes that membership's tokens.
3. Preview the local record and confirm publication.

```sh
tend team preview web/ENG-1
tend team publish web/ENG-1 --service https://team.example.com \
  --team-workspace tw_WORKSPACE_ID --token-file /path/to/team-token --yes
```

Members and Owners can publish. Viewers can read the board. The command prints the team Work ID. Repeating the same publication returns that ID. If the local key was reused for a new record, use `--create-new` or `--attach-to TEAM_WORK_ID` when the service reports a conflict.

Publication copies the local title, goal, and stage. Review the text you share in the preview. The payload excludes agent prompts, paths, check commands, terminal output, and other launch or result internals.

## Hand off and review Work

- Open a Work on the board and select an assignee under **Work details**. Use **Publish Run status** to post a manual snapshot with the publisher and time. Team edits and decisions do not update the local Work stage or stop its Run.
- Under **Request review**, choose another Member or Owner and enter the result summary and any evidence you want to share. The reviewer opens **My pending reviews**, selects the Work, and approves it or requests changes. The Work retains the request, decision, reviewer, reason, and time. Submit a new request after updating the result. An Owner can reassign a pending review when its reviewer leaves.
- Team review works with the local Tend daemon offline. A reviewer needs access to the team service and the shared Work.

To link an existing local review, copy the reviewer ID from the Work details and generate a request UUID. Run the command without `--yes` to preview the exact payload before publishing. Use `--summary` to share edited text instead of the original summary. Reuse the request UUID when retrying.

```sh
tend team request-review TEAM_WORK_ID --service https://team.example.com \
  --team-workspace tw_WORKSPACE_ID --token-file /path/to/team-token \
  --local-review LOCAL_REVIEW_ID --reviewer tu_REVIEWER_ID \
  --request-id REQUEST_UUID --yes
```

Read the record with `tend team decisions TEAM_WORK_ID` and the same service, workspace, and token options. Add `--local-review LOCAL_REVIEW_ID` to compare it with the local disposition. Add `--apply TEAM_REVIEW_UUID` to record the team's decision on exactly that linked local review generation. This explicit operation adds the team decision ID and reviewer ID to the local note. Only the comparison and apply options require a running local daemon.

The [team workspace proposal](proposals/TEAM_WORKSPACES.md) describes the pilot and later multi-node work.
