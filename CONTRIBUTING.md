# Contributing

Issues and pull requests are welcome. A few rules keep speakers and users safe.

## Hardware writes

- Write only registers whose meaning **and** encoding are verified on real hardware (today:
  volume and input). Reading is fine; writing anything else (volume limit, names, pairing
  mode, EQ, firmware/OTA) is out of scope until it is verified and documented.
- Record every hardware finding in `docs/hardware/compatibility.md` with the speaker model,
  the firmware version and the evidence level (documented, upstream-verified, verified).
- Never pair a speaker's Classic (audio) identity to Windows; Detent controls, it doesn't play.

## Privacy

Don't post Bluetooth addresses, device ids or serial numbers in issues, logs or tests. The
agent log is written without them; please check anything else you attach.

## Code

- Before every commit: `powershell -File tools\check.ps1` (rustfmt, clippy with warnings as
  errors, all tests). Tests never touch Bluetooth; use the simulator (`md-sim`).
- Small, focused commits.
- By contributing you agree that your work is licensed under MIT OR Apache-2.0, like the rest
  of the project.
