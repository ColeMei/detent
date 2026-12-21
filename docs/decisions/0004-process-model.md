# 0004 — Process model

**Status:** accepted 2026-12-18 (the author). Phase 2A, language-agnostic.

## Context (Phase 1 facts)

1. Only one process on the PC can own a speaker's control service.
2. Persistent mode (ADR 0003) needs the link held continuously. Holding it is also what keeps
   the iPad audio-only.
3. A cold connect takes 3.5–7 s. Connect-per-command would be slow and would fight the owner for
   the single slot.
4. Notifications (iPad volume, source) need a live subscriber.
5. Global hotkeys must work with no UI open.

## Decision

**One headless agent per user is the only Bluetooth owner. Every front end is a client.**

- **Agent.** A per-user background process in the login session. It is not a Windows Service:
  no elevation, and it lives where the user's Bluetooth pairings and UI are. It is the only
  component that touches Bluetooth. It owns:
  - speaker state;
  - the per-speaker connection state machines (ADR 0003);
  - hotkeys;
  - configuration.
  It is single-instance and starts at login (optional, user setting).
- **Clients.** The tray UI and the CLI.
  - They send **commands**: set volume, switch source, release, resume, …
  - They receive **events**: state changed, connection changed, …
  - They do this over one local IPC interface, and never touch Bluetooth themselves.
- **CLI with no agent running.** It starts the agent, waits for it to be ready, then sends the
  command.
- **Deployment left to Phase 2B.** The tray UI may run inside the agent process or as a separate
  process, depending on the chosen UI framework's weight. The command/event interface is the
  same either way, so the choice can't leak into device logic.

```
 Tray UI ─┐                      ┌─ Speaker A state machine ─┐
 CLI ─────┼─ commands / events ─▶│ Agent (sole BT owner)     │─ BLE ─▶ speakers
 Hotkeys ─┘   (local IPC)        └─ Speaker B state machine ─┘
```

## Rejected

- **Tray app owns everything.** A UI crash or restart drops the link. It also couples the UI
  framework to the device logic, which is wrong while the stack is still open.
- **No owner (each front end connects on demand).** This breaks persistent mode and the
  single-owner rule.

## Consequences

- A command/event protocol has to be designed (2A, command interfaces) and versioned.
- The agent lifecycle (single instance, autostart, crash restart, clean release on exit) is part
  of the design. Exit must close every Bluetooth object so the slot frees in ~4.5 s (ADR 0003).
- The agent can be tested headless with a fake transport. Clients can be tested against a fake
  agent.
