//! The screen as an agent needs to see it: text, plus the things text hides
//! (highlights, style changes) and the things that are easy to miss (what
//! changed, borders that do not line up).

use crate::kitty::Placement;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use tui_test::CellColor;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Style {
    pub fg: CellColor,
    pub bg: CellColor,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub inverse: bool,
}

impl Default for Style {
    fn default() -> Self {
        Style {
            fg: CellColor::Default,
            bg: CellColor::Default,
            bold: false,
            dim: false,
            italic: false,
            underline: false,
            strike: false,
            inverse: false,
        }
    }
}

const NAMES: [&str; 16] = [
    "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white", "bright-black",
    "bright-red", "bright-green", "bright-yellow", "bright-blue", "bright-magenta", "bright-cyan",
    "bright-white",
];

pub fn color_name(color: &CellColor) -> String {
    match color {
        CellColor::Default => "default".into(),
        CellColor::Indexed(i) if *i < 16 => NAMES[*i as usize].into(),
        CellColor::Indexed(i) => {
            let [r, g, b] = indexed(*i);
            format!("#{r:02x}{g:02x}{b:02x}")
        }
        CellColor::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
    }
}

impl Style {
    /// Name the style, leaving out colours that match ordinary text (`base`).
    pub fn describe(&self, base: &Style) -> String {
        let mut out = Vec::new();
        let (fg, bg) = (color_name(&self.fg), color_name(&self.bg));
        match (self.fg == base.fg, self.bg == base.bg) {
            (true, true) => {}
            (false, true) => out.push(fg),
            _ => out.push(format!("{fg} on {bg}")),
        }
        for (on, name) in [
            (self.inverse, "reverse"),
            (self.bold, "bold"),
            (self.dim, "dim"),
            (self.italic, "italic"),
            (self.underline, "underline"),
            (self.strike, "strike"),
        ] {
            if on {
                out.push(name.into());
            }
        }
        if out.is_empty() {
            "plain".into()
        } else {
            out.join(" ")
        }
    }

    /// Text colour, weight and so on cannot be seen on an empty cell.
    pub fn on_blank(self) -> Style {
        if self.inverse || self.underline || self.strike {
            self
        } else {
            Style { bg: self.bg, ..Style::default() }
        }
    }

    /// What fills the cell once reverse video is applied.
    fn fill(&self) -> (bool, &CellColor) {
        if self.inverse {
            // A reversed default foreground is not the default background.
            (self.fg == CellColor::Default, &self.fg)
        } else {
            (false, &self.bg)
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Cell {
    /// Empty for the second column of a wide character.
    pub ch: String,
    pub style: Style,
}

/// How much of the mouse an app has asked to hear about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mouse {
    #[default]
    Off,
    Clicks,
    Drags,
    Motion,
}

#[derive(Clone, Debug, Default)]
pub struct Screen {
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<Cell>,
    /// Row and column, only while the cursor is shown.
    pub cursor: Option<(usize, usize)>,
    pub title: Option<String>,
    pub exited: Option<i32>,
    pub signal: Option<String>,
    pub mouse: Mouse,
    /// Wants to be told what was pasted and what was typed.
    pub paste: bool,
    pub alternate: bool,
    /// Terminal features still switched on, in words, for after the app exits.
    pub left_on: Vec<String>,
    pub palette: Palette,
    /// Active Kitty Graphics Protocol placements visible on this screen, in paint order.
    pub placements: Vec<Placement>,
}

pub type Rgb = [u8; 3];

/// What the named colours look like. A muted modern theme, because the classic
/// VGA one makes any app look worse than it will on the user's screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Palette {
    pub fg: Rgb,
    pub bg: Rgb,
    pub cursor: Rgb,
    pub ansi: [Rgb; 16],
    /// Slots the app itself redefined (OSC 4).
    pub changed: BTreeMap<u8, Rgb>,
}

impl Default for Palette {
    fn default() -> Self {
        Palette {
            fg: [0xd8, 0xdb, 0xe2],
            bg: [0x16, 0x18, 0x1d],
            cursor: [0xd8, 0xdb, 0xe2],
            ansi: [
                [0x2a, 0x2e, 0x37], [0xe0, 0x6c, 0x75], [0x98, 0xc3, 0x79], [0xe5, 0xc0, 0x7b],
                [0x61, 0xaf, 0xef], [0xc6, 0x78, 0xdd], [0x56, 0xb6, 0xc2], [0xc8, 0xcc, 0xd4],
                [0x6b, 0x72, 0x80], [0xf0, 0x8a, 0x92], [0xb1, 0xd9, 0x95], [0xf2, 0xd3, 0x97],
                [0x84, 0xc2, 0xf7], [0xd6, 0x97, 0xe8], [0x7a, 0xcc, 0xd6], [0xf5, 0xf7, 0xfa],
            ],
            changed: BTreeMap::new(),
        }
    }
}

impl Palette {
    pub fn light() -> Self {
        Palette {
            fg: [0x2b, 0x2f, 0x38],
            bg: [0xfb, 0xfb, 0xfa],
            cursor: [0x2b, 0x2f, 0x38],
            ansi: [
                [0x2b, 0x2f, 0x38], [0xc4, 0x31, 0x3f], [0x3d, 0x85, 0x2d], [0xa0, 0x6a, 0x00],
                [0x1f, 0x67, 0xc9], [0x9a, 0x32, 0xb8], [0x0b, 0x7e, 0x8c], [0xc9, 0xcc, 0xd2],
                [0x7a, 0x80, 0x8c], [0xdb, 0x4b, 0x58], [0x4f, 0x9e, 0x3e], [0xba, 0x80, 0x10],
                [0x3a, 0x80, 0xe0], [0xb1, 0x50, 0xcc], [0x1a, 0x96, 0xa5], [0xff, 0xff, 0xff],
            ],
            changed: BTreeMap::new(),
        }
    }

    pub fn rgb(&self, color: &CellColor, default: Rgb) -> Rgb {
        match color {
            CellColor::Default => default,
            CellColor::Rgb(r, g, b) => [*r, *g, *b],
            CellColor::Indexed(i) => self.changed.get(i).copied().unwrap_or_else(|| match i {
                0..=15 => self.ansi[*i as usize],
                _ => indexed(*i),
            }),
        }
    }

    /// The colours a cell really shows, as (text, background).
    pub fn drawn(&self, style: &Style) -> (Rgb, Rgb) {
        let (fg, bg) = (self.rgb(&style.fg, self.fg), self.rgb(&style.bg, self.bg));
        let (fg, bg) = if style.inverse { (bg, fg) } else { (fg, bg) };
        if !style.dim {
            return (fg, bg);
        }
        let mix = |f: u8, b: u8| ((f as u16 * 2 + b as u16) / 3) as u8;
        ([mix(fg[0], bg[0]), mix(fg[1], bg[1]), mix(fg[2], bg[2])], bg)
    }
}

/// Slots 16-255: the colour cube and the greys, the same everywhere.
fn indexed(i: u8) -> Rgb {
    if i >= 232 {
        return [8 + (i - 232) * 10; 3];
    }
    let step = |n: u8| if n == 0 { 0 } else { 55 + n * 40 };
    let n = i - 16;
    [step(n / 36), step(n / 6 % 6), step(n % 6)]
}

/// Text on one row together with the column each character starts at.
struct Line {
    chars: Vec<char>,
    cols: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub row: usize,
    pub col: usize,
    pub width: usize,
}

impl Screen {
    pub fn cell(&self, row: usize, col: usize) -> Option<&Cell> {
        (row < self.rows && col < self.cols)
            .then(|| self.cells.get(row * self.cols + col))
            .flatten()
    }

    fn row(&self, row: usize) -> &[Cell] {
        let start = (row * self.cols).min(self.cells.len());
        let end = (start + self.cols).min(self.cells.len());
        &self.cells[start..end]
    }

    pub fn row_text(&self, row: usize) -> String {
        let text: String = self.row(row).iter().map(|c| c.ch.as_str()).collect();
        text.trim_end().to_string()
    }

    pub fn is_blank(&self) -> bool {
        self.cells.iter().all(|c| c.ch.trim().is_empty()) && self.placements.is_empty()
    }

    /// How many rows at the top are earlier output that the terminal wrapped
    /// anew for this width. `old` is everything printed before, `cols` wide,
    /// so such a row is always a piece of it. None if that goes for all rows:
    /// then the app drew nothing for this size.
    pub fn rewrapped_from(&self, old: &[String], cols: usize) -> Option<usize> {
        let old: String = old.iter().map(|line| line.clone() + &" ".repeat(cols.saturating_sub(line.chars().count()))).collect();
        (0..self.rows).find(|r| !old.contains(self.row_text(*r).as_str()))
    }

    /// Same picture: what is drawn, where the cursor is, whether it still runs.
    pub fn same_as(&self, other: &Screen) -> bool {
        self.cols == other.cols
            && self.rows == other.rows
            && self.exited == other.exited
            && self.cells == other.cells
            && self.placements == other.placements
            && match (self.cursor, other.cursor) {
                (Some(a), Some(b)) => a == b,
                // Apps hide the cursor while they draw; that is not a change.
                _ => true,
            }
    }

    /// The colours of ordinary text here: the most common pair.
    pub fn base(&self) -> Style {
        let mut usage: HashMap<String, (usize, &Style)> = HashMap::new();
        for cell in self.cells.iter().filter(|c| c.ch.chars().any(char::is_alphanumeric) && !c.style.inverse) {
            let key = format!("{:?}{:?}", cell.style.fg, cell.style.bg);
            usage.entry(key).or_insert((0, &cell.style)).0 += 1;
        }
        let mut ranked: Vec<_> = usage.into_iter().collect();
        ranked.sort_by(|a, b| b.1 .0.cmp(&a.1 .0).then_with(|| a.0.cmp(&b.0)));
        ranked.first().map_or_else(Style::default, |(_, (_, s))| Style {
            fg: s.fg.clone(),
            bg: s.bg.clone(),
            ..Style::default()
        })
    }

    /// Rows whose text, style, or Kitty image placements differ. `None` when the sizes differ.
    pub fn changed_rows(&self, before: &Screen) -> Option<Vec<usize>> {
        if self.cols != before.cols || self.rows != before.rows {
            return None;
        }
        let images_differ = self.placements != before.placements;
        Some(
            (0..self.rows)
                .filter(|&r| {
                    if self.row(r) != before.row(r) {
                        return true;
                    }
                    if !images_differ {
                        return false;
                    }
                    let now_row: Vec<&Placement> = self.placements.iter().filter(|p| p.covers_row(r)).collect();
                    let old_row: Vec<&Placement> = before.placements.iter().filter(|p| p.covers_row(r)).collect();
                    now_row != old_row
                })
                .collect(),
        )
    }

    /// Plain-text summary of active Kitty image placements on this screen.
    pub fn image_summary(&self) -> Vec<String> {
        self.placements
            .iter()
            .map(|p| {
                let pid = if p.placement_id > 0 { format!(" p={}", p.placement_id) } else { String::new() };
                let z = if p.z_index != 0 { format!(" z={}", p.z_index) } else { String::new() };
                format!(
                    "id {}{pid} at {},{} ({}x{} cells, {}x{} px{z})",
                    p.image_id, p.row, p.col, p.cols, p.rows, p.image.width, p.image.height
                )
            })
            .collect()
    }

    /// Where the text changed, as rectangles. Panes share rows, so a change in
    /// one pane should not repeat its neighbours. For looks, see `restyled`.
    pub fn changed_regions(&self, before: &Screen) -> Vec<Region> {
        let mut out: Vec<Region> = Vec::new();
        for r in self.changed_rows(before).unwrap_or_default() {
            let (old, new) = (before.row(r), self.row(r));
            let mut c = 0;
            while c < new.len() {
                if old[c].ch == new[c].ch {
                    c += 1;
                    continue;
                }
                let start = c;
                let mut end = c;
                while c < new.len() && c <= end + 3 {
                    if old[c].ch != new[c].ch {
                        end = c;
                    }
                    c += 1;
                }
                let (left, right) = self.widen(r, start, end);
                c = c.max(right + 1);
                // A name and its size in a table are one row, not two news.
                match out.last_mut().filter(|x| x.top == r && x.right < left) {
                    Some(x) if (x.right + 1..left).all(|c| self.glyph(r, c) == ' ') => x.right = right,
                    _ => out.push(Region { top: r, bottom: r, left, right }),
                }
            }
        }
        // Join pieces that touch until nothing more joins.
        let mut i = 0;
        while i < out.len() {
            match (i + 1..out.len()).find(|&j| out[i].touches(&out[j])) {
                Some(j) => {
                    let other = out.swap_remove(j);
                    out[i] = out[i].union(&other);
                    i = 0;
                }
                None => i += 1,
            }
        }
        out.sort_by_key(|x| (x.top, x.left));
        out
    }

    /// Grow a changed span to the whole phrase: up to a border or a gap.
    fn widen(&self, r: usize, mut left: usize, mut right: usize) -> (usize, usize) {
        let blank = |c: usize| self.glyph(r, c) == ' ' && self.cell(r, c).is_some_and(|x| !x.ch.is_empty());
        let wall = |c: usize| arms(self.glyph(r, c)).up || arms(self.glyph(r, c)).down;
        while left > 0 && !wall(left - 1) && !(blank(left - 1) && (left < 2 || blank(left - 2))) {
            left -= 1;
        }
        while right + 1 < self.cols && !wall(right + 1) && !(blank(right + 1) && (right + 2 >= self.cols || blank(right + 2))) {
            right += 1;
        }
        (left, right)
    }

    /// The rows of a region, cut to its columns.
    pub fn crop(&self, region: &Region) -> String {
        let mut out = String::new();
        for r in region.top..=region.bottom {
            let text: String = self.row(r)[region.left..=region.right].iter().map(|c| c.ch.as_str()).collect();
            out.push_str(format!("{r:>3}  {text}").trim_end());
            out.push('\n');
        }
        out
    }

    /// Text that is close to invisible. Colours the user's theme decides are
    /// skipped, because nobody can know how those will look.
    pub fn unreadable(&self) -> Vec<String> {
        let own = |c: &CellColor| !matches!(c, CellColor::Default | CellColor::Indexed(0..=15));
        let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for r in 0..self.rows {
            let row = self.row(r);
            let mut c = 0;
            while c < row.len() {
                let start = c;
                while c < row.len() && row[c].style == row[start].style {
                    c += 1;
                }
                let style = &row[start].style;
                let text: String = row[start..c].iter().map(|x| x.ch.as_str()).collect();
                if text.chars().filter(|c| c.is_alphanumeric()).count() < 2 {
                    continue;
                }
                let same = style.fg == style.bg && style.fg != CellColor::Default;
                if !same && !(own(&style.fg) && (own(&style.bg) || style.bg == CellColor::Default)) {
                    continue;
                }
                let (fg, bg) = self.palette.drawn(style);
                let ratio = contrast(fg, bg);
                if ratio < 2.0 {
                    let hex = |[r, g, b]: Rgb| format!("#{r:02x}{g:02x}{b:02x}");
                    let key = format!("{} on {}, contrast {ratio:.1}:1", hex(fg), hex(bg));
                    found.entry(key).or_default().push(format!("row {r} {:?}", clip(text.trim(), 30)));
                }
            }
        }
        found
            .into_iter()
            .map(|(colors, places)| {
                let more = if places.len() > 1 { format!(" and {} more", places.len() - 1) } else { String::new() };
                format!("hard to read: {}{more} ({colors})", places[0])
            })
            .collect()
    }

    /// Characters that terminals give different widths. Where the app and the
    /// terminal disagree, everything after them on the row slides sideways.
    pub fn uncertain_widths(&self) -> Option<String> {
        let mut found: Vec<String> = Vec::new();
        for r in 0..self.rows {
            let row = self.row(r);
            let mut c = 0;
            while c < row.len() {
                let ch = &row[c].ch;
                let has = |from: char, to: char| ch.chars().any(|x| (from..=to).contains(&x));
                let (joiner, flag) = (has('\u{200d}', '\u{200d}'), has('\u{1f1e6}', '\u{1f1ff}'));
                let mut text = ch.clone();
                if joiner || flag {
                    // The other half sits in the next filled cell.
                    if let Some(next) = (c + 1..row.len()).find(|&i| !row[i].ch.is_empty()) {
                        text.push_str(&row[next].ch);
                        c = next;
                    }
                }
                if joiner || flag || has('\u{fe0f}', '\u{fe0f}') || has('\u{1f3fb}', '\u{1f3ff}') {
                    found.push(format!("{text} (row {r})"));
                }
                c += 1;
            }
        }
        let first = found.iter().take(4).cloned().collect::<Vec<_>>().join(", ");
        let more = if found.len() > 4 { format!(" and {} more", found.len() - 4) } else { String::new() };
        (!found.is_empty()).then(|| {
            format!("terminals disagree on the width of {first}{more}; the rest of the row can slide sideways. Single-code emoji like 🚀 are safe")
        })
    }

    /// Everything worth warning about on this screen.
    pub fn problems(&self) -> Vec<String> {
        let mut out = self.layout_problems();
        out.extend(self.unreadable());
        out
    }

    /// Bottom-right extent of everything drawn, as (cols, rows).
    pub fn extent(&self) -> (usize, usize) {
        let mut extent = (0, 0);
        for r in 0..self.rows {
            for (c, cell) in self.row(r).iter().enumerate() {
                if !cell.ch.trim().is_empty() || cell.style.fill() != (false, &CellColor::Default) {
                    extent = (extent.0.max(c + 1), extent.1.max(r + 1));
                }
            }
        }
        for p in &self.placements {
            let right = p.col.saturating_add(p.cols as i32).clamp(0, self.cols as i32) as usize;
            let bottom = p.row.saturating_add(p.rows as i32).clamp(0, self.rows as i32) as usize;
            extent = (extent.0.max(right), extent.1.max(bottom));
        }
        extent
    }

    fn line(&self, row: usize) -> Line {
        let (mut chars, mut cols) = (Vec::new(), Vec::new());
        for (col, cell) in self.row(row).iter().enumerate() {
            for ch in cell.ch.chars() {
                chars.push(ch);
                cols.push(col);
            }
        }
        Line { chars, cols }
    }

    pub fn find(&self, text: &str) -> Vec<Found> {
        let needle: Vec<char> = text.chars().collect();
        let mut out = Vec::new();
        if needle.is_empty() {
            return out;
        }
        for row in 0..self.rows {
            let line = self.line(row);
            let mut i = 0;
            while i + needle.len() <= line.chars.len() {
                if line.chars[i..i + needle.len()] == needle[..] {
                    let (from, to) = (line.cols[i], line.cols[i + needle.len() - 1]);
                    out.push(Found { row, col: from, width: to - from + 1 });
                    i += needle.len();
                } else {
                    i += 1;
                }
            }
        }
        out
    }

    /// The closest thing on screen to `text`, for "did you mean".
    pub fn nearest(&self, text: &str) -> Option<(usize, String)> {
        let needle: Vec<char> = text.to_lowercase().chars().collect();
        let n = needle.len();
        if n < 3 {
            return None;
        }
        let mut best: Option<(usize, usize, String)> = None;
        for row in 0..self.rows {
            let line = self.line(row).chars;
            for len in [n.saturating_sub(1), n, n + 1] {
                for window in line.windows(len.max(1)) {
                    let lower: Vec<char> = window.iter().flat_map(|c| c.to_lowercase()).collect();
                    let d = distance(&needle, &lower);
                    if d <= n / 4 && best.as_ref().is_none_or(|(b, _, _)| d < *b) {
                        best = Some((d, row, window.iter().collect()));
                    }
                }
            }
        }
        best.map(|(_, row, text)| (row, text.trim().to_string()))
    }

    /// Whether both say the same, give or take colours and what moves by itself:
    /// numbers (clocks, counters), spinners and progress bars.
    pub fn reads_like(&self, other: &Screen) -> bool {
        let moves = |c: char| c.is_ascii_digit() || matches!(c, '\u{2800}'..='\u{28ff}' | '▀'..='▟' | '◐'..='◓');
        let shape = |s: &Screen, r: usize| s.row_text(r).replace(moves, "0");
        let same_images = self.placements.len() == other.placements.len()
            && self.placements.iter().zip(&other.placements).all(|(a, b)| a.visual_key() == b.visual_key());
        (self.cols, self.rows, self.exited) == (other.cols, other.rows, other.exited)
            && same_images
            && (0..self.rows).all(|r| self.row_text(r) == other.row_text(r) || shape(self, r) == shape(other, r))
    }

    pub fn uses_more_colors_than(&self, limit: u16) -> bool {
        let beyond = |c: &CellColor| match c {
            CellColor::Default => false,
            CellColor::Indexed(i) => u16::from(*i) >= limit,
            CellColor::Rgb(..) => true,
        };
        self.cells.iter().any(|c| beyond(&c.style.fg) || beyond(&c.style.bg))
    }

    /// For each cell, how many rows the patch of one background around it covers.
    fn patch_heights(&self) -> Vec<usize> {
        let fills: Vec<_> = self.cells.iter().map(|c| c.style.fill()).collect();
        let mut heights = vec![0; self.cells.len()];
        for start in 0..self.cells.len() {
            if heights[start] > 0 {
                continue;
            }
            heights[start] = 1;
            let (mut patch, mut next) = (vec![start], 0);
            while next < patch.len() {
                let i = patch[next];
                next += 1;
                let (r, c) = (i / self.cols, i % self.cols);
                let around = [
                    (r > 0).then(|| i - self.cols),
                    (r + 1 < self.rows).then(|| i + self.cols),
                    (c > 0).then(|| i - 1),
                    (c + 1 < self.cols).then(|| i + 1),
                ];
                for j in around.into_iter().flatten() {
                    if heights[j] == 0 && fills[j] == fills[start] {
                        heights[j] = 1;
                        patch.push(j);
                    }
                }
            }
            let rows = patch.iter().map(|i| i / self.cols);
            let height = rows.clone().max().unwrap_or(0) - rows.min().unwrap_or(0) + 1;
            // The largest areas are what everything else is drawn on.
            let height = if patch.len() * 2 > self.cells.len() { usize::MAX } else { height };
            for i in patch {
                heights[i] = height;
            }
        }
        heights
    }

    /// Text on a small patch of background of its own: selections, buttons,
    /// bars. A patch taller than four rows is a panel, and a background used on
    /// more than four rows of text is a pattern, such as stripes.
    pub fn highlights(&self) -> Vec<Highlight> {
        let key = |s: &Style| {
            let (reversed, color) = s.fill();
            format!("{reversed}{color:?}")
        };
        let heights = self.patch_heights();
        let base = self.base();
        let mut by_fill: BTreeMap<String, Vec<Highlight>> = BTreeMap::new();
        for r in 0..self.rows {
            let row = self.row(r);
            let mut c = 0;
            while c < row.len() {
                let fill = key(&row[c].style);
                let start = c;
                while c < row.len() && key(&row[c].style) == fill {
                    c += 1;
                }
                if heights[r * self.cols + start] > 4 {
                    continue;
                }
                let text: String = row[start..c].iter().map(|x| x.ch.as_str()).collect();
                if !text.chars().any(char::is_alphanumeric) {
                    continue;
                }
                let style = row[start..c]
                    .iter()
                    .find(|x| !x.ch.trim().is_empty())
                    .map(|x| x.style.describe(&base))
                    .unwrap_or_default();
                by_fill.entry(fill).or_default().push(Highlight {
                    row: r,
                    col: start,
                    text: clip(text.trim(), 60),
                    style,
                });
            }
        }
        let mut out: Vec<Highlight> = by_fill
            .into_values()
            .filter(|runs| runs.iter().map(|h| h.row).collect::<BTreeSet<_>>().len() <= 4)
            .flatten()
            .collect();
        out.sort_by_key(|h| (h.row, h.col));
        out
    }

    /// Places where the text stayed the same but its look changed. This is how
    /// a selection or the focus moves in most TUIs, and plain text shows nothing.
    pub fn restyled(&self, before: &Screen) -> Vec<Restyle> {
        let mut out = Vec::new();
        let base = self.base();
        let rows = self.changed_rows(before).unwrap_or_default();
        if rows.is_empty() {
            return out;
        }
        for b in self.boxes() {
            let i = b.top * self.cols + b.left;
            let (old, new) = (&before.cells[i], &self.cells[i]);
            if old.ch == new.ch && old.style != new.style {
                let title: String = self.row(b.top)[b.left..=b.right].iter().map(|c| c.ch.as_str()).collect();
                out.push(Restyle {
                    row: b.top,
                    what: format!("frame {:?}", words(&title)),
                    from: old.style.describe(&base),
                    to: new.style.describe(&base),
                });
            }
        }
        for r in rows {
            let (old, new) = (before.row(r), self.row(r));
            let same_text = self.row_text(r) == before.row_text(r);
            let differs = |i: usize| old[i].style != new[i].style && old[i].ch == new[i].ch && !arms(self.glyph(r, i)).any();
            let mut c = 0;
            while c < new.len() {
                if !differs(c) {
                    c += 1;
                    continue;
                }
                let start = c;
                let mut end = c + 1;
                // Bridge small gaps so one label reads as one label.
                while end < new.len() && (differs(end) || (end + 1 < new.len() && differs(end + 1))) {
                    end += 1;
                }
                c = end;
                let text: String = new[start..end].iter().map(|x| x.ch.as_str()).collect();
                // Where the text changed too, one matching letter means nothing.
                let letters = text.chars().filter(|c| c.is_alphanumeric()).count();
                if text.trim().is_empty() || (!same_text && letters < 3) {
                    continue;
                }
                let lead = (start..end)
                    .find(|&i| !new[i].ch.trim().is_empty() && differs(i))
                    .unwrap_or(start);
                out.push(Restyle {
                    row: r,
                    what: format!("{:?}", clip(&words(&text), 50)),
                    from: old[lead].style.describe(&base),
                    to: new[lead].style.describe(&base),
                });
            }
        }
        out
    }

    /// The text of one row that is not plain, for `look --color`. Borders are
    /// left out (see `frames`), and blanks belong to the text beside them.
    pub fn runs(&self, r: usize) -> Vec<(String, String)> {
        let (row, base) = (self.row(r), self.base());
        let border = |c: usize| arms(self.glyph(r, c)).any();
        let mut out: Vec<(String, String)> = Vec::new();
        let mut c = 0;
        while c < row.len() {
            if border(c) {
                c += 1;
                continue;
            }
            let start = c;
            let mut lead: Option<usize> = None;
            while c < row.len() && !border(c) && row[c].style.fill() == row[start].style.fill() {
                if !row[c].ch.trim().is_empty() {
                    if lead.is_some_and(|l| row[l].style != row[c].style) {
                        break;
                    }
                    lead = lead.or(Some(c));
                }
                c += 1;
            }
            let text: String = row[start..c].iter().map(|x| x.ch.as_str()).collect();
            match lead {
                Some(l) => {
                    let style = row[l].style.describe(&base);
                    if style != "plain" {
                        out.push((format!("{:?}", clip(&words(&text), 40)), style));
                    }
                }
                None if row[start].style.fill() != (false, &CellColor::Default) => {
                    let blank = Style { fg: base.fg.clone(), ..row[start].style.clone() };
                    out.push((format!("{} blank", c - start), blank.describe(&base)));
                }
                None => {}
            }
        }
        out
    }

    /// The colour of every frame, for `look --color`.
    pub fn frames(&self) -> Vec<String> {
        let base = self.base();
        self.boxes()
            .iter()
            .map(|b| {
                let title: String = self.row(b.top)[b.left..=b.right].iter().map(|c| c.ch.as_str()).collect();
                format!("row {} frame {:?} {}", b.top, words(&title), self.row(b.top)[b.left].style.describe(&base))
            })
            .collect()
    }

    /// Numbered rows from `rows`. Repeated rows are folded.
    pub fn numbered(&self, rows: std::ops::Range<usize>, marks: &[usize]) -> String {
        let mut out = String::new();
        let mut r = rows.start;
        while r < rows.end {
            let text = self.row_text(r);
            let mark = if marks.contains(&r) { '*' } else { ' ' };
            out.push_str(format!("{r:>3}{mark} {text}").trim_end());
            out.push('\n');
            let mut same = r + 1;
            while same < rows.end && self.row_text(same) == text && marks.contains(&same) == marks.contains(&r) {
                same += 1;
            }
            let extra = same - r - 1;
            if extra >= 2 {
                let what = if text.is_empty() { "also blank" } else { "same as above" };
                out.push_str(&format!("     … rows {}-{} {what}\n", r + 1, same - 1));
                r = same;
            } else {
                r += 1;
            }
        }
        out
    }

    /// Frames that do not line up or do not fit.
    pub fn layout_problems(&self) -> Vec<String> {
        let boxes = self.boxes();
        let mut out: Vec<String> = Vec::new();
        for (i, b) in boxes.iter().enumerate() {
            let name = format!("box at row {}, cols {}-{}", b.top, b.left, b.right);
            // A popup drawn over a frame hides part of it; that is fine.
            let covered = |r: usize, c: usize| {
                boxes.iter().enumerate().any(|(j, o)| {
                    j != i
                        && o.holds(r, c)
                        && !(o.top <= b.top && o.left <= b.left && o.right >= b.right
                            && o.bottom.unwrap_or(0) >= b.bottom.unwrap_or(0))
                })
            };
            let Some(bottom) = b.bottom else {
                if let Some(end) = b.ends {
                    if !covered(end, b.left) {
                        out.push(format!("{name}: no bottom border, its sides just stop at row {}", end - 1));
                    }
                } else if b.sides >= 1 {
                    out.push(format!("{name}: no bottom border (cut off?)"));
                }
                continue;
            };
            for (row, side) in [(b.top, "top"), (bottom, "bottom")] {
                let mut gaps: Vec<(usize, usize)> = Vec::new();
                let mut c = b.left;
                while c < b.right {
                    let start = c + 1;
                    let mut end = start;
                    while end < b.right && self.glyph(row, end) == ' ' && !covered(row, end) {
                        end += 1;
                    }
                    if end > start && arms(self.glyph(row, c)).right && arms(self.glyph(row, end)).left {
                        gaps.push((start, end - 1));
                    }
                    c = end;
                }
                // More than a few is a dashed style, not a fault.
                if (1..=3).contains(&gaps.len()) {
                    let list: Vec<String> = gaps.iter().map(|(a, z)| format!("{a}-{z}")).collect();
                    out.push(format!("{name}: gap in the {side} border at cols {}", list.join(", ")));
                }
            }
            for (col, side) in [(b.left, "left"), (b.right, "right")] {
                let mut bad: BTreeMap<String, Vec<usize>> = BTreeMap::new();
                for r in b.top + 1..=bottom {
                    let here = self.glyph(r, col);
                    if arms(here).any() || is_scrollbar(here) || covered(r, col) {
                        continue;
                    }
                    let near = (1..=4usize)
                        .flat_map(|d| [(d, true), (d, false)])
                        .find_map(|(d, right)| {
                            let c = if right { col + d } else { col.checked_sub(d)? };
                            arms(self.glyph(r, c)).up.then(|| {
                                format!("drawn {d} col{} too far {}", if d == 1 { "" } else { "s" },
                                    if right { "right" } else { "left" })
                            })
                        })
                        .unwrap_or_else(|| "missing or overwritten".into());
                    bad.entry(near).or_default().push(r);
                }
                for (what, rows) in bad {
                    out.push(format!("{name}: {side} border {what} on {}", ranges(&rows)));
                }
            }
        }
        out.extend(self.topless(&boxes));
        for r in 0..self.rows {
            for c in 0..self.cols {
                if is_top_left(self.glyph(r, c)) && !self.title_marks(r).contains(&c) && !boxes.iter().any(|b| b.top == r && b.left == c) {
                    let last = self.glyph(r, self.cols - 1);
                    if arms(last).left && arms(last).right {
                        out.push(format!(
                            "box at row {r}, col {c}: runs off the right edge of the screen"
                        ));
                    }
                }
            }
        }
        out
    }

    /// Boxes with sides and a bottom but no top, as when a view is taller than
    /// the screen and its first rows were pushed out.
    fn topless(&self, boxes: &[Frame]) -> Vec<String> {
        let mut out = Vec::new();
        for r in 1..self.rows {
            for c in 0..self.cols {
                let a = arms(self.glyph(r, c));
                if !(a.up && a.right) || a.left || a.down || boxes.iter().any(|b| b.left == c && b.bottom == Some(r)) {
                    continue;
                }
                let Some(right) = (c + 1..self.cols).find(|&x| {
                    let a = arms(self.glyph(r, x));
                    a.left && a.up && !a.right && !a.down
                }) else { continue };
                let line = (c + 1..right).filter(|&x| arms(self.glyph(r, x)).left).count();
                // Short ones are branches in a graph or tree.
                if right - c < 6 || line * 10 < (right - c - 1) * 6 {
                    continue;
                }
                let side = |x: usize| (0..r).rev().take_while(|&y| { let a = arms(self.glyph(y, x)); a.up && a.down }).count();
                let height = side(c).min(side(right));
                let top = r - height;
                if height == 0 || boxes.iter().any(|b| b.holds(top.saturating_sub(1), c) || b.holds(top, c)) {
                    continue;
                }
                // Without a screen of its own, an app's output just scrolls away.
                if top == 0 && !self.alternate {
                    continue;
                }
                out.push(if top == 0 {
                    format!("box at rows 0-{r}, cols {c}-{right}: its top is cut off, the app draws more rows than the screen has")
                } else {
                    format!("box at rows {top}-{r}, cols {c}-{right}: no top border")
                });
            }
        }
        out
    }

    fn glyph(&self, r: usize, c: usize) -> char {
        self.cell(r, c).and_then(|x| x.ch.chars().next()).unwrap_or(' ')
    }

    /// Columns in a top border that look like corners but only hold a title:
    /// `┌──┤ Title ├──┐` and `╭─┐cpu┌──╮`.
    fn title_marks(&self, r: usize) -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        let continues = |c: usize| arms(self.glyph(r + 1, c)).up;
        let mut open: Option<(usize, Arms)> = None;
        for c in 0..self.cols {
            let a = arms(self.glyph(r, c));
            if let Some((start, before)) = open {
                if a.right && !a.left && a.down && a.up == before.up && (a.up || !(continues(start) || continues(c))) {
                    out.extend([start, c]);
                }
            }
            if a.any() {
                open = (a.left && a.down && !a.right).then_some((c, a));
            }
        }
        out
    }

    fn boxes(&self) -> Vec<Frame> {
        let mut out = Vec::new();
        for r in 0..self.rows {
            let titles = self.title_marks(r);
            for c in 0..self.cols {
                if !is_top_left(self.glyph(r, c)) || titles.contains(&c) {
                    continue;
                }
                let right = (c + 1..self.cols)
                    .filter(|x| !titles.contains(x))
                    .take_while(|&x| !is_top_left(self.glyph(r, x)))
                    .find(|&x| {
                        let a = arms(self.glyph(r, x));
                        a.left && a.down && !a.right
                    });
                let Some(right) = right else { continue };
                // A title may start right after the corner, but some line must show.
                if right > c + 1 && !(c + 1..right).any(|x| arms(self.glyph(r, x)).left) {
                    continue;
                }
                let (mut bottom, mut sides, mut gap) = (None, 0, 0);
                for y in r + 1..self.rows {
                    let a = arms(self.glyph(y, c));
                    let end = arms(self.glyph(y, right));
                    // The second case: a tab standing on the edge of a larger box.
                    if a.up && a.right && (!a.down || (end.up && end.left && !end.down)) {
                        bottom = Some(y);
                        break;
                    }
                    if a.up {
                        sides += 1;
                        gap = 0;
                    } else {
                        gap += 1;
                        if gap > 6 {
                            break;
                        }
                    }
                }
                // Give up quietly if the left side vanished before the edge.
                let mut ends = None;
                if bottom.is_none() && gap > 0 {
                    let up = |y: usize, x: usize| arms(self.glyph(y, x)).up;
                    let end = (r + 1..self.rows).find(|&y| !up(y, c)).unwrap_or(self.rows);
                    let together = end < self.rows
                        && (r + 1..end).all(|y| up(y, right))
                        && !arms(self.glyph(end, right)).any()
                        && !arms(self.glyph(end, c)).any();
                    if end < r + 3 || !together {
                        continue;
                    }
                    ends = Some(end);
                }
                out.push(Frame { top: r, left: c, right, bottom, sides, ends });
            }
        }
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub top: usize,
    pub bottom: usize,
    pub left: usize,
    pub right: usize,
}

impl Region {
    fn touches(&self, o: &Region) -> bool {
        self.top <= o.bottom + 1 && o.top <= self.bottom + 1 && self.left <= o.right + 1 && o.left <= self.right + 1
    }

    fn union(&self, o: &Region) -> Region {
        Region {
            top: self.top.min(o.top),
            bottom: self.bottom.max(o.bottom),
            left: self.left.min(o.left),
            right: self.right.max(o.right),
        }
    }

    pub fn area(&self) -> usize {
        (self.bottom - self.top + 1) * (self.right - self.left + 1)
    }
}

/// WCAG contrast ratio, 1 (same) to 21 (black on white).
fn contrast(a: Rgb, b: Rgb) -> f64 {
    let light = |c: Rgb| {
        let part = |v: u8| {
            let v = v as f64 / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * part(c[0]) + 0.7152 * part(c[1]) + 0.0722 * part(c[2])
    };
    let (a, b) = (light(a), light(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

struct Frame {
    top: usize,
    left: usize,
    right: usize,
    bottom: Option<usize>,
    sides: usize,
    /// The row where both sides stop without a bottom border.
    ends: Option<usize>,
}

impl Frame {
    fn holds(&self, r: usize, c: usize) -> bool {
        (self.top..=self.bottom.unwrap_or(self.top)).contains(&r) && (self.left..=self.right).contains(&c)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Highlight {
    pub row: usize,
    pub col: usize,
    pub text: String,
    pub style: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restyle {
    pub row: usize,
    /// The text, quoted, or the frame whose border changed.
    pub what: String,
    pub from: String,
    pub to: String,
}

#[derive(Clone, Copy, Default)]
struct Arms {
    up: bool,
    down: bool,
    left: bool,
    right: bool,
}

impl Arms {
    fn any(self) -> bool {
        self.up || self.down || self.left || self.right
    }
}

/// Which sides of the cell a box-drawing character reaches.
fn arms(ch: char) -> Arms {
    let set = |s: &str| Arms {
        up: s.contains('u'),
        down: s.contains('d'),
        left: s.contains('l'),
        right: s.contains('r'),
    };
    match ch {
        '─' | '━' | '═' | '╌' | '╍' | '┄' | '┅' | '┈' | '┉' => set("lr"),
        '│' | '┃' | '║' | '╎' | '╏' | '┆' | '┇' | '┊' | '┋' => set("ud"),
        '┌' | '┍' | '┎' | '┏' | '╭' | '╔' | '╒' | '╓' => set("dr"),
        '┐' | '┑' | '┒' | '┓' | '╮' | '╗' | '╕' | '╖' => set("dl"),
        '└' | '┕' | '┖' | '┗' | '╰' | '╚' | '╘' | '╙' => set("ur"),
        '┘' | '┙' | '┚' | '┛' | '╯' | '╝' | '╛' | '╜' => set("ul"),
        '├'..='┣' | '╞' | '╟' | '╠' => set("udr"),
        '┤'..='┫' | '╡' | '╢' | '╣' => set("udl"),
        '┬'..='┳' | '╤' | '╥' | '╦' => set("dlr"),
        '┴'..='┻' | '╧' | '╨' | '╩' => set("ulr"),
        '┼'..='╋' | '╪' | '╫' | '╬' => set("udlr"),
        _ => Arms::default(),
    }
}

fn is_top_left(ch: char) -> bool {
    let a = arms(ch);
    a.down && a.right && !a.up && !a.left
}

/// Scrollbars and markers that apps draw on top of a border.
fn is_scrollbar(ch: char) -> bool {
    matches!(ch, '\u{2580}'..='\u{25ff}' | '↑' | '↓' | '⇡' | '⇣' | '\u{2800}'..='\u{28ff}')
}

/// A row's words without frames and padding.
pub fn words(row: &str) -> String {
    let split = row.split(|c: char| c.is_whitespace() || arms(c).any());
    split.filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

pub fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max - 1).chain(['…']).collect()
    }
}

/// `rows 1-3, 7`
pub fn ranges(rows: &[usize]) -> String {
    let mut parts = Vec::new();
    let mut i = 0;
    while i < rows.len() {
        let start = i;
        while i + 1 < rows.len() && rows[i + 1] == rows[i] + 1 {
            i += 1;
        }
        parts.push(if start == i {
            rows[i].to_string()
        } else {
            format!("{}-{}", rows[start], rows[i])
        });
        i += 1;
    }
    format!("row{} {}", if rows.len() == 1 { "" } else { "s" }, parts.join(", "))
}

pub fn distance(a: &[char], b: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let next = (diagonal + usize::from(x != y)).min(row[j] + 1).min(row[j + 1] + 1);
            diagonal = std::mem::replace(&mut row[j + 1], next);
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(lines: &[&str]) -> Screen {
        let cols = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
        let mut cells = Vec::new();
        for line in lines {
            let mut row: Vec<Cell> = line
                .chars()
                .map(|c| Cell { ch: c.to_string(), style: Style::default() })
                .collect();
            row.resize(cols, Cell { ch: " ".into(), style: Style::default() });
            cells.extend(row);
        }
        Screen { cols, rows: lines.len(), cells, ..Default::default() }
    }

    #[test]
    fn output_wrapped_by_the_terminal_is_told_from_output_drawn_anew() {
        let old = ["╭─ a ────╮", "│ one    │", "╰────────╯", "╭─ b ────╮", "╰────────╯"].map(String::from);
        let narrow = screen(&["╭─ a ─", "───╮", "│ one", "   │", "╰─────", "───╯", "╭─ b ╮", "╰────╯"]);
        assert_eq!(narrow.rewrapped_from(&old, 10), Some(6));
        let ignored = screen(&["╭─ b ─", "───╮", "╰─────", "───╯"]);
        assert_eq!(ignored.rewrapped_from(&old, 10), None);
        // And back again: pieces that filled their row are joined.
        let pieces = ["╭─ a ─", "───╮", "│ one", "   │"].map(String::from);
        assert_eq!(screen(&["╭─ a ────╮", "│ one    │", "╭─ b ────╮"]).rewrapped_from(&pieces, 6), Some(2));
    }

    #[test]
    fn style_listing_skips_plain_text_borders_and_gaps() {
        let mut s = screen(&["│ name      size │", "│ a.txt     1 KB │"]);
        reverse(&mut s, 1, 1..17);
        assert_eq!(s.runs(0), []);
        assert_eq!(s.runs(1), [("\"a.txt 1 KB\"".to_string(), "reverse".to_string())]);
        reverse(&mut s, 0, 6..9);
        assert_eq!(s.runs(0), [("3 blank".to_string(), "reverse".to_string())]);
    }

    fn reverse(s: &mut Screen, row: usize, cols: std::ops::Range<usize>) {
        for c in cols {
            s.cells[row * s.cols + c].style.inverse = true;
        }
    }

    #[test]
    fn selection_move_is_visible_even_though_text_is_identical() {
        let mut before = screen(&["  Install   ", "  Configure ", "  Delete    "]);
        let mut after = before.clone();
        reverse(&mut before, 0, 2..9);
        reverse(&mut after, 1, 2..11);
        assert_eq!(after.changed_rows(&before), Some(vec![0, 1]));
        let moved = after.restyled(&before);
        assert_eq!((moved[0].what.as_str(), moved[0].from.as_str(), moved[0].to.as_str()), ("\"Install\"", "reverse", "plain"));
        assert_eq!((moved[1].what.as_str(), moved[1].to.as_str()), ("\"Configure\"", "reverse"));
        assert!(after.changed_regions(&before).is_empty());
        assert_eq!(after.highlights()[0].text, "Configure");
    }

    #[test]
    fn cells_of_one_table_row_stay_together_but_panes_do_not_mix() {
        let before = screen(&["│ a.txt    1 KB │ one        │", "│ b.txt    2 KB │ same       │"]);
        let after = screen(&["│ c.csv    7 MB │ two        │", "│ d.csv    8 MB │ same       │"]);
        let found: Vec<_> = after.changed_regions(&before).iter().map(|x| (x.top, x.bottom, x.left, x.right)).collect();
        assert_eq!(found, [(0, 1, 1, 15), (0, 0, 17, 20)]);
    }

    fn problems(lines: &[&str]) -> Vec<String> {
        screen(lines).layout_problems()
    }

    #[test]
    fn titles_and_tabs_in_borders_are_not_faults() {
        let none: Vec<String> = Vec::new();
        assert_eq!(problems(&["┌──┤ Title ├──┐", "│             │", "└─────────────┘"]), none);
        assert_eq!(problems(&["╭─┐cpu┌───────╮", "│             │", "╰─────────────╯"]), none);
        assert_eq!(problems(&["┌───┐ ┌───┐", "│ a │ │ b │", "└───┘ └───┘"]), none);
        assert_eq!(problems(&["╭───╮╭───╮   ", "│ A ││ B │   ", "├───┴┴───┴──╮", "│           │", "╰───────────╯"]), none);
        assert_eq!(problems(&["├── src      ", "│   └── main.rs", "└── Cargo.toml "]), none);
        assert_eq!(problems(&["┌── a ─── b ──┐", "│             │", "└─ q quit ────┘"]), none);
    }

    #[test]
    fn broken_borders_are_found() {
        let has = |lines: &[&str], text: &str| {
            let found = problems(lines);
            assert!(found.iter().any(|p| p.contains(text)), "no {text:?} in {found:?}");
        };
        // Fine if it just scrolled up, wrong if the app has the screen to itself.
        let mut tall = screen(&["│ list    │", "│         │", "└─────────┘"]);
        assert_eq!(tall.layout_problems(), Vec::<String>::new());
        tall.alternate = true;
        assert!(tall.layout_problems()[0].contains("its top is cut off"));
        has(&["          ", "│ list    │", "│         │", "└─────────┘"], "no top border");
        has(&["┌─────────┐", "│ list    │", "│         │", "           ", "           "], "no bottom border, its sides just stop at row 2");
        has(&["┌───  ────┐", "│ list    │", "└─────────┘"], "gap in the top border at cols 4-5");
        has(&["┌─────────┐", "│ list     │", "└─────────┘"], "right border drawn 1 col too far right on row 1");
    }

    #[test]
    fn a_selection_in_the_desktop_colour_is_still_the_selection() {
        let blank = " ".repeat(20);
        let mut s = screen(&[&blank, &blank, "      Open          ", "      Save          ", "      Quit          ", &blank, &blank, &blank]);
        let blue = CellColor::Indexed(4);
        for (i, cell) in s.cells.iter_mut().enumerate() {
            let panel = (1..=5).contains(&(i / 20)) && (4..16).contains(&(i % 20));
            cell.style.bg = if panel && !(i / 20 == 2 && (5..15).contains(&(i % 20))) { CellColor::Indexed(7) } else { blue.clone() };
        }
        let found: Vec<_> = s.highlights().into_iter().map(|h| h.text).collect();
        assert_eq!(found, ["Open"]);
    }

    #[test]
    fn styles_are_named_relative_to_ordinary_text() {
        let mut s = screen(&["ordinary words here", "picked             "]);
        for c in &mut s.cells {
            c.style.fg = CellColor::Indexed(7);
            c.style.bg = CellColor::Indexed(0);
        }
        reverse(&mut s, 1, 0..6);
        assert_eq!(s.highlights()[0].style, "reverse");
        let faded = Style { fg: CellColor::Indexed(8), ..s.base() };
        assert_eq!(faded.describe(&s.base()), "bright-black");
    }

    #[test]
    fn focus_moving_between_frames_is_one_line_each() {
        let before = screen(&["╭ Logs ─╮", "│ a     │", "╰───────╯"]);
        let mut after = before.clone();
        for c in &mut after.cells {
            if arms(c.ch.chars().next().unwrap()).any() {
                c.style.fg = CellColor::Indexed(4);
            }
        }
        let found = after.restyled(&before);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].what.as_str(), found[0].to.as_str()), ("frame \"Logs\"", "blue"));
    }

    #[test]
    fn good_boxes_are_quiet() {
        let s = screen(&[
            "┌─ Title ──┬─────┐",
            "│ one      │ two █",
            "├──────────┼─────┤",
            "│   ╭───╮  │     │",
            "│   │ x │  │     │",
            "│   ╰───╯  │     │",
            "└──────────┴─────┘",
            " a │ b │ c        ",
        ]);
        assert_eq!(s.layout_problems(), Vec::<String>::new());
    }

    #[test]
    fn popup_over_a_border_is_not_a_problem() {
        let s = screen(&[
            "┌────────┐     ",
            "│     ┌─────┐  ",
            "│     │ hey │  ",
            "│     └─────┘  ",
            "└────────┘     ",
        ]);
        assert_eq!(s.layout_problems(), Vec::<String>::new());
    }

    #[test]
    fn shifted_and_missing_borders_are_reported() {
        let s = screen(&[
            "┌──────┐ ",
            "│ ok   │ ",
            "│ wide  │",
            "│ gone   ",
            "└──────┘ ",
        ]);
        let problems = s.layout_problems();
        assert!(problems.iter().any(|p| p.contains("right border drawn 1 col too far right on row 2")), "{problems:?}");
        assert!(problems.iter().any(|p| p.contains("missing or overwritten on row 3")), "{problems:?}");
    }

    #[test]
    fn clipped_boxes_are_reported() {
        assert!(screen(&["┌────┐", "│    │", "│    │"]).layout_problems()[0].contains("no bottom border"));
        assert!(screen(&["┌─────", "│     ", "└─────"]).layout_problems()[0].contains("runs off the right edge"));
    }

    #[test]
    fn nearest_finds_typos_but_not_nonsense() {
        let s = screen(&["  Done: Install packages  "]);
        assert_eq!(s.nearest("Done: Instal packages").unwrap().1, "Done: Install packages");
        assert_eq!(s.nearest("Quarterly revenue"), None);
    }

    #[test]
    fn a_change_in_one_pane_leaves_the_others_out() {
        let before = screen(&["│ api    │ line one    │", "│ web    │ line two    │", "│ jobs   │ line three  │"]);
        let after = screen(&["│ api    │ line four   │", "│ web    │ line five   │", "│ jobs   │ line six    │"]);
        let regions = after.changed_regions(&before);
        assert_eq!(regions.len(), 1, "{regions:?}");
        let text = after.crop(&regions[0]);
        assert!(text.contains("line five") && !text.contains("web"), "{text}");
    }

    #[test]
    fn invisible_text_is_reported_but_theme_colours_are_not() {
        let mut s = screen(&["secret", "normal", "themed"]);
        for c in 0..6 {
            s.cells[c].style = Style { fg: CellColor::Rgb(60, 60, 60), bg: CellColor::Rgb(50, 50, 50), ..Style::default() };
            s.cells[12 + c].style = Style { fg: CellColor::Indexed(0), ..Style::default() };
        }
        let found = s.unreadable();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("secret"));
    }

    #[test]
    fn emoji_with_uncertain_width_are_reported() {
        let mut s = screen(&["a b c d"]);
        s.cells[0].ch = "⚙\u{fe0f}".into();
        s.cells[2].ch = "🚀".into();
        let found = s.uncertain_widths();
        let found = found.unwrap();
        assert!(found.contains("width of ⚙\u{fe0f} (row 0);"), "{found}");
    }

    #[test]
    fn repeated_rows_fold() {
        let s = screen(&["a", "", "", "", "", "b"]);
        let text = s.numbered(0..s.rows, &[]);
        assert!(text.contains("rows 2-4 also blank"), "{text}");
        assert!(text.contains("  5  b"), "{text}");
    }

    #[test]
    fn find_reports_screen_columns_after_wide_characters() {
        let mut s = screen(&["xx ok"]);
        s.cells[0].ch = "🚀".into();
        s.cells[1].ch = String::new();
        assert_eq!(s.find("ok"), vec![Found { row: 0, col: 3, width: 2 }]);
    }
}
