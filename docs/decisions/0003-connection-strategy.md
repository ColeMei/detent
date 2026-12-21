# 0003 — Connection strategy

**Status:** direction accepted 2026-12-18 (the author), after E4. The details get designed in Phase 2A
(language-agnostic) and validated against the backlog items below.

## Context (verified on Woburn III fw 8.2.4)

- The speaker has **one LE control slot, first come first served**, and the holder keeps it.
- The iPad takes the slot when the speaker pages it on a switch to BT source while the slot is
  free. It then keeps the slot, even after the speaker goes back to AUX.
- When Windows already holds the slot, the iPad connects audio only. The PC keeps full control
  during iPad BT playback with no audible effect.
- Cold connect takes 3–7 s. A warm read takes ~120 ms (p95 180 ms) and a warm write ~150 ms.
- Knob turns don't notify. The iPad volume slider moves the same register; whether that
  notifies is untested.

## Decision

1. **Persistent mode is the default for desktop speakers.**
   - Hold one link per speaker (`GattSession.MaintainConnection`).
   - Reconnect automatically when the slot frees up.
   - Holding the slot is also what keeps the iPad audio-only. Every existing pairing stays as it is.
2. **Explicit "Release control"** per speaker.
   - It drops the link and **pauses auto-reconnect** until the user resumes or for a chosen
     period, so the iPad or the Marshall app can take over.
   - Never unpair to achieve this.
3. **On demand** stays as an option: connect, act, release after ~30 s idle. It fits speakers
   that are shared with apps.
4. **A held connection does not mean polling.**
   - Holding the link costs the app nothing: the Bluetooth controller keeps link-layer
     connection events going, and the app sends no GATT traffic while idle.
   - The app reads state only:
     - when the flyout opens or a hotkey/CLI command runs;
     - after a reconnect;
     - as a light poll (~2 s) **only while the flyout is visible**.
   - It subscribes to volume and source notifications (verified E6). That covers iPad/app
     volume changes and source changes; it does **not** cover knob turns, which never notify,
     so reading on flyout open stays mandatory.
   - Background activity while the flyout is hidden is zero app-level reads.
5. **One state machine per speaker.** States: Released (user paused), Waiting (slot taken or
   not advertising, retry with backoff), Connecting, Held, Lost. Multi-device support comes from
   running several of these independently, not from a shared session.
6. When another device holds the slot, show "Controlled by another device" with plain recovery
   steps: switch source, or turn the other device's Bluetooth off. Don't fight for the slot.

## Handover (verified E4b, 2026-12-18)

PC holds → Marshall app opened: app keeps searching, no error, PC unaffected → **Release
control** → app connects at once → app force-quit (iPad drops `[LE]`) → **Resume control**
(already waiting) → PC holds again automatically. So:

- *Release* = close the session **and every `BluetoothLEDevice` object**, then stop retrying.
  The slot frees in ~4–5 s. A leftover device object (even a status watcher) keeps the link
  ~35 s and blocks the other device.
- *Resume* = enter Waiting: keep a `MaintainConnection` session open and let Windows connect
  when the slot frees. Show "Waiting for … (in use by another device)" until then.
- Closing the app on the iPad frees the slot; an iOS-initiated `[LE]` (after the speaker pages
  the iPad) does not, so the guidance text should say "close the Marshall app, or switch the
  speaker source / turn off the other device's Bluetooth".

## Consequences

- After boot, wake or a link loss the PC has to reconnect quickly, or the iPad may win the slot
  on the next BT source switch.
- Only one process can own a speaker's control service (verified E6). A CLI or hotkey helper
  can't open its own connection while the tray app holds the link; it has to send commands to
  the owning process (local IPC) or own the link itself when no tray is running. Review this
  with the author as part of the Phase 2 architecture.
- Persistent mode keeps the speaker's control identity occupied, so the Marshall app on the iPad
  only works after "Release control".

## Standby (verified E6)

The speaker still goes to standby while we hold the link, and the link survives. Reads don't
wake it; writes do. So a held link costs no speaker power, and refreshing state on flyout open
is safe. Don't write on open: a write wakes the speaker.

## To validate (backlog)

- PC sleep/wake recovery, reboot recovery (does the bond survive and how fast do we reconnect).
- Long-term stability: hours to days of hold; drop and recovery rates.
- Background cost of a held link (CPU/radio). Optionally request power-optimised connection
  parameters (`BluetoothLEPreferredConnectionParameters`, Windows 11; documented, untested).
- Whether iPad (AVRCP) volume changes notify over GATT. If they do, the flyout can use a
  subscription instead of polling.
