# 0006 — Connection lifecycle

**Status:** accepted 2026-12-18 (the author). Phase 2A, language-agnostic. Refines ADR 0003 and is
owned by the connection manager (ADR 0005). It runs independently per speaker.

## States

```
            agent start (not paused)          link up
  ┌──────────┐  Resume / timer   ┌─────────┐ ───────▶ ┌────────────┐  subscribed +   ┌──────┐
  │ Released │ ────────────────▶ │ Waiting │          │ Connecting │ ──────────────▶ │ Held │
  └──────────┘ ◀──── Release ─── └─────────┘ ◀─────── └────────────┘  first read OK  └──────┘
       ▲            (from any state)  ▲      fails after 3 silent retries              │
       └──────────── Release ─────────┴────────────────── link drop ◀──────────────────┘
```

| State | Meaning | Activity |
|---|---|---|
| Released | The user handed control away | No link, no retries, no scans |
| Waiting | Wants the link, slot not available | A standing OS connection request (maintain-connection). No app-level polling. Windows connects when the slot frees |
| Connecting | Link up, setting up | Discover, subscribe to volume + source, one read. **Never writes** (writes wake a sleeping speaker). Up to 3 silent retries |
| Held | Ready | Serves commands. Updates come from notifications; reads happen on flyout open or CLI status. No polling |

**Waiting reason**, shown to the user:

- *In use by another device*: the always-on Fast Pair advert is visible but the control advert
  isn't.
- *Off or out of range*: neither advert is visible.

Telling these apart needs a short scan, so it only runs while the flyout is open or a status is
requested.

## Decisions

1. **Commands while not Held get a short deadline.**
   - Waiting or Connecting: the command waits up to ~8 s (covers a 3.5–7 s cold connect), then
     fails with a reason.
   - Rapid repeats of the same setting collapse to the latest value (latest wins).
   - The command fails immediately if the speaker is Released or *in use by another device*.
   - A command is never applied after its deadline.
2. **Release lasts until Resume.**
   - The paused state is saved in local config and survives agent restarts and reboots.
   - Timed pauses (e.g. 30 min, 1 h) are offered alongside. When the timer expires the speaker
     goes to Waiting.
   - Release closes every Bluetooth object, so the slot frees in ~4.5 s.
3. **Resume is explicit only.**
   - A Released speaker rejects commands with a hint.
   - Control comes back through tray Resume, a `resume` command, or an explicit flag on a
     command (e.g. `--resume`).
   - Nothing takes the slot back silently.

## Other transitions

- **Agent start:** each known speaker goes to Released if paused, otherwise Waiting.
- **Link drop in Held:** goes to Waiting, and the drop is logged. Windows reconnects on its own.
- **Agent exit:** releases every speaker (closes all objects), but keeps the user's paused
  flags as they are.
- **PC sleep/wake:** expected Held → Waiting → Held. To validate in 2C (backlog). After wake,
  reconnect quickly, or the iPad may win the slot on the next BT source switch.
