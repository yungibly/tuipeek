---
name: tuipeek
description: See and drive terminal apps (TUIs) while building or fixing them. Use whenever you write, change or debug a program with a terminal UI (curses, Textual, ratatui, Bubble Tea, Ink, blessed, raw ANSI), or need to operate an interactive one. Each command waits for the app to react, then prints what changed, including selection, focus and colour.
---

# tuipeek

Look at the app you are building. Do not guess from the code what it draws.

```sh
tuipeek run --size 100x30 ./my-app     # start it, see the first screen
tuipeek press Down                     # press, wait, see what changed
tuipeek press Enter
tuipeek do press:/ type:foo press:Enter wait:"3 results"     # one view at the end
tuipeek look --png /tmp/a.png          # then open the image: colour, weight, balance
tuipeek sizes 60x18 80x24 200x50       # crashes, broken borders, at each size
```

Never add `sleep`, and never follow an action with `look`: every command already
waits for the app to settle and answers with the result.

## The loop while building

1. `tuipeek run ...` once.
2. Walk to the screen you are working on.
3. Edit the code, rebuild, then `tuipeek replay`. It restarts the app, repeats
   every step so far, and prints only what looks different.
4. Before you call it done: `tuipeek sizes`, look at one image, and press every
   key the app advertises, including quit.

## Reading the output

```
[main] 100x30  changed rows 2-3 (looks only, same text)
new look, same text:
  row 2 "Install packages": reverse -> plain
  row 3 "Configure network": plain -> reverse
```

- Rows and columns start at 0. `cols 40-62:` means the rows below it are cut to
  the part that changed. `*` marks changed rows in a full view.
- `new look` is how selection and focus move. If you pressed Down and it is not
  there, the user cannot see the selection either.
- `nothing changed within 1.0s` after a key: the app ignored it, which is often a
  bug, or needs longer. If it shows up later, the next answer says so.
- `highlighted:` lists text on a background of its own: the selection, buttons, bars.
- `STILL CHANGING on row 4` is a spinner or clock, or work in progress: `wait` for its result.
- `problems:` lists borders with gaps or out of line, boxes cut off, and text too
  close to its background to read. Fix these, or be sure they are intended.
- `note:` is about the answer itself, for example that the text you waited for
  was already there before.
- `terminal not restored on exit` means the user's shell is left broken.

## Choosing how to look

| Question | Use |
| --- | --- |
| What does it say, is it aligned? | the text you already got, or `look` |
| Does it look good, is colour used well? | `look --png F`, then open F |
| Which colours exactly? | `look --color --rows 3-9` |
| All sizes at a glance? | `sizes --png F`, then open F (one image) |
| Which row is that in the image? | add `--ruler` |

Text cannot show that two panes both look focused, or that a label vanished
into its background. Open at least one image per screen you design.

## Details

- Keys: `Enter Escape Tab Space Up PageDown F5 q ctrl+c shift+Tab Down*5`.
- `type TEXT` is key by key, `paste TEXT` all at once. Neither presses Enter.
- `click "Save"` or `click 12,40` (row,col). `scroll down 5 at 12,40`. `hover X`.
  `drag A B`; with `--hold` you can look at the drag before `tuipeek release`.
- Users have other terminals: check `run --light` and `run --colors 16` once.
- `wait TEXT --timeout 30`, `wait TEXT --gone`. Text that starts with `--`: `type -- --help`.
- Two apps at once: `-n NAME` on every command. Working in parallel with other
  agents: `export TUIPEEK_SESSION=something-unique`, or you will drive each
  other's app.
- `tuipeek stop` when finished. `tuipeek help` lists everything on one page.
