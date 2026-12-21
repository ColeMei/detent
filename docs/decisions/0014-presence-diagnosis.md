# 0014 — Presence diagnosis: evidence, not guesses

**Status:** accepted 2026-12-19 (Phase 2C M5; the author: "distinguish confirmed occupancy from
uncertain connectivity failures; avoid presenting an unreliable diagnosis as a fact").
**Revised the same day after repeated hardware observations** (the author: missed adverts at weak
signal must not be read as another controller). Refines ADRs 0006 and 0008.

## Context

While a speaker is Waiting, a user wants to know why. Bluetooth can't answer "is it off?": a
speaker that is off, out of range or held by another device all look the same to a connection
attempt. Woburn III (fw 8.2.4) has two advertising sets with the same name: the vendor control
identity (`fccd` + Zound company id), silent while any client holds the single control slot,
and Google Fast Pair (`fe2c`), which advertises while the speaker is on.

### Hardware observations (M5 session, 2026-12-19, `verified-here`, RSSI −104 to −92 dBm)

`marshall-agent scan`, 10 s windows, full window (no early stop):

| Condition | Scans | Control packets per scan | First control packet | Fast Pair packets per scan |
|---|---|---|---|---|
| Slot free | 6 | 4–9 (never 0) | 0.5–6.7 s | 43–65 |
| Held by our agent | 5 | 0 | — | 24–35 |
| Held by the Marshall app (iPad) | 6 | 0 | — | 35–46 |
| Speaker off | 3 | 0 | — | 0 |

A free slot's control advert arrives only every ~1–2 s and some are lost: **a 3 s window had
no control packet in 2 of 6 free scans**, so the first version of this ADR (3 s scan, immediate
`in_use` failure) would have rejected commands for a free speaker. Held slots were silent for
110 s in total. Estimated chance of missing a free slot's control advert (Poisson, observed
lowest rate 0.4/s): 3 s ≈ 30 %, 10 s ≈ 2 %, 15 s ≈ 0.3 %.

## Decision

1. **The transport reports evidence only:** a scan of up to 15 s (stops early at the first
   control packet; never connects) returns packet counts and how long it listened.
2. **One pure rule interprets it** (`md_core::rules::diagnose`):

   | Seen | Diagnosis |
   |---|---|
   | Any control packet | Available (a connection should follow) |
   | ≥ 15 s listened, no control packet, ≥ 10 companion packets, attributable | `in_use` (very probably another device) |
   | Anything less (shorter scan, few companion packets, several same-name speakers or adverts) | `not_seen`: off, out of range or in use |
   | No scan possible | none |

   `retrying` separately means the control identity was found but setup keeps failing.
3. **No early rejection.** A diagnosis is shown, never used to reject a command before its
   8 s deadline: the slot can free at any moment and the standing connection request takes it.
   At the deadline the error names the likely cause: `in_use` (exit 4) with the evidence if
   established, else `unreachable` (exit 5).
4. **Our own link is not another device:** for 6 s after the agent closes a link an `in_use`
   result is downgraded to `not_seen`.
5. **On demand only:** a scan starts when a command or a `status` refresh arrives while
   Waiting, runs in the background, and its result is reused for 20 s. `status` answers at
   once; the reason follows as a `speaker` event. No periodic scanning (ADR 0003).
6. **Wording follows the evidence:** "probably in use by another device (heard clearly for
   15 s, never offered its control connection)"; `not_seen` is always phrased as possibilities.

Verified on hardware after the revision: with the Marshall app holding the slot, the first
command waited 8 s and failed `unreachable` (scan unfinished), the reason became `in_use` after
15 s, the next command waited 8 s and failed `in_use`; after the app closed the agent took the
slot within 4 s, unattended, after 2 h 47 min of waiting.

## Consequences

- The `absent` wait reason is gone: nothing can confirm a speaker is off.
- A diagnosis takes 15 s, longer than the command deadline, so the first command after a
  speaker becomes unavailable is answered `unreachable`. That is the price of not guessing.
- The Windows scan matches adverts by the speaker's Windows name (bonded LE addresses are
  random). Two same-name adverts or bindings make the result `not_seen`. Every observed
  advert carried the name (0 unnamed control or Fast Pair advertisers).
- Thresholds come from one speaker in one room at weak signal; M6 re-checks them over a longer
  run. Other generations need their own companion evidence; until then `not_seen` at best.
