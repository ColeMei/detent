# Agent protocol v1

The local protocol between the agent and its clients (CLI, tray GUI, third-party tools).
Decisions: ADR 0009 (interfaces), 0006 (lifecycle), 0008 (state), 0013 (identity). Wire types:
`crates/md-protocol`. The examples below are contract tests (`crates/md-protocol/tests/golden.rs`).
Product name: Detent (binaries `detent`, `detent-agent`).

## Transport

- **Channel:** a Windows named pipe, `\\.\pipe\detent-agent-<user SID>`, created
  by the agent with a DACL that admits only the current user. Remote clients are rejected.
  Clients check that the pipe's server process runs as the same user before sending
  anything.
- **Single instance:** the agent creates the first pipe instance exclusively. If that fails,
  another agent is already running.
- **Framing:** UTF-8, one JSON object per line (`\n`, `\r\n` accepted), at most 64 KiB per line.
  Requests on one connection are answered in order. Replies carry the request `id`.

## Handshake

The client's first line must be `hello`:

```json
{"op":"hello","protocol":1,"client":"marshall-cli/0.1.0"}
{"op":"hello","protocol":1,"agent":"marshall-agent/0.1.0"}
```

If the agent doesn't speak the client's version, it sends a connection-level error and closes
the connection:

```json
{"op":"error","error":{"code":"protocol","message":"unsupported protocol 2; this agent speaks 1"}}
```

**Versioning:**

- **Additive changes keep the version:** new commands, new optional fields, new event types,
  new enum values.
- **Clients must tolerate additions:** ignore unknown fields, and treat unknown enum values and
  event types as `unknown`.
- **An unknown command** gets the reply `invalid`.
- **Removing or changing the meaning of anything** bumps the version.

## Requests and replies

```json
{"op":"request","id":3,"command":{"type":"volume","change":{"by":2}}}
{"op":"reply","id":3,"ok":{"speakers":[{"key":"living","name":"Living room","model":"Woburn III","firmware":"8.2.4","link":{"state":"held","since_ms":5400},"volume":{"value":11,"origin":"own_write","age_ms":0,"pending":true,"live":true},"volume_max":31,"source":{"value":"aux","origin":"read","age_ms":5300,"live":true},"sources":["bluetooth","aux","rca"]}]}}
{"op":"reply","id":4,"error":{"code":"capped","message":"+9 exceeds the +6 cap; add force to override"}}
```

Every successful reply carries `speakers`: the snapshots the command concerns. That is one
speaker, or all of them for `speakers`.

### Commands

`speaker` is optional everywhere. When it's missing, the command goes to the **picked speaker**
(`default_speaker` in the preferences, picked in the panel, the tray menu or by pressing the wheel over the tray icon), or the only known
speaker. With several speakers one is always picked: the first until another is, and again if the
picked one is forgotten.

| `type` | Fields | Effect |
|---|---|---|
| `speakers` | — | Snapshots of all known speakers |
| `status` | `speaker?`, `refresh?` | One snapshot; `refresh: true` reads the device first if the link is held (flyout open, CLI status) |
| `volume` | `speaker?`, `change: {"set": n} \| {"by": ±n}`, `force?`, `clamp?` | Set the hardware volume. `clamp`: trim an increase to the cap instead of failing (wheel, hotkeys) |
| `source` | `speaker?`, `source` | Switch input; only names in the speaker's `sources` |
| `release` | `speaker?`, `for_secs?` | Hand control away until `resume` (or for `for_secs`); closes the link |
| `resume` | `speaker?` | Take control back (Released → Waiting) |
| `watch` | — | Also stream events on this connection (requests still work) |
| `open_gui` | `view?` (`panel`, `settings`, `setup`) | Show a GUI window: the agent starts the GUI process, or sends it `show_gui` if it is already running (ADR 0011). `unsupported` while no GUI is installed |
| `paired` | — | `paired`: speakers that can be added (`device`, `name`, `supported`): paired with Windows, plus nearby Gen II speakers that need no pairing (a scan of up to 10 s that stops ~1 s after one is heard, so the reply can take that long); supported names first. `device` is an opaque local id for `add` |
| `add` | `device`, `name?` | Start controlling a speaker from the last `paired` list (key derived from its name); applies at once. Never pairs |
| `pair` | — | Only on an explicit user action (setup's "Pair new"). Waits up to 60 s for a Gen III speaker in pairing mode (control advert with the pairing flag, random address, no Gen II service), then pairs that LE control identity with Windows (custom pairing, confirm-only, encryption; any other pairing request is refused; 30 s limit). `paired`: that one speaker, ready for `add`. Fails `unreachable` when none showed up or Windows refused, `invalid` when cancelled or one is already running. Never touches Classic audio or a public-address speaker |
| `pair_cancel` | — | Stops a `pair` that is still looking (from another connection); a pairing already under way finishes |
| `forget` | `speaker` | Close its link and remove the binding and its preferences. Never unpairs from Windows |
| `preferences` | — | `preferences`: the stored preferences (same shape as `preferences.toml`) |
| `set_preferences` | `preferences` | Replace them; validated, saved and applied at once (names, limits, default, cap, autostart) |
| `quit` | — | Stop the agent, tray and GUI; the empty reply is written first (`detent quit`) |

Preferences: `default_speaker?`, `volume_cap` (1–31, default 6), `autostart` (false),
`wheel` (true), `theme` (`system`, `light`, `dark`), `hotkeys` (`louder?`, `quieter?`, text
such as `ctrl+alt+up`), `speakers.<key>`: `name?`, `limit?` (1–31, "never go louder than"),
`inputs` (source name → what is connected, e.g. `aux = "This PC"`).

### Rules applied to every command (all clients and future hotkeys alike)

1. **Deadline 8 s** while Waiting or Connecting. After it, the reply is `unreachable`. A command
   is never applied after its deadline.
2. **Immediate failure** only with `released` (the speaker was released). Nothing else rejects
   a command before its deadline. While Waiting, a presence scan (up to 15 s, background,
   reused for 20 s) explains why (ADR 0014). At the deadline the reply is `in_use` if the scan
   established that another device very probably holds the slot, else `unreachable`.
3. **Rapid repeats merge** while a command waits:
   - a later `set` replaces earlier volume changes;
   - `by` steps add up;
   - a later source wins.
   Every merged command keeps its own deadline: one whose deadline passes before the group is
   applied is answered (`unreachable`, or `timeout` once connected) and left out of the
   group. The others all receive the final result.
4. **Freshness:** a relative change uses the stored volume only if it is confirmed device
   state: read or notified in the last 2 s, or our own acknowledged write (`own_write`) in the
   last 1 s (ADR 0008 amendment). Otherwise the agent reads first.
5. **Cap:** one command may raise volume by at most +6 (configurable later) over a fresh value
   unless `force` is set. Decreases are never limited. Values outside `0..=volume_max` are
   `invalid`. A merged group is one write, so the cap applies to its total; commands with
   different cap handling (strict, `clamp`, `force`) never merge. The speaker's `limit` stops
   every increase, `force` included, and never moves a speaker that is already above it.
6. **Optimistic update:**
   - The reply shows the new value as `pending`.
   - Volume is confirmed by the write response, source by its notification (or a read-back).
   - A later failure reverts the value and emits an `error` event.

## Snapshot

| Field | Meaning |
|---|---|
| `key` | Portable speaker key (`[a-z0-9-]`, ADR 0013). The only identity on the wire; device ids never appear |
| `name`, `model`, `firmware` | Friendly name (preferences, defaults to the model), model and firmware strings |
| `link.state` | `released`, `waiting`, `connecting`, `held` |
| `link.reason` | When waiting, if known: `in_use` (heard clearly for 15 s, control identity silent: very probably another device), `not_seen` (uncertain: off, out of range **or** in use), `retrying` (found, but setting up control keeps failing). Clients present `not_seen` as a list of possibilities, never as "off". A `status` refresh while waiting answers at once; the reason arrives later as an event |
| `link.since_ms`, `link.resume_in_secs` | Time in this state; seconds left of a timed release |
| `volume`, `source` | Last known value with `origin` (`read`, `notification`, `own_write`), `age_ms`, `pending`, `live` (false unless held: show greyed with its age) |
| `volume_max` | Top of the volume range, as reported by the speaker |
| `volume_limit` | The speaker's "never go louder than" preference, if set |
| `sources` | Sources this agent will switch to on this speaker: verified only |

## Events (after `watch`)

```json
{"op":"event","event":{"type":"speaker","speaker":{"key":"desk","name":"desk","link":{"state":"waiting","reason":"in_use","since_ms":12000},"sources":[]}}}
{"op":"event","event":{"type":"error","speaker":"living","error":{"code":"unreachable","message":"write failed; volume reverted to 9"}}}
```

The `watch` reply carries all current snapshots. After that, every snapshot change arrives
as a `speaker` event, **once per change**: an event is sent only when a snapshot's content
differs from the last one sent. Timing fields (`age_ms`, `since_ms`, `resume_in_secs`) never
count as a change on their own, so a read that confirms the value already shown sends nothing.
A source switch, for example, sends exactly two events: `pending`, then confirmed.

`{"type":"show_gui","view":"settings"}` is addressed to the GUI process (show that window
now; no `view` means the panel); other watchers ignore it. `{"type":"speaker_removed",
"speaker":"desk"}` follows `forget`; `{"type":"preferences","preferences":{…}}` follows every
change to the preferences.

## Reason codes and CLI exit codes

| Code | Meaning | Exit |
|---|---|---|
| — | Success | 0 |
| `internal` | Agent bug or unexpected failure | 1 |
| `invalid` | Malformed or out-of-range command, unknown speaker, no default (also CLI usage errors) | 2 |
| `released` | Released by the user; `resume` first (or the CLI's `--resume`) | 3 |
| `in_use` | Another device holds the control slot | 4 |
| `unreachable` | Not connected before the deadline, or the link failed | 5 |
| `timeout` | Connected, but the operation didn't finish before the deadline | 6 |
| `capped` | Increase above the cap without `force` | 7 |
| `unsupported` | Not supported or not verified on this speaker | 8 |
| `protocol` | Handshake or framing error | 9 |
| — | CLI only: no agent reachable and it couldn't be started | 10 |

## Bindings and automation

Future hotkeys (Phase 3), macro keypads and automation all use the same mechanism:

- **A binding is a stored `command` object**, exactly as in a request. For example:
  - `{"type":"volume","change":{"by":-2}}` (picked speaker);
  - `{"type":"source","speaker":"living","source":"aux"}`.
- **Hotkeys run inside the agent** and pass the command to the command service, with the same
  rules as any client.
- **External tools have two options:**
  - Run the CLI, one process per action, with stable exit codes: `detent volume -2`,
    `detent source aux --speaker living --resume`.
  - Connect to the pipe and send requests: the same JSON, no new API.
