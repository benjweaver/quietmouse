---
name: verify
description: Format, lint, test, and check that quietmouse stays offline. Use before committing a code change, and when asked to verify a change to this project.
---

# Verify quietmouse

Verified means the workspace is formatted, builds with no warnings (they are errors), passes
its tests, and has no network-capable code in its dependency tree. It does not mean the
change works with a real mouse. Say which of the two you checked.

Needs Rust via rustup, with clippy and rustfmt. If `cargo` isn't found, put rustup's cargo
directory on `PATH`.

## Commands, in order

```sh
cargo fmt --all --check                                  # formatting, as CI checks it
cargo clippy --workspace --all-targets --locked          # no warnings on this OS
cargo test --workspace --locked                          # protocol against scripted devices, config, gestures
sh scripts/check-offline.sh                              # no network-capable crates on any platform
```

`--locked` fails instead of rewriting `Cargo.lock`. If you meant to change dependencies,
update the lockfile on purpose and run these again. `check-offline.sh` checks crate names
against a list, so also read any new dependency and new code for sockets or HTTP calls.

## Code for other platforms

`#[cfg]` code for another OS is not compiled by the commands above. For each target listed by
`rustup target list --installed`, other than the host's, type-check it:

```sh
cargo clippy --workspace --all-targets --locked --target x86_64-pc-windows-msvc
cargo clippy --workspace --all-targets --locked --target x86_64-unknown-linux-gnu
```

A "can't find crate for `std`" error means that target isn't installed, not that the code is
wrong. Don't count it as checked. CI runs clippy and the tests on Linux, macOS, and Windows.

## Only when these change

- `scripts/*.sh` or `packaging/*.sh`: `shellcheck --shell=sh scripts/*.sh packaging/*.sh`
- Dependencies: `sh scripts/third-party-notices.sh aarch64-apple-darwin x86_64-apple-darwin
  x86_64-pc-windows-msvc aarch64-pc-windows-msvc x86_64-unknown-linux-musl` must succeed
  and list every crate.

## What this cannot check

- **Real devices.** Buttons, gestures, DPI, receivers, pairing, and wake from sleep need
  hardware. `quietmouse list` and `quietmouse info` only read; `run`, `dpi`, `pair`, and
  `unpair` change the device, so ask before running them on someone's mouse.
- **Windows behavior.** Test on a Windows machine or VM signed in as a standard user, with
  no admin rights: startup, `autostart`, `stop`, keystrokes, and install scripts. A
  cross-target clippy pass only shows that the code type-checks.
- **Linux and macOS integration.** udev rules, systemd, uinput, the login item, and Input
  Monitoring and Accessibility permissions need that OS.
- **Release packaging and signing.** CI and the release scripts cover those.

## Report

List each command you ran and its result, the test count, which targets you type-checked,
and what was not run (hardware, Windows, Linux). Don't call a change verified on a platform
you only cross-checked.
