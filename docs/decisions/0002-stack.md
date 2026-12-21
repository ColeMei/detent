# 0002 — Technology stack

**Status:** accepted (the author). Core 2026-12-18, GUI 2026-12-19. Split into two decisions.

1. **Core, headless agent and CLI: Rust, accepted 2026-12-18.** C# / .NET 10 is the fallback
   if a significant technical blocker appears. Evidence and reasoning are in
   `docs/research/stack-core.md`. Bluetooth goes through Microsoft's `windows` crate (WinRT)
   directly, not btleplug.
2. **GUI / presentation layer: Rust + Slint, software renderer by default, accepted
   2026-12-19** (ADR 0012). The GUI stays a separate client of the agent (ADR 0004). The
   evidence is the GPUI vs Slint spike (`docs/research/gui-spike-results.md`) and the author's blind
   A/B session.

The toolchain (MSVC Build Tools + rustup) was installed for the spike. Production code starts in
Phase 2C (`docs/phase-2c-plan.md`).

## What actually constrains us

1. **WinRT Bluetooth is the only sane path.** Every option ends up calling
   `Windows.Devices.Bluetooth` (custom pairing, `GattSession`, uncached reads). The question is
   which language calls it most comfortably.
2. **The protocol is tiny.** A few one-byte registers per model. A shared cross-platform core
   saves little; a future macOS port would mostly be new BLE + UI code anyway.
3. **The UI is tiny too.** A tray icon, a flyout with per-speaker volume and source buttons, a
   small settings page. Native feel matters more than UI-framework power.
4. **Resource use matters, but a tray app idling at 40 MB vs 15 MB is not decisive.** CLI
   startup time matters more (hotkeys, scripts).

## Phase 0 comparison (inputs; re-score in 2B, GPUI not yet assessed)

| | C# / .NET 10 + WinRT | Rust + windows-rs | Rust + Tauri | Python |
|---|---|---|---|---|
| WinRT BLE ergonomics | Best: first-class projection, most samples, two working references (WoburnEQ, JBLControl) | Good: same API, more verbose async/events, fewer samples | Via Rust side, same as left | Bleak; fine for experiments |
| Native Windows 11 look | WinUI 3 (best) or WPF with .NET 9+ Fluent theme | Slint Fluent style (close, not native) or raw Win32 | Web UI, imitation | — |
| Tray | Hand-rolled `Shell_NotifyIconW` or H.NotifyIcon | `tray-icon` crate or hand-rolled | Built in | — |
| Idle memory (typical) | ~40–70 MB | ~10–25 MB | ~80–150 MB (WebView2) | — |
| Startup | ~0.3–0.6 s app; NativeAOT CLI ~50 ms | ~50 ms | ~0.5–1 s | slow |
| Distribution size | ~1–3 MB framework-dependent (needs .NET Desktop Runtime) / 60–80 MB self-contained | 3–10 MB single exe | ~5–10 MB + WebView2 | poor |
| Toolchain install here | .NET 10 SDK only (~0.3 GB, winget) | rustup + VS Build Tools + Windows SDK (~3–6 GB) | Rust + Node | already here |
| Debugging | Excellent (VS / VS Code C# Dev Kit) | OK (VS Code + cppvsdbg) | Split | good |
| Contributor pool (Windows tray apps) | Large | Medium, enthusiastic | Medium | — |
| macOS later | Rewrite UI + BLE (Swift) | Core reusable, BLE + UI new | Most reusable | — |

## Candidates for Phase 2B

| Candidate | Core / BLE | UI options to evaluate |
|---|---|---|
| Rust | `windows-rs` calling WinRT Bluetooth | GPUI (the author's lean), Slint, native Win32/WinUI via `windows-rs`, others |
| C# / .NET 10 | WinRT projection | WPF + Fluent theme, WinUI 3 |

Others stay open if 2A requirements point elsewhere. Tauri and Python were set aside in
Phase 0 (WebView memory for a tray flyout; packaging and startup). That can be revisited.

## Requirements Phase 1 already puts on any stack

These are Windows platform APIs, not library choices. Every candidate has to reach them
comfortably:

- WinRT custom pairing (`ConfirmOnly`, protection level), paired-device selectors.
- GATT sessions with maintain-connection, connection-status events, uncached reads,
  write-with-response, notifications (CCCD).
- A long-running background owner process with near-zero idle work (no polling while hidden),
  plus local IPC for a CLI and hotkeys (only one process can own the control service).
- Fast CLI startup (hotkeys, scripts). A small, light tray presence.

Phase 2A is complete. The full requirement list is in `docs/architecture.md` ("Requirements this
design puts on the stack"). Phase 2B scores the candidates against it, with a small spike if
needed.

## Phase 0 recommendation (superseded, kept for the record)

Phase 0 recommended C# on .NET 10 with WinRT directly: a core library, a NativeAOT CLI, and the
tray shell chosen in Phase 3 (WPF + Fluent vs WinUI 3). The reasoning was the shortest path to
WinRT Bluetooth and an existing Woburn III C# reference. The case against Rust was the toolchain
size (~3–6 GB), more hand-wrapping of WinRT, and a less native UI story. These are inputs to
2B, not conclusions.

## Notes for 2B

- macOS later favours a portable core with per-OS BLE + UI shells.
- The protocol layer is tiny, so porting cost sits mostly in BLE + UI.
