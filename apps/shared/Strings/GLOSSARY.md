# Tend's words

The words in this file mean the same thing on Tend for Mac, the iPhone/iPad
app and the web dashboard. [`glossary.json`](glossary.json) names the key
that shows each word on each surface, and
`crates/tend/tests-js/vocabulary.test.mjs` fails when one of those keys says
something else. A new string for one of these concepts uses the word below.
A new concept that two surfaces show belongs here first. See
`docs/proposals/PARITY.md` §2.2.

## User words first

A newcomer meets four words: **Project, Task, Agent, Your turn**
(`docs/proposals/APPROACHABLE.md`). The words in the right column are still
correct and still used in the CLI, IPC, config and details views, but a
first screen, an empty state or a primary button uses the left one.
`glossary.json` lists them under `user_words`.

| User word | English | Korean | Stands for (internal) |
|---|---|---|---|
| Project | Project | 프로젝트 | folder, cwd, repository |
| Task | Task | 작업 | Work, Work ID, unit. Work stays the CLI/IPC/config name. |
| Agent | Agent | 에이전트 | session, worker, primary, lead. Related, shown in details: a pane (the terminal it runs in, which can also hold a plain shell) and a run (one execution attempt of a Work). |
| Your turn | Your turn | 내 차례 | needs you, attention, decision queue |

"Review" can mean three things. Each gets its own label as the surfaces adopt these words:

| Meaning | English | Korean | Internal |
|---|---|---|---|
| Another agent looks at the work | Ask for feedback | 의견 요청 | peer review, `tend peer` |
| The person decides a reported result | Accept result | 결과 수락 | review request, `tend review` |
| The Git diff | View changes | 변경 사항 보기 | Changes |

Room, peer, worker, lead, pipeline, route and fleet stay behind details: a
screen shows them once the person has opted into what they describe.

## Terms

| Concept | English | Korean | Notes |
|---|---|---|---|
| Pane | pane | **페인** | Never 패인 or 창. "창" is a window. Live Pane is a feature name and stays as it is. |
| Lanes | Your turn · In progress · Finished · Backlog | 내 차례 · 진행 중 · 완료 · 백로그 | |
| Agent at work | Working | 작업 중 | |
| An agent waiting on the person | Needs your decision | 결정이 필요합니다 | For the "now" box on an agent or unit. |
| Decide a pending review | Accept result · Return… | 결과 수락 · 돌려보내기… | Push buttons use the same words. The reason is optional. |
| Set a finished unit aside | Looks Good | 확인 완료 | It is not Accept result: it marks a finished unit and decides nothing. |
| Give a finished unit more work | Send Back | 다시 시키기 | |
| Close a report | Dismiss | 닫기 | |
| Answer field | Your answer | 답변 | |
| History outcomes | Answered · Returned · Declined · Withdrawn | 답변 완료 · 반려함 · 거절됨 · 철회됨 | |
| Why a question can't be answered | Session ended · Pane gone | 세션이 종료되었습니다 · 페인 없음 | |
| Host states | Online · Offline · Connecting · Degraded · Version skew · Authentication failed · Disabled | 온라인 · 오프라인 · 연결 중 · 성능 저하 · 버전 불일치 · 인증 실패 · 비활성 | Never show the raw state name. |
| Checks tend ran | tend ran N checks: P passed | tend가 검사 N개를 실행했고 P개가 통과했습니다 | |
| Unnamed asker | an agent | 에이전트 | |

## Decisions (P2)

| Concept | English | Korean | Notes |
|---|---|---|---|
| Close a live question without answering | Decline… → Decline | 거절… → 거절 | The one verb on every surface. The reason is optional; with none, tendd sends the asker its standard text. |
| Decline's field | Reason (optional) | 이유 (선택) | |
| Return's field | Note for the asker (optional) | 요청자에게 남길 메모 (선택) | Return needs no note. |
| A decision this surface cannot take | Decide this on %@. | %@에서 결정하세요. | |
| In flight | Sending… | 보내는 중… | |

"Dismiss / 닫기" closes a report only. A question that can't be answered keeps
**Keep / 유지** and **Close all / 모두 닫기**. The card itself:
`../Design/CARDS.md`.
