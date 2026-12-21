# Upstream references

Reviewed 2026-12-18. Reviewed from local clones (outside the repo,
disposable). "Licence" is what the repo actually contains, not what a README claims.

**Code reuse policy:** facts (UUIDs, byte layouts) are not copyrightable and we record them with
attribution. Code is only adapted from MIT repos, with attribution in a future
`THIRD_PARTY_NOTICES.md`. GPL repos: read for architecture ideas only. No-licence repos: facts
only, no code.

## Marshall-specific

| Repo | Commit | Licence | Hardware tested | Derived from | What we took |
|---|---|---|---|---|---|
| [BritishBand/WOBURN_3_Equalizer](https://github.com/BritishBand/WOBURN_3_Equalizer) | `11d4f09` 2026-12-09 | MIT | **Woburn III fw 5.0.34** (Windows) | independent | **Most relevant.** C#/.NET 8 WPF tray. Its fw 5.0.34 unit uses *legacy* UUIDs (the author's fw 8.2.4 uses modern `fccd`, so it would not find our speaker): service `aa00`, volume `aa08`, EQ `aa16`. Needs LE bond via WinRT custom pairing (`ConfirmOnly`, auto-accept); plain `PairAsync` fails in desktop apps. Speaker runs two advertising sets: vendor (`aa00`) and Google Fast Pair; only the vendor one bonds. Pair *before* creating `GattSession`. Use `BluetoothCacheMode.Uncached` reads (cache goes stale). Knob changes don't reliably notify. ATT errors 0x05/0x0F = bond missing/stale. ⚠️ Auto-unpairs on errors; we will not copy that. |
| [bubuzaza/marshall-bluetooth](https://github.com/bubuzaza/marshall-bluetooth) | `ac9dc06` 2026-11-22 | **none** | Stanmore III (Windows) | own decompile of app v3.9.2 | Facts only. `docs/PROTOCOL.md`: AUDIO_SOURCE `001b`/`aa29` codes `0 BT, 2 AUX, 3 RCA, 5 HDMI, 9 HDMI eARC…`; extended read frame `0xFE` carries a **supported-source bitmask** (capability discovery!). Volume 1 byte, ceiling from VOLUME_LIMIT. Zound company IDs `0x065A`/`0x5A06`. Windows: Electron/Web Bluetooth can't bond → Python Bleak sidecar. ⚠️ Claims LE bond came via CTKD from pairing the Classic audio device — conflicts with our goal; to test (E1). |
| [c0ffee-audio/marshall-protocol](https://github.com/c0ffee-audio/marshall-protocol) | `d4fb1f0` 2026-11-04 | **none** | headphones (Motif II) | decompile of app v3.7.1 | Facts only. Full characteristic table: modern `0000XXXX-1337-1dea-feed-c0ffee70c0de` + legacy `0000aaYY-…`. Names `AUDIO_SOURCE 001b`, `NIGHT_MODE 001f`, `ROOM_PLACEMENT 001e`, `TONE_CONTROL 0025`. No source/volume encodings. Says proprietary chars need a Just Works bond. |
| [anpct/marshall-acton3-ble](https://github.com/anpct/marshall-acton3-ble) | `e49aef9` 2026-06-11 | MIT | Acton III fw 8.2.2 | independent (knob observation) | Modern scheme: service `fccd`, volume `0x07` 1 byte 0–31, max `0x08`=31, EQ `0x0f` 5 bytes `[bass,ff,ff,ff,treble]` 0–10. One BLE client at a time. Bleak, connect-per-request (~1–2 s). |
| [harryless17/marshall-acton3-linux](https://github.com/harryless17/marshall-acton3-linux) | `3bc31e4` 2026-07-31 | MIT | Acton III (Linux) | **derived from anpct** | Five firmware pitfalls: rotating private LE address (resolve by service, never hard-code), several LE identities at once, **LE bond required** (agent needed), EQ read hangs but notify pushes value, single client. Measured ~90 ms per read/write on an established link, ~11 s first connect. Speaker sleeps ~10 min idle; reconnect backoff 1→30 s. Registers `0x01 0x09 0x1b 0x1e 0x1f` present on Acton III. |
| [c0ffee-audio/marshall-linux](https://github.com/c0ffee-audio/marshall-linux) | `b0083a2` 2026-09-18 | README says MIT, **no LICENSE file** | headphones | same author as marshall-protocol | Headphone-only (ANC, EQ). Go + Wails + BlueZ. Names `0008` "VOLUME_LIMIT" (writable) — another reason never to write it. Little relevance. |
| [ashine-gao/marshall-BLEGATT-keepalive](https://github.com/ashine-gao/marshall-BLEGATT-keepalive) | `86b05a5` 2026-11-04 | MIT | **Acton II fw 7.1.9** (macOS) | cites Stanmore II / HA projects | Gen II (2018/19: Acton II, Stanmore II, Woburn II) uses service `FE8F` with 128-bit chars; volume `44FA50B2-…`. A GATT connection creates **no audio route** and doesn't switch input. Acton II accepted a Mac connection while the Marshall app was connected. Speakers advertise only while not connected. |
| [rabbit-aaron/marshall-stanmore-2](https://github.com/rabbit-aaron/marshall-stanmore-2) | `d662377` 2025-04-29 | **none** | Stanmore II | independent | Facts only. Gen II source switching via control char `4446CF5F-…`: write `0x0C` BT, `0x0D` AUX, `0x0E` RCA; status byte 0 reads `0x03` BT, `0x01` AUX, `0x04` RCA. EQ char `31FBB033-…` 5 bands. For Acton II later. |
| [elrobertocarlos/marshall_bluetooth_speaker](https://github.com/elrobertocarlos/marshall_bluetooth_speaker) | `acd4534` 2026-03-09 | MIT | Gen II | — | Home Assistant integration with the FE8F map. Same source codes as Stanmore II (`0x0C` BT, `0x0D` AUX, `0x0E` RCA; status `0x03`/`0x01`/`0x04`); model table: Acton II has BT and AUX, no RCA, no EQ. Control char also takes play/pause and interaction sounds (`0x00`/`0x01`). Facts only. |
| [leechoonguk/roadie](https://github.com/leechoonguk/roadie) | `aaa2935` 2026-10-26 | **none** | Acton III | — | macOS app, FCCD map. Not yet read in depth. |

**Independence check.** Woburn III evidence: one hardware source (WoburnEQ). Source codes: two
independent decompiles agree on names; only bubuzaza gives codes, unverified on hardware.
Bond requirement: WoburnEQ (Woburn III, Windows) + acton3-linux (Acton III, Linux) — independent.

## Other brands / architecture

| Repo | Commit | Licence | Takeaway |
|---|---|---|---|
| [ffrafat/JBLControl](https://github.com/ffrafat/JBLControl) | `7e9bcbf` 2026-10-28 | MIT | Closest product reference. Windows port = C# + WinUI 3, unpackaged self-contained (~75 MB zip, 53 MB is Windows App SDK), hand-rolled `Shell_NotifyIconW` tray, click = flyout / right-click = menu, `--background` for login start, "Copy Diagnostics" for device reports. Separate protocol kit project + tests. |
| [pauci/ha-jbl-partybox](https://github.com/pauci/ha-jbl-partybox) | `9fbfdd0` 2026-10-23 | MIT | Connection lifecycle pattern we want: connect on demand, **idle disconnect after 30 s**, optional persistent mode toggle. |
| [Oppzippy/OpenSCQ30](https://github.com/Oppzippy/OpenSCQ30) | `b9d2bab` 2026-12-13 | GPL-3.0 | Mature Rust multi-model design (lib / cli / gui crates, device + connection-backend abstraction, demo devices). Windows BLE via `windows` crate directly. Ideas only. |
| [SckraT/OpenSCL4](https://github.com/SckraT/OpenSCL4) | `6ffbed9c` 2026-12-15 | GPL-3.0 | **Fork of OpenSCQ30** (shares its history) adding a Slint desktop UI and per-OS transport crates. Not independent. Ideas only. |

## Libraries

| Library | Version | Licence | Notes |
|---|---|---|---|
| [Bleak](https://github.com/hbldh/bleak) | 3.1.0 (2026-11-07) | MIT | Windows backend = WinRT; `pair()` uses custom pairing `ConfirmOnly` with auto-accept (checked in source). Installs cleanly on Python 3.14 here. Used for experiments. |
| [btleplug](https://github.com/deviceplug/btleplug) | — | MIT/BSD | Cross-platform Rust BLE. Bonding support unclear (issue #232); OpenSCQ30 uses `windows` directly on Windows. Not needed if we target WinRT directly. |
| WinRT `Windows.Devices.Bluetooth` | OS | — | The real API under all of the above. Custom pairing, `GattSession.MaintainConnection`, uncached reads, advertisement watcher. |
