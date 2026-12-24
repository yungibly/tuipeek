//! End-to-end tests for Kitty Graphics Protocol rendering through the real `tuipeek` binary.

use std::path::Path;
use std::process::Command;

struct Tool {
    name: String,
    dir: std::path::PathBuf,
}

impl Tool {
    fn new(name: &str) -> Self {
        let dir = Path::new("/tmp").join(format!("tp-kitty-{}", std::process::id()));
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

struct PngFile(std::path::PathBuf);

impl PngFile {
    fn new(tag: &str) -> Self {
        Self(std::env::temp_dir().join(format!("tp-kitty-{tag}-{}.png", std::process::id())))
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }

    fn decode(&self) -> Pixels {
        let file = std::fs::File::open(&self.0).expect("open rendered PNG");
        let mut reader = png::Decoder::new(file).read_info().expect("decode PNG header");
        let mut rgb = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut rgb).expect("decode PNG frame");
        assert_eq!(info.color_type, png::ColorType::Rgb);
        Pixels {
            width: info.width as usize,
            rgb,
        }
    }
}

impl Drop for PngFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct Pixels {
    width: usize,
    rgb: Vec<u8>,
}

impl Pixels {
    fn at(&self, x: usize, y: usize) -> [u8; 3] {
        let i = (y * self.width + x) * 3;
        [self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]]
    }

    /// Center pixel of terminal cell `(row, col)` on a single `look --png` shot
    /// (10x20 cells, 10px left margin, 35px top margin = 10px margin + 25px header).
    fn look_cell_center(&self, row: usize, col: usize) -> [u8; 3] {
        let screen_x = 10;
        let screen_y = 10 + 25;
        self.at(screen_x + col * 10 + 5, screen_y + row * 20 + 10)
    }

    fn count_color(&self, target: [u8; 3], tol: u8) -> usize {
        self.rgb
            .chunks_exact(3)
            .filter(|p| {
                p[0].abs_diff(target[0]) <= tol
                    && p[1].abs_diff(target[1]) <= tol
                    && p[2].abs_diff(target[2]) <= tol
            })
            .count()
    }

    fn count_color_in_rect(&self, x0: usize, y0: usize, x1: usize, y1: usize, target: [u8; 3], tol: u8) -> usize {
        let mut count = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                let p = self.at(x, y);
                if p[0].abs_diff(target[0]) <= tol
                    && p[1].abs_diff(target[1]) <= tol
                    && p[2].abs_diff(target[2]) <= tol
                {
                    count += 1;
                }
            }
        }
        count
    }
}

#[test]
fn chunked_png_transmit_place_move_delete_and_pixel_rendering() {
    let t = Tool::new("chunked");
    let shot = PngFile::new("chunked");
    let app = r#"
import base64, struct, sys, termios, tty, zlib

def make_png(w, h, r, g, b):
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xffffffff)
    raw = b"".join(b"\x00" + bytes([r, g, b, 255]) * w for _ in range(h))
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b"")

tty.setraw(0)
sys.stdout.write("\x1b[?1049h\x1b[?25l\x1b[2J\x1b[1;1HGallery")
# Transmit a 40x40 pure red PNG in 128-byte chunks (a=t, f=100, t=d, m=1/m=0).
b64 = base64.b64encode(make_png(40, 40, 240, 20, 30)).decode()
for off in range(0, len(b64), 128):
    more = 1 if off + 128 < len(b64) else 0
    hdr = f"a=t,i=1,f=100,t=d,q=2,m={more}" if off == 0 else f"m={more},q=2"
    sys.stdout.write(f"\x1b_G{hdr};{b64[off:off+128]}\x1b\\")
# Place 4x2 cells (40x40 px at 10x20 cell metrics) at row 2, col 4.
sys.stdout.write("\x1b[3;5H\x1b_Ga=p,i=1,p=1,c=4,r=2,C=1,q=2\x1b\\")
sys.stdout.flush()

while True:
    k = sys.stdin.read(1)
    if k == "m":
        # Move the same (i=1, p=1) placement to row 5, col 10 without touching text!
        sys.stdout.write("\x1b[6;11H\x1b_Ga=p,i=1,p=1,c=4,r=2,C=1,q=2\x1b\\")
        sys.stdout.flush()
    elif k == "d":
        # Delete placement (i=1, p=1).
        sys.stdout.write("\x1b_Ga=d,d=i,i=1,p=1,q=2\x1b\\")
        sys.stdout.flush()
    elif k == "q":
        break
sys.stdout.write("\x1b[?25h\x1b[?1049l")
sys.stdout.flush()
"#;
    let out = t.expect(
        &["run", "--size", "40x12", "python3", "-c", app],
        0,
        &["Gallery", "images:", "id 1 p=1 at 2,4 (4x2 cells, 40x40 px)"],
    );
    assert!(out.contains("40x12"), "{out}");

    // Render PNG and verify exact red pixels appear at rows 2..4, cols 4..8!
    t.expect(&["look", "--png", shot.path()], 0, &["saved "]);
    let img = shot.decode();
    assert_eq!(img.look_cell_center(2, 4), [240, 20, 30]);
    assert_eq!(img.look_cell_center(3, 7), [240, 20, 30]);
    assert_ne!(img.look_cell_center(5, 10), [240, 20, 30]);

    // Move placement via keypress (text does NOT change, ONLY image moves!).
    t.expect(
        &["press", "m"],
        0,
        &["images changed, same text", "id 1 p=1 at 5,10 (4x2 cells, 40x40 px)"],
    );
    t.expect(&["look", "--png", shot.path()], 0, &["saved "]);
    let moved = shot.decode();
    assert_ne!(moved.look_cell_center(2, 4), [240, 20, 30], "old rect must be gone");
    assert_eq!(moved.look_cell_center(5, 10), [240, 20, 30], "new rect must be red");
    assert_eq!(moved.look_cell_center(6, 13), [240, 20, 30]);

    // Delete placement and verify all red pixels vanish.
    t.expect(&["press", "d"], 0, &["images changed, same text"]);
    t.expect(&["look", "--png", shot.path()], 0, &["saved "]);
    let cleared = shot.decode();
    assert_eq!(cleared.count_color([240, 20, 30], 5), 0);
}

#[test]
fn capability_probe_env_and_pixel_metrics_match_ghostty() {
    let t = Tool::new("probe");
    let app = r#"
import fcntl, os, select, struct, sys, termios, time, tty

tty.setraw(0)
ws = struct.unpack("HHHH", fcntl.ioctl(1, termios.TIOCGWINSZ, b"\x00" * 8))
# Pipeline Kitty query + CSI 16t (cell px) + XTVERSION + DA1 in one write.
sys.stdout.write("\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[16t\x1b[>0q\x1b[c")
sys.stdout.flush()
buf = b""
deadline = time.time() + 3.0
while not buf.endswith(b"c") and time.time() < deadline:
    r, _, _ = select.select([0], [], [], max(0.01, deadline - time.time()))
    if r:
        buf += os.read(0, 4096)
sys.stdout.write(f"\x1b[2J\x1b[HTP={os.environ.get('TERM_PROGRAM')} WS={ws[0]}x{ws[1]}:{ws[2]}x{ws[3]}\r\n")
sys.stdout.write("R=" + repr(buf.decode("latin1")))
sys.stdout.flush()
os.read(0, 1)
"#;
    let out = t.expect(
        &["run", "--size", "50x8", "python3", "-c", app],
        0,
        &[
            "TP=ghostty WS=8x50:500x160",
            r"\x1b_Gi=31;OK\x1b\\",
            r"\x1b[6;20;10t",
            r"\x1bP>|ghostty",
            r"\x1b[?6c",
        ],
    );
    // Kitty OK must arrive BEFORE DA1!
    let ok_idx = out.find("_Gi=31;OK").unwrap();
    let da_idx = out.find("[?6c").unwrap();
    assert!(ok_idx < da_idx, "Kitty reply must arrive before DA1:\n{out}");

    // `--env TERM_PROGRAM=` overrides the default cleanly.
    let t2 = Tool::new("probe-off");
    t2.expect(
        &["run", "--size", "40x5", "--env", "TERM_PROGRAM=", "sh", "-c", "printf 'TP=<%s>' \"$TERM_PROGRAM\"; sleep 10"],
        0,
        &["TP=<>"],
    );
}

#[test]
fn z_order_alt_screen_clear_and_film_render_real_image_pixels() {
    let t = Tool::new("layers");
    let shot = PngFile::new("layers");
    let film = PngFile::new("film");
    let app = r#"
import base64, sys, termios, tty

tty.setraw(0)
green = base64.b64encode(bytes([20, 220, 40]) * 100).decode()   # 10x10 RGB (f=24)
blue  = base64.b64encode(bytes([30, 80, 245, 255]) * 100).decode() # 10x10 RGBA (f=32)

# Primary screen: place green image at row 1, col 2 (2x1 cells, C=1).
sys.stdout.write("\x1b[2J\x1b[1;1HMain screen")
sys.stdout.write(f"\x1b[2;3H\x1b_Ga=T,i=1,f=24,s=10,v=10,c=2,r=1,C=1,q=2;{green}\x1b\\")
sys.stdout.flush()

while True:
    k = sys.stdin.read(1)
    if k == "a":
        # Enter alt screen: main green image disappears; draw full-block text covered by z=0 blue vs z=-1 blue.
        sys.stdout.write("\x1b[?1049h\x1b[?25l\x1b[2J\x1b[1;1HAlt screen")
        sys.stdout.write("\x1b[3;3H██  ██")
        sys.stdout.write(f"\x1b[3;3H\x1b_Ga=T,i=2,f=32,s=10,v=10,c=2,r=1,C=1,z=-1,q=2;{blue}\x1b\\")
        sys.stdout.write(f"\x1b[3;7H\x1b_Ga=T,i=3,f=32,s=10,v=10,c=2,r=1,C=1,z=0,q=2;{blue}\x1b\\")
        sys.stdout.flush()
    elif k == "c":
        # Screen clear removes alt placements.
        sys.stdout.write("\x1b[2J\x1b[1;1HCleared")
        sys.stdout.flush()
    elif k == "b":
        # Leave alt screen: main green image comes back!
        sys.stdout.write("\x1b[?25h\x1b[?1049l")
        sys.stdout.flush()
    elif k == "q":
        break
"#;
    t.expect(&["run", "--size", "40x8", "python3", "-c", app], 0, &["Main screen", "id 1 at 1,2"]);
    t.expect(&["look", "--png", shot.path()], 0, &["saved "]);
    assert_eq!(shot.decode().look_cell_center(1, 2), [20, 220, 40]);

    // Enter alt screen while filming!
    t.expect(&["press", "a", "--film", film.path(), "--frames", "4", "--every", "40ms"], 0, &["Alt screen", "saved "]);
    let film_px = film.decode();
    assert!(film_px.count_color([20, 220, 40], 10) > 100, "film must contain the initial main-screen green frame");
    assert!(film_px.count_color([30, 80, 245], 10) > 100, "film must contain the alt-screen blue frame");

    // Check z-order on alt screen!
    t.expect(&["look", "--png", shot.path()], 0, &["saved "]);
    let alt_img = shot.decode();
    // Main green image must NOT appear on alt screen.
    assert_eq!(alt_img.count_color([20, 220, 40], 10), 0);
    // At (2, 2): z=-1 sits BEHIND `██` -> fg color (bright grey, NOT blue!).
    assert_ne!(alt_img.look_cell_center(2, 2), [30, 80, 245]);
    // At (2, 6): z=0 sits ABOVE `██` -> pure blue!
    assert_eq!(alt_img.look_cell_center(2, 6), [30, 80, 245]);

    // CSI 2 J clears alt placements.
    t.expect(&["press", "c"], 0, &["Cleared"]);
    t.expect(&["look", "--png", shot.path()], 0, &["saved "]);
    assert_eq!(shot.decode().count_color([30, 80, 245], 10), 0);

    // Leaving alt screen restores main green placement!
    t.expect(&["press", "b"], 0, &["Main screen", "id 1 at 1,2"]);
    t.expect(&["look", "--png", shot.path()], 0, &["saved "]);
    assert_eq!(shot.decode().look_cell_center(1, 2), [20, 220, 40]);
}

#[test]
fn c0_placement_advances_cursor_and_sizes_png_renders_images() {
    let t = Tool::new("c0");
    let sizes_shot = PngFile::new("sizes");
    let app = r#"
import base64, sys, termios, tty

tty.setraw(0)
orange = base64.b64encode(bytes([245, 130, 20, 255]) * 400).decode() # 20x20 RGBA
sys.stdout.write("\x1b[2J\x1b[2;3H")
# C=0 (default): 2x1 cells at (row 1, col 2) -> cursor moves to (row 1, col 4).
sys.stdout.write(f"\x1b_Ga=T,i=1,f=32,s=20,v=20,c=2,r=1,C=0,q=2;{orange}\x1b\\Caption")
sys.stdout.flush()
sys.stdin.read(1)
"#;
    let out = t.expect(&["run", "--size", "40x8", "python3", "-c", app], 0, &["  1      Caption", "id 1 at 1,2"]);
    assert!(out.contains("cursor at 1,11"), "{out}");

    // `sizes --png` renders Kitty placements on EVERY resized panel independently!
    t.expect(&["sizes", "40x8", "60x12", "--png", sizes_shot.path()], 0, &["saved "]);
    let sheet = sizes_shot.decode();
    let height = sheet.rgb.len() / (sheet.width * 3);
    // Layout stacks 60x12 and 40x8 vertically (620x490): verify BOTH top and bottom panels render orange pixels!
    let mid_y = height / 2;
    assert!(sheet.count_color_in_rect(0, 0, sheet.width, mid_y, [245, 130, 20], 15) >= 100, "top panel missing orange image");
    assert!(sheet.count_color_in_rect(0, mid_y, sheet.width, height, [245, 130, 20], 15) >= 100, "bottom panel missing orange image");
}

#[test]
fn replay_detects_changed_image_pixels_and_synchronized_update_positions_image() {
    let t = Tool::new("replay-img");
    let shot = PngFile::new("replay-img");
    let color_file = std::env::temp_dir().join(format!("tp-kitty-color-{}.txt", std::process::id()));
    std::fs::write(&color_file, "250,10,10").unwrap();
    let app = r#"
import base64, sys, termios, tty

r, g, b = (int(x) for x in open(sys.argv[1]).read().strip().split(","))
tty.setraw(0)
px = base64.b64encode(bytes([r, g, b, 255]) * 400).decode()
# Wrap cursor move + Kitty image inside Synchronized Output (CSI ?2026h ... CSI ?2026l)!
sys.stdout.write(f"\x1b[?2026h\x1b[2J\x1b[1;1HTitle\x1b[3;5H\x1b_Ga=T,i=1,f=32,s=20,v=20,c=2,r=1,C=1,q=2;{px}\x1b\\\x1b[?2026l")
sys.stdout.flush()
sys.stdin.read(1)
"#;
    let cf = color_file.to_str().unwrap();
    t.expect(&["run", "--size", "40x8", "python3", "-c", app, cf], 0, &["Title", "id 1 at 2,4"]);
    t.expect(&["look", "--png", shot.path()], 0, &["saved "]);
    assert_eq!(shot.decode().look_cell_center(2, 4), [250, 10, 10]);

    // Replay without edits -> truly identical!
    t.expect(&["replay"], 0, &["identical to the one you last saw"]);

    // Change the pixel color from red to blue -> replay MUST report the change!
    std::fs::write(&color_file, "10,20,245").unwrap();
    let out = t.expect(&["replay"], 0, &["changed row 2", "images changed, same text"]);
    assert!(!out.contains("identical"), "{out}");
    t.expect(&["look", "--png", shot.path()], 0, &["saved "]);
    assert_eq!(shot.decode().look_cell_center(2, 4), [10, 20, 245]);
    std::fs::remove_file(&color_file).unwrap();
}

#[test]
fn sizes_reports_image_lost_on_resize() {
    let t = Tool::new("sizes-lost");
    let app = r#"
import base64, signal, sys, termios, tty

tty.setraw(0)
px = base64.b64encode(bytes([220, 30, 30, 255]) * 100).decode()
sys.stdout.write(f"\x1b[2J\x1b[1;1Hhello\x1b[2;1H\x1b_Ga=T,i=1,f=32,s=10,v=10,c=2,r=1,C=1,q=2;{px}\x1b\\")
sys.stdout.flush()
def on_resize(*_):
    sys.stdout.write("\x1b_Ga=d,d=a,q=2\x1b\\")
    sys.stdout.flush()
signal.signal(signal.SIGWINCH, on_resize)
while True:
    try:
        if sys.stdin.read(1) == "q":
            break
    except InterruptedError:
        continue
"#;
    t.expect(&["run", "--size", "36x6", "python3", "-c", app], 0, &["hello", "id 1 at 1,0"]);
    let out = t.expect(&["sizes", "50x6"], 1, &["images changed on resize (1 -> 0)"]);
    assert!(!out.contains("same as before"), "{out}");
}
