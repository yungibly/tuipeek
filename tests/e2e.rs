//! Drives real apps through the real binary.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

struct Tool {
    name: String,
    dir: std::path::PathBuf,
}

impl Tool {
    fn new(name: &str) -> Self {
        let dir = Path::new("/tmp").join(format!("tp-e2e-{}", std::process::id()));
        Tool { name: name.into(), dir }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tuipeek"));
        command.args(args).env("TUIPEEK_SESSION", &self.name).env("TUIPEEK_DIR", &self.dir);
        command.current_dir(env!("CARGO_MANIFEST_DIR"));
        command
    }

    fn call(&self, args: &[&str]) -> (i32, String) {
        let out = self.command(args).output().expect("run tuipeek");
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Run a command and require its exit code and every one of these texts.
    #[track_caller]
    fn expect(&self, args: &[&str], code: i32, texts: &[&str]) -> String {
        let (got, out) = self.call(args);
        assert_eq!(got, code, "{args:?} gave:\n{out}");
        for text in texts {
            assert!(out.contains(text), "{args:?}: no {text:?} in:\n{out}");
        }
        out
    }
}

impl Drop for Tool {
    fn drop(&mut self) {
        self.call(&["stop"]);
    }
}

const fn odd<'a>(mode: &'a str, arg: &'a str) -> [&'a str; 7] {
    ["run", "--size", "60x8", "python3", "tests/apps/odd.py", mode, arg]
}

const MENU: [&str; 5] = ["run", "--size", "60x12", "python3", "tests/apps/menu.py"];

#[test]
fn first_screen_shows_the_selection() {
    let t = Tool::new("first");
    t.expect(&MENU, 0, &["Configure network", "highlighted:\n  row 2 \"Install packages\" (reverse)"]);
}

#[test]
fn moving_the_selection_is_reported_and_only_that() {
    let t = Tool::new("move");
    t.call(&MENU);
    let out = t.expect(
        &["press", "Down"],
        0,
        &["changed rows 2-3", "row 2 \"Install packages\": reverse -> plain", "row 3 \"Configure network\": plain -> reverse"],
    );
    assert!(!out.contains("Set hostname") && out.lines().count() <= 5, "only the news, please:\n{out}");
}

#[test]
fn a_misspelt_key_is_refused_before_anything_is_sent() {
    let t = Tool::new("typo");
    t.call(&MENU);
    t.expect(&["do", "press:Down", "press:Dwn"], 2, &["Did you mean Down?"]);
    t.expect(&["look"], 0, &["row 2 \"Install packages\" (reverse)"]);
}

#[test]
fn steps_wait_for_slow_work_and_click_picks_the_row() {
    let t = Tool::new("steps");
    t.call(&MENU);
    t.expect(&["click", "Set hostname"], 0, &["row 4 \"Set hostname\": plain -> reverse"]);
    t.expect(&["do", "press:Enter", "wait:Done: Set hostname"], 0, &["  7  Done: Set hostname"]);
    t.expect(&["press", "z"], 0, &["nothing changed"]);
}

#[test]
fn a_failed_wait_says_what_was_there_instead() {
    let t = Tool::new("near");
    t.call(&MENU);
    t.expect(&["wait", "Instal packages", "--timeout", "0.3"], 1, &["FAILED", "closest text is \"Install packages\" on row 2"]);
}

#[test]
fn a_crash_shows_the_traceback_and_fails() {
    let t = Tool::new("crash");
    t.call(&MENU);
    t.expect(&["press", "x"], 1, &["exited with code 1", "ValueError: boom"]);
    let again = t.expect(&["press", "Down"], 1, &["the app has exited"]);
    assert!(!again.contains("boom"), "once is enough:\n{again}");
    t.expect(&["replay"], 1, &["exited with code 1", "ValueError: boom"]);
}

#[test]
fn sizes_finds_the_crash_and_comes_back() {
    let t = Tool::new("sizes");
    t.call(&MENU);
    t.call(&["press", "Down"]);
    t.expect(&["sizes", "80x24", "20x10"], 1, &["80x24: ok", "20x10: THE APP EXITED", "too narrow", "back at 60x12: same as before"]);
    t.expect(&["look"], 0, &["row 3 \"Configure network\" (reverse)"]);
}

#[test]
fn replay_returns_to_the_same_place_and_shows_the_edit() {
    let t = Tool::new("replay");
    let label = std::env::temp_dir().join(format!("tp-label-{}", std::process::id()));
    std::fs::write(&label, "Configure network").unwrap();
    let mut run = MENU.to_vec();
    run.push(label.to_str().unwrap());
    t.call(&run);
    t.call(&["press", "Down"]);
    t.expect(&["replay"], 0, &["repeated 1 step", "identical to the one you last saw"]);
    std::fs::write(&label, "Set up network").unwrap();
    let out = t.expect(&["replay"], 0, &["changed row 3", "Set up network"]);
    assert!(!out.contains("Install packages"), "{out}");
    std::fs::remove_file(label).unwrap();
}

#[test]
fn a_spinner_does_not_hold_things_up() {
    let t = Tool::new("spin");
    let app = r#"printf '\033[2J\033[Hbody'; while :; do for c in 1 2 3 4; do printf "\033[5;1H$c loading"; sleep 0.05; done; done"#;
    t.expect(&["run", "--size", "40x8", "sh", "-c", app], 0, &["body", "STILL CHANGING on row 4"]);
}

#[test]
fn no_session_and_bad_program_are_clear() {
    let t = Tool::new("none");
    t.expect(&["press", "Down"], 3, &["no session \"none\""]);
    t.expect(&["run", "no-such-program-here"], 2, &["could not start \"no-such-program-here\""]);
    t.expect(&["press", "Down"], 3, &["no session"]);
}

#[test]
fn a_key_that_does_nothing_is_named() {
    let t = Tool::new("dead");
    t.call(&MENU);
    let out = t.expect(&["press", "Down", "z", "Down"], 0, &["no visible reaction to: press z\n"]);
    assert!(out.contains("row 4 \"Set hostname\": plain -> reverse"), "{out}");
}

#[test]
fn tabs_used_to_move_the_cursor_keep_columns_aligned() {
    let t = Tool::new("tabs");
    let app = r"printf '\033[2J\033[H|\t\t|\n|               |'; sleep 30";
    let out = t.expect(&["run", "--size", "30x5", "sh", "-c", app], 0, &["  0  |               |\n"]);
    assert!(!out.contains('\t'), "{out}");
}

#[test]
fn a_light_terminal_answers_as_one() {
    let t = Tool::new("light");
    // Ask for the background colour the way real apps do (OSC 11).
    let app = "import sys,termios,tty; tty.setraw(0); sys.stdout.write('\x1b]11;?\x07'); sys.stdout.flush(); a=''\nwhile not a.endswith(('\x07','\\\\')): a+=sys.stdin.read(1)\nprint('answer', a[5:-1], end='', flush=True); sys.stdin.read(1)";
    t.expect(&["run", "--light", "--size", "50x5", "python3", "-c", app], 0, &["rgb:fbfb/fbfb/fafa"]);
}

#[test]
fn a_drag_travels_and_can_be_held() {
    let t = Tool::new("drag");
    t.call(&["run", "--size", "40x6", "python3", "tests/apps/drag.py"]);
    t.expect(&["drag", "card A", "slot B", "--hold"], 0, &["button down moves 8"]);
    t.expect(&["release"], 0, &["button up"]);
    t.expect(&["release"], 1, &["not held"]);
}

#[test]
fn a_slow_reaction_is_waited_for_and_a_very_slow_one_owned_up_to() {
    let t = Tool::new("slow");
    t.call(&odd("slow", "0.7"));
    t.expect(&["press", "a"], 0, &["got a"]);
    let t = Tool::new("slower");
    t.call(&odd("slow", "1.3"));
    t.expect(&["press", "a"], 0, &["nothing changed within 1."]);
    std::thread::sleep(Duration::from_millis(600));
    t.expect(&["press", "b"], 0, &["got a", "row 1 changed before this command, probably a late reaction"]);
}

#[test]
fn replay_sends_keys_only_once_the_app_is_ready_for_them() {
    let t = Tool::new("load");
    t.expect(&odd("loading", ""), 0, &["Loading..."]);
    std::thread::sleep(Duration::from_millis(1000));
    t.expect(&["press", "j", "j"], 0, &["item 2"]);
    t.expect(&["replay"], 0, &["identical to the one you last saw"]);
}

#[test]
fn wait_is_not_satisfied_by_old_text() {
    let t = Tool::new("old");
    t.call(&odd("job", ""));
    t.expect(&["do", "press:r", "wait:Done"], 0, &["Done: run 1"]);
    let out = t.expect(&["do", "press:r", "wait:Done"], 0, &["Done: run 2"]);
    assert!(!out.contains("note:"), "{out}");
    t.expect(&["wait", "ready"], 0, &["note: \"ready\" was already there before `press r`"]);
}

#[test]
fn typing_arrives_key_by_key_and_pasting_in_one_piece() {
    let t = Tool::new("keys");
    t.call(&odd("reads", ""));
    t.expect(&["type", "ab c"], 0, &["'a' 'b' ' ' 'c'"]);
    t.expect(&["paste", "x\ny"], 0, &["'c' 'x\\ry'"]);
}

#[test]
fn stop_gets_through_to_a_session_that_is_stuck() {
    let t = Tool::new("stuck");
    t.call(&odd("deaf", ""));
    let long = "x".repeat(20_000);
    let mut typing = t.command(&["paste", &long]).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let start = Instant::now();
    t.expect(&["stop"], 0, &["stopped stuck"]);
    assert!(start.elapsed() < Duration::from_secs(4), "{:?}", start.elapsed());
    typing.wait().unwrap();
}

#[test]
fn a_killed_command_does_not_hold_up_the_next() {
    let t = Tool::new("killed");
    t.call(&MENU);
    let mut waiting = t.command(&["wait", "Never", "--timeout", "30"]).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    waiting.kill().unwrap();
    waiting.wait().unwrap();
    let start = Instant::now();
    t.expect(&["look"], 0, &["Install packages"]);
    assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
}

#[test]
fn starting_five_at_once_leaves_one() {
    let t = Tool::new("five");
    let marker = format!("five-{}", std::process::id());
    let runs: Vec<_> = (0..5).map(|_| t.command(&odd("deaf", &marker)).stdout(Stdio::piped()).spawn().unwrap()).collect();
    for run in runs {
        let out = run.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    }
    let alive = |marker: &str| {
        let ps = Command::new("ps").args(["-eo", "args"]).output().unwrap();
        String::from_utf8_lossy(&ps.stdout).lines().filter(|l| l.contains("odd.py") && l.contains(marker)).count()
    };
    assert_eq!(alive(&marker), 1);
    t.call(&["stop"]);
    assert_eq!(alive(&marker), 0);
}

#[test]
fn losing_the_terminal_is_an_error_not_an_empty_screen() {
    let t = Tool::new("copy");
    t.call(&odd("copy", ""));
    t.expect(&["press", "c"], 1, &["lost sight of the app"]);
    t.expect(&["look"], 1, &["lost sight of the app"]);
    let app = std::env::temp_dir().join(format!("tp-gone-{}", std::process::id()));
    std::fs::write(&app, "#!/bin/sh\ncat\n").unwrap();
    std::fs::set_permissions(&app, std::fs::Permissions::from_mode(0o755)).unwrap();
    t.call(&["run", app.to_str().unwrap()]);
    std::fs::remove_file(&app).unwrap();
    t.expect(&["replay"], 1, &["could not start"]);
    t.expect(&["press", "x"], 1, &["the app is not running", "tuipeek replay"]);
}

#[test]
fn the_app_sees_our_terminal_not_the_one_we_were_called_from() {
    let t = Tool::new("env");
    let out = t.command(&odd("size", "")).env("COLUMNS", "33").env("NO_COLOR", "1").output().unwrap();
    let out = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.contains("COLUMNS=None NO_COLOR=None"), "{out}");
}

#[test]
fn a_terminal_left_raw_is_noticed() {
    let t = Tool::new("raw");
    t.call(&odd("messy", ""));
    t.expect(&["press", "x"], 0, &["terminal not restored on exit: kitty keyboard mode still on, still in raw mode"]);
    t.call(&odd("reads", ""));
    let list = t.call(&["list"]).1;
    assert!(list.contains("raw  running"), "{list}");
}

#[test]
fn pictures_are_pngs() {
    let t = Tool::new("png");
    t.call(&MENU);
    let file = std::env::temp_dir().join(format!("tp-{}.png", std::process::id()));
    let path = file.to_str().unwrap();
    for args in [&["look", "--png", path, "--ruler"][..], &["sizes", "60x12", "80x24", "--png", path][..]] {
        t.expect(args, 0, &["saved ", " pixels)"]);
        assert!(std::fs::read(&file).unwrap().starts_with(b"\x89PNG"));
    }
    std::fs::remove_file(file).unwrap();
}

#[test]
fn an_app_that_asks_for_the_old_mouse_format_gets_it() {
    let t = Tool::new("mouse");
    t.call(&odd("oldmouse", ""));
    t.expect(&["click", "2,5"], 0, &[r"'\x1b[M &#' '\x1b[M#&#'"]);
}

#[test]
fn an_app_that_clears_the_screen_before_it_ends_is_seen_to_exit() {
    let t = Tool::new("fades");
    t.call(&odd("fades", ""));
    t.expect(&["press", "q"], 0, &["the app exited with code 0"]);
}

#[test]
fn one_row_is_a_size_too() {
    let t = Tool::new("tiny");
    t.call(&MENU);
    t.expect(&["sizes", "20x1", "40x12"], 1, &["20x1", "40x12"]);
    t.expect(&["resize", "1x1"], 2, &["2x1 up to 1000x1000"]);
}

#[test]
fn a_pause_to_compute_is_not_the_end_of_a_repaint() {
    let t = Tool::new("ponders");
    t.call(&odd("ponders", ""));
    t.expect(&["press", "x"], 0, &["first half", "second half"]);
}

#[test]
fn earlier_output_wrapped_by_the_terminal_is_not_the_apps_layout() {
    let t = Tool::new("inline");
    let app = ["run", "--size", "80x16", "python3", "tests/apps/inline.py"];
    t.call(&app);
    let out = t.expect(&["sizes", "60x18", "80x24", "120x30", "80x6"], 0, &[
        "60x18: ok", "80x24: ok", "120x30: ok", "80x6: ok", "earlier output, not checked", "stray lines", "> type here",
    ]);
    assert!(!out.contains("runs off"), "{out}");
    assert!(!t.expect(&["look"], 0, &["prompt"]).contains("problems"));
    assert!(!t.expect(&["resize", "80x30"], 0, &["card 1"]).contains("problems"));
    // Half a card at the top is scrolling, not a view that is too tall.
    assert!(!t.expect(&["press", "Enter"], 0, &["card 4"]).contains("cut off"));

    // Nor is what a shell shows.
    t.call(&["run", "--size", "60x12", "sh", "-c", "seq -s ' ' 40; cat"]);
    t.expect(&["sizes", "50x12"], 0, &["50x12: ok", "same as before"]);

    t.call(&[&app[..], &["broken"]].concat());
    t.expect(&["sizes", "60x18"], 1, &["right border drawn 1 col too far left"]);
}

#[test]
fn brief_is_one_line_and_what_is_wrong() {
    let t = Tool::new("brief");
    t.call(&MENU);
    let out = t.expect(&["press", "ArrowDown", "--brief"], 0, &["changed rows"]);
    assert_eq!(out.lines().count(), 1, "{out}");
    let out = t.expect(&["resize", "50x12", "--brief"], 0, &["50x12"]);
    assert_eq!(out.lines().count(), 1, "{out}");
}

#[test]
fn several_steps_report_what_was_wrong_on_the_way() {
    let t = Tool::new("glitch");
    t.call(&odd("glitch", ""));
    let out = t.expect(&["do", "press:a", "press:b", "--brief"], 0, &["problem on the way, after press a: box at row 0", "too far right"]);
    assert!(!out.contains("problems:"), "{out}");
}

const MOTION: [&str; 5] = ["run", "--size", "60x12", "python3", "tests/apps/motion.py"];

/// A picture that is not there yet, and is gone after the test.
struct Sheet(std::path::PathBuf);

impl Sheet {
    fn new(name: &str) -> Self {
        Sheet(std::env::temp_dir().join(format!("tp-{name}-{}.png", std::process::id())))
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }

    #[track_caller]
    fn pixels(&self) -> usize {
        let png = png::Decoder::new(std::fs::File::open(&self.0).expect("a picture")).read_info().unwrap();
        png.info().width as usize * png.info().height as usize
    }
}

impl Drop for Sheet {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn general_options_go_with_run_and_before_any_command() {
    let t = Tool::new("general");
    let started = |out: String| assert_eq!(out.lines().filter(|l| !l.starts_with("(stopped")).count(), 1, "{out}");
    started(t.expect(&["run", "--brief", "--quiet", "50", "--size", "60x12", "python3", "tests/apps/menu.py"], 0, &["60x12"]));
    started(t.expect(&[&["--brief", "--quiet", "50ms"][..], &MENU].concat(), 0, &["60x12"]));
    let out = t.expect(&["--brief", "press", "Down"], 0, &["changed rows 2-3"]);
    assert_eq!(out.lines().count(), 1, "{out}");
    t.expect(&["replay", "--brief"], 0, &["identical"]);
    t.expect(&["--size", "60x12", "run", "sh"], 2, &["--size goes after the command"]);
    t.expect(&["--brief"], 2, &["needs a command after it"]);
    t.expect(&["--brief", "-n"], 2, &["-n needs a value"]);
    t.expect(&["-n", "nobody", "--brief", "press", "Down"], 3, &["no session \"nobody\""]);
}

#[test]
fn a_look_can_be_had_while_everything_moves() {
    let t = Tool::new("now");
    let sheet = Sheet::new("now");
    t.call(&MOTION);
    t.expect(&["press", "w", "--brief"], 0, &["STILL CHANGING on rows 0-11"]);
    let start = Instant::now();
    t.expect(&["look", "--now"], 0, &["60x12\n", "░▒▓█"]);
    t.expect(&["look", "--now", "--png", sheet.path()], 0, &["saved "]);
    assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
}

#[test]
fn a_film_shows_the_motion_that_a_key_sets_off() {
    let t = Tool::new("film");
    let (film, still) = (Sheet::new("film"), Sheet::new("still"));
    let long = ["--frames", "20", "--every", "80ms"];
    t.expect(&[&["run", "--film", film.path()], &long[..], &MOTION[1..]].concat(), 0, &["Motion", "film of the start (20 moments, 0-", "still from"]);
    t.expect(&["press", "z", "--film", still.path(), "--frames", "3"], 0, &["film of `press z` (3 moments", "nothing moved"]);
    // The key before it has had its time, and the wait after it is part of it.
    let steps = ["do", "press:z", "press:s", "wait:slide", "--film", film.path()];
    t.expect(&[&steps[..], &long].concat(), 0, &["film of `press s` (20 moments", "changes on row 2, still from"]);
    assert!(film.pixels() > still.pixels() * 3);
    t.expect(&["replay", "--film", film.path()], 0, &["identical", "film of `press s` (12 moments", "changes on row 2"]);
    t.expect(&["press", "w", "--brief", "--film", film.path(), "--ruler"], 0, &["still moving at the end"]);
    let out = t.expect(&["look", "--film", film.path(), "--frames", "4"], 0, &["film (4 moments", "still moving at the end"]);
    assert_eq!(out.lines().count(), 2, "{out}");
    t.expect(&["do", "press:s", "press:q", "--film", film.path()], 0, &["exited with code 0", "film of `press q`", "the app had exited by"]);
    t.expect(&["look", "--film", film.path()], 0, &["left behind"]);
}

#[test]
fn no_film_without_the_key_it_is_about() {
    let t = Tool::new("missed");
    let sheet = Sheet::new("nofilm");
    t.call(&MENU);
    t.expect(&["do", "click:Nope", "press:Down", "--film", sheet.path()], 1, &["FAILED step 1 of 2", "no film was made"]);
    t.expect(&["click", "Nope", "--film", sheet.path()], 1, &["no film was made"]);
    assert!(!sheet.0.exists());
    assert!(!t.expect(&["press", "Down"], 0, &["changed rows"]).contains("film"));
    t.expect(&["press", "Down", "--every", "20"], 2, &["--every goes with --film"]);
    t.expect(&["press", "Down", "--film", "x.png", "--frames", "1"], 2, &["2 to 60"]);
    t.expect(&["look", "--film", "x.png", "--color"], 2, &["nothing else"]);
}
