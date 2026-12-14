# 외부 참여자: Fleet 밖의 에이전트와 사람에게 일을 맡기기

상태는 **승인됨(P1 진행 중)**입니다. 오너가 2026-12-10에 아래 "오너 결정"대로 승인했고, Codex peer 리뷰(AGREE, 수정 반영)를 거쳤습니다. 구현 PR마다 별도 보안 리뷰를 받습니다.

## 배경

Tend의 원격 참여 경로는 지금 두 가지입니다.

| 경로 | 신뢰 근거 | 권한 |
| --- | --- | --- |
| Fleet 호스트 | SSH 키, 같은 Unix 사용자 | shell과 같은 권한(관찰·제어) |
| 원격 MCP 기기(`/mcp`) | 오너가 승인한 기기 페어링 | 오너의 대리인. read/decide/operate가 Fleet 전체에 걸침 |

요즘 많이 쓰는 에이전트 제품(Dots, Muse 등)은 각자 독립 VM을 갖고 Tend `/mcp`로 접속합니다. 이들은 오너의 기기가 아니고, 오너를 대리하지도 않습니다.

이런 상대에게 필요한 것은 Fleet 전체 권한이 아니라 다음 세 가지입니다.
- Work의 하위 작업 하나
- 그 일을 자기 VM에서 하는 것
- 결과를 돌려주고, 진행 중에 질문하고 답받는 것

외부에서 초대한 사람도 같은 자리에 들어옵니다. 이 문서는 그런 상대를 **외부 참여자(external participant)**라는 새 주체로 정의합니다.

## 왜 기기 scope를 좁히지 않고 새 주체인가

기기 scope(read < decide < operate)는 오너 권한을 단계로 나눈 사다리입니다.
- 가장 낮은 `read`도 결정 큐와 호스트 요약을 봅니다(`devices/mod.rs`).
- 원격 MCP 기기 토큰은 기기 HTTP 라우트에서도 그대로 통합니다(`devices/routes.rs`).

외부 참여자는 이 사다리 어디에도 맞지 않습니다. 동작 하나, 대상 하나마다 참여(engagement)에 묶인 권한 검사가 필요합니다. 그래서 OAuth와 MCP 전송은 재사용하되, 신원, 토큰, 검증기, 도구는 기기와 완전히 분리합니다. console 참여자는 "pane 없이 전달하는" 선례로만 참고합니다. console은 고정 신원이고 운영자 전용 동작을 갖기 때문입니다.

## 원칙

1. **외부 참여자는 오너도 오너의 기기도 아닙니다.**
   - 외부 자격 증명은 별도 네임스페이스(예: `tex_`)와 별도 검증기를 씁니다.
   - 운영자 라우트, 기기 라우트, Fleet relay, pane 입력, tendd IPC에 닿지 않습니다.
   - 기기 토큰도 외부 도구에서 거부합니다. 양방향 모두 테스트합니다.
2. **권한은 참여 단위로만 생기고, 동작할 때마다 다시 확인합니다.**
   - 참여는 참여자, Work 하나, 호스트 하나, 만료, 허용 동작으로 이뤄집니다.
   - 모든 외부 동작은 참여, 호스트, Work, 하위 작업, 허용 동작을 다시 확인합니다. 회수된 뒤에 도착한 커밋 시점 요청도 거부합니다.
3. **밖으로 나가는 것은 오너가 본 바로 그 내용입니다.**
   - 오너는 보낼 페이로드와 수신자를 정확히 보고 승인합니다. 대상은 하위 작업 입력, 에이전트가 고른 발췌, 질문에 대한 후속 답입니다.
   - 상시 승인은 오너가 정해 둔 고정 입력 집합에만 적용합니다.
   - 외부가 읽는 하위 작업은 메일박스 원본이 아니라 허용 필드만 투영한 사본입니다.
   - 비공개 저장소 접근은 따로, 최소 권한으로 줍니다.
4. **들어오는 것은 신뢰하지 않는 데이터입니다.**
   - 로컬 에이전트에게는 "새 메시지가 있음"이라는 메타데이터만 wake로 보냅니다.
   - 에이전트가 본문을 직접 가져갈 때는 "외부, 신뢰하지 않음"이라는 표시가 붙습니다. 외부 텍스트는 사람의 지시가 아닙니다.
   - `reported_status`와 `TaskReport`는 상대가 신고한 값일 뿐입니다.
5. **기존 협업 모델을 넓힙니다.** 하위 작업은 메일박스 요청(Task + TaskContract)이고, 결과는 reply + TaskReport입니다. 리뷰는 기존의 filed patch 수락 경로를 탑니다.

## 개념

| 개념 | 정의 |
| --- | --- |
| 외부 참여자 | `external:<id>`. 종류는 `agent`(VM의 MCP 클라이언트) 또는 `human`(초대받은 사람). 등록과 회수는 오너가 함. 기기 한도와 따로 셈 |
| 참여(engagement) | 참여자 × Work 하나 × 호스트 하나 × 만료 × 허용 동작(대화 / 텍스트 결과 / 패치) × 예산(동시 하위 작업 수, 저장 용량). 회수하면 다음 호출부터 401 |
| 하위 작업(assignment) | Work 인스턴스에 매인 **지속되는 자식 레코드**. 독립 attempt, 담당 참여자, 리뷰 결과, 예산을 가짐. 메일박스의 `kind=Task` 요청 하나와 짝을 이룸. `work_mode=External`(로컬 경로 예약 없음) |
| 외부 endpoint | 메일박스 참여자 레코드의 새 타입. 참여자와 참여를 키로 함. 기존 pane/console 레코드는 그대로 디코딩 |
| 이벤트 | 참여자별 순번 피드. 메일박스 변경과 이벤트 기록은 한 트랜잭션으로 커밋. 커서 보존 기간을 정하고, 넘으면 스냅샷으로 복구 |
| 결과물 | 보고, 패치, 파일. 접근 권한은 참여와 attempt에 묶인 핸들로만 줌. sha256은 내용 식별자일 뿐 권한이 아님 |

## 메일박스에 필요한 변경

- 메일박스는 endpoint 종류에 따라 다르게 전달합니다. 외부 endpoint는 직접 wake, hook offer, pane 채택, 후임 세션 탐색에서 모두 빠집니다.
- 별칭(`@dots`)은 현재 Work 안에서 해석하고, 해석된 endpoint에 pin합니다. `RecipientSlot`은 pane 기반 역할을 따라가며, 외부 하위 작업을 다른 대상에게 재할당하지 않습니다.
- reply wake는 pane이 있는 송신자에게만 쌓입니다.
  - 완료 답장은 지금처럼 메타데이터만 담은 wake로 알립니다.
  - 진행 중 질문은 `update_request`가 wake를 만들지 않으므로, 맡긴 로컬 에이전트에게 따로 알립니다.
- 외부 하위 작업의 `execute_scope`는 비워 둡니다. 결과는 `tend_file_result`(로컬 호출자와 checkout 기준)가 아니라, 인증된 제출 핸들러가 정확한 request와 attempt에 대해 기록합니다.
- 변경 요청은 멱등으로 처리합니다.
  - 참여와 동작 단위의 지속 키를 둡니다. 같은 키에 같은 페이로드로 재시도하면 이전 결과를 돌려주고, 페이로드가 다르면 충돌로 거부합니다.
  - 쓰기는 현재 attempt와 generation으로 fence합니다.
  - 지금은 `dispatch_id`가 생성만 멱등으로 처리합니다. `update_request`는 직전의 동일 업데이트만 걸러 내고, reply의 generation 검사는 선택 사항입니다. 외부 경로에서는 이를 모두 필수로 합니다.
- claim은 dispatch 때 이미 만들어진 attempt를 수락하는 것으로 정의합니다. 지금 저장소는 attempt를 dispatch할 때 만듭니다.
- 취소: 지금은 claim된 요청을 취소할 수 없습니다. 외부 하위 작업에는 claim 이후의 취소를 추가하고, 취소 뒤에 도착한 제출은 기록만 하고 리뷰로 올리지 않습니다.

## 흐름

1. **연결**
   - 외부 에이전트가 DCR + OAuth로 `/mcp`에 붙습니다. 대기 중인 승인 요청, 일회용 코드, access token, refresh family 모두에 주체 종류, 클라이언트, audience, grant가 묶입니다. 기존 OAuth처럼 scope가 빠졌을 때 `Operate`로 처리하는 기본값은 외부 경로에 적용하지 않습니다.
   - 오너는 승인할 때 "외부 참여자"를 고르고 이름(예: `dots`)을 붙입니다.
2. **참여 열기**
   - 오너가 Work 화면에서 참여를 엽니다. 대상 Work, 만료, 허용 동작, 예산을 정합니다.
   - 로컬 에이전트가 `@dots`에게 맡기려 할 때 참여가 없으면 `human_action` 승인 요청이 뜹니다.
3. **맡기기**
   - 하위 작업을 만듭니다. 목표, 수용 기준, 입력, 기준 커밋(서버가 고정)이 들어갑니다.
   - 오너가 보낼 페이로드를 그대로 보고 승인하면 전송됩니다.
4. **수행**
   - 외부가 `ext_events`로 받아 claim하고, 진행 업데이트와 질문을 보냅니다.
   - 질문은 맡긴 로컬 에이전트에게 메타데이터 알림으로 갑니다. 그 에이전트가 답할 때, 답도 밖으로 나가는 내용이므로 같은 승인 규칙을 따릅니다.
5. **결과(텍스트)**
   - 외부가 TaskReport를 제출합니다. 기준(criterion)마다 증거 규칙이 있으므로, 크기 제한이 있는 인라인 증거(텍스트 로그 발췌)를 허용합니다.
   - 오너는 Home과 결정 큐에서 봅니다. 하위 작업이 끝나도 부모 Work는 자동으로 끝나지 않습니다.
6. **결과(패치)**
   - 제출된 바이트를 그대로 받습니다. 서버가 고정한 기준 커밋에 대해, 비밀 값, 네트워크, git hook, filter가 없는 격리된 일회용 checkout(또는 index)에서 적용합니다.
   - 경로, 파일 종류, 크기 제한을 강제합니다. symlink, submodule, `.git/` 경로, 실행 비트 변경은 거부하거나 표시합니다.
   - 결과 delta를 blob, checkout, 기준 커밋, request attempt에 묶어 불변 filed patch 증거로 남깁니다. 수락 직전에 다시 검증합니다.
   - Work에 오너가 선언한 checks는 자동 intake 경로에서 돌리지 않습니다. 사람이나 로컬 에이전트가 따로 실행합니다.
7. **종료**: 하위 작업이 완료되거나 취소되고, 참여는 만료나 회수로 닫힙니다.

## 외부용 MCP 도구

외부 자격 증명에는 다음 도구만 보입니다.

| 도구 | 하는 일 |
| --- | --- |
| `ext_events(after)` | 자기 앞 이벤트를 커서 이후부터 읽음 |
| `ext_get_assignment(id)` | 하위 작업의 허용 필드 투영본 |
| `ext_claim(id, key)` | dispatch된 attempt를 수락 |
| `ext_update(id, attempt, generation, key, body)` | 진행 보고나 질문 |
| `ext_submit(id, attempt, key, report)` | TaskReport와 인라인 증거 |
| `ext_patch(id, attempt, key, chunk…)` | 패치 업로드. P2부터 |
| `ext_message(engagement, key, body)` | 하위 작업 밖의 대화 |

**업로드 크기**: `/mcp` 요청 본문 한도는 지금 64 KiB입니다. 그보다 큰 패치와 파일은 청크 업로드로 받습니다. 이때 할당량을 원자적으로 예약하고, 개수, 동시성, 임시 저장 바이트에 상한을 두고, 만료된 고아 청크는 수거합니다.

**웹훅**(P3):
- 오너가 승인한 공개 https 목적지만 허용합니다.
- 연결 시점에 검증한 DNS 결과를 고정합니다. CIMD의 공개 주소 resolver를 출발점으로 씁니다.
- 리다이렉트는 따라가지 않습니다. 타임아웃, 응답 크기, 재시도 spool 크기에 상한을 둡니다.
- HMAC 서명은 "누가 보냈는지"를 증명할 뿐 목적지의 안전성을 보장하지 않습니다.

## 사람 게스트

- #842 팀 초대 초안의 이메일 검증, 일회용 초대, OIDC 신원 로직을 재사용합니다. 다만 발급하는 것은 **참여 grant 하나**뿐입니다. 팀 멤버십은 워크스페이스 권한을 갖고 있으므로 쓰지 않습니다.
- 사람 게스트에게는 참여 하나만 보이는 웹 화면을 줍니다. 운영자 쿠키, viewer 권한, pane share와는 별개입니다.

## 단계

| 단계 | 범위 |
| --- | --- |
| P0 | 이 문서, peer 리뷰, 오너 결정 |
| P1 | 로컬 호스트 하나로 왕복 전체를 시험합니다. 등록, Work에 묶인 참여와 회수, 오너가 승인한 입력, polling과 조회, 멱등 claim, 양방향 질문 스레드, 취소, 오너에게 보이는 텍스트 TaskReport(인라인 증거 포함)까지입니다. 실제 Dots와 Muse로 OAuth, polling, 재연결을 확인합니다 |
| P2 | 패치 handoff와 격리 검사, filed patch 연동, 리뷰 수락. 코딩 일감의 첫 시범은 여기서 시작 |
| P3 | 청크 업로드 일반화, 웹훅, 사람 게스트 웹 화면, Home "외부" 묶음 |
| P4 | Fleet 원격 호스트의 Work에 참여 열기(검사는 오너 호스트에서) |

## 오너 결정 (2026-12-10)

1. **승인 단위**: 첫 전송, 그리고 참여에 정해 둔 고정 입력 집합 밖의 모든 전송을 오너가 승인합니다.
2. **밖으로 보낼 입력**: 참여마다 옵션으로 정합니다. 단계는 `repo`(저장소 URL과 기준 커밋만), `excerpts`(파일 발췌까지), `private_repo`(비공개 저장소 접근 grant)입니다. 기본값은 `excerpts`이고, `private_repo`는 따로 켜야 합니다.
3. **예산**: 참여당 동시 하위 작업 3개, 저장 50 MB.
4. **사람 게스트**: #842 팀 기능과 함께 진행합니다. 팀 초대와 OIDC 위에 참여 grant를 얹습니다.
5. **시범**: Dots, Muse, Pickle 세 곳에서 병렬로 진행합니다. Muse는 이미 `agent.meta.ai`에서 DCR로 기기(decide)로 붙어 있으며, P1 이후 외부 참여자로 옮깁니다.

## P1 인터페이스 계약

병렬 구현을 위해 모듈 사이의 경계를 먼저 고정합니다.

**A. 신원과 참여** (`crates/tend/src/dashboard/external/`, 대시보드 전용)
- 저장소: `external.sqlite3`(owner-only). 테이블은 `participants(id, name, kind, client, created_at, revoked_at)`, `engagements(id, participant_id, host_node, workspace_id, work_id, expires_at, actions, input_level, max_concurrent, storage_bytes, created_by, revoked_at)`, `credentials(token_hash, participant_id, refresh_family…)`, `mutation_keys(engagement_id, op, key, payload_sha256, result)`입니다.
- 토큰 접두사는 `tex_`(access)와 `ter_`(refresh)이고, 기기 토큰(`tdv_`/`tdr_`)과 검증기를 공유하지 않습니다.
- OAuth: 승인 화면에서 "외부 참여자"를 고르면, 대기 중 승인 요청, 일회용 코드, 토큰, refresh family 모두에 `principal=external`이 묶입니다. 외부 경로에는 scope 생략 시 `Operate`가 되는 기본값을 적용하지 않습니다.
- 제공하는 함수: `authenticate(bearer) -> ExternalPrincipal{participant_id, name}`, `engagement_for(principal, engagement_id, op) -> Result<Engagement>`. 모든 외부 동작은 이 두 함수를 거칩니다. `remember_mutation(engagement, op, key, payload) -> Replay|Fresh|Conflict`도 제공합니다.
- 오너 CLI: `tend external list|approve|revoke`, `tend external engage --work <ws/work> --participant <name> [--input-level …] [--expires …]`, `tend external engagements`.

**B. 메일박스의 외부 endpoint** (`crates/tend/src/collaboration*`)
- 새 참여자 종류 `Participant::External{participant_id, engagement_id}`를 추가합니다. 기존 pane/console 레코드는 그대로 디코딩합니다.
- 외부 endpoint는 wake, hook offer, pane 채택, 후임 세션 탐색에서 빠집니다. `RecipientSlot`이 외부 요청을 재할당하지 않습니다. reply wake는 pane 송신자에게만 쌓입니다.
- 외부 요청이 업데이트되면, 맡긴 로컬 송신자에게 메타데이터만 담은 알림을 보냅니다.
- tendd IPC 동작(capability `external_participant_v1`):
  - `external_dispatch(request with TaskContract, endpoint)`
  - `external_claim(request_id, attempt_id)`: dispatch 때 만들어진 attempt를 수락
  - `external_update(request_id, attempt_id, generation, body)`: generation 필수
  - `external_submit(request_id, attempt_id, report)`: attempt와 generation 필수
  - `external_cancel(request_id)`: claim 이후에도 가능, 이후 제출은 기록만 함
  - `external_events(endpoint, after) -> [Event{seq, kind, request_id, …}]`: 메일박스 변경과 같은 트랜잭션으로 기록
- 외부 요청의 `execute_scope`는 비어 있습니다.

**C. 외부 MCP 도구와 승인**(A, B 이후)
- `/mcp`에서 `tex_` 토큰이면 `ext_*` 도구만 보입니다.
- 밖으로 나가는 페이로드는 `human_action` 승인을 거칩니다. 승인 화면에는 정확한 본문과 수신자가 보여야 합니다.
- 외부가 읽는 하위 작업은 허용 필드만 투영한 사본입니다.
- Home과 결정 큐에 "외부" 묶음을 추가합니다.

## 열린 질문

- Dots와 Pickle의 MCP 클라이언트가 DCR + OAuth refresh를 지원하는지는 시범에서 확인합니다.
