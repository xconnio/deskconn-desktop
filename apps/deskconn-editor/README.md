# DeskConn Editor

Edits the text files on your DeskConn machines, this one included. Pick a machine, then open a file
or a folder on it. It's one of [DeskConn Desktop](../deskconn-desktop)'s apps, and runs alone too:

```sh
cargo run -p deskconn-editor
```

- A folder's files show as a tree, colored by what git says of them. A click looks at a file, until
  the next is clicked; a double click, or an edit, has it stay.
- Each tab is on a machine, picked with the arrow after the tabs, and the tree shows that machine's
  folder.
- What's being opened or saved is picked in its tab, so the other tabs can still be used.
- Opening goes through the machine's folders, or to a path that's typed: click the path, or the
  pencil by it, or start typing with `/` or `~`.
- Long lines wrap to fit the pane.
- A tab, or a file from the tree, dragged to an edge splits the editor there, into two panes that tabs
  can be dragged between.
  A file that's in both is the same file: what's typed in one shows in the other.
- Lines that aren't as they were last committed are marked by their numbers, and Review Changes
  shows them all.
- Saving sends what changed. If the file has changed on the machine since it was opened, it asks
  before replacing it.

Files are UTF-8 text, of 10 MB at most. Those over 2 MB open without colors, and
those over about 950 KB without git marks.

| | Linux | macOS |
|---|---|---|
| New file | Ctrl+N | Cmd+N |
| Open file, folder | Ctrl+O, Ctrl+Shift+O | Cmd+O, Cmd+Shift+O |
| Save, Save As | Ctrl+S, Ctrl+Shift+S | Cmd+S, Cmd+Shift+S |
| Reload | Ctrl+R | Cmd+R |
| Find, replace | Ctrl+F, Ctrl+H | Cmd+F, Cmd+Option+F |
| Next, previous match | F3, Shift+F3 | Cmd+G, Cmd+Shift+G |
| Review changes | Ctrl+Shift+D | Cmd+Shift+D |
| Split right, down | Ctrl+\, Ctrl+Alt+\ | Cmd+\, Cmd+Option+\ |
| Next, previous tab | Ctrl+Tab, Ctrl+Shift+Tab | Ctrl+Tab, Ctrl+Shift+Tab |
| Type a path, when opening | Ctrl+L | Cmd+L |
| Close tab | Ctrl+W | Cmd+W |

The machine, its folder and the files open are kept for the next run, in
`~/.config/deskconn-editor/state.json` on Linux.
