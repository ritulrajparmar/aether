# Aether.app (Phase 3, not started)

A thin SwiftUI client (macOS 15+, Swift 6 strict concurrency) for `aetherd`. It is not the host:
the daemon runs without it. Requirements are in HANDOFF.md §6, Phase 3: a spec-compliant SSE
parser, no hard-coded URLs (read `run/state.json` + Keychain), and memory measured rather than
claimed.
