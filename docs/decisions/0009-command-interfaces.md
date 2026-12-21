# 0009 — Command interfaces

**Status:** accepted 2026-12-18 (the author). Phase 2A, language-agnostic. Implements the client side of
ADR 0004. All rules from ADRs 0006–0008 apply to every interface.

## Decisions

1. **One agent protocol for every client** (tray, CLI, third-party tools).
   - Request/reply for commands and status, plus a subscription stream for events.
   - **Local only**: a per-user channel restricted to the current Windows user. There is no
     network listener.
   - **Line-delimited JSON** with a protocol version, negotiated in a handshake. The tray, CLI and
     agent can update independently, and any language can speak it.
2. **Command set** (v1):
   - list speakers, status (snapshot);
   - volume (absolute or relative, optional force);
   - source;
   - release (optional duration), resume;
   - watch (event stream);
   - add / remove / rename speaker, set connection mode, set default speaker.
3. **Reason codes.** Every error carries a code the UI and CLI can explain: `released`,
   `in_use`, `unreachable`, `timeout`, `capped`, `unsupported`, `invalid`. CLI exit codes map
   1:1 to these.
4. **CLI output is human by default, with `--json`.** Short readable lines by default (e.g.
   "Living room: vol 9, AUX, held"). `--json` gives machine output for scripts. Command names
   are a sketch until 2C:
   ```
   marshall status
   marshall volume +2            marshall volume 12 --speaker living
   marshall source aux
   marshall release --for 1h     marshall resume
   marshall watch
   ```
5. **Hotkeys run inside the agent.**
   - They call the command service directly, with the same caps and rules as any client.
   - **None are bound by default.** The user binds them in settings, where suggested combos are
     offered.
6. **The protocol is public and documented.**
   - It is versioned and documented for local third-party tools (P2: macro keypads, Stream Deck,
     automation).
   - It is still local and current-user only. Breaking changes need a version bump.

## Consequences

- The protocol needs a spec document before 2C: messages, events, reason codes, versioning
  rules.
- The CLI is a thin client. It starts the agent if needed (ADR 0004), sends one request or
  watches events, and maps the reply to output and an exit code.
