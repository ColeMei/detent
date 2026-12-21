# Connection latency and reliability

Raw events: `local/metrics.jsonl` (git-ignored, written by every experiment via
`experiments/ble/common.py`). Summary: `experiments\.venv\Scripts\python.exe experiments\ble\metrics.py`.
Update this table after each test session. Woburn III fw 8.2.4, PC antennas removed, ~5 m,
RSSI −94 … −103 dBm.

## 2026-12-18 (iPad Bluetooth off)

| Step | Success | Median | Max | Notes |
|---|---|---|---|---|
| Scan until control identity seen | 9/9 | 2.1 s | 4.2 s | A 10 s one-shot scan once missed it entirely (weak signal) |
| Connect (Bleak, from scan) | 9/9 | 1.7 s | 8.0 s | Warm reconnects 0.24 s |
| Direct connect via paired record, cold → first value | 3/3 | 3.7 s | 4.8 s | After waiting for link; earlier naive attempt 0/3 (UNREACHABLE) |
| First read after connect | — | ~300 ms | 840 ms | Includes encryption start |
| Read (subsequent) | 17/18 | 120 ms | 240 ms | The 1 failure = link dropped |
| Write volume (with response) | 8/8 | 149 ms | 266 ms | Read-back matched every time |
| Disconnect (app side) | 9/9 | 117 ms | 120 ms | Windows keeps the radio link a few s longer |
| Link drop right after connect | 2 of ~12 sessions | | | Both on first read; retry fixed it |

## 2026-12-18 (E4: iPad Bluetooth on)

| Step | Success | Median | Max | Notes |
|---|---|---|---|---|
| Persistent hold (`hold.py`), 11 min, iPad BT on → BT source → playing | 1/1 | | | 0 drops, 0 read failures |
| Read while holding (2 s poll) | 585/585 | 119 ms | 324 ms | p95 179 ms |
| Write volume during iPad BT playback | 2/2 | | | 8→4→8, read back matched, no audible dropout |
| Control identity re-advertises after PC release | 2/2 | | 4.0 s | 0.4 s and 4.0 s |
| Direct reconnect, cold, iPad connected for audio | 2/2 | 6.4 s | 7.2 s | Slower than iPad-off (3.5–4.8 s) |
| Direct connect, iPad BT on but no audio session | 2/3 | | 24 s | 2.7 s, 24 s; one UNREACHABLE after 17 s |
| Connect while iPad holds `[LE]` | 0/2 | | | Hold: link not up in 60 s. Watcher: control identity absent ≥ 180 s after switch to AUX |
| Hold startup with silent discovery retry | 2/3 first try | | | 1 drop right after link-up (UNREACHABLE), fixed by retry in `hold.py` |
| E4b: hold while Marshall app searches | 1/1 | | | 62 polls, 0 failures, 0 drops |
| E6 slot free after full release (all objects closed) | 2/2 | 4.3 s | 4.6 s | Control identity advertising again |
| E6 link linger while a device object stays open | 3/3 | 33.5 s | 41.2 s | No session, no GATT traffic |
| E6 hold, no polling, notify on | 1/1 | | | iPad volume steps pushed within ms; 0 drops |
| E6 held through speaker standby | 1/1 | | | 23 min, 0 drops; read in standby OK |
| E6 cold connect to sleeping speaker | 1/1 | 3.7 s | | Volume write 9→8→9 read back, woke the speaker |
| E5 source write → read back (1 s settle) | 6/6 | | | Plus connect: 1 of 3 sessions needed the silent discovery retry |
| Resume after app force-quit (PC already waiting) | 1/1 | | 35 s | Measured from start of waiting; includes the author closing the app |

## Implications for connection management

Decided in `docs/decisions/0003-connection-strategy.md`:

- Persistent mode by default, with explicit release.
- No app-level polling while hidden.
- Read on open/command/reconnect.
- Light polling only while visible.
- One silent retry on connect or first read.
- Prefer the paired-record connect (no scan).
- Cold connects (3–7 s) are why we hold the link rather than connect per action.
