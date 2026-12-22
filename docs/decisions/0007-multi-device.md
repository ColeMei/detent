# 0007 — Multi-device management

**Status:** accepted 2026-12-18 (the author). Phase 2A, language-agnostic. Builds on ADRs 0004–0006.

## Decisions

1. **Identity is the Windows bond, never the name or the address.**
   - Two identical models share a name, and LE addresses are randomised.
   - Each managed speaker is keyed on the stable id Windows assigns to the bonded device.
   - The user sees a friendly name they choose, plus model and colour (from advertising data).
   - Ids live only in local config. Never in logs, exports or the repo.
2. **Full isolation per speaker.**
   - Each speaker has its own state machine (ADR 0006), command queue and error handling.
   - One speaker being off, in use or failing never blocks another.
3. **Staggered setup, parallel use.**
   - Only one speaker is in Connecting at a time, because the radio margin is weak (~−95 dBm).
   - Held speakers serve commands in parallel.
4. **Commands address speakers explicitly** by id or a list of ids. This leaves room for P2
   groups and presets without designing them now.
5. **Default target is configured.**
   - Commands and hotkeys that don't name a speaker go to the default speaker set in settings.
   - Amended 2026-12-21: the UI calls it the **picked speaker**. It is picked by clicking it in
     the panel or the tray menu (not in Settings) and stays picked until another is.
   - Amended 2026-12-23: pressing the wheel over the tray icon picks the next speaker, in the
     menu's order, and shows the readout without changing the volume. With several speakers
     one is always picked: the first when none is stored or the picked one is forgotten.
   - With only one speaker known, it is the default automatically.
   - Hotkeys can also be bound to a specific speaker.
6. **Speakers are added explicitly.**
   - Only through an "Add speaker" flow the user starts: pairing mode, LE-only bond (never the
     Classic audio identity).
   - Speakers already bonded to Windows are offered, never adopted silently.
   - Removing a speaker from the agent never unpairs it. Unpairing is a separate, explicit
     user action.
7. **Connection mode is per speaker.**
   - Each speaker is persistent or on-demand (ADR 0003). The default is persistent.
   - Example: Woburn III persistent, which keeps the iPad audio-only; Acton II on-demand if it
     shares with an app.

## Consequences

- Config holds a speaker list: id, friendly name, model, driver/generation, connection mode,
  paused flag, and hotkey bindings. It is local only and outside version control.
- The Add speaker flow is a guided UI and CLI sequence. It needs a user-facing explanation of
  pairing mode per model.
