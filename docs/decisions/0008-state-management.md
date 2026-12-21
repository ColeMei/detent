# 0008 — State management

**Status:** accepted 2026-12-18 (the author). Phase 2A, language-agnostic. Owned by the state store and
the command service (ADR 0005).

## Snapshot per speaker

| Part | Contents |
|---|---|
| Identity | Friendly name, model, firmware, driver generation (id stays internal, ADR 0007) |
| Connection | State (Released / Waiting / Connecting / Held), reason, since |
| Capabilities | Volume range (0–31 on Woburn III), verified sources (BT / AUX / RCA) |
| Values | Volume, source (EQ etc. later). Each value has an **origin** (read, notification, own write) and a **timestamp**. A value can be **pending** (target sent, not yet confirmed) |

The tray and CLI receive the same snapshots and change events (ADR 0005, rule 3).

## Decisions

1. **Values are not persisted.** They are re-read on every connect. Only config is saved.
2. **Freshness rule for relative commands.**
   - "Volume up/down" uses the stored value only if it came from a read or notification in the
     last ~2 s. Otherwise the agent reads first (~120 ms).
   - This keeps a held hotkey smooth, and a knob change since the last read can never cause a jump.
   - Clarified in 2C (the author): only confirmed device state counts, i.e. a read or a
     notification. A write acknowledgement means the speaker accepted the bytes, not what it
     now holds, so a relative change after our own write reads first. A pending value never
     counts.
   - **Amended 2026-12-19 (Phase 3 D3, the author):** our own acknowledged write counts for **1 s**
     (`OWN_WRITE_FRESH_FOR`). Measured on the Woburn III: every wheel click paid a read
     (70–330 ms) plus a write (120–240 ms), so fast scrolling lagged visibly. Accepted risk: a
     knob turn inside that second is missed by the next relative change; after it, the read
     catches the knob as before. Reads and notifications still count for 2 s.
3. **The volume increase cap has an override.**
   - One command may raise volume by at most a set amount (default **+6 of 31**), measured
     against a fresh value.
   - Larger increases need an explicit override (CLI flag such as `--force`, or a deliberate
     drag in the UI).
   - Decreases are never limited. The cap is enforced in the command service, so no client can
     skip it.
4. **Optimistic update with confirmation.**
   - A change shows at once as *pending*.
   - Volume leaves *pending* on the write acknowledgement (~150 ms); it is shown as our own
     write, not as confirmed state (see rule 2). Source is confirmed by its notification.
   - On failure the value reverts and an error event is sent.
5. **Offline display is the last known value, greyed.**
   - When not Held, the tray shows the last values with their age (e.g. "vol 9 · 10 min ago"),
     marked as not live.
   - Commands follow the 8 s deadline rule (ADR 0006).

## Evidence behind these rules

- Knob turns never notify, so stored volume goes stale silently (E3, E6).
- iPad/app volume changes and source changes notify (E6). Own source writes notify, own volume
  writes don't.
- Write responses matched the read-back in every Phase 1 write.
- Reads and writes both wake a sleeping speaker (reads corrected 2026-12-21; E6 first said
  reads don't). Refreshing on panel open therefore wakes it, which is fine: the user is about
  to use it. A source write sent while it wakes is dropped; the agent resends it once.

## Open

- K1 (knob behaviour after a software change) may add a rule. For example, if the knob is
  absolute, the next knob touch jumps back to its position, and the UI may need to warn about
  that.
