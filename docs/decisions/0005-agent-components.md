# 0005 — Components inside the agent

**Status:** accepted 2026-12-18 (the author). Phase 2A, language-agnostic. Builds on ADR 0004.

## Decision

```
            IPC server  ◀── clients (tray, CLI)        Hotkeys
                 │                                        │
                 ▼                                        ▼
            Command service  (validate, safety, route, one queue per speaker)
                 │                         │
                 ▼                         ▼
        Connection manager ──events──▶ State store ──events──▶ IPC server
     (state machine per speaker)       (one snapshot per speaker)
                 │
                 ▼
      Speaker driver  (per protocol generation: logical op ⇄ register + bytes)
                 │
                 ▼
      Bluetooth transport  (Windows only, knows nothing about Marshall)

      Config store: known speakers, friendly names, paused state, hotkey bindings
```

| Component | Owns | Must not |
|---|---|---|
| Bluetooth transport | Scan, pair, open/close link, read/write/subscribe, link-status events | Know about volume, sources or Marshall |
| Speaker driver | Per generation (Gen III now, Gen II later): registers, encodings, capabilities (volume range, verified sources), detection | Do I/O itself. It is pure translation, so it's unit-testable |
| Connection manager | One state machine per speaker (ADR 0003 states), retry/backoff, release/resume, closing every handle | Decide what to write |
| State store | Latest known state per speaker, with source (read / notification / own write) and freshness | Talk to Bluetooth |
| Command service | Validate commands against capabilities and safety policy; execute them in order per speaker | Open connections (it asks the connection manager) |
| IPC server, hotkeys | Translate requests and key presses into commands; publish events | Hold logic |
| Config store | Local settings, outside version control | — |

## Rules

1. **Safety has two layers.**
   - The driver exposes only allow-listed, verified operations. Writes to the volume limit,
     rename, pairing mode, OTA or unidentified registers cannot be expressed at all.
   - The command service enforces policy, for example a maximum volume jump per command.
   - Clients can't bypass either layer.
2. **Pure driver, dumb transport.**
   - A new speaker generation (Acton II, Gen II `FE8F`) means a new driver.
   - A new platform (macOS) means a new transport.
   - Neither change touches the other components.
3. **The state store is the single source of truth.** Tray, CLI and hotkeys all see the same
   snapshots and events.
4. **Dependencies point downward only.** The command service is the only way to change a
   speaker, and the connection manager is the only component that opens or closes links.

## Consequences

- The transport is defined as an interface with a fake implementation from the start, for
  tests and development without hardware.
- Command behaviour while a speaker isn't connected is decided with the connection lifecycle.
