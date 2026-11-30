# DeskConn Desktop

Native desktop apps for your DeskConn machines, built with [GPUI](https://www.gpui.rs). They
connect through the local deskconn daemon (`desk serve`), as the `desk` CLI does.

| App | |
|---|---|
| [DeskConn Desktop](apps/deskconn-desktop) | The apps below in one window, picked from a sidebar; it shows as DeskConn |
| [DeskConn Terminal](apps/deskconn-terminal) | Terminals on your machines, in tabs |

## Layout

The repository is one Cargo workspace, so every app builds with the same dependencies, GPUI
among them.

- `apps/`: the apps. Each is a library, the app's views, and an executable that runs it in a
  window of its own. DeskConn Desktop shows them all in one.
- `crates/deskconn-ui`: what the apps' windows share: their frame and title bar, the window's
  buttons, widgets, the theme, and registering with a Linux desktop.

## Building

```sh
make run            # build and run DeskConn Terminal
make desktop        # build and run DeskConn Desktop
make test           # unit tests
make check          # formatting and lints
make release        # optimized builds in target/release/
make snap-terminal  # DeskConn Terminal's snap, with snapcraft
make snap-desktop   # DeskConn Desktop's snap
```

### Requirements

- On Linux, the development packages GPUI needs. On Debian and Ubuntu:

  ```sh
  sudo apt install build-essential clang cmake pkg-config libxkbcommon-dev \
    libxkbcommon-x11-dev libwayland-dev libxcb1-dev libx11-xcb-dev libvulkan-dev \
    libfontconfig-dev libfreetype-dev libzstd-dev
  ```

- On Linux, [Zig](https://ziglang.org/download/) 0.17 to build libghostty-vt from source (set
  `ZIG` if it isn't on your `PATH`). macOS uses Ghostty's prebuilt library. Either way, it's
  linked statically, so the apps need nothing else to run.

- For the snaps, `snapcraft` and `objdump` (binutils), on Ubuntu 26.04 or older: the apps are built for their snaps as they
  are for running, and the snaps' base, core26, is Ubuntu 26.04.

## Releases

The apps share one version, in `Cargo.toml`'s `[workspace.package]`, and are released together.
Run the **Prepare release** workflow with the new version: it opens a pull request that bumps it.
Merging that publishes the `v<version>` GitHub release, with both apps for Linux and macOS. The
snaps are built too, but aren't part of the release: CI keeps them with each run, to try out.

The Linux releases run on glibc 2.28 or newer (Ubuntu 20.04, Debian 10, RHEL 8 and later): CI
builds them in the manylinux_2_28 image.

`packaging/package.sh linux|macos` packs the apps, built with `make release`, into `dist/`:

- Linux: `<app>-<version>-linux-x86_64.tar.gz`, a folder named `<app>` with the app, a README and
  the license. A newer one unpacks over it.
- macOS: `<app>-<version>-macos-arm64.dmg`, the app to drag to Applications. It isn't signed with
  a Developer ID yet, so the first time, macOS won't open it: open it from System Settings →
  Privacy & Security → **Open Anyway**.

## Notes

GPUI comes from Zed's repository at a release tag. Its dependency `zed-async-tar` needs `xattr`
0.2, which no longer builds with current `libc`. `vendor/xattr` is that crate with a one-line fix,
applied through `[patch.crates-io]` until GPUI moves on.
