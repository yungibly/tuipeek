//! tuipeek: eyes and hands for coding agents that build terminal apps.

mod busy;
mod film;
mod image;
mod keys;
mod kitty;
mod screen;
mod server;
mod terminal;

use film::Film;
use serde::{Deserialize, Serialize};
use server::{Launch, Pace, Picture, Request, Response, Step, Target, View};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const HELP: &str = "\
tuipeek - see and drive a terminal app while you build it

Every command waits for the app to settle, then prints what changed, including
selection, focus and colour. So never sleep, and never `look` after an action.

WHILE BUILDING
  1. `tuipeek run ./my-app`, then walk to the screen you are working on.
  2. Edit, rebuild, `tuipeek replay`. It repeats your steps on the new build and
     shows only what looks different.
  3. For every screen you design, `look --png F` and open the image. Text cannot
     show bad colours, or two panes that both look focused.
  4. For everything that moves, `press KEY --film F`: one image with the second
     after the key, moment by moment.
  5. Before you call it done: `sizes`, one run with --light, one with
     --colors 16, and press every key the app advertises, including quit.

COMMANDS
  run [--size 100x30] [--cwd DIR] [--env K=V] CMD [ARGS...]
                      start the app and show its first screen
      --light         as a terminal with a light background
      --colors 256|16|none   as a terminal with fewer colours
  press KEY...        Enter Escape Tab Up Down*5 ctrl+c shift+Tab F5 q
  type TEXT           key by key (does not press Enter)
  paste TEXT          all at once, as from the clipboard
  click TEXT | R,C    on text, or on row,col    [--right --double --nth N]
  drag FROM TO        each is TEXT or R,C       [--hold, look at it, release]
  hover TEXT | R,C
  scroll up|down [N] [at TEXT | R,C]
  wait TEXT           until TEXT is on screen   [--gone] [--timeout SEC]
  do STEP...          several steps, one view at the end, and the problems seen
                      on the way:
                        do press:Down*2 press:Enter wait:Done 'type:hi there'
                      steps: press type paste click drag(A->B) hover scroll wait
                      gone sleep(ms) resize
  look                the whole screen again
      --now           as it is this moment, without waiting for it to settle
      --png FILE      as an image               [--ruler numbers rows and cols]
      --color         and the style of all text that is not plain
      --rows 3-9      only those rows (works with --color)
      --scrollback    what was printed so far (the last 10,000 lines)
  sizes [60x18 200x50 ...] [--show] [--png FILE] [--ruler]
                      try several sizes, report crashes and broken borders;
                      --png puts all of them in one image
  resize 80x24
  replay              restart the app and repeat every step so far
  list                what is running
  stop [NAME | --all]

READING THE OUTPUT
  [main] 100x30  changed rows 2-3 (looks only, same text)
  new look, same text:
    row 2 \"Install packages\": reverse -> plain
    row 3 \"Configure network\": plain -> reverse

  Rows and cols start at 0. Only what changed is printed, unless that is most of
  the screen; `cols 40-62:` means the rows below it are cut to that part, and in
  a full view `*` marks changed rows (--full always gives the full view). So
  text left over beside a change is not shown: use `look` to check for that.
  new look            how a selection or focus moves. If you pressed Down and
                      see none, the user cannot see the selection either.
  highlighted         text on its own background: selection, buttons, bars
  nothing changed     the app ignored it, often a bug, or needs longer
  STILL CHANGING      a spinner, a clock, or unfinished work: `wait` for it
  problems            broken or cut off borders, text too faint to read
  terminal not restored on exit   the user's shell would be left broken

OPTIONS (before or after the command)
  -n NAME       a second app at the same time. If other agents work on this
                machine too, export TUIPEEK_SESSION=something-unique
  --quiet MS    how long the screen must rest to count as settled (120)
  --brief       one line and what is wrong, nothing else: for scripts that run
                many commands (not for look and sizes)
  --film FILE   one image of 12 moments, 80 ms apart: from the last key or click
                on, with `run` from the start, with `look` from now on
                [--frames N] [--every MS] [--ruler]   (not for sizes)
  --            before text that starts with --, as in: type -- --help
Exit codes: 0 ok, 1 something is wrong in the app or a wait failed, 2 bad usage,
3 no such session.
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "__serve") && args.len() == 3 {
        if let Err(e) = server::serve(&args[1], Path::new(&args[2])) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    let (code, out) = match client(args) {
        Ok(response) => (response.code, response.out),
        Err((code, message)) => (code, format!("{message}\n")),
    };
    // A closed pipe (`| head`) is not worth a crash.
    let _ = std::io::stdout().write_all(out.as_bytes());
    std::process::exit(code);
}

type Fail = (i32, String);

const FILM: [&str; 3] = ["--film", "--frames", "--every"];

fn usage(message: impl Into<String>) -> Fail {
    (2, format!("{} (see `tuipeek help`)", message.into()))
}

/// A command line, sorted into words and options. Strict, because whatever an
/// agent wrote and we did not use would otherwise be lost without a word.
#[derive(Default)]
struct Args {
    words: Vec<String>,
    flags: Vec<String>,
    values: Vec<(String, String)>,
}

impl Args {
    fn sort(command: &str, args: Vec<String>) -> Result<Args, Fail> {
        let (flags, values): (&[&str], &[&str]) = match command {
            "click" => (&["--right", "--double"], &["--nth"]),
            "drag" => (&["--hold"], &[]),
            "wait" => (&["--gone"], &[]),
            "look" => (&["--now", "--color", "--scrollback"], &["--rows", "--png"]),
            "sizes" => (&["--show", "--ruler"], &["--png"]),
            "stop" => (&["--all"], &[]),
            _ => (&[], &[]),
        };
        // What goes with every command that does something to the app.
        let acts = !matches!(command, "look" | "sizes" | "replay" | "list" | "stop");
        let brief = acts || command == "replay";
        let films = brief || command == "look";
        // An option in the middle of a text is probably part of the text.
        let is_text = matches!(command, "type" | "paste" | "wait" | "click" | "hover");
        let mut out = Args::default();
        let mut after_option = false;
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            if arg == "--" {
                out.words.extend(args.by_ref());
            } else if arg == "--full" || arg == "--brief" && brief || arg == "--ruler" && films || flags.contains(&arg.as_str()) {
                out.flags.push(arg);
                after_option = !out.words.is_empty();
            } else if ["-n", "--quiet", "--timeout"].contains(&arg.as_str()) || FILM.contains(&arg.as_str()) && films || values.contains(&arg.as_str()) {
                let value = args.next().ok_or_else(|| usage(format!("{arg} needs a value")))?;
                out.values.push((arg, value));
                after_option = !out.words.is_empty();
            } else if arg.starts_with("--") && arg.len() > 2 {
                return Err(usage(format!("{command} has no option {arg:?}. If it is text, put -- before it")));
            } else if is_text && after_option {
                return Err(usage(format!(
                    "is the option before {arg:?} part of the text? Quote the text, or put options first and -- before it"
                )));
            } else {
                out.words.push(arg);
            }
        }
        if matches!(command, "type" | "paste") && after_option {
            return Err(usage(format!("put options before the text: {command} --full TEXT")));
        }
        Ok(out)
    }

    fn flag(&self, flag: &str) -> bool {
        self.flags.iter().any(|f| f == flag)
    }

    fn value(&self, name: &str) -> Option<&str> {
        self.values.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    /// The words as one text.
    fn text(&mut self, what: &str) -> Result<String, Fail> {
        match std::mem::take(&mut self.words).join(" ") {
            text if text.is_empty() => Err(usage(what)),
            text => Ok(text.replace("\r\n", "\n")),
        }
    }
}

fn number<T: std::str::FromStr>(text: &str, what: &str) -> Result<T, Fail> {
    text.parse().map_err(|_| usage(format!("{what} should be a number, not {text:?}")))
}

fn size(text: &str) -> Result<(u16, u16), Fail> {
    let parsed = text.split_once(['x', 'X']).and_then(|(c, r)| Some((c.parse().ok()?, r.parse().ok()?)));
    match parsed {
        Some((c, r)) if (2..=1000).contains(&c) && (1..=1000).contains(&r) => Ok((c, r)),
        Some(_) => Err(usage(format!("{text} is out of range: 2x1 up to 1000x1000"))),
        _ => Err(usage(format!("size should look like 100x30 (columns x rows), not {text:?}"))),
    }
}

fn client(mut args: Vec<String>) -> Result<Response, Fail> {
    if args.first().is_some_and(|a| matches!(a.as_str(), "--version" | "-V")) {
        return Ok(Response { code: 0, out: format!("tuipeek {}\n", env!("CARGO_PKG_VERSION")) });
    }
    let early = early_options(&mut args)?;
    if args.is_empty() && !early.is_empty() {
        return Err(usage(format!("{} needs a command after it", early.join(" "))));
    }
    if args.is_empty() || matches!(args[0].as_str(), "help" | "--help" | "-h") {
        return Ok(Response { code: 0, out: HELP.into() });
    }
    let command = args.remove(0);
    if args.first().is_some_and(|a| a == "--help" || a == "-h") {
        return Ok(Response { code: 0, out: HELP.into() });
    }
    args.splice(0..0, early);
    if command == "run" {
        return run(args);
    }
    let mut args = Args::sort(&command, args)?;
    let named = args.value("-n").map(String::from);
    let request = match command.as_str() {
        "list" | "stop" => None,
        _ => {
            let request = parse(&command, &mut args)?;
            Some(match film(&args)? {
                Some(film) => Request::Film { film, during: (command != "look").then(|| Box::new(request)) },
                None => request,
            })
        }
    };
    if command == "stop" && args.words.len() == 1 && named.is_none() && !args.flag("--all") {
        return send(&args.words[0], &Request::Stop);
    }
    if let Some(extra) = args.words.first() {
        return Err(usage(format!("{command} does not take {extra:?}")));
    }
    if let Some(request) = request {
        return send(&session_name(named), &request);
    }
    if command == "list" {
        return list();
    }
    if !args.flag("--all") {
        return send(&session_name(named), &Request::Stop);
    }
    let mut out = String::new();
    for (name, _) in sessions()? {
        out.push_str(&send(&name, &Request::Stop)?.out);
    }
    Ok(Response { code: 0, out: if out.is_empty() { "nothing is running\n".into() } else { out } })
}

/// Options that any command takes may come before it. Takes them off.
fn early_options(args: &mut Vec<String>) -> Result<Vec<String>, Fail> {
    let mut count = 0;
    while let Some(option) = args.get(count).filter(|a| a.starts_with('-') && !matches!(a.as_str(), "-h" | "--help")) {
        count += match option.as_str() {
            "--brief" | "--full" | "--ruler" => 1,
            option if FILM.contains(&option) || ["-n", "--quiet", "--timeout"].contains(&option) => 2,
            _ => return Err(usage(format!("{option} goes after the command it is for"))),
        };
        if count > args.len() {
            return Err(usage(format!("{} needs a value", args[count - 2])));
        }
    }
    Ok(args.drain(..count).collect())
}

fn quiet(args: &Args, normal: u64) -> Result<u64, Fail> {
    args.value("--quiet").map_or(Ok(normal), |v| number(v.trim_end_matches("ms"), "--quiet"))
}

fn view(args: &Args, normal: View) -> Result<View, Fail> {
    match (args.flag("--full"), args.flag("--brief")) {
        (true, true) => Err(usage("--full and --brief do not go together")),
        (true, false) => Ok(View::Full),
        (false, true) => Ok(View::Brief),
        (false, false) => Ok(normal),
    }
}

/// The image that `option` asks for.
fn picture(args: &Args, option: &str) -> Option<Picture> {
    args.value(option).map(|path| Picture {
        path: std::path::absolute(path).map_or(path.to_string(), |p| p.display().to_string()),
        ruler: args.flag("--ruler"),
    })
}

fn film(args: &Args) -> Result<Option<Film>, Fail> {
    let Some(picture) = picture(args, "--film") else {
        return match FILM.iter().find(|option| args.value(option).is_some()) {
            Some(option) => Err(usage(format!("{option} goes with --film FILE"))),
            None => Ok(None),
        };
    };
    let frames = args.value("--frames").map_or(Ok(12), |v| number(v, "--frames"))?;
    let every_ms = args.value("--every").map_or(Ok(80), |v| number(v.trim_end_matches("ms"), "--every"))?;
    if !(2..=60).contains(&frames) || !(10..=10_000).contains(&every_ms) {
        return Err(usage("a film has 2 to 60 --frames, one --every 10 to 10000 ms"));
    }
    Ok(Some(Film { picture, frames, every_ms }))
}

/// Uses up the words it understands; the caller refuses any that are left.
fn parse(command: &str, args: &mut Args) -> Result<Request, Fail> {
    let wait = Pace {
        quiet_ms: quiet(args, 120)?,
        timeout_ms: match args.value("--timeout").map(|v| number::<f64>(v.trim_end_matches('s'), "--timeout")).transpose()? {
            None => 10_000,
            Some(s) if (0.0..=86_400.0).contains(&s) => (s * 1000.0) as u64,
            Some(s) => return Err(usage(format!("--timeout {s} is not a sensible number of seconds"))),
        },
    };
    let view = view(args, View::Changes)?;
    let image = picture(args, "--png");
    if args.flag("--ruler") && image.is_none() && args.value("--film").is_none() {
        return Err(usage("--ruler goes with an image: --png FILE or --film FILE"));
    }
    let step = match command {
        "press" if args.words.is_empty() => return Err(usage("press what?")),
        "press" => press(std::mem::take(&mut args.words))?,
        "type" => Step::Type(args.text("type what?")?),
        "paste" => Step::Paste(args.text("paste what?")?),
        "click" => {
            let nth = args.value("--nth").map(|v| number(v, "--nth")).transpose()?;
            let (right, double) = (args.flag("--right"), args.flag("--double"));
            Step::Click { target: target(&args.text("click on what?")?, nth)?, right, double }
        }
        "drag" => {
            let words = std::mem::take(&mut args.words);
            let [from, to] = words.as_slice() else {
                return Err(usage("drag needs FROM and TO"));
            };
            Step::Drag { from: target(from, None)?, to: target(to, None)?, hold: args.flag("--hold") }
        }
        "release" => Step::Release,
        "hover" => Step::Hover(target(&args.text("hover over what?")?, None)?),
        "scroll" => scroll(&args.text("scroll up or down?")?)?,
        "wait" => Step::Wait { text: args.text("wait for what text?")?, gone: args.flag("--gone") },
        "resize" => {
            let (cols, rows) = size(args.words.first().map_or("", String::as_str))?;
            args.words.remove(0);
            Step::Resize(cols, rows)
        }
        "do" => {
            let steps = args.words.drain(..).map(|s| step(&s)).collect::<Result<Vec<_>, _>>()?;
            if steps.is_empty() {
                return Err(usage("do needs steps, for example: do press:Down press:Enter wait:Done"));
            }
            return Ok(Request::Do { steps, wait, view });
        }
        "look" => {
            let rows = args.value("--rows").map(|v| {
                let (a, b) = v.split_once('-').unwrap_or((v, v));
                Ok::<_, Fail>((number(a, "--rows")?, number(b, "--rows")?))
            });
            let (color, scrollback) = (args.flag("--color"), args.flag("--scrollback"));
            if args.value("--film").is_some() && (color || scrollback || rows.is_some() || image.is_some()) {
                return Err(usage("look --film shows the film and nothing else; look again for the rest"));
            }
            return Ok(Request::Look {
                now: args.flag("--now"),
                color,
                scrollback,
                rows: rows.transpose()?,
                image,
                quiet_ms: quiet(args, 60)?,
            });
        }
        "sizes" => {
            let mut sizes = args.words.drain(..).map(|s| size(&s)).collect::<Result<Vec<_>, _>>()?;
            if sizes.is_empty() {
                sizes = vec![(40, 12), (60, 18), (80, 24), (120, 40), (200, 60)];
            }
            return Ok(Request::Sizes { sizes, show: args.flag("--show"), image, quiet_ms: wait.quiet_ms });
        }
        "replay" => return Ok(Request::Replay { wait, view }),
        other => return Err(usage(format!("unknown command {other:?}"))),
    };
    Ok(Request::Do { steps: vec![step], wait, view })
}

/// Check key names before anything is sent, so a typo has no side effects.
fn press(keys: Vec<String>) -> Result<Step, Fail> {
    for key in &keys {
        let bare = match key.rsplit_once('*') {
            Some((k, n)) if !k.is_empty() && n.chars().all(|c| c.is_ascii_digit()) && !n.is_empty() => {
                if !n.parse::<usize>().is_ok_and(|n| (1..=500).contains(&n)) {
                    return Err(usage(format!("{key:?}: a key can be repeated 1 to 500 times")));
                }
                k
            }
            _ => key,
        };
        keys::normalize(bare).map_err(|e| (2, e))?;
    }
    Ok(Step::Press(keys))
}

fn target(text: &str, nth: Option<usize>) -> Result<Target, Fail> {
    if text.is_empty() {
        return Err(usage("needs a TEXT or row,col"));
    }
    if let Some((r, c)) = text.split_once(',') {
        if let (Ok(row), Ok(col)) = (r.trim().parse(), c.trim().parse()) {
            return Ok(Target::At { row, col });
        }
    }
    Ok(Target::Text { text: text.into(), nth })
}

fn scroll(text: &str) -> Result<Step, Fail> {
    let (head, at) = match text.split_once(" at ") {
        Some((head, at)) => (head, Some(target(at, None)?)),
        None => (text, None),
    };
    let mut words = head.split_whitespace();
    let up = match words.next() {
        Some("up") => true,
        Some("down") => false,
        _ => return Err(usage("scroll up or down?")),
    };
    let amount = words.next().map_or(Ok(3), |n| number(n, "scroll amount"))?;
    if let Some(extra) = words.next() {
        return Err(usage(format!("to scroll at a place, write `at` before it: scroll down {amount} at {extra}")));
    }
    Ok(Step::Scroll { up, amount, target: at })
}

fn step(text: &str) -> Result<Step, Fail> {
    let (verb, rest) = text.split_once(':').ok_or_else(|| {
        usage(format!("steps look like verb:value, for example press:Enter or wait:Done, not {text:?}"))
    })?;
    match verb {
        "press" => press(rest.split_whitespace().map(String::from).collect()),
        "type" => Ok(Step::Type(rest.into())),
        "paste" => Ok(Step::Paste(rest.into())),
        "click" => Ok(Step::Click { target: target(rest, None)?, right: false, double: false }),
        "drag" => {
            let (from, to) = rest.split_once("->").ok_or_else(|| usage("drag steps look like drag:A->B"))?;
            Ok(Step::Drag { from: target(from.trim(), None)?, to: target(to.trim(), None)?, hold: false })
        }
        "hover" => Ok(Step::Hover(target(rest, None)?)),
        "scroll" => scroll(rest),
        "wait" | "gone" if rest.is_empty() => Err(usage("wait for what text?")),
        "wait" => Ok(Step::Wait { text: rest.into(), gone: false }),
        "gone" => Ok(Step::Wait { text: rest.into(), gone: true }),
        "sleep" => Ok(Step::Sleep(number(rest.trim_end_matches("ms"), "sleep")?)),
        "resize" => size(rest).map(|(c, r)| Step::Resize(c, r)),
        other => Err(usage(format!("unknown step {other:?}"))),
    }
}

/// What `list` shows; also how `run` knows whose session it would replace.
#[derive(Serialize, Deserialize)]
struct Info {
    argv: Vec<String>,
    cwd: String,
}

fn session_name(given: Option<String>) -> String {
    given.or_else(|| std::env::var("TUIPEEK_SESSION").ok()).filter(|n| !n.is_empty()).unwrap_or_else(|| "main".into())
}

/// A private directory for sockets. Short, because socket paths have a limit.
fn runtime_dir() -> Result<PathBuf, Fail> {
    let uid = unsafe { libc::getuid() };
    let dir = match std::env::var_os("TUIPEEK_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(format!("/tmp/tuipeek-{uid}")),
    };
    let failed = |e: std::io::Error| (1, format!("cannot use {}: {e}", dir.display()));
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).map_err(failed)?;
    let meta = std::fs::symlink_metadata(&dir).map_err(failed)?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err((1, format!("{} must be a directory only you can open", dir.display())));
    }
    Ok(dir)
}

fn paths(name: &str) -> Result<(PathBuf, PathBuf), Fail> {
    let ok = !name.is_empty() && name.len() <= 40 && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c));
    if !ok {
        return Err(usage(format!("session names use letters, digits, - and _ (up to 40), not {name:?}")));
    }
    let dir = runtime_dir()?;
    Ok((dir.join(format!("{name}.sock")), dir.join(format!("{name}.json"))))
}

fn run(mut args: Vec<String>) -> Result<Response, Fail> {
    // Options end where the app's command line begins.
    let mut own = Args::default();
    while let Some(first) = args.first().filter(|a| a.starts_with('-')).cloned() {
        args.remove(0);
        match first.as_str() {
            "--" => break,
            "--light" | "--brief" | "--full" | "--ruler" => own.flags.push(first),
            option if FILM.contains(&option) || ["--size", "--cwd", "--env", "--colors", "-n", "--quiet"].contains(&option) => {
                if args.is_empty() {
                    return Err(usage(format!("{first} needs a value")));
                }
                own.values.push((first, args.remove(0)));
            }
            _ => return Err(usage(format!("unknown option {first:?} for run"))),
        }
    }
    if args.is_empty() {
        return Err(usage("run what?"));
    }
    let name = session_name(own.value("-n").map(String::from));
    let (quiet_ms, view, film) = (quiet(&own, 200)?, view(&own, View::Full)?, film(&own)?);
    if own.flag("--ruler") && film.is_none() {
        return Err(usage("--ruler goes with --film FILE"));
    }
    let (cols, rows) = own.value("--size").map_or(Ok((100, 30)), size)?;
    let here = std::env::current_dir().map_err(|e| (1, e.to_string()))?;
    let cwd = here.join(own.value("--cwd").unwrap_or_default());
    let mut env = Vec::new();
    let set = |k: &str, v: &str| (k.to_string(), v.to_string());
    let colors = match own.value("--colors") {
        None | Some("full") => None,
        Some("256") => {
            env.push(set("COLORTERM", ""));
            Some(256)
        }
        Some("16") => {
            env.extend([set("COLORTERM", ""), set("TERM", "xterm")]);
            Some(16)
        }
        Some("none") => {
            env.extend([set("COLORTERM", ""), set("NO_COLOR", "1")]);
            Some(0)
        }
        Some(other) => return Err(usage(format!("--colors is full, 256, 16 or none, not {other:?}"))),
    };
    for (_, pair) in own.values.iter().filter(|(k, _)| k == "--env") {
        let (k, v) = pair.split_once('=').ok_or_else(|| usage(format!("--env needs K=V, not {pair:?}")))?;
        env.push(set(k, v));
    }

    let (socket, info_path) = paths(&name)?;
    // One start at a time per name, or two would take each other's place.
    let _turn = take_turn(&socket.with_extension("lock"))?;
    let mut before = String::new();
    if UnixStream::connect(&socket).is_ok() {
        if let Some(old) = read_info(&info_path) {
            let command = old.argv.join(" ");
            if Path::new(&old.cwd) != cwd {
                return Err((1, format!(
                    "session {name:?} is already running `{command}` from {}. Use `run -n OTHER_NAME ...`, or stop it first.",
                    old.cwd
                )));
            }
            before = format!("(stopped `{command}`, which was running in this session)\n");
        }
        send(&name, &Request::Stop)?;
    }
    let _ = std::fs::remove_file(&socket);

    let log = std::fs::File::create(socket.with_extension("log")).map_err(|e| (1, e.to_string()))?;
    let me = std::env::current_exe().map_err(|e| (1, e.to_string()))?;
    let mut server = Command::new(me);
    server.arg("__serve").arg(&name).arg(&socket);
    server.stdin(Stdio::null()).stdout(Stdio::null()).stderr(log);
    // Its own session, so closing the agent's shell does not take the app down.
    unsafe {
        server.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = server.spawn().map_err(|e| (1, format!("could not start the background process: {e}")))?;
    let start = Instant::now();
    while UnixStream::connect(&socket).is_err() {
        if start.elapsed() > Duration::from_secs(5) || matches!(child.try_wait(), Ok(Some(_))) {
            let log = std::fs::read_to_string(socket.with_extension("log")).unwrap_or_default();
            return Err((1, format!("the background process did not start: {}", log.trim())));
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    let info = Info { argv: args.clone(), cwd: cwd.display().to_string() };
    let _ = std::fs::write(&info_path, serde_json::to_string(&info).unwrap_or_default());
    let light = own.flag("--light");
    let launch = Launch { argv: args, cwd: info.cwd, env, cols, rows, light, colors, quiet_ms };
    let started = send(&name, &Request::Start { launch, view, film })?;
    Ok(Response { out: before + &started.out, ..started })
}

/// Waits for, then holds, an exclusive lock until the file is closed.
fn take_turn(path: &Path) -> Result<std::fs::File, Fail> {
    let failed = |e: std::io::Error| (1, format!("cannot lock {}: {e}", path.display()));
    let file = std::fs::File::create(path).map_err(failed)?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(failed(std::io::Error::last_os_error()));
    }
    Ok(file)
}

fn read_info(path: &Path) -> Option<Info> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn sessions() -> Result<Vec<(String, Info)>, Fail> {
    let entries = std::fs::read_dir(runtime_dir()?).map_err(|e| (1, e.to_string()))?;
    let mut out: Vec<(String, Info)> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "sock"))
        .filter(|e| UnixStream::connect(e.path()).is_ok())
        .filter_map(|e| {
            let name = e.path().file_stem()?.to_str()?.to_string();
            Some((name, read_info(&e.path().with_extension("json"))?))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn list() -> Result<Response, Fail> {
    let lines: String = sessions()?
        .iter()
        .map(|(name, i)| {
            let state = send(name, &Request::Status).map_or("not answering".into(), |r| r.out);
            format!("{name}  {state}  `{}`  in {}\n", i.argv.join(" "), i.cwd)
        })
        .collect();
    Ok(Response { code: 0, out: if lines.is_empty() { "nothing is running\n".into() } else { lines } })
}

fn send(name: &str, request: &Request) -> Result<Response, Fail> {
    let (socket, _) = paths(name)?;
    let mut stream = UnixStream::connect(&socket).map_err(|_| {
        let others: Vec<String> = sessions().unwrap_or_default().into_iter().map(|(n, _)| n).collect();
        let hint = if others.is_empty() {
            "start one with `tuipeek run CMD`".to_string()
        } else {
            format!("running: {} (choose with -n)", others.join(", "))
        };
        (3, format!("no session {name:?}; {hint}"))
    })?;
    let mut line = serde_json::to_string(request).map_err(|e| (1, e.to_string()))?;
    line.push('\n');
    stream.write_all(line.as_bytes()).map_err(|e| (1, e.to_string()))?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply).map_err(|e| (1, e.to_string()))?;
    serde_json::from_str(&reply).map_err(|_| (1, format!("session {name:?} ended without answering")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_parse() {
        assert_eq!(step("press:Down*2 Enter").unwrap(), Step::Press(vec!["Down*2".into(), "Enter".into()]));
        assert_eq!(step("type:a:b c").unwrap(), Step::Type("a:b c".into()));
        assert_eq!(step("wait:Done").unwrap(), Step::Wait { text: "Done".into(), gone: false });
        assert_eq!(
            step("click:12,5").unwrap(),
            Step::Click { target: Target::At { row: 12, col: 5 }, right: false, double: false }
        );
        assert!(step("press:Dwn").unwrap_err().1.contains("Did you mean Down?"));
        assert!(step("Enter").unwrap_err().1.contains("verb:value"));
    }

    #[test]
    fn help_names_every_command_and_fits_on_a_page() {
        for command in ["run", "press", "type", "paste", "click", "drag", "hover", "scroll", "wait", "do", "look", "sizes", "resize", "replay", "list", "stop"] {
            assert!(HELP.lines().any(|l| l.strip_prefix("  ").is_some_and(|l| l.split(' ').next() == Some(command))), "{command}");
        }
        assert!(HELP.lines().all(|l| l.chars().count() <= 80) && HELP.len() < 5000, "{}", HELP.len());
    }

    #[test]
    fn nothing_written_is_ever_dropped() {
        let sort = |command: &str, line: &str| {
            let args = Args::sort(command, line.split(' ').map(String::from).collect());
            args.and_then(|mut a| parse(command, &mut a).map(|_| a.words))
        };
        assert!(sort("type", "ls --full --timeout 5 dir").is_err());
        assert!(sort("type", "ls --full").is_err());
        assert!(sort("click", "Save --dbl").is_err());
        assert!(sort("scroll", "down 1 0,1").unwrap_err().1.contains("at 0,1"));
        assert_eq!(sort("resize", "50x6 99x9").unwrap(), ["99x9"]);
        assert_eq!(sort("look", "junk").unwrap(), ["junk"]);
        assert!(sort("wait", "All done --timeout 5").is_ok());
        assert!(sort("press", "a*0").is_err() && sort("press", "a*600").is_err());
        let mut literal = Args::sort("type", vec!["--full".into(), "--".into(), "--help".into()]).unwrap();
        assert_eq!(literal.text("").unwrap(), "--help");
    }

    #[test]
    fn scroll_takes_amount_and_place() {
        assert_eq!(
            scroll("down 5 at Log lines").unwrap(),
            Step::Scroll { up: false, amount: 5, target: Some(Target::Text { text: "Log lines".into(), nth: None }) }
        );
        assert!(scroll("sideways").is_err());
    }
}
