# 0012 — GUI framework: Slint, software renderer by default

**Status:** accepted 2026-12-19 (the author). Completes ADR 0002 (part 2) and the lifetime part of
ADR 0011. Evidence: `docs/research/gui-spike-results.md`, `gui-spike-friction.md`,
`stack-gui.md`.

## Decision

1. **The GUI is Rust + Slint 1.x, using Slint's software renderer by default.**
2. **The renderer stays a configuration choice inside Slint, not a code fork.**
   - The UI is written once in `.slint` markup. The renderer is picked at startup (software
     by default; FemtoVG or Skia allowed later).
   - Switch only if a future visual requirement measurably needs hardware acceleration. The
     same measurements as the spike decide: cold/resident latency, resource cost, 1000 cycles,
     soak.
   - Spike data for that day: FemtoVG animated most steadily but cost ~70 MB and grew slowly
     over 1000 cycles; Skia cost ~227 MB.
3. **Lifetime policy: resident** (closes ADR 0011 point 3).
   - The agent starts the GUI process on the first open and keeps it hidden after dismissal.
   - If the process exits, the agent restarts it on the next open (a cold open, ~135 ms).
   - No warm policy: it adds a timer without a measured benefit for the software renderer.
4. **The GUI stays a separate client of the headless agent** (ADRs 0004, 0011). It speaks
   only the ADR 0009 protocol. No Slint type, thread or event loop reaches the agent, the core
   or the CLI.
5. **The spike prototypes are engineering experiments only.** Layout, look and interaction of
   the product are designed separately in Phase 3. No prototype code is copied into production
   without review. The Windows glue lessons (friction log S1–S9) are what carries over.

## Why

- **Blind A/B (the author, 2026-12-19):** no perceivable difference between GPUI and Slint software
  in responsiveness, start-up, interaction smoothness or visual quality. Both acceptable for
  daily use.
- **Measured** (30 repetitions, 1080p and 4K):
  - Slint software opens a new process ~230 ms faster (135 vs 368 ms).
  - It costs 4 MB vs 65 MB private memory resident, with no GPU memory and ~0 idle CPU.
  - Input → pixels was equal (30 ms).
  - GPUI's one-frame advantage on resident re-open (18 vs 35 ms) was not perceivable.
- **API maturity:** Slint is 1.x with a documented API (one unstable winit feature for window
  placement). GPUI is pre-1.0, with larger Win32 glue that relies on undocumented behaviour
  (friction G1–G4).
- **Fit with the product principles:** a light, fast, native-feeling tray utility (`product.md`).

## Consequences

- **Licence choice before publication** (Phase 5): Slint is GPL-3.0, Royalty-free 2.0 (desktop
  apps, with attribution: AboutSlint widget or a download-page badge), or commercial. The
  project licence and attribution follow from that choice.
- **Pin Slint to an exact version** (`=1.x.y`) and re-check the friction items on each upgrade:
  - S2, the unstable winit API;
  - S9, the DWM transition;
  - Windows Animation effects handling.
- **Known open item, non-blocking:** Slint software input → pixels was 13 ms in one run
  and 30 ms in the others (results § Interaction). Recheck with the production GUI in Phase 3.
- **Phase 3 builds the product GUI from scratch** on this decision. Phase 2C (core, agent, CLI)
  needs only the agent's GUI launcher and the resident policy.
