# Tend Chat 성능 측정

## 재현

기준 빌드는 `5b7f7edb`에 벤치 계측만 추가한 `021551bb`다. 앱 디렉터리에서 macOS Release를 빌드하고 한 번 만든 데이터를 기준 빌드와 개선 빌드에서 함께 사용한다. 벤치는 테스트용 아카이브에서 컴퓨터 4대, 도우미 48명, 메시지 400개를 복원한다. 메시지에는 답변 선택 카드, 수신 확인, PR 카드, 터미널 캡처가 포함된다.

```sh
xcodegen generate
perf_dir="$(mktemp -d /tmp/tend-chat-perf.XXXXXX)"
xcodebuild -project TendChat.xcodeproj -scheme TendChatMac -configuration Release \
  -destination 'platform=macOS' -derivedDataPath "$perf_dir/build" build </dev/null
bench_bin="$perf_dir/build/Build/Products/Release/Tend Chat.app/Contents/MacOS/Tend Chat"
"$bench_bin" --prepare-chat-bench "$perf_dir/fixture"
python3 -c 'import os, sys, time; os.environ["TEND_CHAT_BENCH_LAUNCH"] = str(time.time()); os.execv(sys.argv[1], sys.argv[1:])' \
  "$bench_bin" --bench-chat-large "$perf_dir/fixture"
```

- 시작 시간은 프로세스 실행 직전부터 복원한 대화를 호스팅하는 AppKit 창의 첫 레이아웃과 `displayIfNeeded` 반환까지다. 같은 실행에서 동기 복원 구간도 따로 측정한다.
- 방 전환은 앱의 `openRequest` 경로로 12페이지 떨어진 방과 Tend 방을 왕복한다. 가로는 AppKit 클립 뷰에서 한 페이지 분량의 스와이프 변위를, 세로는 Tend 방에서 약 1,050pt 변위를 재생한다. 각 동작을 실행당 4회 반복하고 실제 오프셋이 이동했는지 확인한다. 제스처 인식과 트랙패드 관성은 미측정이다.
- 스크롤에서 프로세스 CPU 시간과 레이아웃·디스플레이 작업을 포함한 메인 런루프 틱 간격을 측정한다. 틱의 목표 간격은 16ms이며 표시 장치의 프레임 간격은 미측정이다.
- 폴링은 디코딩된 스냅샷을 정상 적용 경로에 넣어 메인 액터에서 반환할 때까지 잰다. 동일 응답 24회와 화면 밖 도우미의 요약 하나가 바뀐 응답 24회를 각각 사용한다. HTTP·디코딩과 이후 뷰 갱신은 이 시간에서 제외한다. 뷰 갱신은 별도 `body` 카운터로 센다.
- 대기 CPU는 마지막 입력과 폴링 이후 5초 동안의 앱 프로세스 CPU를 코어 하나 기준으로 표시한다. `MessageRow`, `AttachmentView`, `TendBlob`의 `body`와 모델 조회 카운터는 별도다. 모델 조회 횟수는 상위 뷰의 전체 `body` 횟수로 환산하지 않는다.

## 결과

Apple M5, macOS 27.2.1, Xcode 27.2에서 동일 fixture로 기준과 개선 빌드를 순서를 바꿔 가며 각각 3회 실행했다. 표는 시작·대기·폴링은 실행별 결과 3개의 중앙값, 방 전환·스크롤은 동작별 결과 12개의 중앙값이다. 폴링과 런루프의 p95는 각 실행 또는 동작에서 구한 뒤 중앙값을 냈다.

| 지표 | 기준 | 개선 |
| --- | ---: | ---: |
| 프로세스 실행부터 첫 대화 레이아웃까지 | 1,434 ms | 1,052 ms |
| 그중 동기 복원 구간 | 105 ms | 40 ms |
| 12페이지 방 전환, 메인 런루프 p95 / 프로세스 CPU 시간 | 112.86 / 702 ms | 101.51 / 723 ms |
| 가로 스와이프 변위 재생, 메인 런루프 p95 / 프로세스 CPU 시간 | 116.87 / 664 ms | 106.90 / 639 ms |
| 세로 스크롤, 메인 런루프 p95 / 프로세스 CPU 시간 | 43.79 / 346 ms | 26.65 / 239 ms |
| 동일 스냅샷 적용, 메인 액터 중앙값 / p95 | 0.464 / 1.004 ms | 0.167 / 0.259 ms |
| 요약 1건 변경 스냅샷 적용, 메인 액터 중앙값 / p95 | 0.633 / 1.600 ms | 0.356 / 0.723 ms |
| 대기 CPU | 10.25% | 0.02% |
| 대기 Canvas 아바타 그리기 | 0회/s | 0회/s |
| 시작 구간 `MessageRow.body` | 158회 | 158회 |
| 가로 이동 1회당 `MessageRow.body` | 33회 | 26회 |
| 동일 응답 24회당 `MessageRow.body` | 0회 | 0회 |
| 요약 변경 24회당 `MessageRow.body` | 1,320회 | 55회 |

시작 시간 범위는 기준 578~2,047ms, 개선 600~2,239ms였다. 공유 호스트의 부하와 실행 간 편차 때문에 시작이 빨라졌다고 판단하기 어렵다. 먼 방으로 전환할 때의 프로세스 CPU 시간도 줄지 않았다.

- 가로 이동에서 메인 메시지 목록을 동작당 20회 읽었다. 목록 조회에 걸린 누적 시간은 14.85ms에서 0.19ms로 줄었다. 같은 구간의 스레드 조회는 1.12ms에서 0.04ms로 줄었다. 메시지 또는 관련 설정이 바뀔 때 투영 결과를 갱신한다.
- 변경 폴링에서 도우미 한 명을 읽는 뷰들이 전체 도우미 사전 변경에 반응했다. 도우미별 관찰을 적용하고, 도우미 목록의 스타일 계산도 캐시했다. 변경 응답 24회에서 전체 도우미 조회에 든 누적 시간은 37.32ms에서 1.57ms로 줄었다. 동일 스냅샷의 소식 비교는 생략하며, 변경 응답에서 떠난 도우미는 ID 집합으로 찾는다.
- macOS `sample`로 대기 중에도 `TimelineView`의 갱신 작업을 확인했다. 모델 변경만 포함한 시험 빌드의 대기 CPU는 11.53%였다. 가로 페이저나 세로 스크롤의 보이는 범위 밖에 있는 타이핑 표시를 일시 정지한 뒤 같은 벤치에서 대기 CPU가 0.02%로 줄었다. 아바타 Canvas는 두 빌드 모두 대기 중 다시 그리지 않았다.
- SwiftUI Instruments 추적에서도 `TendRoom.body`와 `HelperRoom.body`의 재평가를 확인했다. 표의 횟수는 추적 오버헤드 없이 벤치가 직접 센 값이다.

## 방 구조 변경 작업에서 검토할 점

- `Pager.swift`와 `ChatStore.rooms / roomOrder`에서 세션의 표시 순서와 멤버십을 한 번 계산해 공유한다. 헤더의 현재 방, 뒤로가기, 탐색 메뉴도 이 목록을 함께 쓰게 한다. 12페이지 점프에서는 중간 방의 내용까지 구성되므로, 먼 방으로 이동할 때 중간 페이지를 통과하지 않는 전환도 비교할 수 있다.
- `ChatView.swift`와 `ThreadView.swift`에서 스크롤 기준을 방의 좌표계로 두고, 끝에 가까운지 또는 헤더가 접혔는지 상태가 바뀔 때만 갱신한다. 가로 재생 한 번에 메인 메시지 목록을 20회 읽은 경로를 이 변경 후 다시 측정한다.
- `Composer.swift`의 초안과 파일 바인딩은 현재 방 하나를 관찰하게 하고 멘션 후보는 입력 중인 접두사에 맞춰 갱신한다. 이번 벤치에는 타이핑 부하가 없으므로 비용은 미측정이다.
- `ChatStore.send / deliver`는 세션 전환 후 다중 수신자 전송과 영수증 갱신을 별도 부하로 재측정한다. 이번 폴링 벤치의 변경 응답은 메시지 추가나 전송 상태 변경을 발생시키지 않는다.

## 빌드와 테스트

- `xcodegen generate`로 새 벤치 소스가 포함된 프로젝트를 생성했다.
- `xcodebuild -project TendChat.xcodeproj -scheme TendChatMac -destination 'platform=macOS' -derivedDataPath <임시폴더> test </dev/null`에서 35개 테스트가 통과했다. 도우미별 관찰과 아카이브에서 복원한 방별 메시지의 순서·중복·갱신을 확인하는 회귀 테스트를 포함한다.
- macOS Release와 `-destination 'generic/platform=iOS Simulator' build` 빌드가 통과했다. iOS 런타임은 미확인이다.

## 0.7.0: 목록 ↔ 방 2단계

가로 페이저를 없애고 `NavigationSplitView`(목록 + 방 하나)로 바꾼 뒤 같은 fixture로 다시 쟀다. 벤치 창은 목록이 함께 보이도록 1100×760으로 넓혔다. 방 전환은 `openRequest`로 메시지가 가장 많은 세션과 Tend 방을 번갈아 연다. 가로 스와이프 측정은 페이저가 없어져 뺐다. 대기는 바쁜 방(작업 중인 도우미의 타이핑 표시가 보임), Tend 방, 다시 바쁜 방 순서로 5초씩 잰다. Apple M5, Release, 1~2회 실행이다.

| 지표 | 0.6 (페이저) | 0.7 |
| --- | ---: | ---: |
| 방 전환, 메인 런루프 p95 | 101.51 ms (12페이지) | 24.1~26.6 ms |
| 세로 스크롤, 메인 런루프 p95 | 26.65 ms | 23.9~26.1 ms |
| 동일 스냅샷 적용, 중앙값 | 0.167 ms | 0.120~0.126 ms |
| 요약 1건 변경 스냅샷 적용, 중앙값 | 0.356 ms | 0.288~0.406 ms |
| 요약 변경 24회당 `MessageRow.body` | 55회 | 0회 |
| 대기 CPU, Tend 방 | 0.02% | 0.02% |
| 대기 CPU, 타이핑 표시가 보이는 방 | 미측정 | 14.0% → 0.6~0.8% |

- 방 화면이 도우미 하나의 요약 변경에도 다시 그려지면서 모든 `MessageRow`를 다시 평가했다(24회당 3,648회). 행이 메시지·방 표시 여부만 비교하도록 `Equatable`로 만들었다. 행이 읽는 도우미 정보는 각 행이 따로 관찰한다.
- 타이핑 표시가 화면에 보이는 동안 60fps 애니메이션이 매 프레임 창 전체의 디스플레이 리스트를 다시 만들었다(`sample`에서 `NSHostingView.layout` → `renderDisplayList`). 점이 초당 3번 차례로 켜지게 바꿨다. 반복 애니메이션(`repeatForever`)으로 바꾼 시험 빌드는 줄지 않았다.
- Debug 빌드는 같은 장면에서 대기 CPU가 더 높게 나온다. 위 표는 Release 값이다.
