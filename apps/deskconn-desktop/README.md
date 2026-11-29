# DeskConn Desktop

The DeskConn apps in one window: a sidebar lists them, and the one picked shows beside it, with
its tabs in the title bar. For now it has one, [DeskConn Terminal](../deskconn-terminal).

Each app is made the first time it's picked, and kept as the others are, so that what's open in
it stays. Closing an app's last tab leaves the window open, on what it can open next.

Settings, from the sidebar or Ctrl+, (Cmd+, on macOS), and quitting are the window's. The
terminal's settings are those of DeskConn Terminal, in the same `settings.json`.

It's built from the root of the repository: see its [README](../../README.md). On Linux, it
registers itself with the desktop as DeskConn Terminal does, under its own app ID,
`io.xconn.deskconn.desktop`. The desktop shows it as DeskConn, its window's title too, as it's the
DeskConn apps' home.

## Snap

Its snap is made with `make snap-desktop`, from [`snap/`](snap) here: the app is built as it is for
running, and snapcraft packs that build, in `snap-build/deskconn-desktop`. The
[Makefile](../../Makefile) says why.

Like DeskConn Terminal's, the snap needs access to the `desk` CLI's configuration and daemon in
`~/.deskconn`, given with `sudo snap connect deskconn-desktop:deskconn`. Its settings are its own,
apart from those of DeskConn Terminal's snap.

Its releases are to be tagged `deskconn-desktop-v<version>`, as `v<version>` is DeskConn
Terminal's; a build from anything else has the commit in its version.
