# Architecture (Phase 2A design; stack chosen in 2B)

Current design overview. Implemented in Phase 2C (M0–M5): see `docs/phase-2c-plan.md`; latency
instrumentation in `docs/research/latency.md`. The decisions and their reasons live in the ADRs; this page only
connects them. Overwrite in place when a decision changes.

```
 Tray UI ─┐                       Agent (one per user, sole Bluetooth owner)
 CLI ─────┼── JSON over local ──▶ IPC server ─▶ Command service ─▶ Connection manager ─▶ Driver ─▶ Transport ─▶ BLE
 Tools ───┘   per-user channel        ▲          (caps, freshness,   (state machine per    (per gen,   (Windows,
                                      │           deadline)           speaker)              pure)       dumb)
                                 State store ◀────────── events ──────────┘
            Hotkeys ─▶ Command service          Config store (local only)    Diagnostic log (redacted)
```

| Topic | Decision | ADR |
|---|---|---|
| Connection strategy | Persistent by default; Release / Resume; a held link is not polling | 0003 |
| Process model | A headless per-user agent is the only Bluetooth owner. Tray, CLI and tools are clients | 0004 |
| Components | Transport, driver, connection manager, state store, command service, IPC, hotkeys, config | 0005 |
| Connection lifecycle | Released / Waiting / Connecting / Held; 8 s command deadline; release until Resume; explicit resume | 0006 |
| Multi-device | Bond id as identity; isolation; staggered setup; configured default; explicit add; per-speaker mode | 0007 |
| State | Origin + age per value; freshness rule; +6 volume cap with override; optimistic + confirm | 0008 |
| Interfaces | Line-delimited JSON, versioned, reason codes; human CLI + `--json`; no default hotkeys; documented | 0009 |
| Testing | Driver / state machine / command / protocol tests on a behavioural simulator; hardware checklist; soak | 0010 |
| Tray and GUI lifetime | The agent owns the tray icon (optional component, still headless-capable); GUI is a separate client process, kept resident (hidden) and restarted on exit | 0011 |
| Drivers | One per generation, picked from the control service the speaker exposes: `gen3` (`fccd` / `aa00`, LE bond) and `gen2` (`FE8F`, no bond; opened by public address, found by a short scan, never paired). Each only encodes verified writes (Phase 4 A1) | 0005 |
| Configuration | Portable preferences, machine device bindings and runtime state in separate local files; speaker key is the only shared identity | 0013 |
| Presence | On-demand 15 s advert scan reports evidence; `in_use` needs a full silent window while the companion advert is heard; diagnoses explain, never reject early | 0014 |
| Stack | Rust for core, agent and CLI (`windows` crate for WinRT); GUI in Slint, software renderer by default | 0002, 0012 |

## Requirements this design puts on the stack (input to Phase 2B, ADR 0002; met by Rust + Slint)

1. **Windows Bluetooth:** WinRT custom pairing, GATT with maintain-connection,
   connection-status events, notifications, uncached reads, paired-device selectors, advertising
   scan.
2. **Long-running agent:**
   - near-zero idle CPU and memory;
   - async I/O with timers (deadlines, backoff, fake clock in tests);
   - reliable cleanup on exit (every Bluetooth handle closed).
3. **Local IPC:** a per-user, access-restricted channel (e.g. a named pipe) with JSON
   messages; single-instance detection; starting the agent from the CLI.
4. **Global hotkeys and autostart** at login, without elevation.
5. **CLI:** fast startup (hotkeys and scripts), small binary, exit codes.
6. **Tray UI:**
   - a notification-area icon and a small flyout;
   - native-feeling on Windows 11;
   - light enough to run inside or beside the agent (deployment open, ADR 0004).
7. **Testability:** interfaces with swappable implementations; a deterministic clock; fast unit
   tests.
8. **Distribution:** small footprint, no admin install, open-source friendly licensing.
9. **Later:** a portable core for macOS (new transport + UI only).
