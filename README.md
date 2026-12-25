<p align="center">
  <img src="design/icons/app/detent-256.png" alt="Detent app icon" width="120">
</p>

<h1 align="center">Detent</h1>

<p align="center">
  for Marshall speakers
</p>

<p align="center">
  <b>Your speaker's own volume and input, from the Windows tray.</b><br>
  No network access, no account, no telemetry.
</p>

<p align="center">
  <a href="#licence"><img src="https://img.shields.io/badge/license-MIT_OR_Apache--2.0-blue?style=flat-square" alt="License: MIT OR Apache-2.0"></a>
  <img src="https://img.shields.io/badge/built_with-Rust-orange?logo=rust&style=flat-square" alt="Built with Rust">
  <img src="https://img.shields.io/badge/platform-Windows_10+-lightgrey?style=flat-square" alt="Platform: Windows 10+">
  <a href="https://github.com/ColeMei/detent/releases"><img src="https://img.shields.io/github/v/release/ColeMei/detent?style=flat-square" alt="Latest release"></a>
</p>

<p align="center">
  <a href="https://github.com/ColeMei/detent/releases/latest"><b>Download for Windows</b></a>
  · <a href="#install">Install</a>
  · <a href="#speakers">Supported speakers</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="artifacts/detent-dark.png">
    <img src="artifacts/detent-hero.png" alt="The Detent panel above the Windows tray: volume 14 of 31, input buttons and a second speaker, with the small volume readout beside it" width="640">
  </picture>
</p>

A small Windows tray app that sets a Marshall speaker's **hardware** volume and input over its
Bluetooth LE control channel. Audio keeps flowing however it already does (AUX, RCA, HDMI, another
device on Bluetooth). Windows never becomes a Bluetooth audio source.

Detent is independent and not made by Marshall. It is not affiliated with Marshall Group or
Zound Industries. Marshall and the speaker names are trademarks of their owners.

## What it does

- **Tray icon** shows the volume; scroll over it to turn the speaker up or down.
- **Panel** (click the icon): volume, input buttons (AUX, RCA, HDMI, Bluetooth), other speakers.
- **Several speakers:** press the wheel over the tray icon to switch to the next one, or click
  one in the panel or in the tray menu. The wheel, shortcuts and the command line follow the
  picked speaker.
- **Hand over** to the Marshall app or a phone ("Release for the Marshall app"), for a while
  or until you take control back.
- **Opt-in keyboard shortcuts**, a volume limit, input names, start at sign-in.
- **Command line:** `detent volume +2`, `detent source aux`, `detent status`, `detent watch`.

<p align="center">
  <img src="artifacts/detent-switching.png" alt="The panel while the speaker switches from AUX to Bluetooth" width="46%">
  <img src="artifacts/detent-settings.png" alt="Settings: speaker and input names, volume limit, mouse wheel, keyboard shortcuts and theme" width="46%">
</p>

## Speakers

| Speaker | Firmware tested | Status |
|---|---|---|
| Woburn III | 8.2.4 | Works: volume, input (AUX, RCA, HDMI, Bluetooth), handover |
| Acton II | 7.1.9 | Works: volume, input (AUX, Bluetooth), knob changes |

Other Marshall home speakers of the same generations (II and III) use the same control
protocols and may work; they are untested. Details and evidence:
[docs/hardware/compatibility.md](docs/hardware/compatibility.md).

## Install

1. Download `Detent-Setup-<version>.exe` from the [Releases](../../releases) page and check its
   SHA-256 against the one listed there (`Get-FileHash .\Detent-Setup-<version>.exe`).
2. Run it. It installs for your user only (no admin rights) to
   `%LOCALAPPDATA%\Programs\Detent`.
3. The installer is not code-signed, so Windows SmartScreen may say it doesn't recognise the
   app: choose **More info → Run anyway**.
4. Detent opens setup: pick your speaker.
   - **Generation III** (for example Woburn III) needs a one-time pairing of its control
     identity: put the speaker in pairing mode and choose **Pair new**. Detent pairs only the
     `[LE]` control identity, never the audio one.
   - **Generation II** (for example Acton II) needs no pairing.

Requires Windows 10 1809 or later (x64) with Bluetooth LE. Uninstall from Windows Settings →
Apps; your settings in `%LOCALAPPDATA%\detent` stay unless you delete that folder.

## Privacy

No network access, no accounts, no telemetry. Settings and the speaker list are plain files in
`%LOCALAPPDATA%\detent`. The log there never contains Bluetooth addresses. Detent writes only
the speaker registers whose meaning has been verified (volume, input); it never touches
firmware, pairing mode, names or the volume limit stored on the speaker.

## Build from source

Needs Rust (MSVC toolchain) on Windows.

```powershell
powershell -File tools\check.ps1            # format, lint, all tests (no Bluetooth needed)
powershell -File tools\build-installer.ps1  # release build + installer (needs Inno Setup 6)
```

Tests run against a simulator: `detent-agent --transport sim --sim-speakers 2` gives two
virtual speakers, so the app can be tried without hardware.

| Path | What |
|---|---|
| `crates/` | `md-protocol` (wire types), `md-core` (drivers, connection state, commands), `md-sim` (simulator), `md-windows` (named pipe, Bluetooth LE, tray, autostart) |
| `apps/` | `detent-agent` (owns Bluetooth, tray icon), `detent-gui` (panel, readout, Settings, setup; Slint), `detent` (command line) |
| `design/` | Slint theme, icons, Barlow font |
| `docs/` | Architecture, decisions, the agent's pipe protocol, the speakers' control protocol |
| `installer/`, `tools/` | Installer script, build and check scripts |

## Licence

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.

[Third-party notices](THIRD_PARTY_NOTICES.md) · [Protocol references](docs/research/upstream.md)
