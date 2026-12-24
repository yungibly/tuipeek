# tuipeek

Eyes and hands for coding agents that build terminal apps.

An agent that writes a TUI has to look at it, press keys, change the code and
look again, hundreds of times. tuipeek makes each of those one command that
waits for the app to settle and answers with what changed:

```
$ tuipeek press Down
[main] 80x30  changed rows 2-3 (looks only, same text)
new look, same text:
  row 2 "Install packages": reverse -> plain
  row 3 "Configure network": plain -> reverse
```

As plain text those two screens are identical. An agent reading only text cannot
tell which item is selected.

## What it does

- **Every action reports its result.** Only the pane that changed is printed.
  "Nothing changed" is said out loud.
- **Shows what text hides:** selection, focus, colour changes, invisible text.
- **`replay`** after a rebuild: restarts the app, repeats every step so far, and
  shows only what looks different.
- **`sizes`** tries several terminal sizes and reports crashes, borders out of
  line and boxes cut off.
- **Images** of one screen, or of every size on one sheet, with an optional ruler.
- **Films.** `press s --film sheet.png` puts the second after the key on one sheet,
  moment by moment, and says what moved and when it came to rest. Animations are
  over before a second command could look.
- **Refuses typos.** `press Dwn` is an error, not three letters typed into the app.
- **Acts like a person.** Keys arrive one by one, clicks take a moment, drags
  travel. Apps that only work with a robot's input are caught.
- **Doubts itself.** If the text you waited for was already there, or a reaction
  came late, it says so.
- **Notices a broken exit:** cursor hidden, mouse reporting on, no echo.

## Install

Linux and macOS, on Intel or ARM. With [Homebrew](https://brew.sh):

```sh
brew install yungibly/tap/tuipeek
```

Or download the one binary by itself:

```sh
mkdir -p ~/.local/bin && curl -fsSL "https://github.com/yungibly/tuipeek/releases/latest/download/tuipeek-$(uname -s)-$(uname -m).tar.gz" | tar xz -C ~/.local/bin
```

Or build it, with Rust 1.90 or newer:

```sh
cargo install --git https://github.com/yungibly/tuipeek
```

## Tell your agent

`tuipeek help` is one page and all an agent needs. A line like this in your
`CLAUDE.md` or `AGENTS.md` is enough:

> When you build or change a terminal UI, look at it with `tuipeek` (read `tuipeek help` first).

## How it works

`tuipeek run` starts one small background process that owns the app's terminal.
The other commands talk to it over a private socket. It ends with `tuipeek stop`
or after two hours unused.

The terminal itself (process handling, emulation, key encoding) is Microsoft's
[tui-test](https://github.com/microsoft/tui-test) library, used unmodified under
its MIT licence. If you want a cross-language *test framework* for terminal
apps, with recordings and Windows support, use tui-test itself.

## Limits

- No Windows.
- "Settled" means quiet for 120 ms (`--quiet` changes it). An app that pauses
  longer in the middle of its work looks settled, so use `wait` for its result.
- `replay` repeats real input. Do not use it when the steps have lasting effects,
  such as deleting files.
- An app that prints into the normal scrollback cannot redraw what it printed, and
  the terminal wraps those lines anew on a resize. They are recognised by their
  text and left out of the border checks; `sizes` says which rows that was.
- Border checks understand line-drawing characters, not `+--+` boxes.
- An app that copies with an empty clipboard name (`ESC ]52;;`, as tmux does)
  makes the terminal library give up. tuipeek reports it; `replay` recovers.
- Arabic and Indic scripts are not joined up in images, and Chinese, Japanese
  and Korean need a font installed on the machine.
- It is not a sandbox: the app runs with your rights.

## Releasing

Raise `version` in `Cargo.toml` and push to `main`. If the tests pass on all four
platforms, GitHub builds and publishes the release, tests the Homebrew formula on
each platform, and updates [`yungibly/homebrew-tap`](https://github.com/yungibly/homebrew-tap).

## Licence

MIT. The fonts in `assets/fonts` have their own licences, included there.
