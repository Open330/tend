# Remote MCP: let a cloud agent read and answer Tend

[한국어 가이드](REMOTE_MCP.ko.md)

`tend mcp` ([MCP.md](MCP.md)) is a local stdio server for agents on your own
machine. A cloud agent host (a ChatGPT custom connector, a Claude.ai custom
connector, any MCP client that speaks **Streamable HTTP** and **OAuth 2.1**)
cannot start a local process. For those, the dashboard can serve a remote MCP
endpoint at `https://<your dashboard>/mcp`.

It is **off by default** and narrow by design: a remote client is a **paired
device**, approved by you in the dashboard exactly like a phone, and its tools
are the device routes the phone app already uses. There is no pane input, no
Fleet command, no operator route, and nothing returns a secret.

## What a client can do

You choose the access **per client** when you approve it. A client that
asks for nothing in particular (ChatGPT and Claude.ai don't) is offered
`operate` as an opt-in checkbox; left unticked it gets `decide`. A client
that explicitly asks for `read` or `decide` is never granted more.

| Access | Tools |
| --- | --- |
| `read` | `get_home` (Your turn), `list_decisions`, `get_decision`, `list_hosts` (counts) |
| `decide` (default) | the above, plus `answer_decision` |
| `operate` (opt-in) | the above, plus `mark_reviewed`, `capture_agent`, `list_work_options`, `start_work`, `list_hosts` with a host's agents, and `get_home`'s running and finished lanes |

| Tool | What it calls | Notes |
| --- | --- | --- |
| `get_home` | `GET /api/decisions/turn` (`GET /api/device/home` with `operate`) | the board's `counts`, every `groups` entry (`project · host`, item count) and one `page` of the lane, grouped, one line per item: `id`, `kind`, `host`, `title`, `age`, `generation` (a question's `action`; a unit's `state` and `session_id`). `lane`: `your_turn` (default), `waiting_on_you`, `fyi`, `deferred`, `needs_account`; with `operate` also `running` and `finished` (finished units carry the `review_key` for `mark_reviewed`). `group`: one group, project or host |
| `list_decisions` | `GET /api/decisions` | one line per item (`id`, `kind`, `host`, `title`, `age`, `generation`) in queue order per host, and each host's `count` and what it could not read (`unavailable`) |
| `get_decision` | `GET /api/decisions` | the full item, by a question's `request_id`, a review's `id` or a waiting agent's `session_id`; returns its `generation` |
| `answer_decision` | `POST /api/decisions/requests/{id}` or `POST /api/decisions/reviews/{id}` | **requires `generation`**: refused (409, nothing recorded) if the item changed since it was read. Returns `before`, `after` (null once it leaves the queue), the route's `receipt` and the `idempotency_key` (pass your own UUID to retry safely) |
| `mark_reviewed` | `POST /api/device/home/reviewed` | Looks Good at the `review_key` `get_home` (`lane: finished`) showed |
| `list_hosts` | `GET /api/device/hosts`; with `host`, `GET /api/device/fleet` | every scope: each host's name, reachability, version and agent counts by state, nothing about any agent. With `host` (`operate` only): that host's agents, one line each (`session_id`, `project` — the folder's name —, `kind`, `state`, `age`, `awaiting_reply`), for `capture_agent` |
| `capture_agent` | `POST /api/device/capture` | sanitized, bounded recent output; the most recent end is kept |
| `list_work_options` | `GET /api/device/work-options` | `operate` only: the host's project folders (registered ones, then folders its agents already use; at most 12) and its pipelines (`name`, one-line `description`) in pages, exactly what `start_work` accepts; names and folders are never shortened |
| `start_work` | `POST /api/device/work` | create-only, `idempotency_key` UUID; needs `allow_work_start`. `pipeline` and `project` must be values from `list_work_options`; a refused one returns `valid_pipelines` and `valid_projects` |

### Sized for a cloud agent

The routes serve the phone app, which wants every field; a cloud agent's
context does not. So each tool answers with what an agent acts on, and
reads the rest on demand:

- **One line per item.** Lists carry ids, kinds, a one-line `title` (at most
  120 characters), a short `age` (`45s`, `12m`, `3h`, `5d`) and the
  `generation`; never transcripts, prompts or answers. `get_decision` has the
  full item, `capture_agent` the output.
- **Pages.** `get_home`, `list_decisions` and `list_hosts` take `limit`
  (default 25, at most 100) and `cursor`. A result says `total`,
  `truncated` and, when more remain, `next_cursor`: pass it back, with the
  same other arguments, for the next page. A cursor is a position in the
  list as it is now; items that come or go between calls can shift it.
- **A hard cap.** No tool result is larger than **24 KB** as sent: the
  whole MCP result, with its content as escaped text *and* as
  `structuredContent`. A page that would not fit ends early with
  `truncated: true` and a `next_cursor`; a single result that would not fit
  (a long decision, a capture) has its longest texts shortened (`…`; a
  capture keeps its recent end), then its longest lists, and says
  `truncated: true` and `truncated_note`. Routing fields (`id`,
  `request_id`, `session_id`, `host`, `review_key`, `next_cursor`, `group`,
  …) are never shortened. A result that still would not fit becomes a short
  stub with its top-level routing fields, a write's `receipt` and
  `idempotency_key` (short values only) and a note — or, if even that would
  not fit, the note and status alone. Nothing is cut silently.
- **Pages vs. sources.** `truncated` says more pages remain. Whether the
  pages hold everything is separate: `list_decisions` reads at most 200
  items per host and says `source_complete: false` (with `source_note`, and
  the host's `more_than_listed` or `unavailable`) when a host had more or
  could not read a source.
- **Groups and agents.** A `get_home` group is `project · host`; two
  checkouts with the same name on one host get their `project_id` appended
  (`tend · mini #checkout:1a2b…`) so they stay apart; pass the whole group
  string as `group`. A unit's `host` and
  `session_id` come from the same agent (its focus, else its source), so
  they can be passed to `capture_agent` together.

On a 160-agent fleet with 40 waiting decisions (the test fixture), every
tool result is under 24 KB on the wire; before, `operate`'s `get_home` was
about 770 KB, `list_hosts` about 1.9 MB and `list_decisions` with `limit: 3`
about 20 KB.

Each tool call runs the existing route in-process with the client's own
token, so every check, scope gate, idempotency rule, redaction and audit line
of that route applies unchanged. Every authenticated call — refused ones
(rate limit, unknown tool, wrong scope) included — also writes an `mcp_tool`
line to the decision audit: the device, its OAuth client reference (kept with
the device, the same one `mcp_token_issued` names), who approved it, the tool,
the target identifiers (`id`, `host`, `session_id`, `project`, `pipeline`,
`idempotency_key`) and the status, never a body (`answer`, `request`, `note`).
Each client may make 60 tool calls a minute.

## Turning it on

Requirements: `auth = "token"` with a token, and a public **https** origin —
the `public_url` of `[dashboard.login]` (operator sign-in) or
`[dashboard.sharing]`. Cloud hosts must be able to reach that origin.

```toml
[dashboard]
enabled = true
remote_mcp = true          # default false
# auth = "token" and a token are required
[dashboard.login]
public_url = "https://tend.example.com"
# ...
```

Restart `tendd`.

### Turning it off, and rolling back

- **Disable** (the supported way): set `remote_mcp = false` (or remove the
  line) on the **same, new** binary and restart `tendd`. Every route below
  disappears (`/mcp` and the OAuth endpoints answer like any unknown path).
  Connected clients' devices stay listed in **Access** until you remove them;
  they can no longer reach `/mcp`, but a device token still works on the
  device routes for its scope, as a phone's would. Remove them in Access to
  revoke them fully.
- **Rolling back the binary** to a tendd older than this feature: works as
  long as the device store has **never** held a `read` client. The first
  `read` client raises the store to schema version 3, and it **stays** at 3
  even after that client is removed; an older tendd then refuses the device
  store, and every paired device (phones included) stops working until you
  return to the new binary (or move the store aside and pair again).
  `decide` and `operate` clients do not raise the version, and the new
  `client` column is additive, so an older tendd still opens a store that
  only ever held those.
- Likewise, the first client issued a **refresh token** raises the store to
  schema version **4**, and it stays there: a tendd without refresh tokens
  (which would ignore the one-hour access token expiry) refuses the store
  rather than accept an expired access token again. Rolling back past this
  release then needs the store moved aside (every device pairs again).

## Where the credential lives

There is **no token to copy or paste**. OAuth issues the credential straight
to the client after you approve it, and tendd keeps only its hash.

| You want to | Where |
| --- | --- |
| **Approve** a client | the dashboard (`https://<your dashboard>/`, signed in as an operator) ▸ **Access** ▸ **Pair a device**: enter the 8-character code the client's Tend page shows, check the name (`<client> · <redirect host>`) and platform `mcp`, tick **Allow this device to see hosts, agents, and recent output** for `operate`, **Approve** |
| **See** connected clients | **Access** ▸ **Paired devices**: each client is a row with platform `mcp`, its access (Read only / Decide only / Decide and see hosts), who approved it, when, and when it was last used |
| **Narrow** one | **Limit** on its row (`operate` → `decide`) |
| **Revoke** one | **Remove** on its row: its next call gets `401` |
| **Revoke all** | **Remove all** (phones too) |
| **Audit** | the decision audit log: `mcp_*` actions plus every route's own lines |

A static token for clients without OAuth is deliberately **not** offered:
ChatGPT and Claude.ai custom connectors both do OAuth (client ID metadata
documents or dynamic client registration), and a pasted long-lived secret would be the one credential
that bypasses the per-client approval. (If one is ever needed, it should be
minted in Access, operate-scoped, revocable, and shown once.)

## Behind a tunnel or proxy

The OAuth issuer, resource and every URL in the metadata come from the
configured `public_url`, never from the request's `Host`,
`X-Forwarded-Host` or `X-Forwarded-Proto`: a Cloudflare tunnel (or any
reverse proxy) that forwards `Host: <your dashboard>` to a loopback bind
works as is, and no loopback address appears in what clients see. The
dashboard's host guard already admits that `Host`.

## Connecting a client

The server URL to enter is **`https://<your dashboard>/mcp`**.

### ChatGPT (Plugins)

1. In ChatGPT on the web, open **Plugins** and add a custom MCP server. On
   some plans this sits under **Settings ▸ Apps & Connectors** and needs
   developer mode.
2. Fill in the form:
   - **Name:** `Tend`. **Description** is optional.
   - **Connection:** the server URL, exactly `https://<your dashboard>/mcp`,
     with no trailing slash or space.
   - **Authentication:** **OAuth**. Leave the client ID and secret empty:
     ChatGPT identifies itself with its client ID metadata document
     (`https://chatgpt.com/oauth/client.json`, see
     [Client ID metadata documents](#client-id-metadata-documents)) and
     signs its token requests (`private_key_jwt`).
   - **Icon** (optional): a PNG of **at most 10 KB**, 256 × 256 or larger.
     Add it after the connection works if the form refuses it.
   - Tick **I understand and want to continue**.
3. ChatGPT opens a Tend page showing an **8-character code**, with the
   client's host (`chatgpt.com`) in large type and ChatGPT's name.
4. On a computer signed in to your dashboard, open **Access ▸ Pair a device**,
   enter the code, check the name and address (`ChatGPT · chatgpt.com`,
   platform `mcp`), tick **Allow this device to see hosts, agents, and
   recent output** if this client should have `operate` (start work,
   capture, hosts), and **Approve**. Approve only the code that your own
   ChatGPT window shows.
5. The Tend page continues by itself and sends you back to ChatGPT.

### Claude.ai (custom connector)

1. In Claude, open **Settings ▸ Connectors ▸ Add custom connector**.
2. Enter a name and the server URL; leave the OAuth client fields empty.
3. **Connect**, then approve the code in **Access ▸ Pair a device** as above
   (the name reads `Claude · claude.ai`).

Other MCP clients (Claude Desktop, MCP Inspector, …) follow the same flow if
they support OAuth with dynamic client registration and PKCE.

### Client ID metadata documents

A client whose `client_id` is an `https` URL (CIMD, the registration the MCP
2026-07-28 authorization spec prefers) is described by the JSON document at
that URL; nothing is registered.

- Only documents on **`chatgpt.com`** and **`claude.ai`** are fetched:
  `https`, default port, a path, no query, fragment, credentials or dot
  segments. Names resolve to public addresses only (no loopback, private,
  link-local, CGNAT or metadata addresses), proxies are not used, the fetch
  times out after 5 s, a document over 5 KiB (a JWKS over 64 KiB) is
  refused, and a redirect may not leave the document's origin. Documents
  and JWKS are cached for 5 minutes.
- The document must name its own URL as `client_id` and list the redirect
  URI in use (up to 8 `https` URIs). `grant_types` containing
  `refresh_token` gets refresh tokens; other grants it lists are ignored.
- `token_endpoint_auth_method` `none` (the default): PKCE only.
  `private_key_jwt`: the token request carries `client_assertion_type=urn:ietf:params:oauth:client-assertion-type:jwt-bearer`
  and a `client_assertion` signed `RS256` or `ES256` with a key from the
  document's `jwks` or `jwks_uri` (also on the hosts above), with
  `iss` = `sub` = the client ID, `aud` the token endpoint or the issuer,
  `exp` no more than an hour ahead, and a `jti` that is accepted once.
  Shared-secret methods are refused for a document client.
  A grant made to a signing client stays bound to signing: if its document
  later drops `private_key_jwt`, its code and refresh tokens stop working.
- Fetches run one at a time (a request for a URL being fetched waits and
  reads the cached answer); a token request is checked for its grant and
  code or refresh token before anything is fetched.
- The waiting page and the pairing request show the document's host
  (`ChatGPT · chatgpt.com`); a self-registered client is shown by its
  redirect host.

### Try it

Start with something that only reads, then answer:

- "What needs me in Tend?" (`get_home`)
- "List Tend's open decisions for rtzr." (`list_decisions`)
- "Show me the deploy question and answer it with yes." (`get_decision`,
  then `answer_decision` with the `generation` it read)
- With `operate`: "Which agents are running on jiun-mini, and what is the
  api one doing?" (`list_hosts` with `host`, `capture_agent`), or "Start
  the review pipeline in the api folder." (`start_work`)

The app asks before it calls a tool that changes something.

## Troubleshooting

| Symptom | Cause and fix |
| --- | --- |
| A browser shows a "Tend remote MCP" page at `/mcp` | Expected: the address is for AI apps. Paste it into the app instead. |
| ChatGPT: "Some app settings were rejected" | ChatGPT rejected something while reading the metadata, before any login. Check that both `/.well-known/oauth-protected-resource/mcp` and `/.well-known/oauth-authorization-server` return JSON through your tunnel, that the URL is exact, and that the icon is a PNG of at most 10 KB (or none). Servers before 0.10.60 lacked CIMD, which ChatGPT needs; upgrade first. |
| The Tend page shows a code but nothing happens | Nobody has approved it yet: **Access ▸ Pair a device**. The request expires after 10 minutes; connect again for a new code. |
| A client gets `401` on every call | Its access ended (Removed, 30 days unused, or 90 days) or the dashboard token was rotated with no refresh left. Connect again and approve again. |
| Calls fail behind Cloudflare with `403` or error 1010 | A bot rule is answering for the origin. Skip Bot Fight Mode and browser integrity checks for `/mcp`, `/oauth/` and `/.well-known/oauth-` (cloud apps use plain HTTP clients). |
| `operate` tools say they need `operate` | The client was approved without the box ticked. **Remove** it and connect again, ticking it this time. **Limit** only narrows. |

## Revoking

Every client is a device in **Access ▸ Paired devices** (platform `mcp`).
**Remove** revokes it at once; **Limit** narrows `operate` to `decide`
(never widens `read`). **Remove all** removes every device and client.
Rotating the dashboard token voids every *registration* (clients must
register again) and every refresh, but not access tokens already issued —
remove those in Access.

A client's access lasts like a device's: 30 days unused or 90 days in all
from your approval, whichever comes first. Refreshing never extends that;
when it ends, connect again (and approve again).

### Refresh tokens

A client that registers for the `refresh_token` grant (ChatGPT, Claude.ai
and the MCP SDKs do) gets, with its access token, a **refresh token**
(`tdr_…`), and its access token then lasts **one hour**. Before that the
client trades the refresh token at `POST /oauth/token` for a new access
token *and* a new refresh token:

- **Same device, same access.** A refresh keeps the device, the approver
  and the scope as it is now (after **Limit**, `decide`); a `scope`
  parameter is ignored and nothing is ever widened. Nothing new appears in
  Access; the row's *last used* moves.
- **Rotation, once.** Both old tokens stop working at once. A refresh
  token is `tdr_<family>.<generation>.<secret>.<tag>`: the family is random
  per device, and the tag is an HMAC under a key derived from the dashboard
  token (never kept in the device store), so a modified or made-up token is
  simply refused. Any genuinely issued older generation of a device's
  family presented again by the same client (a leak, or a confused
  client) **removes the device** and so the whole family
  (`mcp_refresh_reused`), across restarts and however many rotations ago.
  The one exception: the token just replaced, within 60 s of its rotation
  (a client retrying a request whose answer it lost), is only refused. A
  token from another client is only refused. The device keeps a
  constant-size record (hashes of the current token and of the family, the
  generation, when it was issued); nothing grows with refreshes.
- **Bound to the client.** The refresh request must name the same
  `client_id` (in the form, or as the HTTP Basic user) the device was
  issued to.
- **Bounded by the device.** The refresh token works until the device ends:
  30 days without a call or refresh, 90 days after approval, or **Remove**
  in Access. Only hashes are kept in the device store, like the device
  token's, never a token.
- **Rotating the dashboard token** voids every registration, so refreshes
  stop too: each client's access ends within the hour and it connects
  again. Its device stays listed in Access (its last access token works
  until it expires); remove it there.

A client registered without the grant (or before this existed) gets no
refresh token and an access token that lasts as long as its device, as
before.

## Protocol details

| Route | What |
| --- | --- |
| `GET /.well-known/oauth-protected-resource[/mcp]` | RFC 9728: resource `<origin>/mcp`, authorization server `<origin>` |
| `GET /.well-known/oauth-authorization-server` | RFC 8414 metadata: `grant_types_supported` `authorization_code`, `refresh_token`; `token_endpoint_auth_methods_supported` `client_secret_basic`, `client_secret_post`, `none`, `private_key_jwt` (document clients); `token_endpoint_auth_signing_alg_values_supported` `RS256`, `ES256`; `client_id_metadata_document_supported: true` |
| `GET /.well-known/openid-configuration` | 404 on purpose: Tend is not an OpenID provider (no ID tokens, no JWKS). ChatGPT probes it and rejects a connector whose OpenID document is incomplete |
| `POST /oauth/register` | RFC 7591 dynamic registration. `token_endpoint_auth_method` `none` (the default): a public client, PKCE only. `client_secret_basic` or `client_secret_post`: a confidential client, answered with a `client_secret` (`client_secret_expires_at: 0`) that it must present at the token endpoint (Basic or form, either is accepted), on top of PKCE. Any other method is refused. `grant_types`: `authorization_code` and optionally `refresh_token` (echoed when asked for). `https` redirect URIs (or `http` to loopback), at most 4; 20 registrations / 10 min |
| `GET /oauth/authorize` | authorization code request; **PKCE `S256` required**; `resource`, if sent, must be `<origin>/mcp`; `scope` (`read`/`decide`/`operate`, the widest wins, none = `operate` as the ceiling) bounds what the operator may grant; opens a pairing request (10 min) and shows its code |
| `GET /oauth/authorize/wait` | the waiting page (refreshes every 3 s, no script); redirects to the client with `code`, `state` and `iss` once approved |
| `POST /oauth/token` | `grant_type=authorization_code` + `code_verifier` (+ the same `redirect_uri` if `/authorize` named one) → `{access_token, token_type: "Bearer", expires_in, scope}`, plus `refresh_token` for a client registered for it. `grant_type=refresh_token` + `refresh_token` + `client_id` → a new `{access_token, refresh_token, expires_in: ≤3600, scope}`. `client_id` (and a confidential client's `client_secret`) may come in the form or as HTTP Basic user and password; a confidential client without its secret gets `401 invalid_client`; a form `client_id` that disagrees with the Basic user gets `400` |
| `POST /mcp` | JSON-RPC: `initialize` (its `serverInfo` carries `icons`, the dashboard's app icon under `/static/`), `server/discover`, `ping`, `tools/list`, `tools/call`; answers with `application/json`. An `Origin` other than the public origin gets `403`; an `MCP-Protocol-Version` other than `2026-07-28`, `2025-06-18`, `2025-03-26` or `2024-11-05` gets `400` with `UnsupportedProtocolVersionError` (`-32022`, listing the supported versions) |
| `GET /mcp` | a browser (`Accept: text/html`) gets the connection page; anyone else without a device token gets the `401` challenge below; an MCP client with one gets 405 (no server stream) |
| `DELETE /mcp` | 405: no session |

- **MCP 2026-07-28 (stateless).** A request whose `params._meta` carries
  `io.modelcontextprotocol/protocolVersion`, or whose
  `MCP-Protocol-Version` header is `2026-07-28`, is served on its own: no
  `initialize` first. `server/discover` answers `supportedVersions`,
  `capabilities`, `instructions` and `_meta["io.modelcontextprotocol/serverInfo"]`;
  every modern result carries `resultType: "complete"`; an unknown method is
  `404` with `-32601`. The `MCP-Protocol-Version`, `Mcp-Method` and `Mcp-Name`
  headers (base64 sentinel decoded) must agree with the body, else `400`
  `HeaderMismatch` (`-32020`). Legacy clients (`initialize`, 2025-06-18 and
  earlier) are served as before.

- The `client_id` is self-describing (name, redirect URIs, refresh and
  confidential flags) and signed with a key derived from the dashboard
  token; a confidential client's secret is an HMAC of its `client_id` under
  another key derived from the same token. Nothing is stored per
  registration, and rotating the token voids every id and secret.
- The authorization code lives 60 s and works once. If it is not exchanged in
  time, or the verifier, client or redirect URI does not match, its device is
  removed and never usable.
- The access token **is** the device token (`tdv_…`); only its SHA-256 is
  kept. For a client with a refresh token it is replaced at every refresh
  and stops working after an hour (`401`, then the client refreshes).
- `GET /favicon.ico` serves the app icon, for hosts that show an origin's
  favicon next to the connector. An unauthenticated `/mcp` call gets `401` with
  `WWW-Authenticate: Bearer resource_metadata="<origin>/.well-known/oauth-protected-resource/mcp"`.
- Errors inside a tool come back as an MCP tool result with `isError: true`
  and the route's `status` and `error`.
- Audit actions: `mcp_client_registered`, `mcp_client_unknown`,
  `mcp_client_auth_failed`, `mcp_authorization_requested`,
  `mcp_client_approved`, `mcp_token_issued`, `mcp_token_refused`,
  `mcp_token_refreshed`, `mcp_refresh_refused`, `mcp_refresh_reused`,
  `mcp_code_expired`, `mcp_tool`, plus the device routes' own lines and
  `device_read_refused`.
- A store holding a `read` client is marked schema version 3, so an older
  `tendd` refuses it rather than reading `read` as `decide`; one that ever
  held a refreshable client is marked 4, for the same reason.
- `client_id`s carry a random value per registration: two registrations
  with the same metadata are two clients with two secrets.
