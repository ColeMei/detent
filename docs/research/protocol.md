# Protocol knowledge

Evidence levels: **D** documented (app decompile), **U** upstream-verified on someone's
hardware, **H** verified here on the author's hardware, **A** assumption. Sources: see `upstream.md`.

## Transport model (all generations)

- Speakers are dual-mode. **Classic BR/EDR** = A2DP/AVRCP audio (public address).
  **BLE** = GATT control (random/private address). (U, multiple)
- A BLE GATT connection does not create an audio route or switch input. (U: keepalive, Acton II)
- Usually one BLE control client at a time; the official app and we compete. (U: Acton III)
  Woburn III: exactly one, first come first served; the holder keeps it. (H, fw 8.2.4)
  Acton II accepted a second client alongside the app. (U: keepalive) → per-model, test it.
- Speakers stop advertising a BLE identity while it is connected. (U)

## Gen III (2022+: Woburn III, Acton III, Stanmore III, …)

UUIDs: modern characteristics `0000XXXX-1337-1dea-feed-c0ffee70c0de` under the 16-bit service
`0000fccd-0000-1000-8000-00805f9b34fb` (SIG base; H, Phase 1 scripts), legacy
`0000aaYY-0000-1000-8000-00805f9b34fb` under service `0000aa00-…`. Clients should try modern,
fall back to legacy. (D)

Which set a unit exposes depends on **firmware, not model**: Woburn III fw 5.0.34 exposed legacy
`aa00` (U: WoburnEQ); the author's Woburn III **fw 8.2.4 exposes only modern `fccd`** (H); Acton III
fw 8.2.2 modern (U). Discover both at runtime, prefer modern.

| Function | Modern | Legacy | Encoding | Evidence |
|---|---|---|---|---|
| Volume | `0007` | `aa08` | 1 byte, `0..limit`; ≥ `0x80` invalid. Read/write/notify | **H read + write** (fw 8.2.4, 0–31) |
| Volume limit | `0008` | `aa09` | 1 byte, 31. Read-only property on Woburn III fw 8.2.4. **Never write** | H read |
| Graphical EQ | `000f` | `aa16` | 5 bytes `[bass, low, mid, upper, treble]`, 0–10, `0xFF` = band absent. Woburn III: `[bass,ff,ff,ff,treble]` | H read (`05 ff ff ff 05`); write U |
| Audio source | `001b` | `aa29` | Write 1 byte code. Read: plain code, or extended frame `[0xFE, ?, ?, mask_hi, mask_lo, current]` with big-endian supported-source bitmask (bit = code) | **H**: reads plain byte (0 BT, 2 AUX, 3 RCA, 5 HDMI seen); writes 0/2/3/5 switch the input, LED follows for 0/2/3 (fw 8.2.4) |
| Night mode | `001f` | `aa2d` | 1 byte 0/1 | D; H read `00` |
| Room placement | `001e` | `aa2c` | unknown; reads `02` | D name; H read |
| `0x47` (undocumented) | `0047` | — | read-only, ASCII `0.2.5` (some component version) | H read |
| Tone control | `0025` | `aa33` | 1 byte preset (not bass/treble) | D |
| Audio control | `0009` | `aa10` | 1 byte: pause 0, play 1, prev 2, next 3 | D |
| Model / firmware | `2a24` / `2a26` | standard | UTF-8 | D |

Source codes (D): `0 BLUETOOTH, 1 WIFI, 2 AUX, 3 RCA, 4 OPTICAL, 5 HDMI, 6 BLE_AUDIO,
7 USB_C, 8 BROADCAST, 9 HDMI_eARC, 0xFF ERROR`. Woburn III's HDMI is ARC
(D: Marshall's manual) and reads `5` (H, fw 8.2.4, nothing plugged in).

### Security / connection (Gen III)

- Control characteristics need an **encrypted, bonded** LE link; unbonded writes fail with ATT
  0x05/0x0F. (U: Woburn III on Windows, Acton III on Linux)
- Windows desktop apps must bond with `DeviceInformationCustomPairing.PairAsync(ConfirmOnly)`
  and accept the request in code; plain `PairAsync` fails. Pair before opening a `GattSession`,
  then reconnect for the encrypted session. (U: WoburnEQ) Bleak's `pair()` does the same. (D: source)
- Two advertising sets with the same name `WOBURN III [LE]`: vendor (`fccd` service + Zound
  manufacturer data `0x065A`, 9 bytes) and Google Fast Pair (`fe2c` service data). Only the
  vendor one is the control identity. (H, fw 8.2.4)
- **Single control slot, first come first served** (H, fw 8.2.4). While any client holds the LE
  control link the vendor identity stops advertising and nobody else can connect.
  - When the speaker switches to Bluetooth source it **pages the last audio device itself**
    (the iPad did not reconnect on its own after a Bluetooth toggle; the author had to tap it).
    If the control slot is free at that moment, the iPad brings up `[LE]` too and keeps it,
    even after the speaker goes back to AUX (PC locked out ≥ 180 s). iOS offers no
    "Disconnect" for `[LE]`, only "Forget".
  - If Windows already holds the slot, the iPad connects **audio only** and the PC keeps
    full control during iPad BT playback (volume writes clean, no dropout). (H)
  - A manual iPad reconnect (tap `WOBURN III`) also came up audio only with the slot free;
    the PC could still connect afterwards. (H, one trial)
  - The Marshall app uses the same slot: while the PC holds it the app keeps searching
    without an error; once the PC releases, the app connects at once. Force-quitting the app
    drops the iPad's `[LE]` (audio stays), unlike the `[LE]` that iOS brings up itself when
    the speaker pages it, which persisted without the app. (H, one trial each)
- The iPad's volume slider sets the same hardware register `0x07` (AVRCP absolute volume):
  connecting for playback set it to 13, the slider moved it to 8. Whether that change
  notifies over GATT is untested. (H)
- Manufacturer data byte 8 = pairing-mode flag: `0` normally, `1` in pairing mode. (H; D: bubuzaza)
- **LE bonding only succeeds in pairing mode** (select Bluetooth, hold source until BT LED
  pulses red). Outside it, SMP refuses immediately: `FAILED`, no pairing ceremony. In pairing
  mode the speaker requests `ConfirmOnly` (Just Works) and bonds at `Encryption`. (H)
- Windows LE-only bond creates exactly one `WOBURN III [LE]` Bluetooth device: no Classic
  entry, no audio endpoint, so the CTKD worry did not materialise. (H) Bleak's `pair()` after
  connecting failed outside pairing mode; untested inside it. `experiments/ble/pair.py` pairs
  before any GATT session. (H)
- After bonding, encrypted reads work at ~120 ms each; first read ~840 ms. (H)
- Windows read cache goes stale; always read `Uncached`. (U)
- Knob changes (volume, bass, treble) produce **no notifications**; neither do our own volume
  writes. iPad (AVRCP) volume changes **do** notify on `0x07`, instantly and per step, and our
  source writes notify on `0x1b`. (H)
  Subscribing pushes each characteristic's current value once (useful as a read). (H)
- Volume register tracks the physical knob, ~3.1 register steps per knob marking (0–10). (H)
- Direct reconnect without scanning: `BluetoothLEDevice.FromIdAsync(paired id)` +
  `GattSession.MaintainConnection = true`, wait for `ConnectionStatus == Connected`, then discover
  `fccd` uncached. Calling GATT before the link is up returns `Unreachable`. (H)
- After the app closes its session **and** every `BluetoothLEDevice` object, Windows drops the
  link and the speaker advertises again in ~4–5 s. Any open device object keeps the link up for
  ~33–41 s. (H)
- Standby (10 min unused per manual) keeps the LE link and the control service alive: reads
  work and wake the speaker (corrected 2026-12-21; first noted as not waking), a volume write
  wakes it, and a cold connect to a sleeping speaker takes ~4 s. A held link does not prevent
  standby. A source write that arrives while it is waking is acknowledged but dropped; send it
  again once the speaker is awake. (H)
- Only one process on the PC can use the control service at a time; a second process sees no
  characteristics while another holds a session. (H)
- Speaker may evict our bond when other devices pair (WoburnEQ's assumption). (A)

## Gen II (2018/19: Acton II, Stanmore II, Woburn II)

Different service: `0000FE8F-0000-1000-8000-00805F9B34FB`, 128-bit characteristics. (U)

| Function | Characteristic | Encoding | Evidence |
|---|---|---|---|
| Volume | `44FA50B2-D0A3-472E-A939-D80CF17638BB` | 1 byte `0..max` | U (Acton II fw 7.1.9) |
| Control / status | `4446CF5F-12F2-4C1E-AFE1-B15797535BA8` | write source `0x0C` BT, `0x0D` AUX, `0x0E` RCA; status byte 0: `0x03` BT, `0x01` AUX, `0x04` RCA | U (Stanmore II, HA integration); **H** on Acton II: `0x0C`/`0x0D` switch, status follows in < 0.3 s |
| EQ | `31FBB033-1013-BD3E-A249-D856F156A319` | 5 bands 0–10 | U (Stanmore II) |

Here, 2026-12-18: `ACTON II` advertises service `FE8F`. (H)
Here, 2026-12-20 (Acton II fw 7.1.9 (230810)): reads need **no bond** (H); its LE identity
uses a **public** address, likely the same as the Classic one, so pairing it is ruled out (H);
volume 1 byte, range 0–32, reads and writes without a bond, knob turns notify (H); source writes `0x0C` BT / `0x0D` AUX switch the input and status byte 0 reads `0x03` / `0x01` back (H). The control characteristic also carries play/pause and interaction sounds (`0x00`/`0x01`, U), so only the source codes are ever written. Full table:
`docs/hardware/compatibility.md`.
