# DeskConn Desktop

The DeskConn apps in one window: a sidebar lists them, and the one picked shows beside it, with
its tabs in the title bar. They are [DeskConn Terminal](../deskconn-terminal), Review,
[Editor](../deskconn-editor), Files and Management.

Management lists the account's machines, with the deskconn version each runs, to update them and
detach them. The local daemon does it, and a machine updates itself once told to, so both need a
daemon that has it: one that doesn't shows "Update manually", for `desk self update` to be run there
once. Only a machine's owner can update or detach it.

Each app is made the first time it's picked, and kept as the others are, so that what's open in
it stays. Closing an app's last tab leaves the window open, on what it can open next.

`desk open PATH`, run in a terminal here, opens a file or folder of the terminal's machine in the
Editor, whether or not this app is installed there. `deskconn-desktop PATH` does the same, where it
is; outside a DeskConn terminal, it opens the path in the app on this machine, starting it if it
isn't running.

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
`~/.deskconn`, given with `sudo snap connect deskconn-desktop:dot-deskconn`. Its settings are its own,
apart from those of DeskConn Terminal's snap.

It's released with DeskConn Terminal, at the same version: see the [README](../../README.md).
