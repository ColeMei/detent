# Compatibility matrix

Levels: **H** verified on the author's hardware · **U** upstream-verified (other unit) · **D** documented
only · **?** unknown · **✗** not supported. Record firmware with every H result.
No addresses or serials in this file.

## Woburn III (primary) — firmware 8.2.4, hardware V1.0 (read 2026-12-18)

| Capability | Level | Notes |
|---|---|---|
| Control identity advertises | H | `WOBURN III [LE]`, service `fccd`, Zound company id `0x065A`. Stops advertising while any client holds the single control slot (see coexistence rows). A second `WOBURN III [LE]` (Fast Pair, `fe2c`) is always visible; ignore it |
| UUID scheme | H | **Modern** characteristics `…-1337-1dea-feed-c0ffee70c0de` under the 16-bit service `0000fccd-0000-1000-8000-00805f9b34fb` (SIG base); legacy `aa00` absent. (WoburnEQ's fw 5.0.34 used legacy: don't assume per model, detect) |
| Control reads without bond | H ✗ | ATT 0x0F Insufficient Encryption on every control register |
| LE-only bond (no Classic pairing) | **H** | Needs **pairing mode** (Bluetooth source, hold source button until BT LED pulses red; adv byte 8 flips 0→1). Then WinRT custom pairing `ConfirmOnly` succeeds at `Encryption`. Windows gains only a `WOBURN III [LE]` device: no Classic entry, no audio endpoint. Outside pairing mode: SMP rejects (`FAILED`, no ceremony) |
| Read volume `0x07` | H | 1 byte, read 11; limit `0x08` = 31 (read-only property). Matches knob (~1/3) |
| Read source `0x1b` | H | Plain 1 byte; `0x02` while on AUX (matches documented code). No `0xFE` extended frame seen |
| Read EQ `0x0f` | H | `[bass, ff, ff, ff, treble]`, read `05 ff ff ff 05`. Read works on Windows (hung on Linux upstream) |
| Other registers | H (values only) | night mode `0x1f` = 0; room placement `0x1e` = 2 (encoding unknown); `0x01` = 0; `0x47` = ASCII `0.2.5` (version string?); Airoha vendor service present (chipset hint, don't touch) |
| Latency / reliability | H | See `docs/hardware/metrics.md`. Scan 0.8–4.2 s, connect 0.24–8 s, write ~150 ms, read ~120 ms (first ~300–840 ms). 2 link drops right after connect in ~12 sessions (RSSI −94…−103 dBm) |
| Write volume `0x07` | **H** | Write-with-response, 119–266 ms, read-back always matched (8/8). Tested +1, +2, −6, all restored. Audible, no dropout |
| AUX playback uninterrupted during control | **H** | Music on AUX kept playing through connects, reads and volume writes; source stayed `02`. Pairing mode itself switches source to BT (one-time cost) |
| Physical knob → register | **H** | Register follows the knob (knob ~3.3/10 ↔ 10/31, so register ≈ knob × 3.1). **No notification on knob turns** (volume, bass, treble: 0 in 45 s). Subscribing pushes current values once. Our own writes don't notify either. Sync = read on demand |
| Knob after software change | ? | Absolute (jumps back to knob) or relative? → **K1** |
| Reconnect via paired record (no scan) | **H** | `direct.py`: wait for `ConnectionStatus == Connected` (MaintainConnection) before GATT, else WinRT returns UNREACHABLE in ~3 s. Cold 3.5–4.8 s to first value |
| Link after release | **H** | Once every WinRT object for the device is closed, the slot frees (control identity advertises again) in 4.0–4.6 s (2/2). While **any** `BluetoothLEDevice` object stays open, even without a session, Windows keeps the link 33–41 s (3/3) |
| One owner process | **H** | While one process holds a `GattSession` on the control service, a second process on the same PC gets an empty characteristic list (no access). Commands must go through the owning process |
| Notifications | **H** | Subscribing (`Notify`) works on volume `0x07` and source `0x1b`. iPad (AVRCP) volume changes are pushed instantly, step by step. Our source writes notify; our volume writes and physical knob turns do not |
| Single control slot | **H** | One LE control client at a time, first come first served; the holder keeps it. Others see no control identity and cannot connect |
| iPad takes the slot | **H** | When the speaker is switched to BT source it pages the iPad itself; with the slot free the iPad connects audio **and** `[LE]` and keeps `[LE]`, even back on AUX (PC locked out ≥ 180 s). iOS has no Disconnect for `[LE]`, only Forget |
| PC holds, iPad plays BT audio | **H** | Reverse order works: PC held the link 11 min (291 polls, 0 failures, 0 drops) while the iPad's BT was toggled on, the source switched to BT and the iPad played. iPad connected audio only. Volume dip 8→4→8 during iPad playback: read back correctly, no audible dropout, no source change |
| PC reconnect while iPad connected for audio | **H** | After release, control identity advertised again within 0.4–4 s; direct reconnect 5.7–7.2 s cold (2/2), including after an iPad Bluetooth toggle + manual reconnect |
| iPad volume slider → register | **H** | AVRCP absolute volume drives the same `0x07` register (iPad set 13, slider → 8). GATT notification on that change: untested |
| Coexist with Marshall app (iPad) | **H** | Same single slot. With the PC holding, the app just keeps searching (no error; PC unaffected: 62 polls, 0 failures). Normally it connects in a few s |
| Handover PC → app → PC | **H** | PC release (close session) → the waiting app connects at once. Force-quit app → iPad drops `[LE]` (audio stays) → a waiting PC resume got the link back automatically (≤ 35 s from start of waiting, incl. the author's reaction time), 0 failures |
| Switch BT / AUX / RCA | **H** | Write 1 plain byte to `0x1b` (0 BT, 2 AUX, 3 RCA): 6/6 writes read back correctly ~1 s later; the author heard each switch and saw the source LED follow BT→AUX→RCA→BT. Volume unchanged (no per-source volume seen). Reads always plain byte, never the `0xFE` extended frame |
| Back to BT after a source write | **H** | Speaker re-pages the iPad by itself; iOS reconnects audio but leaves playback paused (press play). With the PC holding the slot during the switch, the iPad did not take `[LE]` |
| Read HDMI | **H** | Source button pressed until the HDMI light was on, nothing plugged in (2026-12-25): `0x1b` reads code 5 (HDMI), not 9 (eARC). Marshall's manual labels the port `HDMI ARC INPUT`. The code with a TV connected is not checked yet. Detent's stored input stayed on AUX until the next read, so the button press apparently doesn't notify |
| Switch HDMI | **H** | Write 5 to `0x1b` through Detent (release build, 2026-12-25): AUX → HDMI → AUX, each confirmed by notification in 239–299 ms and read back; volume unchanged. Nothing was plugged in: HDMI **sound** is untested |
| Standby with a held link | **H** | Auto-standby (manual: 10 min unused) still happens while the PC holds the link with no polling; the link **survived** standby (0 drops in 23 min) |
| Control while asleep | **H** | Reads on the held link work. **Corrected 2026-12-21:** a read **does wake** it (one `detent status` on a dimmed speaker turned the lights bright; opening the panel, which reads, does too); the 2026-12-18 note "reads don't wake it" was wrong. Cold reconnect to the sleeping speaker 3.7 s, no button press. A volume write (9→8→9) works and wakes it. Audio on AUX also wakes it (the author) |
| Source write while waking | **H** | A source write sent right after a read of a dimmed speaker is acknowledged but **dropped**: no switch, no notification (2 of 2, 2026-12-21). The same write a moment later switches and notifies in ~0.3 s. Detent resends an unconfirmed switch once after 2 s: **verified-here** 2026-12-21 (read then switch at once: first write dropped, resend switched, ~4.3 s in total) |

### Production core (Phase 2C M4, 2026-12-19, fw 8.2.4)

Rust agent + CLI (`marshall-agent --transport windows`, WinRT transport) against the existing LE
bond. No pairing change. Checklist: `tools/hw-check.ps1`.

| Check | Level | Result |
|---|---|---|
| Connect via paired record + `MaintainConnection` | **H** | Waiting → Connecting → Held in ~7 s from agent start; setup reads only, no writes |
| Model / firmware via Device Information (`2a24` / `2a26`) | **H** | `WOBURN III` / `8.2.4`; capabilities detected: volume 0–31 writable, sources BT / AUX / RCA |
| Volume steps with read-back | **H** | 9 → 7 → 9 → 10 → 9 (−2, +2, +1, −1), each read back from the speaker; 350–550 ms per CLI call including process start and the freshness read. Restored to 9. Audible, no dropout |
| Knob → stale value until read | **H** | Knob turned down: no event; stored value stayed 9; `status` read 6 |
| Release → Marshall app → resume | **H** | Release refused commands (exit 3); iPad Marshall app connected and showed AUX still playing (control and audio are separate); app closed → resume → Held in 6 s |
| Source switch AUX → RCA → AUX | **H** | 200–300 ms per command; pending → confirmed within the 2 s window both ways. Whether confirmation came from the notification or the read-back was not distinguished in this run |
| iPad volume notification via the agent | ? | Not run (needs Bluetooth playback from the iPad) |
| Presence adverts (ADR 0014; 20 scans × 10 s, M5) | **H** | Free: control 4–9 packets/10 s, first at 0.5–6.7 s (a 3 s window missed it 2/6), Fast Pair 43–65. Held by our agent or the Marshall app: control 0 in 110 s, Fast Pair 24–46. Off: nothing. All adverts carried the name |
| Presence diagnosis in the agent (revised rule) | **H** | Marshall app holding: first command 8 s → `unreachable`; reason `in_use` after the 15 s scan; next command 8 s → `in_use` (exit 4). No early rejection. App closed after 2 h 47 min of waiting → agent held the slot 4 s later |
| Latency breakdown (M5) | **H** | Stale volume change: read 189–327 ms + write 119–179 ms = 369–454 ms; within 2 s of a read: 129 ms; CLI adds ~19 ms. First operation on an idle link costs ~150–200 ms extra. Source writes 128–286 ms, confirmed by notification 239–299 ms later. Details: `docs/research/latency.md` |
| Recovery (M6, release build) | **H** | Speaker power cycle: drop seen at once, held again unattended after power-on. PC sleep 1 min: held again 6 s after wake |
| Resource use (M6) | **H** | Idle while held: 0.4 s CPU in 3 h (debug), 0.17 s in 1.4 h (release) ≈ 0 %; working set ~20 MB, private ~4 MB |
| Tray wheel (Phase 3 D2, release build) | **H** | Wheel over the pinned tray icon: 3 clicks down 12 → 9, then exactly 1 click up → 10 (one command). 0.2–0.5 s per click to the speaker; the icon showed the level as digits. Data folder and autostart entry migrated to `detent` on first start |
| Panel and readout (Phase 3 D3, release build) | **H** | Tray click opens the panel focused (Esc closes it). Wheel over the icon with the panel closed: 2 clicks down 10 → 8 (two writes, 0.2–0.3 s each), readout above the icon, gone after ~2 s, focus stayed in the current window |
| Scrolling and dragging feel (Phase 3 D3, release build) | **H** | Before: every relative change read then wrote, 190–540 ms per click, and the panel flashed grey per click. After the ADR 0008 amendment (own write counts 1 s), solid own changes and the drag-start limit with Keep/Go to: the author reports scrolling and dragging smooth |
| Settings and first-time setup (Phase 3 D4, release build) | **H** | Settings from the tray menu shows the stored name, limit and options. Forget, then Add a speaker: setup listed the Woburn III, connected, 2 wheel clicks down over the window 6 → 4 (heard on the speaker), I heard it, Done. Re-added under the same key; the Windows pairing untouched. Name typed back in Settings and applied at once |
| Done-when checklist (spec §14, Phase 3 D5, release build) | **H** | All 10 pass. Tray wheel with the panel closed 4 → 1 with the readout. Knob turned up to 8 (unannounced), one wheel step down: read first, then 7. Speaker switched off, scrolled, on again after ~30 s: the waiting change was dropped after 8 s, volume still 7. Click far above the level sent nothing; Keep held it. Released: scrolling and opening the panel left the iPad's Marshall app connected; closing the app let Detent resume by itself. Windows light/dark switch updated the open Settings and the panel live. GUI stopped: wheel over the icon showed the number icon and changed the level (7 → 6). Panel and setup (forget, add, test, done) by keyboard only. Tray states and accent use checked from 16 px renders and previews |
| Add / config / restart (M5) | **H** | `marshall-agent add` bound the existing LE bond (no pairing change) with a friendly name. Timed release (10 min) and open-ended release both survived an agent restart (tray Quit → `marshall status`); shutdown never recorded a pause. Placeholder tray glyph and tooltip match the state |

## Acton II (secondary, Phase 4) — firmware 7.1.9 (230810)

Probed 2026-12-20 (Phase 4 A0, `experiments/ble/identity.py`, `probe.py` without `--pair`).
No Windows pairing exists or was made; audio runs from the PC's analog output to AUX.

| Capability | Level | Notes |
|---|---|---|
| BLE advertising | **H** | One identity, `ACTON II`, service `FE8F`, manufacturer id `0x0812`, connectable, ~-88 dBm at the desk. **Public** address (the Woburn III's control identity is random static), so it is likely shared with the Classic audio identity: never pair it |
| Bond required | **H: no** | Connect (3.3 s) and every read below worked with no pairing; nothing was added to Windows |
| GATT map | **H** | GAP, GATT, Device Information (model, firmware, hardware rev), Battery (`2a19`), `FE8F` with 14 characteristics (`773e4203`, `7dd2f744`, `44fa50b2`, `4446cf5f`, `95c09f26`, `d5b5e4c2`, `fa302d24`, `3ba91c2e`, `8f5c9932`, `5f189e51`, `4a75c20f`, `0e1e75ed`, `35e3b090`, `31fbb033`), one more vendor service (`8fe6819d`, notify only) |
| Volume (`44FA50B2…`) | **H** | 1 byte, **0–32** (knob fully down and up, `experiments/ble/gen2_watch.py`). Write with response, no bond: 13 → 11 in 27 ms, read back 11, restored 13 (`gen2_volume_step.py`, nothing playing) |
| Knob changes notify | **H** | Every knob step arrives as a notification on `44FA50B2…` within ~0.2 s (unlike the Woburn III, which needs reads); a status notification also came once |
| Source (`4446CF5F…`) | **H** | Reads 5 bytes; byte 0 is the source: `0x01` AUX (`01 00 00 01 01`), `0x03` BT (`03 02 00 01 01`, byte 1 `0x02` = stopped). Write 1 byte with response, no bond: `0x0C` → BT in 27 ms, status read BT after 288 ms; `0x0D` → back to AUX, read AUX after 131 ms (`gen2_source_switch.py`, nothing playing). Same codes as Stanmore II; Acton II has no RCA (HA integration model table). The same characteristic also takes play/pause and interaction-sound values: write only `0x0C`/`0x0D` |
| Detent connects without pairing (Phase 4 A2, release build) | **H** | Found by the agent's scan (`paired`), added as `acton-ii`; Windows opened it by public address and held the link in 4.6 s (`driver=gen2`), steady for minutes. Windows still lists only `WOBURN III [LE]` under Bluetooth: no pairing, no audio endpoint added |
| Volume through Detent | **H** | `detent -s acton-ii volume -2`: 13 → 11 (write 83 ms, read back), then `volume 13` restored (86 ms). Nothing playing |
| Advertising at the desk | **H** | Weak: −94 to −97 dBm, adverts in bursts ~6 s apart (43 packets in 20 s). A 3 s scan missed it twice; the agent now scans up to 10 s and stops 1 s after hearing it |
| Two speakers in the panel (Phase 4 A5, release build, the author) | **H** | the author: rows, choosing a row, and the default coming back on close behave as planned; the tray wheel kept moving the Woburn III (log: 3 writes, 121–248 ms) |
| Knob and input through the panel (Phase 4 A5, the author) | **H** | the author: a knob turn on the Acton II showed in the panel (volume now 15, was 13). Input switched from the panel AUX → BT (log: 185 ms incl. 97 ms queued); it stays on BT |
| Installer and sign-in (Phase 4 A5, `Detent-Setup-0.1.0.exe`, the author) | **H** | Installed per-user to `%LOCALAPPDATA%\Programs\Detent`, Start menu start works, sign-in entry points at the installed `detent-gui.exe --start`. After sign-out/in: agent from the installed copy, no Terminal window; Acton II held in 3.9 s, Woburn III in 7.1 s |
| Volume per input (2026-12-21, release build, the author) | **H** | The speaker keeps **its own volume per input**: AUX 12 and Bluetooth 15 stayed apart across switches (AUX → set 12 → BT showed 15 → AUX showed 12). The speaker notifies the new level on each switch and the panel follows; Detent sends no volume write. Native behaviour, not a Detent bug. The Woburn III has one volume for all inputs |
| Wheel press over the tray icon (2026-12-23, release build, the author) | **H** | Picks the next speaker: Woburn III → Acton II (log: preferences changed, no volume write with the press). Rolling then moved only the Acton II (first change read 66 ms + write 87 ms, the rest 62–213 ms) |
| Coexist with official app | U | Acton II accepted a second client |
