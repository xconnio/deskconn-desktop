# DeskConn Terminal

A terminal for your DeskConn machines, built with [GPUI](https://www.gpui.rs) and
[libghostty-vt](https://ghostty.org) (through the [ghostty-vt](https://crates.io/crates/ghostty-vt) crate).

It connects through the local deskconn daemon (`desk serve`), as the `desk` CLI does, and
opens the machines the CLI knows about (`desk ls`). Each tab is a persistent session on its
machine: a lost connection is restored without losing the shell, and closing the tab ends it.

It needs a signed-in `desk` CLI with its daemon running (`desk auth login`, then `desk serve`).
It's built from the root of the repository: see its [README](../../README.md).

## Keys

| Linux                                  | macOS                       | Action             |
|----------------------------------------|-----------------------------|--------------------|
| Ctrl+Shift+T                           | Cmd+T                       | New tab            |
| Ctrl+Shift+K                           | Cmd+Shift+K                 | New tab on…        |
| Ctrl+Shift+W                           | Cmd+W                       | Close tab          |
| Ctrl+Q, with no tabs open              | Cmd+Q                       | Quit               |
| Ctrl+Tab, Ctrl+Page Down               | Ctrl+Tab, Cmd+Shift+]       | Next tab           |
| Ctrl+Shift+Tab, Ctrl+Page Up           | Ctrl+Shift+Tab, Cmd+Shift+[ | Previous tab       |
| Ctrl+Shift+Left, Ctrl+Shift+Page Up    | Cmd+Shift+Left              | Move tab left      |
| Ctrl+Shift+Right, Ctrl+Shift+Page Down | Cmd+Shift+Right             | Move tab right     |
| Ctrl+Shift+G                           | Cmd+Shift+G                 | Group tabs by machine |
| Ctrl+,                                 | Cmd+,                       | Settings           |
| Alt+1 … Alt+9, Alt+0                   | Cmd+1 … Cmd+9               | Tab 1 to 9, tab 10 |
| Ctrl+Shift+C, Ctrl+Insert              | Cmd+C                       | Copy               |
| Ctrl+Shift+V, Shift+Insert             | Cmd+V                       | Paste              |
| Ctrl+Shift+A                           | Cmd+A                       | Select all         |
| Ctrl+Shift+F                           | Cmd+F                       | Find               |
| Ctrl+Shift+L                           | Cmd+K                       | Clear              |
| Ctrl+Shift+Alt+L                       | Cmd+Alt+K                   | Reset              |
| Ctrl+=                                 | Cmd+=                       | Larger font        |
| Ctrl+-                                 | Cmd+-                       | Smaller font       |
| Ctrl+0                                 | Cmd+0                       | Default font size  |

On Linux, selected text can be pasted with a middle click. Ctrl+click (Cmd+click on macOS) opens
a link, and a right click opens the terminal menu.

Closing a tab or the window asks first if a command is still running there. A machine whose daemon
can't say is taken to have one once anything has been entered.

Find searches the current tab's screen and scrollback. Type a query and press Enter to search.
Press Enter again to move toward older matches, Shift+Enter to move toward newer matches, and Esc
to close the search.

Programs that use the mouse, such as Claude Code, Codex, vim, and htop, receive its clicks, drags,
and wheel. Hold Shift to select text or open the menu instead. Ctrl+click still opens a link.

Clear removes the scrollback and moves the prompt to the top. Reset restores the terminal to its
initial state, which helps when a program has left it garbled.

`+` opens a tab on the current tab's machine. To open one on another machine, pick it from `▾`, or
press Ctrl+Shift+K and type part of its name.

**Group Tabs by Machine** is also available in a tab's right-click menu. The groups follow the
order in which their machines first appear in the tab bar, and the active tab stays selected.
**New Tab Here** opens a shell beside the clicked tab, on its machine and in its working directory.

`desk open PATH` in a terminal opens a file or folder of its machine in the Editor of
[DeskConn Desktop](../deskconn-desktop). DeskConn Terminal alone has no editor: on Linux, it hands the
path to DeskConn Desktop, which has to be installed.

## Settings

Settings can be changed on the settings screen, which Ctrl+, (Cmd+, on macOS) or Settings… in a
terminal's right-click menu opens. A change applies straight away, to the tabs open too. Settings
are kept in `settings.json`, in `~/.config/deskconn-terminal` on Linux and
`~/Library/Application Support/deskconn-terminal` on macOS:

```json
{
  "font_size": 14.0,
  "scrollback_lines": 10000,
  "theme": "default"
}
```

- `font_size`: the font size in pixels, from 8 to 40. The zoom keys change it.
- `scrollback_lines`: how many lines of history each tab keeps beyond its screen, 10,000 by
  default. It's approximate: history is dropped in blocks of several hundred lines, so up to a
  block fewer may stay. A long line that wraps counts once per row it takes. The settings screen
  takes up to 1,000,000.
- `theme`: the colors, `"default"` or `"ubuntu"`. `"ubuntu"` is the dark palette of Ubuntu 26.04's
  terminal, white on aubergine.

## Notes

The icon, `assets/icon.svg` (and `icon.png`, the same at 512px), is the terminal glyph of
[Bootstrap Icons](https://icons.getbootstrap.com/), as DeskConn's web app shows its terminal,
under the MIT License (`assets/bootstrap-icons-LICENSE`).

The terminal font, [JetBrains Mono](https://www.jetbrains.com/lp/mono/), is bundled from
`assets/fonts` under the SIL Open Font License (`assets/fonts/OFL.txt`).

Its snap is made with `make snap-terminal`, from [`snap/`](snap) here: the app is built as it is
for running, and snapcraft packs that build, in `snap-build/deskconn-terminal`. The
[Makefile](../../Makefile) says why. The snap
needs access to the `desk` CLI's configuration and daemon in `~/.deskconn`, which it's given with
`sudo snap connect deskconn-terminal:dot-deskconn`.

On Linux, the app registers itself with the desktop on startup, unless it's a snap. It writes an entry to
`~/.local/share/applications` and its icon to `~/.local/share/icons`, both named after its app ID,
`io.xconn.deskconn.terminal`. The desktop needs these to show the window's icon. The entry
launches the executable it was first written for, for as long as that's still there, and else the
one run since. Starting another copy of the app leaves it as it is, as rewriting it has GNOME Shell
lose track of the windows already open. To have it launch another copy, delete the entry and run
that copy.
