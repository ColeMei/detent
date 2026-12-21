# 0010 — Testing strategy

**Status:** accepted 2026-12-18 (the author). Phase 2A, language-agnostic.

## Layers

| Layer | What | Hardware |
|---|---|---|
| 1. Driver | Pure encode/decode against the exact bytes verified in Phase 1 (volume 0–31, sources 0/2/3). Proof that forbidden registers (volume limit, rename, pairing, OTA, unidentified) can't be expressed | No |
| 2. Connection manager | State machine against the simulated speaker and a **fake clock**: instant and deterministic | No |
| 3. Command service | Volume cap and override, freshness rule, 8 s deadline, latest-wins, reason codes | No |
| 4. Protocol / CLI | JSON contract tests, version handshake, CLI output and exit codes against a fake agent | No |
| 5. Hardware checklist | Scripted, opt-in run with the author under the Phase 1 safety limits. Results go into `docs/hardware/compatibility.md` with the firmware version | Yes |
| 6. Soak | Hours/days held, PC sleep/wake, reboot recovery, background cost, with diagnostic logs | Yes |

## Decisions

1. **The simulated speaker is a behavioural model** of verified Woburn III behaviour, behind
   the transport interface:
   - single control slot, first come first served; a "second client" can take or release it;
   - notification rules: iPad/app volume and source notify, knob turns and own volume writes
     don't;
   - standby: reads and writes wake it; a source write while waking is dropped;
   - drop right after connect, and slow cold connects (3.5–7 s);
   - release linger while handles stay open.
   Phase 1 incidents become named, reproducible scenarios. The same model drives development
   and UI work without hardware.
2. **Hardware checklist cadence:**
   - before each milestone or release;
   - after a speaker firmware update;
   - when a driver or the connection manager changes.
   It is never run automatically, and a person is always present for audible steps.
3. **Diagnostic log: redacted and rotating.**
   - Contents: connection events, timings, errors.
   - Device ids and addresses are always redacted.
   - Stored as a small rotating file in the user's local app data, with a switchable debug level.
   - Nothing leaves the PC.

## Consequences

- The transport interface (ADR 0005) is shaped so that the simulator and the real Windows
  transport can be swapped without changing other components.
- The simulator's behaviour is versioned alongside `compatibility.md`. When hardware evidence
  changes, the model changes with it.
