# 0011 — Tray ownership and GUI process lifetime

**Status:** accepted 2026-12-18 (the author). The lifetime policy was decided 2026-12-19 from the
Phase 2B spike: **resident** (ADR 0012). Refines ADRs 0004 and 0005.

## Decisions

1. **The agent owns the notification-area (tray) icon**, as an **optional, lightweight platform
   component**.
   - On Windows it is `Shell_NotifyIcon` on the agent's existing hidden message window: no GPU,
     no UI framework.
   - The agent still runs fully **headless** when the component is disabled (CLI-only use,
     testing, the simulator).
   - The tray component is a client of the command service like any other front end. It holds
     no logic.
   - The tray icon reflects state cheaply (e.g. connected / waiting / released) and opens the
     flyout on click.
   - Re-registering after an Explorer restart (`TaskbarCreated`) is part of the component.
2. **The GUI is always a separate client process** (flyout, settings), launched by the agent on
   tray click or by command. It talks to the agent over the ADR 0009 protocol. The framework
   choice (Slint, ADR 0012) can't leak into the agent.
3. **The GUI lifetime policy is decided by measurement.** The candidates:

   | Policy | Behaviour | Trade-off |
   |---|---|---|
   | Cold | Exit the GUI process after dismissal | Zero idle cost; every open pays cold start |
   | Warm | Keep it for a configurable period after dismissal, then exit | Fast repeat opens; bounded idle cost |
   | Resident | Keep the process with the window hidden | Fastest opens; permanent idle cost |

   **Responsiveness is the priority.** A noticeably better interaction wins over saving a few
   dozen MB. The policy may end up configurable, with the measured best as the default.

   **Outcome (2026-12-19): resident.** With Slint's software renderer a hidden GUI costs ~4 MB
   and ~0 CPU, and re-opens in ~35 ms (cold open ~135 ms). The agent restarts the GUI process
   on the next open if it exits. Details: ADR 0012, `docs/research/gui-spike-results.md`.

## Consequences

- The agent gains a small launcher responsibility: start the GUI, hand it the IPC endpoint,
  detect when it exits, and apply the lifetime policy.
- Click-to-visible latency now spans two processes (agent sees the click → GUI shows the
  window). The spike measures exactly that path.
