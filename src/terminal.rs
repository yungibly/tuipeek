//! Headless PTY session combining `AlacrittyEmu` with Kitty Graphics Protocol
//! interception, Ghostty capability replies, synchronized-output framing
//! (`CSI ?2026 h/l`), non-blocking reply delivery, and atomic screen snapshots.

use crate::kitty::{KittyState, CELL_PIXEL_H, CELL_PIXEL_W};
use crate::screen::{Cell, Mouse, Palette, Rgb, Screen, Style};
use portable_pty::{native_pty_system, Child, CommandBuilder, ExitStatus, MasterPty, PtySize};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tui_test::input::keys::{tokens_to_seq_for_action_with_mode, InputModes};
use tui_test::profile::{xterm_color, Profile};
use tui_test::terminal::alacritty::AlacrittyEmu;
use tui_test::terminal::cell::{rows_to_strings, Attrs, Color};
use tui_test::terminal::emu::{Emulator, MouseMode, TerminalMode};
use tui_test::{CellColor, KeyAction};

const POLL_MS: u64 = 10;
const SHUTDOWN_DRAIN: Duration = Duration::from_millis(250);
const MAX_KITTY_APC_BYTES: usize = 96 * 1024 * 1024;
const MAX_SYNC_BYTES: usize = 64 * 1024 * 1024;
const SYNC_TIMEOUT: Duration = Duration::from_millis(200);
const REPLY_QUEUE_CAP: usize = 256;
const XTVERSION_REPLY: &[u8] = b"\x1bP>|ghostty 1.1.3\x1b\\";

/// Parameters for launching a child program in the virtual terminal.
pub struct SpawnConfig {
    pub program: String,
    pub args: Vec<String>,
    pub cols: u16,
    pub rows: u16,
    pub cwd: String,
    pub env: Vec<(String, String)>,
    pub profile: Profile,
}

/// Shareable handle to the session's active terminal (if running).
pub struct Terminal {
    lifecycle: Mutex<()>,
    session: RwLock<Option<Arc<ActiveSession>>>,
    interrupt_target: Mutex<Option<Arc<PtyHandle>>>,
}

impl Terminal {
    pub fn new() -> Self {
        Self {
            lifecycle: Mutex::new(()),
            session: RwLock::new(None),
            interrupt_target: Mutex::new(None),
        }
    }

    pub fn spawn(&self, config: SpawnConfig) -> Result<(), String> {
        let _guard = self.lifecycle.lock().unwrap_or_else(|p| p.into_inner());
        self.close_locked();
        let active = Arc::new(ActiveSession::open(config)?);
        *self
            .interrupt_target
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(active.pty.clone());
        *self.session.write().unwrap_or_else(|p| p.into_inner()) = Some(active);
        Ok(())
    }

    /// Kill the child and close the master PTY immediately so any blocked
    /// reader or writer unblocks right away. Never waits on `lifecycle`.
    pub fn interrupt(&self) {
        if let Some(pty) = self
            .interrupt_target
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        {
            pty.kill();
        }
    }

    pub fn close(&self) {
        let _guard = self.lifecycle.lock().unwrap_or_else(|p| p.into_inner());
        self.close_locked();
    }

    fn close_locked(&self) {
        let old = self.session.write().unwrap_or_else(|p| p.into_inner()).take();
        *self
            .interrupt_target
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
        if let Some(session) = old {
            session.close();
        }
    }

    fn current(&self) -> Result<Arc<ActiveSession>, String> {
        self.session
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .ok_or_else(|| "no terminal session is open".to_string())
    }

    pub fn child_pid(&self) -> Option<u32> {
        self.current().ok()?.child_pid
    }

    pub fn mouse_sgr(&self) -> bool {
        let Ok(session) = self.current() else { return false };
        let st = session.state.lock().unwrap_or_else(|p| p.into_inner());
        st.mouse.relayable() != MouseMode::None
    }

    pub fn write_raw(&self, bytes: &[u8]) -> Result<(), String> {
        let session = self.current()?;
        session.pty.write(bytes).map_err(|e| e.to_string())
    }

    pub fn send_key(&self, key: &str) -> Result<(), String> {
        let session = self.current()?;
        let modes = {
            let st = session.state.lock().unwrap_or_else(|p| p.into_inner());
            InputModes {
                keyboard: st.emu.keyboard_mode(),
                cursor_key_application: st.emu.cursor_key_application(),
            }
        };
        let seq = tokens_to_seq_for_action_with_mode(&[key.to_string()], KeyAction::Press, modes)
            .map_err(|e| e.to_string())?;
        session.pty.write(seq.as_bytes()).map_err(|e| e.to_string())
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        if cols == 0 || rows == 0 {
            return Err("terminal columns and rows must be greater than zero".into());
        }
        let session = self.current()?;
        let mut st = session.state.lock().unwrap_or_else(|p| p.into_inner());
        session.pty.resize(cols, rows)?;
        let pending = st.flush_sync();
        let in_alt = st.emu.mode(TerminalMode::AlternateScreen);
        let (_, old_cy) = st.emu.cursor();
        st.emu.resize(cols, rows);
        let (_, new_cy) = st.emu.cursor();
        let row_shift = if !in_alt {
            i32::from(new_cy) - i32::from(old_cy)
        } else {
            0
        };
        st.kitty.resize(cols, rows, row_shift);
        st.scroll_top = 0;
        st.scroll_bottom = rows.saturating_sub(1) as usize;
        st.last_history = st.emu.viewport().history;
        drop(st);
        if !pending.is_empty() {
            session.enqueue_reply(pending);
        }
        Ok(())
    }

    pub fn full_text(&self) -> Result<String, String> {
        let session = self.current()?;
        let mut st = session.state.lock().unwrap_or_else(|p| p.into_inner());
        let stale = st.flush_stale_sync();
        if let Some(fault) = st.combined_fault() {
            return Err(format!(
                "lost sight of the app, the terminal emulator stopped: {fault}\n`tuipeek replay` starts it again."
            ));
        }
        let rows = st.emu.full_rows();
        drop(st);
        if !stale.is_empty() {
            session.enqueue_reply(stale);
        }
        let text = rows_to_strings(&rows)
            .iter()
            .map(|line| line.trim_end())
            .collect::<Vec<_>>()
            .join("\n")
            .trim_end()
            .to_string();
        Ok(text)
    }

    /// Atomically capture cells, cursor, modes, palette, exit status, and Kitty placements.
    pub fn snapshot(&self, light: bool, tty_is_raw: impl FnOnce() -> bool) -> Result<Screen, String> {
        let session = self.current()?;
        let mut st = session.state.lock().unwrap_or_else(|p| p.into_inner());
        let stale = st.flush_stale_sync();
        if let Some(fault) = st.combined_fault() {
            return Err(format!(
                "lost sight of the app, the terminal emulator stopped: {fault}\n`tuipeek replay` starts it again."
            ));
        }
        let (cols, rows) = st.emu.size();
        let viewable = st.emu.viewable_rows();
        let mut grid = Vec::with_capacity(cols as usize * rows as usize);
        for row in &viewable {
            for c in row {
                let hidden = c.has(Attrs::INVISIBLE) || c.ch.starts_with(|x: char| x.is_control());
                let ch = if hidden { " ".into() } else { c.ch.to_string() };
                let style = Style {
                    fg: cell_color(c.fg),
                    bg: cell_color(c.bg),
                    bold: c.has(Attrs::BOLD),
                    dim: c.has(Attrs::DIM),
                    italic: c.has(Attrs::ITALIC),
                    underline: c.underline.is_underlined(),
                    strike: c.has(Attrs::STRIKE),
                    inverse: c.has(Attrs::INVERSE),
                };
                grid.push(Cell {
                    style: if ch == " " { style.on_blank() } else { style },
                    ch,
                });
            }
        }
        let cursor_visible = st.emu.cursor_visible();
        let (cx, cy) = st.emu.cursor();
        let alternate = st.emu.mode(TerminalMode::AlternateScreen);
        let bracketed_paste = st.emu.mode(TerminalMode::BracketedPaste);
        let focus_events = st.emu.mode(TerminalMode::FocusEvents);
        let mouse_mode = st.mouse.mode();
        let mut left_on = Vec::new();
        if alternate {
            left_on.push("still on the alternate screen".to_string());
        }
        if !cursor_visible {
            left_on.push("cursor still hidden".into());
        }
        if mouse_mode != MouseMode::None {
            left_on.push("mouse reporting still on".into());
        }
        if bracketed_paste {
            left_on.push("bracketed paste still on".into());
        }
        if focus_events {
            left_on.push("focus reporting still on".into());
        }
        if st.exited.is_some() && !st.emu.keyboard_mode().is_empty() {
            left_on.push("kitty keyboard mode still on".into());
        }
        if st.exited.is_some() && tty_is_raw() {
            left_on.push("still in raw mode (typing would not show)".into());
        }

        let colors = st.emu.colors();
        let base = if light { Palette::light() } else { Palette::default() };
        let ansi_defaults = st.profile.colors.ansi();
        let mut changed: BTreeMap<u8, Rgb> = BTreeMap::new();
        for (i, &c) in colors.palette.iter().enumerate() {
            let expected = if i < 16 { ansi_defaults[i] } else { xterm_color(i as u8) };
            if c != expected {
                changed.insert(i as u8, [c.r, c.g, c.b]);
            }
        }
        let palette = Palette {
            fg: [colors.foreground.r, colors.foreground.g, colors.foreground.b],
            bg: [colors.background.r, colors.background.g, colors.background.b],
            cursor: [colors.cursor.r, colors.cursor.g, colors.cursor.b],
            changed,
            ansi: base.ansi,
        };
        let screen = Screen {
            cols: cols as usize,
            rows: rows as usize,
            cells: grid,
            cursor: cursor_visible.then_some((cy as usize, cx as usize)),
            title: st.emu.title(),
            exited: st.exited,
            signal: st.exit_signal.clone(),
            mouse: match mouse_mode {
                MouseMode::None => Mouse::Off,
                MouseMode::Click => Mouse::Clicks,
                MouseMode::Drag => Mouse::Drags,
                MouseMode::Motion => Mouse::Motion,
            },
            paste: bracketed_paste,
            alternate,
            left_on,
            palette,
            placements: st.kitty.active_placements(),
        };
        drop(st);
        if !stale.is_empty() {
            session.enqueue_reply(stale);
        }
        Ok(screen)
    }
}

fn cell_color(color: Option<Color>) -> CellColor {
    match color {
        None => CellColor::Default,
        Some(Color::Named(n)) => CellColor::Indexed(n.index()),
        Some(Color::Idx(i)) => CellColor::Indexed(i),
        Some(Color::Rgb(r, g, b)) => CellColor::Rgb(r, g, b),
    }
}

// ---------------------------------------------------------------- PTY handle

struct PtyHandle {
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    child: Mutex<Box<dyn Child + Send + Sync>>,
    closed: Arc<AtomicBool>,
}

struct ProcessExit {
    code: i32,
    signal: Option<String>,
}

impl From<ExitStatus> for ProcessExit {
    fn from(status: ExitStatus) -> Self {
        Self {
            code: status.exit_code() as i32,
            signal: status.signal().map(str::to_string),
        }
    }
}

struct CancellableReader {
    reader: Box<dyn Read + Send>,
    readiness: OwnedFd,
    closed: Arc<AtomicBool>,
    shutdown_started: Option<Instant>,
}

impl Read for CancellableReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if self.closed.load(Ordering::Acquire) {
                let started = self.shutdown_started.get_or_insert_with(Instant::now);
                if started.elapsed() >= SHUTDOWN_DRAIN {
                    return Ok(0);
                }
            }
            match self.reader.read(buf) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    let mut pfd = libc::pollfd {
                        fd: self.readiness.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    let rc = unsafe { libc::poll(&mut pfd, 1, POLL_MS as i32) };
                    if rc == -1 {
                        let e = std::io::Error::last_os_error();
                        if e.kind() != std::io::ErrorKind::Interrupted {
                            return Err(e);
                        }
                    }
                }
                result => return result,
            }
        }
    }
}

fn nonblocking_master(master: &dyn MasterPty) -> std::io::Result<OwnedFd> {
    let fd = master.as_raw_fd().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::Unsupported, "PTY has no file descriptor")
    })?;
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned()
}

fn pty_size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: cols.saturating_mul(CELL_PIXEL_W),
        pixel_height: rows.saturating_mul(CELL_PIXEL_H),
    }
}

fn term_for_env(env: &[(String, String)]) -> &str {
    env.iter()
        .rev()
        .find(|(k, _)| k == "TERM")
        .map_or("xterm-256color", |(_, v)| v.as_str())
}

/// Ensures a freshly spawned child is terminated and reaped if post-spawn setup fails.
struct ChildGuard(Option<Box<dyn Child + Send + Sync>>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl PtyHandle {
    fn spawn(config: &SpawnConfig) -> Result<(Self, Box<dyn Read + Send>), String> {
        let cwd = Path::new(&config.cwd);
        let meta = cwd
            .metadata()
            .map_err(|e| format!("invalid working directory {}: {e}", cwd.display()))?;
        if !meta.is_dir() {
            return Err(format!("working directory is not a directory: {}", cwd.display()));
        }
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(pty_size(config.cols, config.rows))
            .map_err(|e| e.to_string())?;
        let readiness = nonblocking_master(pair.master.as_ref()).map_err(|e| e.to_string())?;
        // Acquire reader and writer BEFORE spawning the child so no child leaks on failure.
        let reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let writer = pair.master.take_writer().map_err(|e| e.to_string())?;

        let mut cmd = CommandBuilder::new(&config.program);
        for arg in &config.args {
            cmd.arg(arg);
        }
        for (k, v) in std::env::vars() {
            cmd.env(k, v);
        }
        cmd.env("TERM", term_for_env(&config.env));
        for (k, v) in &config.env {
            cmd.env(k, v);
        }
        cmd.cwd(cwd);

        let mut child_guard = ChildGuard(Some(pair.slave.spawn_command(cmd).map_err(|e| {
            let why = e.to_string();
            if why.contains("No viable candidates") {
                "not found on PATH".to_string()
            } else {
                why
            }
        })?));
        drop(pair.slave);

        let child = child_guard.0.take().expect("child guard holds child");
        let closed = Arc::new(AtomicBool::new(false));
        let reader = Box::new(CancellableReader {
            reader,
            readiness,
            closed: closed.clone(),
            shutdown_started: None,
        });
        Ok((
            Self {
                master: Mutex::new(Some(pair.master)),
                writer: Mutex::new(Some(writer)),
                child: Mutex::new(child),
                closed,
            },
            reader,
        ))
    }

    fn pid(&self) -> Option<u32> {
        self.child
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .process_id()
    }

    fn try_wait(&self) -> std::io::Result<Option<ProcessExit>> {
        self.child
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .try_wait()
            .map(|s| s.map(Into::into))
    }

    fn write(&self, mut data: &[u8]) -> std::io::Result<()> {
        let mut guard = self.writer.lock().unwrap_or_else(|p| p.into_inner());
        let writer = guard
            .as_mut()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "PTY is closed"))?;
        while !data.is_empty() {
            if self.closed.load(Ordering::Acquire) {
                return Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "PTY is closed"));
            }
            match writer.write(data) {
                Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
                Ok(n) => data = &data[n..],
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(POLL_MS));
                }
                Err(e) => return Err(e),
            }
        }
        writer.flush()
    }

    fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        let guard = self.master.lock().unwrap_or_else(|p| p.into_inner());
        let master = guard.as_ref().ok_or_else(|| "PTY is closed".to_string())?;
        master.resize(pty_size(cols, rows)).map_err(|e| e.to_string())
    }

    fn kill(&self) {
        self.closed.store(true, Ordering::Release);
        {
            let mut child = self.child.lock().unwrap_or_else(|p| p.into_inner());
            if !matches!(child.try_wait(), Ok(Some(_))) {
                let _ = child.kill();
            }
        }
        let master = self.master.lock().unwrap_or_else(|p| p.into_inner()).take();
        drop(master);
    }

    fn close(&self) {
        self.kill();
        let _ = self.writer.lock().unwrap_or_else(|p| p.into_inner()).take();
    }
}

// ---------------------------------------------------------------- Session

struct ActiveSession {
    child_pid: Option<u32>,
    pty: Arc<PtyHandle>,
    state: Arc<Mutex<TermState>>,
    reply_tx: Mutex<Option<SyncSender<Vec<u8>>>>,
    reader: Mutex<Option<JoinHandle<()>>>,
    reply_writer: Mutex<Option<JoinHandle<()>>>,
    watcher: Mutex<Option<JoinHandle<()>>>,
}

impl ActiveSession {
    fn open(config: SpawnConfig) -> Result<Self, String> {
        let (pty, mut reader) = PtyHandle::spawn(&config)?;
        let child_pid = pty.pid();
        let pty = Arc::new(pty);
        let state = Arc::new(Mutex::new(TermState::new(config.cols, config.rows, config.profile)));

        // Dedicated ordered reply writer so PTY output draining never stalls on input backpressure.
        let (reply_tx, reply_rx) = mpsc::sync_channel::<Vec<u8>>(REPLY_QUEUE_CAP);
        let writer_pty = pty.clone();
        let reply_writer_handle = std::thread::spawn(move || {
            while let Ok(bytes) = reply_rx.recv() {
                if !bytes.is_empty() && writer_pty.write(&bytes).is_err() {
                    break;
                }
            }
        });

        let reader_state = state.clone();
        let reader_reply_tx = reply_tx.clone();
        let reader_finished = Arc::new(AtomicBool::new(false));
        let finished = reader_finished.clone();
        let reader_handle = std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Err(_) => break,
                    Ok(n) => {
                        let replies = {
                            let mut st = reader_state.lock().unwrap_or_else(|p| p.into_inner());
                            st.process_output(&buf[..n])
                        };
                        if !replies.is_empty() {
                            let _ = reader_reply_tx.try_send(replies);
                        }
                    }
                }
            }
            // Flush any unfinished synchronized update on EOF so final output is visible.
            let final_replies = {
                let mut st = reader_state.lock().unwrap_or_else(|p| p.into_inner());
                st.flush_sync()
            };
            if !final_replies.is_empty() {
                let _ = reader_reply_tx.try_send(final_replies);
            }
            finished.store(true, Ordering::Release);
        });

        let watcher_state = state.clone();
        let watcher_pty = pty.clone();
        let watcher_handle = std::thread::spawn(move || loop {
            match watcher_pty.try_wait() {
                Ok(Some(status)) => {
                    let start = Instant::now();
                    while !reader_finished.load(Ordering::Acquire) && start.elapsed() < SHUTDOWN_DRAIN {
                        std::thread::sleep(Duration::from_millis(POLL_MS));
                    }
                    let mut st = watcher_state.lock().unwrap_or_else(|p| p.into_inner());
                    let _ = st.flush_sync();
                    st.exited = Some(status.code);
                    st.exit_signal = status.signal;
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(POLL_MS)),
                Err(error) => {
                    let mut st = watcher_state.lock().unwrap_or_else(|p| p.into_inner());
                    st.fault = Some(format!("process wait failed: {error}"));
                    break;
                }
            }
        });

        Ok(Self {
            child_pid,
            pty,
            state,
            reply_tx: Mutex::new(Some(reply_tx)),
            reader: Mutex::new(Some(reader_handle)),
            reply_writer: Mutex::new(Some(reply_writer_handle)),
            watcher: Mutex::new(Some(watcher_handle)),
        })
    }

    fn enqueue_reply(&self, bytes: Vec<u8>) {
        if let Some(tx) = self.reply_tx.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
            let _ = tx.try_send(bytes);
        }
    }

    fn close(&self) {
        self.pty.close();
        let _ = self.reply_tx.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(h) = self.reader.lock().unwrap_or_else(|p| p.into_inner()).take() {
            let _ = h.join();
        }
        if let Some(h) = self.reply_writer.lock().unwrap_or_else(|p| p.into_inner()).take() {
            let _ = h.join();
        }
        if let Some(h) = self.watcher.lock().unwrap_or_else(|p| p.into_inner()).take() {
            let _ = h.join();
        }
    }
}

// ---------------------------------------------------------------- VT + Kitty pipeline

#[derive(Default)]
struct MouseTracker {
    tracking: MouseMode,
    sgr: bool,
}

impl MouseTracker {
    fn mode(&self) -> MouseMode {
        self.tracking
    }

    fn relayable(&self) -> MouseMode {
        if self.sgr {
            self.tracking
        } else {
            MouseMode::None
        }
    }

    fn reset(&mut self) {
        *self = Self::default();
    }

    fn on_private_mode(&mut self, enabled: bool, modes: &[u16]) {
        for &mode in modes {
            match mode {
                9 | 1000 if enabled => self.tracking = MouseMode::Click,
                1002 if enabled => self.tracking = MouseMode::Drag,
                1003 if enabled => self.tracking = MouseMode::Motion,
                9 | 1000 if self.tracking == MouseMode::Click => self.tracking = MouseMode::None,
                1002 if self.tracking == MouseMode::Drag => self.tracking = MouseMode::None,
                1003 if self.tracking == MouseMode::Motion => self.tracking = MouseMode::None,
                1006 if enabled => self.sgr = true,
                1005 | 1015 | 1016 if enabled => self.sgr = false,
                1006 => self.sgr = false,
                _ => {}
            }
        }
    }
}

/// Streaming VT/APC splitter that keeps exact wire ordering between normal VT
/// bytes (`AlacrittyEmu`), Kitty Graphics APC sequences, synchronized updates
/// (`CSI ?2026 h/l`), and capability queries.
struct TermState {
    emu: AlacrittyEmu,
    profile: Profile,
    kitty: KittyState,
    mouse: MouseTracker,
    parser: StreamParser,
    scroll_top: usize,
    scroll_bottom: usize,
    last_history: usize,
    sync_active: bool,
    sync_started: Option<Instant>,
    sync_queue: Vec<StreamEvent>,
    sync_bytes: usize,
    exited: Option<i32>,
    exit_signal: Option<String>,
    fault: Option<String>,
}

impl TermState {
    fn new(cols: u16, rows: u16, profile: Profile) -> Self {
        let emu = AlacrittyEmu::new(cols, rows, &profile);
        let last_history = emu.viewport().history;
        Self {
            emu,
            profile,
            kitty: KittyState::with_scrollback(cols, rows, profile.scrollback),
            mouse: MouseTracker::default(),
            parser: StreamParser::default(),
            scroll_top: 0,
            scroll_bottom: rows.saturating_sub(1) as usize,
            last_history,
            sync_active: false,
            sync_started: None,
            sync_queue: Vec::new(),
            sync_bytes: 0,
            exited: None,
            exit_signal: None,
            fault: None,
        }
    }

    fn combined_fault(&self) -> Option<String> {
        self.fault.clone().or_else(|| self.emu.fault())
    }

    fn process_output(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut replies = Vec::new();
        let events = self.parser.feed(bytes);
        for event in events {
            self.route_event(event, &mut replies);
        }
        replies
    }

    fn flush_sync(&mut self) -> Vec<u8> {
        if !self.sync_active && self.sync_queue.is_empty() {
            return Vec::new();
        }
        self.sync_active = false;
        self.sync_started = None;
        self.sync_bytes = 0;
        let queued = std::mem::take(&mut self.sync_queue);
        let mut replies = Vec::new();
        for ev in queued {
            self.apply_event(ev, &mut replies);
        }
        replies
    }

    fn flush_stale_sync(&mut self) -> Vec<u8> {
        if self.sync_active && self.sync_started.is_some_and(|t| t.elapsed() >= SYNC_TIMEOUT) {
            return self.flush_sync();
        }
        Vec::new()
    }

    /// Owns synchronized output (`CSI ?2026 h/l`) so text, cursor moves,
    /// Kitty placements, and queries execute together in strict wire order.
    fn route_event(&mut self, event: StreamEvent, replies: &mut Vec<u8>) {
        if let StreamEvent::Csi {
            ref prefix,
            ref params,
            ref intermediates,
            final_byte,
            ..
        } = event
        {
            if *prefix == Some(b'?')
                && intermediates.is_empty()
                && matches!(final_byte, b'h' | b'l')
                && params.contains(&2026)
            {
                let remaining: Vec<u16> = params.iter().copied().filter(|&m| m != 2026).collect();
                let rebuilt = (!remaining.is_empty()).then(|| {
                    let body = remaining
                        .iter()
                        .map(|m| m.to_string())
                        .collect::<Vec<_>>()
                        .join(";");
                    let raw = format!("\x1b[?{body}{}", final_byte as char).into_bytes();
                    StreamEvent::Csi {
                        raw,
                        prefix: Some(b'?'),
                        params: remaining,
                        intermediates: Vec::new(),
                        final_byte,
                    }
                });
                if final_byte == b'h' {
                    if let Some(other) = rebuilt {
                        self.route_non_sync(other, replies);
                    }
                    if !self.sync_active {
                        self.sync_active = true;
                        self.sync_started = Some(Instant::now());
                    }
                } else {
                    // End synchronized update: flush buffered events first, then any sibling modes.
                    if let Some(other) = rebuilt {
                        self.sync_queue.push(other);
                    }
                    let flushed = self.flush_sync();
                    replies.extend_from_slice(&flushed);
                }
                return;
            }
        }
        if matches!(event, StreamEvent::Ris) {
            self.sync_active = false;
            self.sync_started = None;
            self.sync_bytes = 0;
            self.sync_queue.clear();
            self.apply_event(event, replies);
            return;
        }
        self.route_non_sync(event, replies);
    }

    fn route_non_sync(&mut self, event: StreamEvent, replies: &mut Vec<u8>) {
        if self.sync_active {
            let cost = event.byte_len();
            self.sync_bytes = self.sync_bytes.saturating_add(cost);
            self.sync_queue.push(event);
            if self.sync_bytes > MAX_SYNC_BYTES
                || self.sync_started.is_some_and(|t| t.elapsed() >= SYNC_TIMEOUT)
            {
                let flushed = self.flush_sync();
                replies.extend_from_slice(&flushed);
            }
            return;
        }
        self.apply_event(event, replies);
    }

    fn apply_event(&mut self, event: StreamEvent, replies: &mut Vec<u8>) {
        match event {
            StreamEvent::Pass(chunk) => {
                self.feed_pass(&chunk, replies);
            }
            StreamEvent::EscIndex(action) => {
                self.handle_esc_index(action, replies);
            }
            StreamEvent::Csi {
                raw,
                prefix,
                params,
                intermediates,
                final_byte,
            } => {
                self.handle_csi(&raw, prefix, &params, &intermediates, final_byte, replies);
            }
            StreamEvent::Ris => {
                self.feed_emu_raw(b"\x1bc", replies);
                self.kitty.reset();
                self.mouse.reset();
                let (_, rows) = self.emu.size();
                self.scroll_top = 0;
                self.scroll_bottom = rows.saturating_sub(1) as usize;
                self.last_history = self.emu.viewport().history;
            }
            StreamEvent::KittyApc(body) => {
                let cursor = self.emu.cursor();
                let region = (self.scroll_top, self.scroll_bottom);
                let outcome = self.kitty.handle_apc(&body, cursor, region);
                if !outcome.reply.is_empty() {
                    replies.extend_from_slice(&outcome.reply);
                }
                if let Some(cm) = outcome.cursor_move {
                    if cm.scroll_up > 0 {
                        let seq = format!("\x1b[{}S", cm.scroll_up);
                        self.emu.process(seq.as_bytes());
                    }
                    // Under Origin Mode (DECOM), CUP rows are relative to `scroll_top`.
                    let cup_row = if self.emu.mode(TerminalMode::Origin) {
                        usize::from(cm.row).saturating_sub(self.scroll_top) + 1
                    } else {
                        usize::from(cm.row) + 1
                    };
                    let mov = format!("\x1b[{};{}H", cup_row, usize::from(cm.col) + 1);
                    self.emu.process(mov.as_bytes());
                    let pending = self.emu.take_pending_writes();
                    replies.extend_from_slice(&pending);
                    self.last_history = self.emu.viewport().history;
                }
            }
        }
    }

    fn is_full_scroll_region(&self) -> bool {
        let (_, rows) = self.emu.size();
        self.scroll_top == 0 && self.scroll_bottom + 1 >= usize::from(rows)
    }

    /// Feeds ordinary bytes to `AlacrittyEmu`, handling scroll tracking accurately on
    /// primary screens, full scrollback buffers, alternate screens, and scroll regions.
    fn feed_pass(&mut self, bytes: &[u8], replies: &mut Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        let in_alt = self.emu.mode(TerminalMode::AlternateScreen);
        let history_saturated = !in_alt && self.last_history >= self.profile.scrollback;
        let need_linefeed_tracking =
            self.kitty.active_has_placements() && (in_alt || !self.is_full_scroll_region() || history_saturated);

        if !need_linefeed_tracking {
            self.feed_emu_with_history(bytes, replies);
            return;
        }

        let mut start = 0;
        for (idx, &b) in bytes.iter().enumerate() {
            if matches!(b, b'\n' | 0x0b | 0x0c) {
                if idx > start {
                    self.feed_emu_with_history(&bytes[start..idx], replies);
                }
                let (_, cy) = self.emu.cursor();
                let old_history = self.last_history;
                self.feed_emu_raw(&[b], replies);
                let new_history = self.emu.viewport().history;
                let history_grew = !in_alt && new_history > old_history;
                self.last_history = new_history;
                if history_grew {
                    self.kitty.scroll_up(new_history - old_history);
                } else if usize::from(cy) == self.scroll_bottom {
                    self.kitty.scroll_region(self.scroll_top, self.scroll_bottom, -1);
                }
                start = idx + 1;
            }
        }
        if start < bytes.len() {
            self.feed_emu_with_history(&bytes[start..], replies);
        }
    }

    fn handle_esc_index(&mut self, action: u8, replies: &mut Vec<u8>) {
        let in_alt = self.emu.mode(TerminalMode::AlternateScreen);
        let (_, cy) = self.emu.cursor();
        let old_history = self.last_history;
        self.feed_emu_raw(&[0x1b, action], replies);
        let new_history = self.emu.viewport().history;
        let history_grew = !in_alt && new_history > old_history;
        self.last_history = new_history;
        match action {
            b'D' | b'E' => {
                if history_grew {
                    self.kitty.scroll_up(new_history - old_history);
                } else if usize::from(cy) == self.scroll_bottom {
                    self.kitty.scroll_region(self.scroll_top, self.scroll_bottom, -1);
                }
            }
            b'M' if usize::from(cy) == self.scroll_top => {
                self.kitty.scroll_region(self.scroll_top, self.scroll_bottom, 1);
            }
            _ => {}
        }
    }

    fn feed_emu_raw(&mut self, bytes: &[u8], replies: &mut Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        self.emu.process(bytes);
        let pending = self.emu.take_pending_writes();
        replies.extend_from_slice(&pending);
    }

    fn feed_emu_with_history(&mut self, bytes: &[u8], replies: &mut Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        let was_alt = self.emu.mode(TerminalMode::AlternateScreen);
        let old_history = self.last_history;
        self.feed_emu_raw(bytes, replies);
        let now_alt = self.emu.mode(TerminalMode::AlternateScreen);
        let new_history = self.emu.viewport().history;
        if was_alt != now_alt {
            self.kitty.on_alt_screen_change(now_alt);
            let (_, rows) = self.emu.size();
            self.scroll_top = 0;
            self.scroll_bottom = rows.saturating_sub(1) as usize;
        } else if !now_alt && new_history > old_history {
            self.kitty.scroll_up(new_history - old_history);
        }
        self.last_history = new_history;
    }

    fn handle_csi(
        &mut self,
        raw: &[u8],
        prefix: Option<u8>,
        params: &[u16],
        intermediates: &[u8],
        final_byte: u8,
        replies: &mut Vec<u8>,
    ) {
        // Intercepted terminal capability / metric queries (answered in exact wire order).
        if prefix.is_none() && intermediates.is_empty() && final_byte == b't' && params.len() == 1 {
            let (cols, rows) = self.emu.size();
            match params[0] {
                14 => {
                    let r = format!(
                        "\x1b[4;{};{}t",
                        u32::from(rows) * u32::from(CELL_PIXEL_H),
                        u32::from(cols) * u32::from(CELL_PIXEL_W)
                    );
                    replies.extend_from_slice(r.as_bytes());
                    return;
                }
                16 => {
                    let r = format!("\x1b[6;{CELL_PIXEL_H};{CELL_PIXEL_W}t");
                    replies.extend_from_slice(r.as_bytes());
                    return;
                }
                _ => {}
            }
        }
        if prefix == Some(b'>')
            && intermediates.is_empty()
            && final_byte == b'q'
            && (params.is_empty() || params == [0])
        {
            replies.extend_from_slice(XTVERSION_REPLY);
            return;
        }

        // Everything else goes through AlacrittyEmu first so cursor/modes stay exact.
        let old_history = self.last_history;
        let was_alt = self.emu.mode(TerminalMode::AlternateScreen);
        let (_, cy_before) = self.emu.cursor();
        self.feed_emu_with_history(raw, replies);
        let now_alt = self.emu.mode(TerminalMode::AlternateScreen);

        if prefix == Some(b'?') && intermediates.is_empty() && matches!(final_byte, b'h' | b'l') {
            self.mouse.on_private_mode(final_byte == b'h', params);
            return;
        }

        if prefix.is_some() || !intermediates.is_empty() {
            return;
        }

        match final_byte {
            b'J' => {
                // Erase Display interprets ONLY the first parameter (`0` default).
                match params.first().copied().unwrap_or(0) {
                    2 => self.kitty.clear_active_screen(),
                    3 => self.kitty.clear_scrollback(),
                    _ => {}
                }
            }
            b'S' => {
                let n = params.first().copied().filter(|&v| v > 0).unwrap_or(1) as i32;
                let history_grew = !was_alt && !now_alt && self.last_history > old_history;
                if !history_grew {
                    self.kitty.scroll_region(self.scroll_top, self.scroll_bottom, -n);
                }
            }
            b'T' if params.len() <= 1 => {
                let n = params.first().copied().filter(|&v| v > 0).unwrap_or(1) as i32;
                self.kitty.scroll_region(self.scroll_top, self.scroll_bottom, n);
            }
            b'L' => {
                // Insert Line (IL): shifts lines [cy..=scroll_bottom] down by n.
                let cy = usize::from(cy_before);
                if cy >= self.scroll_top && cy <= self.scroll_bottom {
                    let n = params.first().copied().filter(|&v| v > 0).unwrap_or(1) as i32;
                    self.kitty.scroll_region(cy, self.scroll_bottom, n);
                }
            }
            b'M' => {
                // Delete Line (DL): shifts lines [cy..=scroll_bottom] up by n.
                let cy = usize::from(cy_before);
                if cy >= self.scroll_top && cy <= self.scroll_bottom {
                    let n = params.first().copied().filter(|&v| v > 0).unwrap_or(1) as i32;
                    self.kitty.scroll_region(cy, self.scroll_bottom, -n);
                }
            }
            b'r' => {
                let (_, rows) = self.emu.size();
                let top = params
                    .first()
                    .copied()
                    .filter(|&v| v > 0)
                    .unwrap_or(1)
                    .saturating_sub(1) as usize;
                let bottom = params
                    .get(1)
                    .copied()
                    .filter(|&v| v > 0)
                    .unwrap_or(rows)
                    .min(rows)
                    .saturating_sub(1) as usize;
                if top < bottom {
                    self.scroll_top = top;
                    self.scroll_bottom = bottom;
                } else {
                    self.scroll_top = 0;
                    self.scroll_bottom = rows.saturating_sub(1) as usize;
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- Stream parser

enum StreamEvent {
    Pass(Vec<u8>),
    EscIndex(u8),
    Csi {
        raw: Vec<u8>,
        prefix: Option<u8>,
        params: Vec<u16>,
        intermediates: Vec<u8>,
        final_byte: u8,
    },
    Ris,
    KittyApc(Vec<u8>),
}

impl StreamEvent {
    fn byte_len(&self) -> usize {
        match self {
            StreamEvent::Pass(v) | StreamEvent::KittyApc(v) => v.len(),
            StreamEvent::Csi { raw, .. } => raw.len(),
            StreamEvent::EscIndex(_) | StreamEvent::Ris => 2,
        }
    }
}

#[derive(Default)]
enum ParseState {
    #[default]
    Ground,
    Esc,
    Csi(Vec<u8>),
    Osc,
    OscEsc,
    Dcs,
    DcsEsc,
    ApcStart,
    KittyApc {
        body: Vec<u8>,
        overflowed: bool,
    },
    KittyApcEsc {
        body: Vec<u8>,
        overflowed: bool,
    },
    OtherApc,
    OtherApcEsc,
}

#[derive(Default)]
struct StreamParser {
    state: ParseState,
}

fn is_exec_c0(b: u8) -> bool {
    matches!(b, 0x00..=0x17 | 0x19 | 0x1c..=0x1f)
}

impl StreamParser {
    fn feed(&mut self, bytes: &[u8]) -> Vec<StreamEvent> {
        let mut events = Vec::new();
        let mut pass = Vec::new();

        let flush_pass = |pass: &mut Vec<u8>, events: &mut Vec<StreamEvent>| {
            if !pass.is_empty() {
                events.push(StreamEvent::Pass(std::mem::take(pass)));
            }
        };

        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            i += 1;
            match std::mem::take(&mut self.state) {
                ParseState::Ground => {
                    if b == 0x1b {
                        self.state = ParseState::Esc;
                    } else {
                        pass.push(b);
                        self.state = ParseState::Ground;
                    }
                }
                ParseState::Esc => match b {
                    b if is_exec_c0(b) => {
                        // VT500: C0 controls execute immediately without leaving ESC state.
                        if b != 0x00 {
                            pass.push(b);
                        }
                        self.state = ParseState::Esc;
                    }
                    0x18 | 0x1a => {
                        pass.push(b);
                        self.state = ParseState::Ground;
                    }
                    0x1b => {
                        // Repeated ESC restarts ESC without sending a stray ESC to Alacritty.
                        self.state = ParseState::Esc;
                    }
                    b'[' => {
                        flush_pass(&mut pass, &mut events);
                        self.state = ParseState::Csi(vec![0x1b, b'[']);
                    }
                    b']' => {
                        pass.extend_from_slice(b"\x1b]");
                        self.state = ParseState::Osc;
                    }
                    b'P' => {
                        pass.extend_from_slice(b"\x1bP");
                        self.state = ParseState::Dcs;
                    }
                    b'_' => {
                        flush_pass(&mut pass, &mut events);
                        self.state = ParseState::ApcStart;
                    }
                    b'c' => {
                        flush_pass(&mut pass, &mut events);
                        events.push(StreamEvent::Ris);
                        self.state = ParseState::Ground;
                    }
                    b'D' | b'E' | b'M' => {
                        flush_pass(&mut pass, &mut events);
                        events.push(StreamEvent::EscIndex(b));
                        self.state = ParseState::Ground;
                    }
                    _ => {
                        pass.push(0x1b);
                        pass.push(b);
                        self.state = ParseState::Ground;
                    }
                },
                ParseState::Csi(mut buf) => match b {
                    b if is_exec_c0(b) => {
                        // Execute embedded C0 control immediately while retaining CSI state.
                        if b != 0x00 {
                            flush_pass(&mut pass, &mut events);
                            events.push(StreamEvent::Pass(vec![b]));
                        }
                        self.state = ParseState::Csi(buf);
                    }
                    0x1b => {
                        // Interrupted CSI: discard incomplete CSI (never sent to Alacritty) and start ESC.
                        self.state = ParseState::Esc;
                    }
                    0x18 | 0x1a => {
                        // CAN/SUB cancels CSI cleanly.
                        self.state = ParseState::Ground;
                    }
                    0x40..=0x7e => {
                        buf.push(b);
                        let (prefix, params, intermediates) = parse_csi_bytes(&buf[2..buf.len() - 1]);
                        events.push(StreamEvent::Csi {
                            raw: buf,
                            prefix,
                            params,
                            intermediates,
                            final_byte: b,
                        });
                        self.state = ParseState::Ground;
                    }
                    _ => {
                        if buf.len() < 4096 {
                            buf.push(b);
                            self.state = ParseState::Csi(buf);
                        } else {
                            // Overlong CSI: cancel cleanly.
                            self.state = ParseState::Ground;
                        }
                    }
                },
                ParseState::Osc => match b {
                    0x07 | 0x18 | 0x1a => {
                        pass.push(b);
                        self.state = ParseState::Ground;
                    }
                    0x1b => {
                        self.state = ParseState::OscEsc;
                    }
                    _ => {
                        pass.push(b);
                        self.state = ParseState::Osc;
                    }
                },
                ParseState::OscEsc => {
                    if b == b'\\' {
                        pass.extend_from_slice(b"\x1b\\");
                        self.state = ParseState::Ground;
                    } else {
                        // Cancel Alacritty's in-progress OSC with CAN (0x18) before handling ESC + b.
                        pass.push(0x18);
                        flush_pass(&mut pass, &mut events);
                        i -= 1;
                        self.state = ParseState::Esc;
                    }
                }
                ParseState::Dcs => match b {
                    0x18 | 0x1a => {
                        pass.push(b);
                        self.state = ParseState::Ground;
                    }
                    0x1b => {
                        self.state = ParseState::DcsEsc;
                    }
                    _ => {
                        pass.push(b);
                        self.state = ParseState::Dcs;
                    }
                },
                ParseState::DcsEsc => {
                    if b == b'\\' {
                        pass.extend_from_slice(b"\x1b\\");
                        self.state = ParseState::Ground;
                    } else {
                        pass.push(0x18);
                        flush_pass(&mut pass, &mut events);
                        i -= 1;
                        self.state = ParseState::Esc;
                    }
                }
                ParseState::ApcStart => match b {
                    b'G' => {
                        self.state = ParseState::KittyApc {
                            body: Vec::new(),
                            overflowed: false,
                        };
                    }
                    0x1b => {
                        pass.extend_from_slice(b"\x1b_");
                        self.state = ParseState::OtherApcEsc;
                    }
                    0x18 | 0x1a => {
                        self.state = ParseState::Ground;
                    }
                    _ => {
                        pass.extend_from_slice(&[0x1b, b'_', b]);
                        self.state = ParseState::OtherApc;
                    }
                },
                ParseState::KittyApc {
                    mut body,
                    mut overflowed,
                } => match b {
                    0x1b => {
                        self.state = ParseState::KittyApcEsc { body, overflowed };
                    }
                    0x18 | 0x1a => {
                        self.state = ParseState::Ground;
                    }
                    _ => {
                        if !overflowed {
                            if body.len() < MAX_KITTY_APC_BYTES {
                                body.push(b);
                            } else {
                                overflowed = true;
                                body.clear();
                            }
                        }
                        self.state = ParseState::KittyApc { body, overflowed };
                    }
                },
                ParseState::KittyApcEsc { body, overflowed } => {
                    if b == b'\\' {
                        if !overflowed {
                            events.push(StreamEvent::KittyApc(body));
                        }
                        self.state = ParseState::Ground;
                    } else {
                        i -= 1;
                        self.state = ParseState::Esc;
                    }
                }
                ParseState::OtherApc => match b {
                    0x18 | 0x1a => {
                        pass.push(b);
                        self.state = ParseState::Ground;
                    }
                    0x1b => {
                        self.state = ParseState::OtherApcEsc;
                    }
                    _ => {
                        pass.push(b);
                        self.state = ParseState::OtherApc;
                    }
                },
                ParseState::OtherApcEsc => {
                    if b == b'\\' {
                        pass.extend_from_slice(b"\x1b\\");
                        self.state = ParseState::Ground;
                    } else {
                        pass.push(0x18);
                        flush_pass(&mut pass, &mut events);
                        i -= 1;
                        self.state = ParseState::Esc;
                    }
                }
            }
        }

        flush_pass(&mut pass, &mut events);
        events
    }
}

fn parse_csi_bytes(body: &[u8]) -> (Option<u8>, Vec<u16>, Vec<u8>) {
    let mut idx = 0;
    let prefix = if body.first().is_some_and(|&b| (0x3c..=0x3f).contains(&b)) {
        idx = 1;
        Some(body[0])
    } else {
        None
    };
    let mut params = Vec::new();
    let mut cur: u16 = 0;
    let mut in_subparam = false;
    let mut has_param_bytes = false;
    while idx < body.len() {
        let b = body[idx];
        if (0x20..=0x2f).contains(&b) {
            break;
        }
        idx += 1;
        match b {
            b'0'..=b'9' => {
                has_param_bytes = true;
                if !in_subparam {
                    cur = cur.saturating_mul(10).saturating_add(u16::from(b - b'0'));
                }
            }
            b':' => {
                has_param_bytes = true;
                in_subparam = true;
            }
            b';' => {
                has_param_bytes = true;
                params.push(cur);
                cur = 0;
                in_subparam = false;
            }
            _ => {}
        }
    }
    if has_param_bytes {
        params.push(cur);
    }
    let intermediates = body[idx..].to_vec();
    (prefix, params, intermediates)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD as BASE64;
    use base64::Engine as _;

    #[test]
    fn capability_queries_reply_in_exact_wire_order_before_da1() {
        let mut st = TermState::new(80, 24, Profile::default());
        let batch = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[16t\x1b[14t\x1b[>0q\x1b[c";
        let replies = st.process_output(batch);
        let text = String::from_utf8(replies).unwrap();
        assert_eq!(text, "\x1b_Gi=31;OK\x1b\\\x1b[6;20;10t\x1b[4;480;800t\x1bP>|ghostty 1.1.3\x1b\\\x1b[?6c");
    }

    #[test]
    fn synchronized_updates_preserve_cursor_and_reply_ordering() {
        let mut st = TermState::new(60, 20, Profile::default());
        let px = BASE64.encode([255u8, 0, 0, 255]);
        let batch = format!(
            "\x1b[?2026h\x1b[4;5H\x1b_Ga=T,i=1,f=32,s=1,v=1,c=4,r=2,C=1,q=2;{px}\x1b\\\x1b[6n\x1b[16tHi\x1b[?2026l"
        );
        let replies = st.process_output(batch.as_bytes());
        // Image MUST be at (row=3, col=4), NOT (0, 0)!
        let placements = st.kitty.active_placements();
        assert_eq!(placements.len(), 1);
        assert_eq!((placements[0].row, placements[0].col), (3, 4));
        // CPR (4;5R) MUST precede CSI 16t (6;20;10t)!
        let rep = String::from_utf8(replies).unwrap();
        assert_eq!(rep, "\x1b[4;5R\x1b[6;20;10t");
        let rows = rows_to_strings(&st.emu.viewable_rows());
        assert_eq!(&rows[3][4..6], "Hi");
    }

    #[test]
    fn interrupted_escape_sequences_never_swallow_subsequent_text() {
        let cases: &[(&str, &[u8])] = &[
            ("csi", b"hello\x1b[12\x1b_Gi=1,a=q,s=1,v=1,f=24;AAAA\x1b\\World"),
            ("osc", b"hello\x1b]0;unterminated\x1b_Gi=1,a=q,s=1,v=1,f=24;AAAA\x1b\\World"),
            ("dcs", b"hello\x1bPunterminated\x1b_Gi=1,a=q,s=1,v=1,f=24;AAAA\x1b\\World"),
            ("apc", b"hello\x1b_Xunterminated\x1b_Gi=1,a=q,s=1,v=1,f=24;AAAA\x1b\\World"),
            ("esc", b"hello\x1b\x1b_Gi=1,a=q,s=1,v=1,f=24;AAAA\x1b\\World"),
        ];
        for (name, input) in cases {
            // Test byte-by-byte delivery to cover every possible chunk split.
            let mut st = TermState::new(40, 4, Profile::default());
            for b in *input {
                let _ = st.process_output(&[*b]);
            }
            let row0 = rows_to_strings(&st.emu.viewable_rows())[0].trim_end().to_string();
            assert_eq!(row0, "helloWorld", "failed interrupted {name} case");
        }
    }

    #[test]
    fn embedded_c0_controls_execute_without_breaking_escape_recognition() {
        let mut st = TermState::new(40, 4, Profile::default());
        // NUL between ESC and `[` must not break CSI 16t recognition; LF inside CSI 16t must move cursor down.
        let r1 = st.process_output(b"\x1b\x00[16t");
        assert_eq!(r1, b"\x1b[6;20;10t");
        let r2 = st.process_output(b"A\x1b[16\ntB");
        assert_eq!(r2, b"\x1b[6;20;10t");
        let rows = rows_to_strings(&st.emu.viewable_rows());
        assert_eq!(rows[0].trim_end(), "A");
        assert_eq!(rows[1].trim_end(), " B");
    }

    #[test]
    fn cursor_moves_and_kitty_placements_stay_synchronized_within_one_chunk() {
        let mut st = TermState::new(60, 20, Profile::default());
        let px = BASE64.encode([255u8, 0, 0, 255]);
        let seq = format!(
            "\x1b[3;5H\x1b_Ga=T,i=1,p=1,f=32,s=1,v=1,c=8,r=4,C=1,q=2;{px}\x1b\\\
             \x1b[3;20H\x1b_Ga=p,i=1,p=2,c=8,r=4,C=1,q=2\x1b\\\
             \x1b[10;1Hhello"
        );
        for chunk in seq.as_bytes().chunks(7) {
            let _ = st.process_output(chunk);
        }
        let placements = st.kitty.active_placements();
        assert_eq!(placements.len(), 2);
        assert_eq!((placements[0].row, placements[0].col), (2, 4));
        assert_eq!((placements[1].row, placements[1].col), (2, 19));
        assert_eq!(st.emu.cursor(), (5, 9));
    }

    #[test]
    fn alt_screen_scrolling_and_reverse_index_shift_placements() {
        let mut st = TermState::new(40, 6, Profile::default());
        let px = BASE64.encode([0u8, 255, 0, 255]);
        // Enter alt screen, place image at row 3, print newline at bottom row 5 -> image shifts to row 2!
        let _ = st.process_output(
            format!("\x1b[?1049h\x1b[4;1H\x1b_Ga=T,i=1,f=32,s=1,v=1,c=4,r=1,C=1,q=2;{px}\x1b\\\x1b[6;1H\n").as_bytes(),
        );
        assert_eq!(st.kitty.active_placements()[0].row, 2);

        // Set scroll region rows 2..5 (1-based 3..6), move to top of region (row 2), send ESC M (RI) -> image shifts down to row 3!
        let _ = st.process_output(b"\x1b[3;6r\x1b[3;1H\x1bM");
        assert_eq!(st.kitty.active_placements()[0].row, 3);
    }

    #[test]
    fn c0_under_origin_mode_and_margins_positions_cursor_accurately() {
        let mut st = TermState::new(30, 8, Profile::default());
        let px = BASE64.encode([0u8, 0, 255, 255]);
        // Margins rows 2..=4 (1-based 3..=5), enable Origin Mode (CSI ?6h) -> cursor starts at physical row 2, col 0.
        let _ = st.process_output(
            format!("\x1b[3;5r\x1b[?6h\x1b_Ga=T,i=1,f=32,s=1,v=1,c=4,r=1,C=0,q=2;{px}\x1b\\OK").as_bytes(),
        );
        // Physical row 2, cols 4..6 must hold "OK" (NOT row 4!).
        let rows = rows_to_strings(&st.emu.viewable_rows());
        assert_eq!(&rows[2][4..6], "OK");
    }

    #[test]
    fn utf8_bytes_like_0x9f_do_not_trigger_apc() {
        let mut st = TermState::new(20, 4, Profile::default());
        let _ = st.process_output("🚀 ok".as_bytes());
        let rows = rows_to_strings(&st.emu.viewable_rows());
        assert!(rows[0].starts_with("🚀 ok"), "{:?}", rows[0]);
    }

    #[test]
    fn resize_tracks_alacritty_row_shifts_and_recovers_from_scrollback() {
        let mut st = TermState::new(32, 6, Profile::default());
        let px = BASE64.encode([255u8, 0, 0, 255]);
        // Put MARK and an image on row 4 (1-based 5), cursor on row 5 (1-based 6).
        let _ = st.process_output(
            format!("\x1b[5;1HMARK \x1b_Ga=T,i=1,f=32,s=1,v=1,c=2,r=1,C=1,q=2;{px}\x1b\\\x1b[6;1Hbottom").as_bytes(),
        );
        assert_eq!(st.kitty.active_placements()[0].row, 4);

        // Shrink 32x6 -> 32x4: Alacritty pushes top 2 rows to scrollback so MARK moves from row 4 to row 2.
        let (_, old_cy) = st.emu.cursor();
        st.emu.resize(32, 4);
        let (_, new_cy) = st.emu.cursor();
        st.kitty.resize(32, 4, i32::from(new_cy) - i32::from(old_cy));
        let rows = rows_to_strings(&st.emu.viewable_rows());
        let mark_row = rows.iter().position(|r| r.contains("MARK")).unwrap();
        assert_eq!(st.kitty.active_placements()[0].row, mark_row as i32);

        // Grow back 32x4 -> 32x6: Alacritty restores scrollback so MARK and image move back to row 4!
        let (_, old_cy) = st.emu.cursor();
        st.emu.resize(32, 6);
        let (_, new_cy) = st.emu.cursor();
        st.kitty.resize(32, 6, i32::from(new_cy) - i32::from(old_cy));
        let rows = rows_to_strings(&st.emu.viewable_rows());
        let mark_row = rows.iter().position(|r| r.contains("MARK")).unwrap();
        assert_eq!(st.kitty.active_placements()[0].row, mark_row as i32);
        assert_eq!(mark_row, 4);
    }
}
