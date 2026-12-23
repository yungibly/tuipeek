//! One background process per session. It owns the app's terminal, remembers
//! what the agent last saw, and answers one request at a time.

use crate::busy;
use crate::film::{Film, Rolling};
use crate::image::{self, Shot};
use crate::keys;
use crate::screen::{clip, ranges, words, Cell, Found, Mouse, Palette, Region, Restyle, Rgb, Screen, Style};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tui_test::logger::Logger;
use tui_test::{Engine, KeyAction, Operation, OperationResult};

/// Strict: a newer client may ask for something this version does not know.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Request {
    Start { launch: Launch, view: View, film: Option<Film> },
    Do { steps: Vec<Step>, wait: Pace, view: View },
    /// `now` is without waiting for the app to settle.
    Look { now: bool, color: bool, scrollback: bool, rows: Option<(usize, usize)>, image: Option<Picture>, quiet_ms: u64 },
    Sizes { sizes: Vec<(u16, u16)>, show: bool, image: Option<Picture>, quiet_ms: u64 },
    Replay { wait: Pace, view: View },
    /// Film the app while carrying out another request, or as it is.
    Film { film: Film, during: Option<Box<Request>> },
    Status,
    Stop,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Picture {
    pub path: String,
    pub ruler: bool,
}

impl Picture {
    pub fn save(&self, screens: &[(String, Screen)]) -> Result<String, String> {
        let shots: Vec<Shot> = screens.iter().map(|(label, screen)| Shot { label: Some(label.clone()), screen }).collect();
        let options = image::Options { ruler: self.ruler, ..Default::default() };
        let image = image::render(&shots, &options)?;
        std::fs::write(&self.path, &image.png).map_err(|e| format!("could not save {}: {e}", self.path))?;
        let mut out = format!("saved {} ({}x{} pixels)\n", self.path, image.width, image.height);
        for note in &image.notes {
            out.push_str(&format!("note: {note}\n"));
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Launch {
    pub argv: Vec<String>,
    pub cwd: String,
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
    /// Pretend to be a terminal with a light background.
    pub light: bool,
    /// Pretend to have only this many colours; 0 is none, absent is all.
    pub colors: Option<u16>,
    /// How long the first screen must rest to count as settled.
    pub quiet_ms: u64,
}

/// How much an answer shows.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum View {
    /// One line, and whatever is wrong.
    Brief,
    Changes,
    Full,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Pace {
    /// The screen counts as settled after this long without a change.
    pub quiet_ms: u64,
    /// Limit for `wait` steps.
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum Target {
    Text { text: String, nth: Option<usize> },
    At { row: usize, col: usize },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum Step {
    Press(Vec<String>),
    Type(String),
    Paste(String),
    Click { target: Target, right: bool, double: bool },
    /// `hold` keeps the button down at the end, to look at the drag itself.
    Drag { from: Target, to: Target, hold: bool },
    Release,
    Hover(Target),
    Scroll { up: bool, amount: u16, target: Option<Target> },
    Wait { text: String, gone: bool },
    Sleep(u64),
    Resize(u16, u16),
}

impl Step {
    /// Something the user does, as opposed to waiting and window sizes.
    fn is_input(&self) -> bool {
        !matches!(self, Step::Wait { .. } | Step::Sleep(_) | Step::Resize(..))
    }

    pub fn describe(&self) -> String {
        let target = |t: &Target| match t {
            Target::Text { text, .. } => format!("\"{text}\""),
            Target::At { row, col } => format!("{row},{col}"),
        };
        match self {
            Step::Press(keys) => format!("press {}", keys.join(" ")),
            Step::Type(text) => format!("type {:?}", clip(text, 40)),
            Step::Paste(text) => format!("paste {:?}", clip(text, 40)),
            Step::Click { target: t, .. } => format!("click {}", target(t)),
            Step::Drag { from, to, .. } => format!("drag {} to {}", target(from), target(to)),
            Step::Release => "release".into(),
            Step::Hover(t) => format!("hover {}", target(t)),
            Step::Scroll { up, .. } => format!("scroll {}", if *up { "up" } else { "down" }),
            Step::Wait { text, gone } => format!("wait {}{text:?}", if *gone { "until gone " } else { "" }),
            Step::Sleep(ms) => format!("sleep {ms}"),
            Step::Resize(c, r) => format!("resize {c}x{r}"),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub code: i32,
    pub out: String,
}

impl Response {
    fn ok(out: String) -> Self {
        Response { code: 0, out }
    }
    fn fail(out: String) -> Self {
        Response { code: 1, out }
    }
}

/// Put lines back together that the terminal had to break at its right edge.
/// A space right at the edge is not kept there, hence the one column of slack.
fn unwrapped(lines: &[&str], cols: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut joins = None;
    for line in lines {
        let line = line.trim_end();
        let filled = line.chars().count();
        match (joins, out.last_mut()) {
            (Some(gap), Some(last)) => {
                last.push_str(gap);
                last.push_str(line);
            }
            _ => out.push(line.to_string()),
        }
        let border = line.ends_with(|c| ('\u{2500}'..='\u{259f}').contains(&c));
        joins = match filled {
            _ if border || cols < 2 => None,
            n if n >= cols => Some(""),
            n if n + 1 == cols && n > 0 => Some(" "),
            _ => None,
        };
    }
    out
}

/// The same problem, or the same text in other colours, or the same colours on
/// other text.
fn same_problem(a: &str, b: &str) -> bool {
    match (a.split_once(" (#"), b.split_once(" (#")) {
        (Some(a), Some(b)) => a.0 == b.0 || a.1 == b.1,
        _ => a == b,
    }
}

/// The lines in `these` that `those` does not have, or not as often.
fn beyond(these: &[String], those: &[String]) -> Vec<String> {
    let mut left: HashMap<&str, usize> = HashMap::new();
    for line in those {
        *left.entry(line).or_default() += 1;
    }
    let spare = |line: &&String| match left.get_mut(line.as_str()) {
        Some(n) if *n > 0 => {
            *n -= 1;
            false
        }
        _ => true,
    };
    these.iter().filter(spare).cloned().collect()
}

// Mouse codes, as terminals send them.
const LEFT: u8 = 0;
const RIGHT: u8 = 2;
const NO_BUTTON: u8 = 3;
const MOVING: u8 = 32;
const WHEEL_UP: u8 = 64;
const WHEEL_DOWN: u8 = 65;

const DRAG_STEPS: i32 = 8;
const POLL: Duration = Duration::from_millis(10);
/// A press and its release arrive apart, as from a hand; some apps need that.
const CLICK: Duration = Duration::from_millis(40);
/// How long an app may take to show anything before we say nothing changed.
const NO_REACTION: Duration = Duration::from_millis(1000);
/// Shorter in the middle of a sequence, so that `g g` still works as a chord.
const NO_REACTION_BETWEEN: Duration = Duration::from_millis(250);
/// Many apps hold Escape back for up to a second, to tell it from Alt+key.
const NO_REACTION_ESCAPE: Duration = Duration::from_millis(1300);
/// How long the app must be idle as well, and how much extra time a busy one gets.
const BREATH: Duration = Duration::from_millis(30);
const BUSY: Duration = Duration::from_millis(400);
/// How long a screen that just went blank may stay so before we believe it.
const BLANK: Duration = Duration::from_millis(1000);
/// Two looks this far apart that agree are not at a half drawn screen.
const BLINK: Duration = Duration::from_millis(3);
const LONGEST_SETTLE: Duration = Duration::from_millis(3000);
const FIRST_PAINT: Duration = Duration::from_millis(8000);
const UNUSED_LIMIT: Duration = Duration::from_secs(2 * 60 * 60);

struct Settled {
    screen: Screen,
    changed: bool,
    took: Duration,
    /// Rows that never stopped moving (spinners, clocks, progress).
    moving: Vec<usize>,
    /// After a resize: so many rows at the top are earlier output, which the
    /// terminal wrapped anew and the app did not draw again.
    history: usize,
}

struct Server {
    name: String,
    engine: Arc<Engine>,
    /// Who is waiting for the current answer.
    client: Option<UnixStream>,
    /// Why there is no app at all: the last attempt to start it failed.
    down: Option<String>,
    launch: Launch,
    size: (u16, u16),
    seen: Screen,
    /// Where a held mouse button is, as (row, col).
    held: Option<(u16, u16)>,
    /// Every step so far, for `replay`.
    history: Vec<Past>,
    /// Where the last step ended, and when. The app may move on by itself.
    landed: (Screen, Instant),
    /// Lines the app was done with, as the terminal wrapped them on a resize.
    rewrapped: HashSet<String>,
    /// The last input, and the screen just before it.
    input: Option<(String, Screen)>,
    /// The last answer was that nothing changed; a reaction may still come.
    quiet: bool,
    /// Remarks for the current answer.
    notes: Vec<String>,
    /// A film that was asked for, until it is time for it; then the one being made.
    film: Option<Film>,
    rolling: Option<Rolling>,
}

#[derive(Clone)]
struct Past {
    step: Step,
    took: Duration,
    /// The app changed by itself before this step (it was still loading, say):
    /// the screen it had reached by then, and how long that was.
    moved_on: Option<(Screen, Duration)>,
}

/// What the agent's own shell sets but the app's terminal is not. Left in, they
/// make apps draw for another terminal or size, or without colour.
const NOT_OURS: [&str; 24] = [
    "COLUMNS", "LINES", "NO_COLOR", "FORCE_COLOR", "CLICOLOR", "CLICOLOR_FORCE", "COLORFGBG", "CI",
    "CONTINUOUS_INTEGRATION", "TERM_PROGRAM", "TERM_PROGRAM_VERSION", "TERM_FEATURES", "TERMINFO", "TMUX", "TMUX_PANE",
    "STY", "WINDOW", "KITTY_WINDOW_ID", "KITTY_PID", "WEZTERM_PANE", "ITERM_SESSION_ID", "LC_TERMINAL", "WT_SESSION",
    "VTE_VERSION",
];

/// Shared by the threads that answer clients.
struct Shared {
    name: String,
    socket: std::path::PathBuf,
    /// Held by whichever request is being carried out; the others queue.
    server: Mutex<Option<Server>>,
    /// Outside the lock, so that `stop` can interrupt a request in progress.
    engine: Arc<Engine>,
    last_used: Mutex<Instant>,
}

pub fn serve(name: &str, socket: &Path) -> std::io::Result<()> {
    for key in NOT_OURS {
        std::env::remove_var(key);
    }
    let listener = UnixListener::bind(socket)?;
    listener.set_nonblocking(true)?;
    let shared = Arc::new(Shared {
        name: name.into(),
        socket: socket.into(),
        server: Mutex::new(None),
        engine: Arc::new(Engine::new(name.into(), Arc::new(Logger::disabled()), socket.with_extension("cast"))),
        last_used: Mutex::new(Instant::now()),
    });
    loop {
        // Sleeps in the kernel until someone connects.
        let mut ready = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        unsafe { libc::poll(&mut ready, 1, 5_000) };
        match listener.accept() {
            Ok((stream, _)) => {
                let shared = shared.clone();
                std::thread::spawn(move || shared.answer(stream));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                let idle = lock(&shared.last_used).elapsed();
                // Nobody asked for an app: the client that started us is gone.
                let abandoned = idle > Duration::from_secs(20);
                match shared.server.try_lock() {
                    Ok(server) if idle > UNUSED_LIMIT || (server.is_none() && abandoned) => {
                        drop(server);
                        shared.stop();
                        return Ok(());
                    }
                    _ => {}
                }
            }
            // A client that gave up before we got to it is no reason to stop.
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// A panic in one request must not make every later one fail.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Shared {
    fn answer(&self, stream: UnixStream) {
        // These fail if the client only looked whether we are here (macOS).
        if stream.set_nonblocking(false).is_err() || stream.set_read_timeout(Some(Duration::from_secs(5))).is_err() {
            return;
        }
        let mut line = String::new();
        if BufReader::new(&stream).read_line(&mut line).is_err() || line.is_empty() {
            return;
        }
        let request: Request = match serde_json::from_str(&line) {
            Ok(request) => request,
            Err(e) => {
                let _ = reply(&stream, &Response::fail(format!(
                    "this session was started by another version of tuipeek ({e}). `tuipeek stop`, then `tuipeek run` again.\n"
                )));
                return;
            }
        };
        if matches!(request, Request::Status) {
            let out = match self.server.try_lock() {
                Ok(server) => match server.as_ref().map(Server::capture) {
                    Some(Ok(Screen { exited: Some(code), .. })) => format!("exited with code {code}"),
                    Some(Ok(_)) => "running".into(),
                    Some(Err(_)) => "not running".into(),
                    None => "starting".into(),
                },
                Err(_) => "busy".into(),
            };
            let _ = reply(&stream, &Response::ok(out));
            return;
        }
        if matches!(request, Request::Stop) {
            self.stop();
            let _ = reply(&stream, &Response::ok(format!("stopped {}\n", self.name)));
            std::process::exit(0);
        }
        let mut slot = lock(&self.server);
        if hung_up(&stream) {
            return;
        }
        let response = match (request, slot.as_mut()) {
            (Request::Start { .. }, Some(_)) => Response::fail("an app is already running here\n".into()),
            (Request::Start { launch, view, film }, None) => match Server::start(&self.name, self.engine.clone(), launch, view, film) {
                Ok((server, response)) => {
                    *slot = Some(server);
                    response
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&self.socket);
                    let _ = reply(&stream, &Response { code: 2, out: format!("{e}\n") });
                    std::process::exit(0);
                }
            },
            (request, Some(server)) => {
                server.client = stream.try_clone().ok();
                let response = server.handle(request);
                server.client = None;
                response
            }
            (_, None) => Response { code: 3, out: "no app is running in this session\n".into() },
        };
        *lock(&self.last_used) = Instant::now();
        drop(slot);
        let _ = reply(&stream, &response);
    }

    /// End the app, even in the middle of a wait or a write it is not reading.
    fn stop(&self) {
        // First, so that a new session of this name can never lose its socket.
        let _ = std::fs::remove_file(&self.socket);
        self.engine.interrupt();
        let engine = self.engine.clone();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = engine.execute(Operation::Close);
            let _ = done.send(());
        });
        let _ = finished.recv_timeout(Duration::from_secs(3));
    }
}

/// Whether the client went away (it was killed, or its own time limit passed).
fn hung_up(stream: &UnixStream) -> bool {
    let mut byte = 0u8;
    let flags = libc::MSG_PEEK | libc::MSG_DONTWAIT;
    unsafe { libc::recv(stream.as_raw_fd(), (&mut byte as *mut u8).cast(), 1, flags) == 0 }
}

fn reply(mut stream: &UnixStream, response: &Response) -> std::io::Result<()> {
    stream.write_all(serde_json::to_string(response)?.as_bytes())
}

impl Server {
    fn start(name: &str, engine: Arc<Engine>, launch: Launch, view: View, film: Option<Film>) -> Result<(Server, Response), String> {
        let filmed = film.is_some();
        let mut server = Server {
            name: name.into(),
            engine,
            client: None,
            down: None,
            size: (launch.cols, launch.rows),
            launch,
            seen: Screen::default(),
            held: None,
            history: Vec::new(),
            landed: (Screen::default(), Instant::now()),
            rewrapped: HashSet::new(),
            input: None,
            quiet: false,
            notes: Vec::new(),
            film,
            rolling: None,
        };
        server.spawn()?;
        server.roll(" of the start");
        let settled = server.first_paint()?;
        server.landed = (settled.screen.clone(), Instant::now());
        let out = server.report(&settled, view, &[]);
        let mut response = Response { code: crashed(&settled.screen), out };
        if filmed {
            server.develop(&mut response);
        }
        Ok((server, response))
    }

    fn spawn(&mut self) -> Result<(), String> {
        self.held = None;
        self.rewrapped.clear();
        self.down = self.try_spawn().err();
        self.down.clone().map_or(Ok(()), Err)
    }

    fn try_spawn(&self) -> Result<(), String> {
        // Paths like ./app and .venv/bin/python are relative to where the app
        // runs, as in a shell. The library would only search PATH for them.
        let mut program = self.launch.argv[0].clone();
        if program.contains('/') {
            program = Path::new(&self.launch.cwd).join(&program).display().to_string();
        }
        let mut env = vec![("COLORTERM".to_string(), "truecolor".to_string())];
        let locale = |k: &str| std::env::var(k).is_ok_and(|v| !v.is_empty());
        if !["LC_ALL", "LC_CTYPE", "LANG"].iter().any(|k| locale(k)) {
            // Containers often have none, and then apps garble anything but ASCII.
            env.push(("LANG".to_string(), "C.UTF-8".to_string()));
        }
        if self.launch.light {
            // For apps that read this instead of asking the terminal.
            env.push(("COLORFGBG".to_string(), "0;15".to_string()));
        }
        env.extend(self.launch.env.clone());
        self.engine
            .execute(Operation::Run(tui_test::RunOptions {
                backend: tui_test::Backend::Alacritty,
                program,
                args: self.launch.argv[1..].to_vec(),
                profile: profile(&Self::palette_base(self.launch.light)),
                cols: self.size.0,
                rows: self.size.1,
                cwd: Some(self.launch.cwd.clone()),
                env,
                wait_ready: None,
                restart: true,
                timeouts: Default::default(),
                recording: Default::default(),
                style: Default::default(),
            }))
            .map(|_| ())
            .map_err(|e| {
                let why = e.to_string();
                // The library lists every PATH entry; the first line says it all.
                let why = if why.contains("No viable candidates") { "not found on PATH" } else { why.as_str() };
                format!("could not start {:?}: {why}", self.launch.argv[0])
            })
    }

    /// The screen right now. Fails if there is no terminal to look at, which
    /// must never pass for an empty screen.
    fn capture(&self) -> Result<Screen, String> {
        if let Some(why) = &self.down {
            return Err(format!("the app is not running: {why}\nFix that, then `tuipeek replay`."));
        }
        Self::read(&self.engine, self.launch.light)
    }

    /// The screen at this very moment, but not one that is only half drawn.
    fn glimpse(engine: &Engine, light: bool) -> Result<Screen, String> {
        let mut last = Self::read(engine, light)?;
        for _ in 0..5 {
            std::thread::sleep(BLINK);
            let screen = Self::read(engine, light)?;
            if screen.same_as(&last) {
                break;
            }
            last = screen;
        }
        Ok(last)
    }

    fn read(engine: &Engine, light: bool) -> Result<Screen, String> {
        let broken = |e: String| {
            format!("lost sight of the app, the terminal emulator stopped: {e}\n`tuipeek replay` starts it again.")
        };
        let state = match engine.execute(Operation::State) {
            Ok(OperationResult::State(state)) => state,
            Ok(_) => return Err(broken("unexpected answer".into())),
            Err(e) => return Err(broken(e.to_string())),
        };
        let (cols, rows) = (state.cols, state.rows);
        let cells = match engine.execute(Operation::Cells { x: 0, y: 0, w: cols, h: rows }) {
            Ok(OperationResult::Cells(cells)) => cells,
            Ok(_) => return Err(broken("unexpected answer".into())),
            Err(e) => return Err(broken(e.to_string())),
        };
        let blank = Cell { ch: " ".into(), style: Style::default() };
        let mut grid = vec![blank; cols as usize * rows as usize];
        for c in cells {
            if let Some(slot) = grid.get_mut(c.y as usize * cols as usize + c.x as usize) {
                // Apps move the cursor with tabs, and the emulator keeps the tab in
                // the cell. One cell must stay one column.
                let hidden = c.invisible || c.char.starts_with(|x: char| x.is_control());
                let ch = if hidden { " ".into() } else { c.char };
                let style = Style {
                        fg: c.fg,
                        bg: c.bg,
                        bold: c.bold,
                        dim: c.dim,
                        italic: c.italic,
                        underline: c.underline,
                        strike: c.strike,
                        inverse: c.inverse,
                };
                *slot = Cell { style: if ch == " " { style.on_blank() } else { style }, ch };
            }
        }
        let mode = |name: &str| state.modes.get(name).copied().unwrap_or(false);
        let mut left_on = Vec::new();
        if mode("alternate_screen") {
            left_on.push("still on the alternate screen".to_string());
        }
        if !state.cursor.visible {
            left_on.push("cursor still hidden".into());
        }
        if state.mouse_mode != "none" {
            left_on.push("mouse reporting still on".into());
        }
        if mode("bracketed_paste") {
            left_on.push("bracketed paste still on".into());
        }
        if mode("focus_events") {
            left_on.push("focus reporting still on".into());
        }
        if state.exited.is_some() && engine.frame().is_some_and(|f| !f.keyboard_mode.is_empty()) {
            left_on.push("kitty keyboard mode still on".into());
        }
        if state.exited.is_some() && tty_is_raw() {
            left_on.push("still in raw mode (typing would not show)".into());
        }
        Ok(Screen {
            cols: cols as usize,
            rows: rows as usize,
            cells: grid,
            cursor: state.cursor.visible.then_some((state.cursor.y as usize, state.cursor.x as usize)),
            title: state.title.clone(),
            exited: state.exited,
            signal: state.exit_signal.clone(),
            mouse: match state.mouse_mode.as_str() {
                "none" => Mouse::Off,
                "click" => Mouse::Clicks,
                "drag" => Mouse::Drags,
                _ => Mouse::Motion,
            },
            paste: mode("bracketed_paste"),
            alternate: mode("alternate_screen"),
            left_on,
            palette: Self::palette(&state.colors, light),
        })
    }

    fn palette_base(light: bool) -> Palette {
        if light { Palette::light() } else { Palette::default() }
    }

    fn palette(colors: &tui_test::TerminalColors, light: bool) -> Palette {
        let read = |hex: &str| -> Option<Rgb> {
            let n = u32::from_str_radix(hex.strip_prefix('#')?, 16).ok()?;
            Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
        };
        let base = Self::palette_base(light);
        Palette {
            fg: read(&colors.foreground).unwrap_or(base.fg),
            bg: read(&colors.background).unwrap_or(base.bg),
            cursor: read(&colors.cursor).unwrap_or(base.cursor),
            changed: colors.palette.iter().filter_map(|(i, hex)| Some((*i, read(hex)?))).collect(),
            ansi: base.ansi,
        }
    }

    /// Wait until the app has reacted and stopped drawing. Never sleeps longer
    /// than it has to, and gives up on rows that animate forever.
    fn settle(&self, before: &Screen, reaction: Duration, quiet: Duration) -> Result<Settled, String> {
        let start = Instant::now();
        let mut last = before.clone();
        let mut changed_at: Option<Instant> = None;
        let mut log: Vec<(Instant, Vec<usize>)> = Vec::new();
        let mut family: Option<Vec<u32>> = None;
        let mut busy_at = start;
        loop {
            let screen = self.capture()?;
            let now = Instant::now();
            if changed_at.is_some() {
                let app = || self.engine.status().shell_pid.map(busy::family).unwrap_or_default();
                if busy::working(family.get_or_insert_with(app)) {
                    busy_at = now;
                }
            }
            if !screen.same_as(&last) {
                let rows = screen.changed_rows(&last).unwrap_or_else(|| (0..screen.rows).collect());
                log.push((now, rows));
                changed_at = Some(now);
                last = screen;
            }
            let done = |moving: Vec<usize>| Settled {
                changed: changed_at.is_some(),
                took: changed_at.map_or(start.elapsed(), |t| t - start),
                moving,
                screen: last.clone(),
                history: 0,
            };
            match changed_at {
                None if start.elapsed() >= reaction => return Ok(done(Vec::new())),
                // An app that blanks the screen is about to draw or to quit.
                Some(at) if last.is_blank() && !before.is_blank() && last.exited.is_none() && now - at < BLANK => {}
                // Resting, but only to work out what to draw next.
                Some(at) if now - busy_at < BREATH && now - at < quiet + BUSY => {}
                Some(at) if now - at >= quiet => return Ok(done(Vec::new())),
                _ => {}
            }
            // Something keeps moving. If it is only a row or two, everything
            // else has settled and waiting longer tells us nothing.
            if changed_at.is_some() && start.elapsed() > (quiet * 5).max(Duration::from_millis(400)) {
                let window = quiet * 4;
                let mut times: HashMap<usize, usize> = HashMap::new();
                for (_, rows) in log.iter().filter(|(t, _)| now - *t <= window) {
                    for r in rows {
                        *times.entry(*r).or_default() += 1;
                    }
                }
                let mut moving: Vec<usize> = times.keys().copied().collect();
                moving.sort_unstable();
                let animated = matches!(moving.len(), 1 | 2) && times.values().all(|n| *n >= 3);
                if animated || start.elapsed() > LONGEST_SETTLE {
                    return Ok(done(moving));
                }
            }
            std::thread::sleep(POLL);
        }
    }

    /// Apps often blank the screen, then draw: wait for something to look at.
    fn first_paint(&self) -> Result<Settled, String> {
        let start = Instant::now();
        let blank = self.capture()?;
        let quiet = Duration::from_millis(self.launch.quiet_ms);
        loop {
            let settled = self.settle(&blank, Duration::from_millis(300), quiet)?;
            if !settled.screen.is_blank() || settled.screen.exited.is_some() || start.elapsed() > FIRST_PAINT {
                return Ok(Settled { took: start.elapsed(), ..settled });
            }
        }
    }

    fn handle(&mut self, request: Request) -> Response {
        self.notes.clear();
        self.try_handle(request).unwrap_or_else(|why| Response::fail(format!("{why}\n")))
    }

    fn try_handle(&mut self, request: Request) -> Result<Response, String> {
        match request {
            Request::Do { steps, wait, view } => self.act(steps, wait, view),
            Request::Look { now, color, scrollback, rows, image, quiet_ms } => {
                let settled = if now {
                    self.capture()?;
                    let screen = Self::glimpse(&self.engine, self.launch.light)?;
                    Settled { screen, changed: false, took: Duration::ZERO, moving: Vec::new(), history: 0 }
                } else {
                    self.settle(&self.seen, Duration::ZERO, Duration::from_millis(quiet_ms))?
                };
                self.look(settled, color, scrollback, rows, image)
            }
            Request::Sizes { sizes, show, image, quiet_ms } => self.sizes(&sizes, show, image, Duration::from_millis(quiet_ms)),
            Request::Replay { wait, view } => self.replay(wait, view),
            Request::Film { film, during } => {
                if during.is_none() {
                    self.capture()?;
                }
                self.film = Some(film);
                let mut response = match during {
                    Some(request) => self.handle(*request),
                    None => {
                        self.roll("");
                        Response::ok(String::new())
                    }
                };
                self.develop(&mut response);
                Ok(response)
            }
            Request::Start { .. } | Request::Status | Request::Stop => unreachable!("handled by answer"),
        }
    }

    /// Start the film, if one was asked for: what it is about comes next.
    fn roll(&mut self, subject: &str) {
        if let Some(film) = self.film.take() {
            let (engine, light) = (self.engine.clone(), self.launch.light);
            self.rolling = Some(film.roll(subject, move || Self::glimpse(&engine, light)));
        }
    }

    fn develop(&mut self, response: &mut Response) {
        self.film = None;
        let film = match self.rolling.take() {
            Some(rolling) => rolling.finish(|| self.client.as_ref().is_some_and(hung_up)),
            None => Err("no film was made".into()),
        };
        match film {
            Ok(film) => response.out.push_str(&film),
            Err(why) => {
                response.code = response.code.max(1);
                response.out.push_str(&format!("{why}\n"));
            }
        }
    }

    fn act(&mut self, steps: Vec<Step>, pace: Pace, view: View) -> Result<Response, String> {
        let quiet = Duration::from_millis(pace.quiet_ms);
        // Keys are pressed one at a time, as a person would, so that each one
        // can be seen to work or not.
        let steps: Vec<Step> = steps
            .into_iter()
            .flat_map(|step| match step {
                Step::Press(keys) => keys.into_iter().map(|k| Step::Press(vec![k])).collect(),
                other => vec![other],
            })
            .collect();
        let mut settled: Option<Settled> = None;
        let mut ignored: Vec<String> = Vec::new();
        let mut unanswered = false;
        let count = steps.len();
        let cue = steps.iter().rposition(Step::is_input).unwrap_or(0);
        let known = if count > 1 { self.problems(&self.seen) } else { Vec::new() };
        let mut passing: Vec<(String, String)> = Vec::new();
        for (i, step) in steps.into_iter().enumerate() {
            let before = self.capture()?;
            if let Some(code) = before.exited {
                let seen = self.seen.exited.is_some();
                let out = format!(
                    "cannot {}: the app has exited (code {code}). Start it again with `tuipeek replay` or `tuipeek run`.\n{}",
                    step.describe(),
                    if seen { String::new() } else { self.exit_text(&before) }
                );
                self.seen = before;
                return Ok(Response::fail(out));
            }
            if i == 0 && self.quiet {
                if let Some(rows) = before.changed_rows(&self.seen).filter(|rows| !rows.is_empty()) {
                    self.notes.push(format!(
                        "{} changed before this command, probably a late reaction to the one before it",
                        ranges(&rows)
                    ));
                }
            }
            let waiting = matches!(step, Step::Wait { .. });
            let input = step.is_input();
            if unanswered && !before.same_as(&self.landed.0) {
                ignored.pop(); // It did react, only later.
                unanswered = false;
            }
            let moved_on = (!before.reads_like(&self.landed.0)).then(|| (before.clone(), self.landed.1.elapsed()));
            if input {
                self.input = Some((step.describe(), before.clone()));
            }
            if i == cue {
                self.roll(&format!(" of `{}`", step.describe()));
            }
            let began = Instant::now();
            match self.perform(&step, &before, pace) {
                Ok(screen) => {
                    let now = match screen {
                        Some(s) => s,
                        None => self.settle(&before, reaction(&step, i + 1 == count), quiet)?,
                    };
                    if waiting && unanswered && !now.screen.same_as(&before) {
                        ignored.pop();
                        unanswered = false;
                    }
                    if count > 1 && input {
                        unanswered = !now.changed;
                        if unanswered {
                            ignored.push(step.describe());
                        }
                    }
                    if i + 1 < count && now.screen.exited.is_none() {
                        for p in self.problems(&now.screen) {
                            if !known.iter().chain(passing.iter().map(|(_, p)| p)).any(|k| same_problem(k, &p)) {
                                passing.push((step.describe(), p));
                            }
                        }
                    }
                    self.landed = (now.screen.clone(), Instant::now());
                    self.history.push(Past { step, took: began.elapsed(), moved_on });
                    settled = Some(now);
                }
                Err(why) => {
                    if input {
                        self.rolling = None; // Of what?
                    }
                    let place = if count > 1 { format!("step {} of {count}, ", i + 1) } else { String::new() };
                    let now = self.settle(&before, Duration::ZERO, quiet)?;
                    let view = self.report(&now, view, &[]);
                    return Ok(Response::fail(format!("FAILED {place}{}: {why}\n{view}", step.describe())));
                }
            }
        }
        Ok(match settled {
            Some(settled) => {
                if !ignored.is_empty() {
                    self.notes.push(format!("no visible reaction to: {}", ignored.join(", ")));
                }
                let last = self.problems(&settled.screen);
                passing.retain(|(_, p)| !last.iter().any(|l| same_problem(l, p)));
                for (step, p) in passing.iter().take(6) {
                    self.notes.push(format!("problem on the way, after {step}: {p}"));
                }
                let mut out = self.report(&settled, view, &[]);
                for note in self.notes.drain(..) {
                    out.push_str(&format!("note: {note}\n"));
                }
                Response { code: crashed(&settled.screen), out }
            }
            None => Response { code: 2, out: "nothing to do\n".into() },
        })
    }

    /// Report one mouse event in the format the app asked for. Old curses
    /// versions, such as the one macOS comes with, know only the first.
    fn mouse(&self, code: u8, release: bool, row: u16, col: u16) -> Result<(), String> {
        let modern = self.engine.monitor_mouse_size().is_some();
        let bytes = if modern {
            format!("\x1b[<{code};{};{}{}", col + 1, row + 1, if release { 'm' } else { 'M' }).into_bytes()
        } else {
            // One byte each, which is why this format ends at column 222.
            let place = |n: u16| u8::try_from(n + 33).map_err(|_| {
                "the app asked for the old mouse format, which cannot say anything beyond row or column 222; \
                 it should also turn on mode 1006".to_string()
            });
            vec![0x1b, b'[', b'M', 32 + if release { NO_BUTTON } else { code }, place(col)?, place(row)?]
        };
        self.engine.write_monitor_input_raw(&bytes).map_err(|e| e.to_string())
    }

    /// Carry out one step. Waiting steps return the screen they ended on.
    fn perform(&mut self, step: &Step, now: &Screen, pace: Pace) -> Result<Option<Settled>, String> {
        let run = |op: Operation| self.engine.execute(op).map(|_| ()).map_err(|e| e.to_string());
        let write = |data: String| run(Operation::Write { data });
        let quiet = Duration::from_millis(pace.quiet_ms);
        match step {
            Step::Press(names) => {
                let mut keys = Vec::new();
                for name in names {
                    let (key, times) = match name.rsplit_once('*') {
                        Some((key, n)) if !key.is_empty() => match n.parse::<usize>() {
                            Ok(n) if (1..=500).contains(&n) => (key, n),
                            _ => (name.as_str(), 1),
                        },
                        _ => (name.as_str(), 1),
                    };
                    keys.extend(std::iter::repeat_n(keys::normalize(key)?, times));
                }
                let last = keys.len().saturating_sub(1);
                for (i, key) in keys.into_iter().enumerate() {
                    let escape = key == "Escape";
                    run(Operation::Key { keys: vec![key], action: KeyAction::Press })?;
                    if i < last {
                        // Sent together, Escape then x would arrive as Alt+x.
                        std::thread::sleep(Duration::from_millis(if escape { 120 } else { 8 }));
                    }
                }
            }
            Step::Type(text) => {
                // One key at a time. In one piece it would look like a paste.
                let gap = Duration::from_millis(if text.chars().count() > 100 { 1 } else { 5 });
                let mut rest = text.as_str();
                while let Some(first) = rest.chars().next() {
                    let plain = |c: char| c.is_ascii();
                    let end = if plain(first) { 1 } else { rest.find(plain).unwrap_or(rest.len()) };
                    let (key, after) = rest.split_at(end);
                    write(if key == "\n" { "\r".into() } else { key.into() })?;
                    rest = after;
                    if !rest.is_empty() {
                        std::thread::sleep(gap);
                    }
                }
            }
            Step::Paste(text) => {
                let text = text.replace('\n', "\r");
                write(if now.paste { format!("\x1b[200~{text}\x1b[201~") } else { text })?;
            }
            Step::Click { target, right, double } => {
                let (row, col) = self.point(target, now)?;
                let button = if *right { RIGHT } else { LEFT };
                for i in 0..if *double { 4 } else { 2 } {
                    if i > 0 {
                        std::thread::sleep(CLICK);
                    }
                    self.mouse(button, i % 2 == 1, row, col)?;
                }
            }
            Step::Drag { from, to, hold } => {
                let (r1, c1) = self.point(from, now)?;
                let (r2, c2) = self.point(to, now)?;
                self.mouse(LEFT, false, r1, c1)?;
                // Apps act on the pointer travelling, not on it jumping.
                let along = |a: u16, b: u16, i: i32| (a as i32 + (b as i32 - a as i32) * i / DRAG_STEPS) as u16;
                // To an app that asked for clicks only, a terminal reports none of it.
                for i in 1..=if now.mouse >= Mouse::Drags { DRAG_STEPS } else { 0 } {
                    std::thread::sleep(Duration::from_millis(12));
                    self.mouse(LEFT + MOVING, false, along(r1, r2, i), along(c1, c2, i))?;
                }
                if !hold {
                    std::thread::sleep(Duration::from_millis(12));
                    self.mouse(LEFT, true, r2, c2)?;
                }
                self.held = hold.then_some((r2, c2));
            }
            Step::Release => {
                let (row, col) = self.held.take().ok_or("the button is not held; use `drag --hold` first")?;
                self.mouse(LEFT, true, row, col)?;
            }
            Step::Hover(target) => {
                let (row, col) = self.point(target, now)?;
                match self.held {
                    Some(_) => {
                        self.held = Some((row, col));
                        self.mouse(LEFT + MOVING, false, row, col)?;
                    }
                    None if now.mouse < Mouse::Motion => {
                        return Err("the app has not asked for pointer movement (mode 1003), so it would never see this".into());
                    }
                    None => self.mouse(NO_BUTTON + MOVING, false, row, col)?,
                }
            }
            Step::Scroll { up, amount, target } => {
                let centre = Target::At { row: now.rows / 2, col: now.cols / 2 };
                let (row, col) = self.point(target.as_ref().unwrap_or(&centre), now)?;
                for _ in 0..(*amount).max(1) {
                    self.mouse(if *up { WHEEL_UP } else { WHEEL_DOWN }, false, row, col)?;
                }
            }
            Step::Sleep(ms) => {
                std::thread::sleep(Duration::from_millis(*ms));
                return self.settle(&self.seen, Duration::ZERO, quiet).map(Some);
            }
            Step::Resize(cols, rows) => return self.resize_to(*cols, *rows, quiet).map(Some),
            Step::Wait { text, gone } => return self.wait(text, *gone, now, pace).map(Some),
        }
        Ok(None)
    }

    fn wait(&mut self, text: &str, gone: bool, before: &Screen, pace: Pace) -> Result<Settled, String> {
        let start = Instant::now();
        let limit = Duration::from_millis(pace.timeout_ms);
        let met = |screen: &Screen| screen.find(text).is_empty() == gone;
        // Already so before the last input, on the very same lines? Then it says
        // nothing about that input: give the app time to come up with news.
        let input = self.input.clone();
        let old = |screen: &Screen| {
            input.as_ref().is_some_and(|(_, then)| {
                met(then) && screen.find(text).iter().all(|f| f.row < then.rows && screen.row_text(f.row) == then.row_text(f.row))
            })
        };
        let mut news = false;
        loop {
            let screen = self.capture()?;
            news |= !met(&screen) || !old(&screen);
            if met(&screen) && (news || start.elapsed() >= NO_REACTION.min(limit)) {
                let took = start.elapsed();
                if let Some((input, _)) = input.as_ref().filter(|_| !news) {
                    self.notes.push(if gone {
                        format!("{text:?} was not there before `{input}` either, so this may be too early")
                    } else {
                        format!("{text:?} was already there before `{input}`, so this may be the old one")
                    });
                }
                let settled = self.settle(&screen, Duration::ZERO, Duration::from_millis(pace.quiet_ms))?;
                return Ok(Settled { took, changed: true, ..settled });
            }
            if let Some(code) = screen.exited {
                return Err(format!("the app exited (code {code}) first"));
            }
            if self.client.as_ref().is_some_and(hung_up) {
                return Err("the command that asked for this is gone".into());
            }
            if start.elapsed() >= limit {
                let mut why = format!("gave up after {}", human(start.elapsed()));
                if !gone {
                    if let Some((row, near)) = screen.nearest(text) {
                        why.push_str(&format!("; closest text is {near:?} on row {row}"));
                    }
                }
                if screen.same_as(before) {
                    why.push_str("; the screen did not change at all while waiting");
                }
                return Err(why);
            }
            std::thread::sleep(POLL);
        }
    }

    fn point(&self, target: &Target, screen: &Screen) -> Result<(u16, u16), String> {
        if screen.mouse == Mouse::Off {
            return Err("the app has not turned on mouse reporting, so it would never see this".into());
        }
        let at = |f: &Found| (f.row as u16, (f.col + f.width / 2) as u16);
        match target {
            Target::At { row, col } if *row < screen.rows && *col < screen.cols => Ok((*row as u16, *col as u16)),
            Target::At { .. } => Err(format!(
                "outside the {}x{} screen (positions are row,col starting at 0)",
                screen.cols, screen.rows
            )),
            Target::Text { text, nth } => {
                let found = screen.find(text);
                match (found.as_slice(), nth) {
                    ([], _) => Err(match screen.nearest(text) {
                        Some((row, near)) => format!("no such text on screen; closest is {near:?} on row {row}"),
                        None => "no such text on screen".into(),
                    }),
                    (all, Some(n)) => all.get(*n).map(at).ok_or_else(|| {
                        format!("only {} match(es); --nth counts from 0", all.len())
                    }),
                    ([one], None) => Ok(at(one)),
                    (all, None) => {
                        let list: Vec<String> = all
                            .iter()
                            .take(8)
                            .enumerate()
                            .map(|(i, f)| format!("  --nth {i}  at {},{}  {}", f.row, f.col, clip(&words(&screen.row_text(f.row)), 60)))
                            .collect();
                        Err(format!("{} matches; choose one:\n{}", all.len(), list.join("\n")))
                    }
                }
            }
        }
    }

    fn look(&mut self, settled: Settled, color: bool, scrollback: bool, rows: Option<(usize, usize)>, image: Option<Picture>) -> Result<Response, String> {
        if let Some(picture) = image {
            let mut out = String::new();
            if let Some(code) = settled.screen.exited {
                out.push_str(&format!("note: the app has exited (code {code}); this is what it left behind\n"));
            }
            let label = format!("{}x{}", settled.screen.cols, settled.screen.rows);
            out.push_str(&picture.save(&[(label, settled.screen)])?);
            return Ok(Response::ok(out));
        }
        if scrollback {
            return match self.engine.execute(Operation::Text { full: true }) {
                Ok(OperationResult::Text(text)) => Ok(Response::ok(format!("{}\n", text.trim_end()))),
                Ok(_) => Err("no text".into()),
                Err(e) => Err(e.to_string()),
            };
        }
        let last = settled.screen.rows;
        if let Some((from, to)) = rows.filter(|(a, b)| *a >= last || a > b) {
            return Err(format!("no rows {from}-{to}: the screen has rows 0-{}", last.saturating_sub(1)));
        }
        let shown = rows.map_or(0..last, |(a, b)| a..(b + 1).min(last));
        let mut extra = Vec::new();
        if color {
            extra.push(format!("styles, left to right (whatever is not listed is {}):", settled.screen.base().describe(&Style::default())));
            if rows.is_none() {
                extra.extend(settled.screen.frames().into_iter().map(|f| format!("  {f}")));
            }
            for r in shown.clone() {
                let runs = settled.screen.runs(r);
                if !runs.is_empty() {
                    let list: Vec<String> = runs.iter().map(|(t, s)| format!("{t} {s}")).collect();
                    extra.push(format!("{r:>3}  {}", list.join(" | ")));
                }
            }
        }
        if rows.is_some() {
            extra.push(String::new());
            return Ok(Response::ok(settled.screen.numbered(shown, &[]) + &extra.join("\n")));
        }
        Ok(Response::ok(self.report(&settled, View::Full, &extra)))
    }

    /// The app died while its terminal was being resized: say so, and bring it
    /// back to where it was so that the other sizes still get their turn.
    fn revive(&mut self, screen: &Screen, original: (u16, u16)) -> Result<String, String> {
        let (cols, rows) = (screen.cols, screen.rows);
        let code = screen.exited.unwrap_or_default();
        let mut out = format!("{cols}x{rows}: THE APP EXITED (code {code})\n{}", self.exit_text(screen));
        match self.restart(original, Pace { quiet_ms: 120, timeout_ms: 10_000 }) {
            Ok((_, notes)) if notes.is_empty() => out.push_str("(restarted and brought back to the same place)\n"),
            Ok((_, notes)) => {
                out.push_str("(restarted, but it may not be in the same place)\n");
                for note in notes {
                    out.push_str(&format!("  {note}\n"));
                }
            }
            Err(e) => return Err(format!("{out}could not restart it: {e}")),
        }
        Ok(out)
    }

    fn sizes(&mut self, sizes: &[(u16, u16)], show: bool, image: Option<Picture>, quiet: Duration) -> Result<Response, String> {
        let original = self.size;
        let before = self.settle(&self.seen, Duration::ZERO, quiet)?;
        if before.screen.exited.is_some() {
            return Err("the app has exited; start it again with `tuipeek replay`".into());
        }
        let printed = self.printed();
        let mut moving = before.moving;
        let mut drawn = before.screen.extent();
        let mut out = String::new();
        let mut shots = Vec::new();
        let mut bad = false;
        for &(cols, rows) in sizes {
            let settled = self.resize_to(cols, rows, quiet).map_err(|e| format!("{out}{cols}x{rows}: {e}"))?;
            let screen = settled.screen;
            if image.is_some() {
                shots.push((format!("{cols}x{rows}"), screen.clone()));
            }
            if screen.exited.is_some() {
                bad = true;
                let revived = self.revive(&screen, original).map_err(|e| format!("{out}{e}"))?;
                out.push_str(&revived);
                continue;
            }
            let mut notes = Vec::new();
            if screen.is_blank() {
                notes.push("the screen is blank".to_string());
            }
            let (w, h) = screen.extent();
            let cut = drawn.0 > cols as usize || drawn.1 > rows as usize;
            // Ordinary output is wrapped by the terminal, never cut.
            if !settled.changed && cut && screen.alternate {
                notes.push("the app did not adapt to this size: part of it is cut off".to_string());
            }
            drawn = (w, h);
            notes.extend(self.problems(&screen));
            bad |= !notes.is_empty();
            let used = if settled.history > 0 {
                format!("  ({}: earlier output, not checked)", ranges(&(0..settled.history).collect::<Vec<_>>()))
            } else if (w, h) == (cols as usize, rows as usize) || !screen.alternate {
                String::new()
            } else {
                format!("  (draws on {w}x{h} of it)")
            };
            if notes.is_empty() {
                out.push_str(&format!("{cols}x{rows}: ok{used}\n"));
            } else {
                out.push_str(&format!("{cols}x{rows}:{used}\n  - {}\n", notes.join("\n  - ")));
            }
            if show {
                out.push_str(&screen.numbered(0..screen.rows, &[]));
            }
        }
        let back = self.resize_to(original.0, original.1, quiet).map_err(|e| format!("{out}{e}"))?;
        moving.extend(back.moving);
        let (cols, rows) = original;
        if back.screen.exited.is_some() {
            bad = true;
            out.push_str("on the way back:\n");
            let revived = self.revive(&back.screen, original).map_err(|e| format!("{out}{e}"))?;
            out.push_str(&revived);
        } else {
            let differ: Vec<usize> = back
                .screen
                .changed_rows(&before.screen)
                .unwrap_or_default()
                .into_iter()
                .filter(|r| !moving.contains(r))
                .collect();
            out.push_str(&if differ.is_empty() {
                format!("back at {cols}x{rows}: same as before\n")
            } else if !back.screen.alternate {
                self.leftovers(&printed, &moving, &before.screen, &back.screen)
            } else {
                format!(
                    "back at {cols}x{rows}: {} not the same as before (scrolled, a clock, leftovers, or state lost on resize?)\n",
                    ranges(&differ)
                )
            });
        }
        self.seen = self.capture()?;
        if let Some(picture) = image {
            out.push_str(&picture.save(&shots)?);
        }
        Ok(Response { code: i32::from(bad), out })
    }

    /// Everything printed so far, scrolled away or not, without empty lines.
    fn printed(&self) -> Vec<String> {
        match self.engine.execute(Operation::Text { full: true }) {
            Ok(OperationResult::Text(text)) => {
                text.lines().map(|l| l.trim_end().to_string()).filter(|l| !l.is_empty()).collect()
            }
            _ => Vec::new(),
        }
    }

    /// An app without a screen of its own is back at its first size. Rows have
    /// moved, which is fine. Lines that were not there before are not: usually
    /// the app erased fewer rows than its old output took up once wrapped.
    fn leftovers(&self, old: &[String], moving: &[usize], before: &Screen, now: &Screen) -> String {
        let lively: Vec<String> = [before, now].iter().flat_map(|s| moving.iter().map(|r| s.row_text(*r).trim_end().to_string())).collect();
        let new = self.printed();
        let differ = |a: &[String], b: &[String]| -> Vec<String> {
            beyond(a, b).into_iter().filter(|l| !lively.contains(l)).collect()
        };
        let sample = |lines: &[String]| {
            let mut shown: Vec<String> = lines.iter().map(|l| words(l)).filter(|l| !l.is_empty()).collect();
            shown.sort();
            shown.dedup();
            if shown.is_empty() {
                return "only borders".to_string();
            }
            shown.iter().take(3).map(|l| format!("{:?}", clip(l, 40))).collect::<Vec<_>>().join(", ")
        };
        let (extra, gone) = (differ(&new, old), differ(old, &new));
        let mut out = format!("back at {}x{}: ", now.cols, now.rows);
        if extra.is_empty() && gone.is_empty() {
            return out + "same as before, only scrolled\n";
        }
        if !extra.is_empty() {
            out.push_str(&format!(
                "resizing left {} stray line{} above the app, which the user sees: {}\n",
                extra.len(), if extra.len() == 1 { "" } else { "s" }, sample(&extra)
            ));
        }
        if !gone.is_empty() {
            let start = if extra.is_empty() { "" } else { "  and " };
            out.push_str(&format!(
                "{start}{} line{} from before {} gone: {}\n",
                gone.len(), if gone.len() == 1 { "" } else { "s" }, if gone.len() == 1 { "is" } else { "are" }, sample(&gone)
            ));
        }
        out
    }

    /// What is wrong on a screen, but not with lines that the terminal broke
    /// in two after the app was done with them.
    fn problems(&self, screen: &Screen) -> Vec<String> {
        let mut found = screen.problems();
        if !screen.alternate && !self.rewrapped.is_empty() {
            found.retain(|p| {
                let row = p.strip_prefix("box at row").and_then(|p| {
                    p.trim_start_matches(['s', ' ']).split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
                });
                !row.is_some_and(|r: usize| r < screen.rows && self.rewrapped.contains(&screen.row_text(r)))
            });
        }
        found
    }

    fn resize_to(&mut self, cols: u16, rows: u16, quiet: Duration) -> Result<Settled, String> {
        let before = self.capture()?;
        let printed = self.printed();
        self.engine.execute(Operation::Resize { cols, rows }).map_err(|e| e.to_string())?;
        self.size = (cols, rows);
        // The grid changes size at once; the app redraws a moment later.
        let resized = self.capture()?;
        let base = if (before.cols, before.rows) == (cols as usize, rows as usize) { &before } else { &resized };
        let mut settled = self.settle(base, NO_REACTION, quiet.max(Duration::from_millis(150)))?;
        // An app that draws nothing at all has not adapted: check everything.
        if !settled.screen.alternate && before.cols != cols as usize {
            let screen = &settled.screen;
            let history = screen.rewrapped_from(&printed, before.cols);
            // Includes what has scrolled away and may come back into view.
            self.rewrapped = if history.is_some() { self.printed().into_iter().collect() } else { HashSet::new() };
            settled.history = history.unwrap_or(0);
            for r in settled.history..screen.rows {
                self.rewrapped.remove(&screen.row_text(r));
            }
        }
        Ok(settled)
    }

    /// Start the app afresh and walk through the recorded steps. Waits that no
    /// longer succeed are noted, not fatal: the text may have been reworded.
    fn restart(&mut self, size: (u16, u16), pace: Pace) -> Result<(Settled, Vec<String>), String> {
        let quiet = Duration::from_millis(pace.quiet_ms);
        self.size = size;
        self.spawn()?;
        let cue = self.history.iter().rposition(|past| past.step.is_input());
        if cue.is_none() {
            self.roll(" of the start");
        }
        let mut settled = self.first_paint()?;
        let mut notes = Vec::new();
        let mut patience = Duration::from_millis(pace.timeout_ms);
        for (i, Past { step, took, moved_on }) in self.history.clone().into_iter().enumerate() {
            if let Some((place, after)) = moved_on {
                self.catch_up(&place, after, &mut patience, quiet)?;
            }
            let now = self.capture()?;
            let label = format!("step {} of {} ({})", i + 1, self.history.len(), step.describe());
            if now.exited.is_some() {
                return Err(format!("the app exited before {label}\n{}", self.exit_text(&now)));
            }
            if !matches!(step, Step::Wait { .. }) {
                self.input = Some((step.describe(), now.clone()));
            }
            if cue == Some(i) {
                self.roll(&format!(" of `{}`", step.describe()));
            }
            let timeout_ms = (took.as_millis() as u64 * 3).max(pace.timeout_ms);
            match self.perform(&step, &now, Pace { timeout_ms, ..pace }) {
                Ok(Some(s)) => settled = s,
                Ok(None) => settled = self.settle(&now, reaction(&step, true), quiet)?,
                Err(why) if matches!(step, Step::Wait { .. }) => {
                    notes.push(format!("{label}: {why}"));
                    settled = self.settle(&now, Duration::ZERO, quiet)?;
                }
                Err(why) => {
                    self.rolling = None;
                    return Err(format!("{label} no longer works: {why}"));
                }
            }
        }
        // What was seen last may also have come up by itself.
        let (landed, seen) = (self.landed.0.clone(), self.seen.clone());
        self.landed = (settled.screen.clone(), Instant::now());
        if !seen.reads_like(&landed) && (seen.cols, seen.rows) == (settled.screen.cols, settled.screen.rows) {
            settled = self.catch_up(&seen, patience, &mut patience, quiet)?;
        }
        self.notes.clear();
        Ok((settled, notes))
    }

    /// The first time round, the app had moved on by itself to `place` within
    /// `after`. Wait for that, or, as it may look different now, for it to move
    /// on to anything and stay there.
    fn catch_up(&self, place: &Screen, after: Duration, patience: &mut Duration, quiet: Duration) -> Result<Settled, String> {
        let start = Instant::now();
        let from = self.capture()?;
        let limit = (after * 2).max(Duration::from_secs(1)).min(*patience);
        let mut last = (from.clone(), start);
        loop {
            let screen = self.capture()?;
            if !screen.reads_like(&last.0) {
                last = (screen.clone(), Instant::now());
            }
            let elsewhere = !last.0.reads_like(&from) && last.1.elapsed() > quiet.max(Duration::from_millis(500));
            if screen.reads_like(place) || elsewhere || screen.exited.is_some() || start.elapsed() >= limit {
                *patience = patience.saturating_sub(start.elapsed());
                return self.settle(&screen, Duration::ZERO, quiet);
            }
            std::thread::sleep(POLL);
        }
    }

    /// Restart the app (it was probably just rebuilt) and walk back to the
    /// same place, then show only what looks different.
    fn replay(&mut self, pace: Pace, view: View) -> Result<Response, String> {
        let before = self.seen.clone();
        let steps = self.history.len();
        let (mut settled, notes) = match self.restart((self.launch.cols, self.launch.rows), pace) {
            Ok(done) => done,
            Err(why) if self.down.is_some() => return Err(why),
            Err(why) => {
                let now = self.capture()?;
                let settled = self.settle(&now, Duration::ZERO, Duration::from_millis(60))?;
                let view = if now.exited.is_some() { String::new() } else { self.report(&settled, View::Full, &[]) };
                self.seen = now;
                return Err(format!("restarted, but {why}\n{}", view.trim_end()));
            }
        };
        self.seen = before;
        let mut head = format!("restarted and repeated {steps} step{}\n", if steps == 1 { "" } else { "s" });
        for note in &notes {
            head.push_str(&format!("note: {note}\n"));
        }
        let same = settled.screen.changed_rows(&self.seen).is_some_and(|rows| rows.is_empty())
            && settled.screen.exited == self.seen.exited;
        if same && settled.screen.exited.is_none() {
            let cursor = match settled.screen.cursor {
                now if now == self.seen.cursor => String::new(),
                Some((row, col)) => format!(", except that the cursor is now at {row},{col}"),
                None => ", except that the cursor is now hidden".into(),
            };
            self.seen = settled.screen;
            return Ok(Response::ok(format!("{head}the screen is identical to the one you last saw{cursor}\n")));
        }
        settled.changed = true;
        let code = crashed(&settled.screen);
        let view = self.report(&settled, view, &[]);
        Ok(Response { code, out: head + &view })
    }

    fn exit_text(&self, screen: &Screen) -> String {
        let text = match self.engine.execute(Operation::Text { full: true }) {
            Ok(OperationResult::Text(text)) => text,
            _ => String::new(),
        };
        let lines: Vec<&str> = text.trim_end().lines().collect();
        // An error message in a narrow window is unreadable in pieces.
        let lines = if screen.exited == Some(0) { lines.iter().map(|l| l.to_string()).collect() } else { unwrapped(&lines, screen.cols) };
        let from = lines.len().saturating_sub(40);
        let mut out = String::new();
        if from > 0 {
            out.push_str(&format!("(last 40 of {} lines)\n", lines.len()));
        }
        for line in &lines[from..] {
            out.push_str(&format!("  | {}\n", line.trim_end()));
        }
        if !screen.left_on.is_empty() {
            out.push_str(&format!("terminal not restored on exit: {}\n", screen.left_on.join(", ")));
        }
        out
    }

    /// The one view every command answers with.
    fn report(&mut self, settled: &Settled, view: View, extra: &[String]) -> String {
        let now = &settled.screen;
        let full = view == View::Full;
        let before = std::mem::replace(&mut self.seen, now.clone());
        if let Some(code) = now.exited {
            let signal = now.signal.as_ref().map(|s| format!(", signal {s}")).unwrap_or_default();
            return format!("[{}] the app exited with code {code}{signal}\n{}", self.name, self.exit_text(now));
        }
        let changed = now.changed_rows(&before);
        let cursor_moved = now.cursor != before.cursor;
        self.quiet = !cursor_moved && changed.as_ref().is_some_and(|rows| rows.is_empty());
        let rows = changed.clone().unwrap_or_default();
        let asked = full;
        let regions = now.changed_regions(&before);
        let (w, h) = now.extent();
        let touched: usize = regions.iter().map(Region::area).sum();
        let full = full || changed.is_none() || now.alternate != before.alternate || touched * 10 > w * h * 6;

        let mut head = format!("[{}] {}x{}", self.name, now.cols, now.rows);
        if let Some(title) = now.title.as_ref().filter(|t| !t.is_empty()) {
            head.push_str(&format!("  title {title:?}"));
        }
        let steady: Vec<usize> = rows.iter().copied().filter(|r| !settled.moving.contains(r)).collect();
        if !full && rows.is_empty() {
            if cursor_moved {
                head.push_str("  only the cursor moved");
            } else if settled.changed || settled.took < NO_REACTION_BETWEEN {
                head.push_str("  nothing changed");
            } else {
                head.push_str(&format!("  nothing changed within {}", human(settled.took)));
            }
        } else if !full {
            let look = if regions.is_empty() { " (looks only, same text)" } else { "" };
            head.push_str(&format!("  changed {}{look}", ranges(&rows)));
        }
        if settled.changed && settled.moving.is_empty() && settled.took.as_millis() >= 500 {
            head.push_str(&format!("  took {}", human(settled.took)));
        }
        if !settled.moving.is_empty() {
            head.push_str(&format!("  STILL CHANGING on {}", ranges(&settled.moving)));
        }
        let mut out = head + "\n";
        if view == View::Brief {
            // The line above is all.
        } else if full {
            let marks = if changed.is_some() && rows.len() < now.rows { rows.as_slice() } else { &[] };
            out.push_str(&now.numbered(0..now.rows, marks));
        } else {
            for region in &regions {
                // Nearly the whole row changed: the frame around it helps.
                let wide = (region.right - region.left + 1) * 10 > now.cols * 9;
                if wide {
                    out.push_str(&now.numbered(region.top..region.bottom + 1, &[]));
                    continue;
                }
                if region.left > 0 || regions.len() > 1 {
                    out.push_str(&format!("     cols {}-{}:\n", region.left, region.right));
                }
                out.push_str(&now.crop(region));
            }
        }

        let mut restyled = Vec::new();
        if changed.is_some() && !before.cells.is_empty() && view != View::Brief {
            restyled = now.restyled(&before);
            restyled.retain(|x| steady.contains(&x.row));
        }
        if !restyled.is_empty() {
            out.push_str("new look, same text:\n");
            // One line per kind of change, so a theme switch stays short.
            let mut kinds: Vec<(String, Vec<&Restyle>)> = Vec::new();
            for x in &restyled {
                let kind = format!("{} -> {}", x.from, x.to);
                match kinds.iter_mut().find(|(k, _)| *k == kind) {
                    Some((_, list)) => list.push(x),
                    None => kinds.push((kind, vec![x])),
                }
            }
            // Half the screen at once is a recolour (dimmed behind a window, a
            // new theme), where a sample says as much as the full list.
            let mut rows: Vec<usize> = restyled.iter().map(|x| x.row).collect();
            rows.dedup();
            let limit = if kinds.len() > 8 || rows.len() * 2 > now.rows { 2 } else { 8 };
            for (kind, list) in kinds.iter().take(limit) {
                let mut places: Vec<String> = list.iter().take(3).map(|x| format!("row {} {}", x.row, x.what)).collect();
                if list.len() > 3 {
                    places.push(format!("{} more", list.len() - 3));
                }
                out.push_str(&format!("  {}: {kind}\n", places.join(", ")));
            }
            if kinds.len() > limit {
                out.push_str(&format!("  and {} more: most of the screen was recoloured\n", kinds.len() - limit));
            }
        }
        let old = if full { Vec::new() } else { before.highlights() };
        let highlights: Vec<_> = now
            .highlights()
            .into_iter()
            .filter(|h| !old.contains(h) && !restyled.iter().any(|x| x.row == h.row))
            .collect();
        if !highlights.is_empty() && view != View::Brief {
            out.push_str("highlighted:\n");
            for h in highlights.iter().take(10) {
                out.push_str(&format!("  row {} {:?} ({})\n", h.row, h.text, h.style));
            }
            if highlights.len() > 10 {
                out.push_str(&format!("  and {} more\n", highlights.len() - 10));
            }
        }
        if let Some((row, col)) = now.cursor.filter(|_| view != View::Brief) {
            out.push_str(&format!("cursor at {row},{col}\n"));
        }
        // Repeating a known problem after every key would only be noise.
        let known = if asked { Vec::new() } else { self.problems(&before) };
        let problems: Vec<_> = self.problems(now).into_iter().filter(|p| !known.iter().any(|k| same_problem(k, p))).collect();
        if !problems.is_empty() {
            out.push_str("problems:\n");
            for p in problems.iter().take(8) {
                out.push_str(&format!("  - {p}\n"));
            }
            if problems.len() > 8 {
                out.push_str(&format!("  and {} more\n", problems.len() - 8));
            }
        }
        if let Some(note) = now.uncertain_widths().filter(|n| full && before.uncertain_widths().as_ref() != Some(n)) {
            out.push_str(&format!("note: {note}\n"));
        }
        if full {
            if now.is_blank() {
                out.push_str(&format!("note: the screen is blank (after {})\n", human(settled.took)));
            }
            if let Some(n) = self.launch.colors.filter(|n| now.uses_more_colors_than(*n)) {
                let what = if n == 0 { "colour although NO_COLOR is set".into() } else { format!("colours that a {n}-colour terminal does not have") };
                out.push_str(&format!("note: the app uses {what}\n"));
            }
        }
        for line in extra {
            out.push_str(line);
            out.push('\n');
        }
        out
    }
}

fn reaction(step: &Step, last: bool) -> Duration {
    match step {
        Step::Press(keys) if keys.iter().any(|k| keys::normalize(k).is_ok_and(|k| k == "Escape")) => NO_REACTION_ESCAPE,
        _ if last => NO_REACTION,
        _ => NO_REACTION_BETWEEN,
    }
}

/// Whether the app left the terminal without line editing and echo. Our end of
/// the only terminal this process owns can tell.
fn tty_is_raw() -> bool {
    (3..256).any(|fd| unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        libc::tcgetattr(fd, &mut t) == 0 && t.c_lflag & (libc::ICANON | libc::ECHO) == 0
    })
}

/// Tell the emulator about our colours, so an app that asks gets true answers.
fn profile(p: &Palette) -> tui_test::profile::Profile {
    let rgb = |[r, g, b]: Rgb| tui_test::profile::Rgb::new(r, g, b);
    let mut profile = tui_test::profile::Profile::default();
    profile.colors.foreground = rgb(p.fg);
    profile.colors.background = rgb(p.bg);
    profile.colors.cursor = rgb(p.cursor);
    let c = &mut profile.colors;
    for (slot, color) in [
        &mut c.black, &mut c.red, &mut c.green, &mut c.yellow, &mut c.blue, &mut c.magenta, &mut c.cyan,
        &mut c.white, &mut c.bright_black, &mut c.bright_red, &mut c.bright_green, &mut c.bright_yellow,
        &mut c.bright_blue, &mut c.bright_magenta, &mut c.bright_cyan, &mut c.bright_white,
    ]
    .into_iter()
    .zip(p.ansi)
    {
        *slot = rgb(color);
    }
    profile
}

fn crashed(screen: &Screen) -> i32 {
    i32::from(screen.exited.is_some_and(|c| c != 0))
}

fn human(d: Duration) -> String {
    if d.as_millis() < 1000 {
        format!("{}ms", d.as_millis())
    } else {
        format!("{:.1}s", d.as_secs_f64())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_message_broken_by_a_narrow_window_is_put_back_together() {
        let lines = ["Trace", "  File \"ab", "c.py\", in", "draw", "│ box    │", "end"];
        assert_eq!(super::unwrapped(&lines, 10), ["Trace", "  File \"abc.py\", in draw", "│ box    │", "end"]);
    }
}
