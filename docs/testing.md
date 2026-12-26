# Trying Amber out by program

Amber can be worked by a script or an AI agent instead of a person. The real
window runs off the edge of the screen: it never takes the mouse, the
keyboard, the clipboard or the front of the desktop, and it keeps its
settings in a folder of its own that is thrown away afterwards.

## From an AI agent

`amber mcp` is a [Model Context Protocol](https://modelcontextprotocol.io)
server on standard input and output. Any client that takes one can use it:

```json
{ "mcpServers": { "amber": { "command": "amber", "args": ["mcp"] } } }
```

| Tool | What it does |
| --- | --- |
| `amber_app_start` | Opens the window, with files if you like, or in the touch layout. |
| `amber_app_do` | Runs commands and returns their answers and a screenshot. |
| `amber_app_stop` | Closes it. |

The server's other tools list printers and resins and check, repair, slice,
inspect and verify files without any window.

## From a script

`amber --drive` reads commands from standard input, one a line, and answers
each with a line of JSON once Amber has finished what the command set off:

```
open C:/models/boat.stl
click Scale
fill 100% = 150
list mm
shot scale.png
```

`"ok": false` comes with an `error`. The window closes at the end of the
input. Set `AMBER_DATA` to a folder to keep its settings between runs, and
`AMBER_TOUCH=1` for the layout phones get.

## Commands

| Command | |
| --- | --- |
| `click T`, `doubleclick T`, `rightclick T`, `hover T` | |
| `drag T to T`, `drag T by DX DY` | |
| `scroll T DY` | Down with a `DY` above 0. |
| `fill T = TEXT` | Clicks a field, replaces what it holds and presses Enter. |
| `type TEXT`, `key ctrl+Z` | |
| `list [WORDS]` | What is on the screen, or the part with `WORDS` in it. |
| `open PATH` | A model, plate or print file. |
| `answer PATH` | The file or folder the next dialog is to be given. Say it before the click that asks. |
| `wait SECONDS` | Seldom needed: every command waits for Amber's own work. |
| `shot PATH [X Y W H]` | A picture of the window or a part of it, a pixel a point. |
| `help`, `quit` | |

`T` is one of these:

- a name on the screen: `click Slice`. Icons in names are left out, and a
  control without a name lists as `(no name)`: please give it one. `Slice #2`
  is the second of that name, in reading order.
- a widget beside a name: `X > 2` is the second one to the right of X.
- a place in points from the window's top left corner: `click 500 400`. The
  3D view has no names in it, so it is worked this way.

`shift+`, `ctrl+` or `alt+` before a command holds that key: `shift+click 500 400`.

## Updates

`python3 packaging/try-update.py` with a built `amber.exe`, `.tar.gz` or
`.dmg` has that build update itself from a server on this computer that stands
in for GitHub, and go back again. GitHub Actions does so on all three systems.
