# Command latency: where the time goes

the author's M4 observation: production volume commands (350–550 ms per CLI call) felt slower than
the Phase 1 experiments (~150 ms per write). Measure before optimising.

## Instrumentation (M5)

| Where | What | How to see it |
|---|---|---|
| CLI | Process start → `main`, pipe connect + handshake, request round trip | `detent --timing volume +1` (stderr) |
| Agent IPC | Parse → command service → reply written | log line `request op=… execute_ms total_ms` |
| Speaker task | Queue wait, freshness reads (count + ms), BLE write, total | log line `command timing … queued_ms reads read_ms write_ms total_ms` |
| Source confirm | Notification vs read-back, time after the write ack | log line `source confirmation confirmed_by=notification\|read_back confirm_ms` |
| Connect | Waiting → held | log line `link held connect_ms` |

## Simulator (Phase 1 latencies: read 120 ms, write 150 ms)

| Command | CLI start | Connect + hello | Freshness read | BLE write | Total |
|---|---|---|---|---|---|
| `volume +1` / `volume 12`, stored value stale | ~20 ms | < 1 ms | ~130 ms | ~155 ms | ~305 ms |
| Same, within 2 s of a read or notification | ~20 ms | < 1 ms | — | ~155 ms | ~175 ms |
| `source rca` | ~20 ms | < 1 ms | — | ~160 ms | ~180 ms |

## Woburn III (M5 hardware session, 2026-12-19, fw 8.2.4, held link, ~−95 dBm)

| Command | Freshness read | BLE write | Agent total | CLI total |
|---|---|---|---|---|
| `volume` ±n, stored value stale (9 samples) | 189–327 ms (typ. ~270) | 119–179 ms (typ. 119) | 369–454 ms | + ~19 ms process start, < 0.5 ms pipe |
| `volume +1` within 2 s of a read | — | 129 ms | 129 ms | ~150 ms |
| `status` (two reads) after ~3 s idle | 531 ms | — | | |
| `status` (two reads) right after a command | ~95 ms each | — | | |
| `source rca` after idle / `source aux` warm | — | 286 ms / 128 ms | | confirmed by **notification** 239–299 ms after the write ack (2/2) |

## Reading

- The gap to Phase 1 has two parts:
  1. **The freshness read before a volume change** (ADR 0008). Knob turns aren't notified, so
     a change reads first unless a confirmed value is under 2 s old. Absolute values read too,
     because the +6 cap compares against confirmed state. Kept: it is a safety rule.
  2. **An idle-link penalty of ~150–200 ms on the first operation:** back-to-back reads take
     ~95 ms and writes ~119 ms (Phase 1 speed), but the first read after a few seconds idle
     takes ~270 ms. Likely Windows moves an idle link to a slower connection interval.
- Process start and IPC are small (~20 ms).
- **No optimisation yet** (the author: collect first). Candidates for later, all keeping the safety
  rules: ask Windows for a lower-latency connection while the flyout is open
  (`BluetoothLEDevice.RequestPreferredConnectionParameters`, at a power cost), or a read-back
  after each write so a follow-up step within 2 s needs no read.
- Phase 3 D3 (Woburn III, panel and tray wheel): a relative change cost a read (70–330 ms) plus a
  write (120–240 ms), 190–540 ms per click; absolute sets from a drag 120–260 ms (no read).
  Since the ADR 0008 amendment an acknowledged write counts for 1 s, so rapid clicks skip the
  read.
