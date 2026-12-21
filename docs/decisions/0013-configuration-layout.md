# 0013 — Configuration layout: preferences, device identities, runtime state

**Status:** accepted 2026-12-19 (the author's Phase 2C preference). Refines ADRs 0007 and 0008. The
store itself is built in Phase 2C M5; the types follow it from M1.

## Decision

Local data is split into three files by what it describes. None of them is ever in the repo,
logs or exports.

| File | Holds | Portable? |
|---|---|---|
| `preferences.toml` | User choices: per-speaker friendly name, connection mode, default speaker, volume cap, autostart (off by default), later hotkey bindings and UI options. Speakers are referenced by a **speaker key** (a short slug the user can read, e.g. `living`) | Yes: can be copied to another PC or OS |
| `devices.toml` | This machine's bindings from speaker key to the Windows bond id, model, firmware and driver generation | No: machine-specific, private |
| `state.toml` | Runtime state that must survive restarts: paused (Released) flag and timed-pause expiry per speaker | No: runtime, private |

All three live in the user's local app data folder (`%LOCALAPPDATA%\<app>\`), under a
provisional name until the product is named in Phase 3.

## Rules

1. **The speaker key is the only cross-file identity.** Clients, the protocol and preferences
   use the key. Device ids appear only in `devices.toml` and inside the Windows transport.
2. **Values are not stored** (ADR 0008). `state.toml` holds only what the lifecycle needs.
3. **Missing files are normal.** Defaults apply, and a speaker known in `devices.toml` but not
   in `preferences.toml` gets default preferences.
4. **Secrets do not exist here.** The bond (keys) stays in Windows.

## Consequences

- In code, a `SpeakerKey` (portable) and a `DeviceRef` (machine-specific, redacted in `Debug`
  and `Display`) are separate types.
- Moving preferences between machines or to a future macOS build means re-binding devices
  through "Add speaker", not editing ids.
