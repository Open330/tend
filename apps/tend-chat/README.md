# Tend Chat (prototype)

One chat for every computer and agent session: talk to Tend, reply to a
helper (one agent session) in its own thread, see links, artifacts and the
helper's screens in place. Design and plan:
[docs/proposals/TEND_CHAT.md](../../docs/proposals/TEND_CHAT.md).

iPhone, iPad and Mac from one set of sources (`Sources/`), a paired client
of one tend dashboard like Tend for iPhone. Until it is paired it runs a
demo fleet.

| Path | What |
| --- | --- |
| `Sources/Avatar/TendBlob.swift` | the placeholder blob avatar and its moods |
| `Sources/Model/` | helpers, messages, `FleetFeed` (fleet snapshots → messages), `ChatStore`, the demo fleet |
| `Sources/Net/` | the device routes it uses, and the pairing in the Keychain |
| `Sources/Views/` | main chat, thread (sub chat), composer, attachment cards |
| `Sources/App/SnapshotRunner.swift` | `--render-snapshots <dir>`: PNGs of a scripted demo (macOS) |

## Build and test

```sh
cd apps/tend-chat
xcodegen generate
# Mac app + unit tests (Swift Testing, run on the Mac)
xcodebuild -project TendChat.xcodeproj -scheme TendChatMac CODE_SIGN_IDENTITY=- test
# iOS: build only (run it in CI or on a device)
xcodebuild -project TendChat.xcodeproj -scheme TendChat -destination 'generic/platform=iOS Simulator' CODE_SIGN_IDENTITY=- build
# Snapshots of the demo, drawn off screen
"<DerivedData>/Build/Products/Debug/Tend Chat.app/Contents/MacOS/Tend Chat" --render-snapshots /tmp/tend-chat-shots
```

To use it with your fleet, the dashboard needs `[dashboard]
allow_session_followup = true` (replies) and `allow_work_start = true`
(new tasks); pair from the ✨ menu → Connect to Your Dashboard, and approve
it on the dashboard with hosts and new work allowed.
