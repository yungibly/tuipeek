//! Screens as a picture, so that an agent can judge how its app looks.
//!
//! Every character is drawn into its own cell(s) and nothing else decides where
//! it goes, so the picture is as true to the grid as the terminal itself. Lines,
//! blocks and other shapes that must touch are drawn here instead of taken from
//! a font. A character nobody can draw becomes a small box, never an error.

use crate::kitty::{Placement, CELL_PIXEL_H, CELL_PIXEL_W};
use crate::screen::{Cell, Rgb, Screen};
use std::collections::{BTreeSet, HashMap};
use tiny_skia::{
    BlendMode, Color, ColorU8, FillRule, FilterQuality, Mask, Path, PathBuilder, Pixmap, PixmapPaint,
    Rect, Stroke, Transform,
};
use tui_test::CellColor;
use ttf_parser::Face;

pub struct Shot<'a> {
    pub label: Option<String>,
    pub screen: &'a Screen,
}

pub struct Options {
    /// Column and row numbers around each screen.
    pub ruler: bool,
    /// Makes the text larger or smaller than the size chosen for the content.
    pub scale: f32,
}

impl Default for Options {
    fn default() -> Self {
        Options { ruler: false, scale: 1.0 }
    }
}

pub struct Image {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// What the reader should know about the picture, in plain words.
    pub notes: Vec<String>,
}

const PAGE: Rgb = [0x50, 0x54, 0x5d];
const FRAME: Rgb = [0x9a, 0xa0, 0xac];
const LABEL: Rgb = [0xff, 0xff, 0xff];
const RULER: Rgb = [0xc9, 0xcd, 0xd6];

pub fn render(shots: &[Shot], options: &Options) -> Result<Image, String> {
    if shots.is_empty() {
        return Err("there is no screen to draw".into());
    }
    let (fonts, lost) = Fonts::covering(shots);
    let layout = Layout::choose(shots, options);
    let mut canvas = Canvas::new(layout.width, layout.height, PAGE);
    let mut pen = Pen::new(&fonts, layout.cell);
    let mut label_pen = Pen::new(&fonts, layout.label);
    for (shot, &(x, y)) in shots.iter().zip(&layout.places) {
        if let Some(label) = &shot.label {
            let room = layout.box_size(shot.screen).0 / layout.label;
            canvas.text(&mut label_pen, x, y, &clip(label, room), LABEL);
        }
        let (x, y) = (x + layout.gutter(shot.screen), y + layout.header());
        if options.ruler {
            canvas.ruler(&mut pen, x, y, shot.screen);
        }
        canvas.screen(&mut pen, x, y, shot.screen);
    }

    let mut notes = Vec::new();
    if !lost.is_empty() {
        let named: Vec<String> = lost.iter().take(12).map(|c| format!("{c} (U+{:04X})", *c as u32)).collect();
        let more = if lost.len() > 12 { format!(" and {} more", lost.len() - 12) } else { String::new() };
        notes.push(format!(
            "no font on this machine has {}{more}: drawn as an empty box, though a real terminal may show it",
            named.join(", ")
        ));
    }
    if options.scale >= 1.0 && layout.seen_cell() < SMALLEST as f32 {
        notes.push(if shots.len() > 1 {
            "the text is too small to read here: show fewer or smaller screens at once".into()
        } else {
            "the text is too small to read here: this screen is very large, so judge its details at a smaller size".into()
        });
    }
    Ok(Image { png: canvas.png()?, width: layout.width as u32, height: layout.height as u32, notes })
}

fn clip(text: &str, room: usize) -> String {
    if text.chars().count() <= room {
        return text.into();
    }
    text.chars().take(room.saturating_sub(1)).chain(['…']).collect()
}

// ---------------------------------------------------------------- layout

/// Vision models shrink pictures beyond about this many pixels.
const LONGEST: usize = 1568;
const COMFORTABLE: usize = 1_400_000;
/// Larger pictures are refused outright or cost more than they are worth.
const LONGEST_EVER: usize = 7900;
const LARGEST_EVER: usize = 24_000_000;
/// Cell widths. Cells are twice as high as wide, so half blocks and braille
/// dots come out evenly spaced.
const LARGEST: usize = 10;
/// Below this a picture may cost more, because the text would suffer.
const SMALL: usize = 7;
/// The smallest that can still be read.
const SMALLEST: usize = 5;

/// All sizes are in pixels.
struct Layout {
    /// Width of a cell on the screens and in the labels.
    cell: usize,
    label: usize,
    labelled: bool,
    ruler: bool,
    width: usize,
    height: usize,
    /// Top left corner of each shot, its label included.
    places: Vec<(usize, usize)>,
}

impl Layout {
    fn choose(shots: &[Shot], options: &Options) -> Layout {
        let best = (SMALLEST..=LARGEST)
            .rev()
            .find(|&cell| {
                let area = if cell < SMALL { usize::MAX } else { COMFORTABLE };
                Layout::new(shots, options, cell).fits(LONGEST, area)
            })
            .unwrap_or(SMALLEST);
        let scale = if options.scale.is_finite() && options.scale > 0.0 { options.scale } else { 1.0 };
        let wanted = (best as f32 * scale).round().clamp(1.0, 40.0) as usize;
        (1..=wanted)
            .rev()
            .map(|cell| Layout::new(shots, options, cell))
            .find(|layout| layout.fits(LONGEST_EVER, LARGEST_EVER))
            .unwrap_or_else(|| Layout::new(shots, options, 1))
    }

    /// Shots wrapped into rows at the width that makes the page most compact,
    /// in the given order unless putting tall ones first saves space.
    fn new(shots: &[Shot], options: &Options, cell: usize) -> Layout {
        let mut layout = Layout {
            cell,
            label: cell.max(8),
            labelled: shots.iter().any(|s| s.label.is_some()),
            ruler: options.ruler,
            width: 0,
            height: 0,
            places: Vec::new(),
        };
        let boxes: Vec<_> = shots.iter().map(|s| layout.box_size(s.screen)).collect();
        let gap = 2 * cell.max(4);
        let widest = boxes.iter().map(|b| b.0).max().unwrap_or(0);
        let given: Vec<usize> = (0..boxes.len()).collect();
        let mut tall_first = given.clone();
        tall_first.sort_by_key(|&i| std::cmp::Reverse(boxes[i].1));
        let mut longest_side = usize::MAX;
        for order in [given, tall_first] {
            for limit in (widest..=LONGEST_EVER.max(widest)).step_by(widest / 10 + 1) {
                let (places, width, height) = wrap(&boxes, &order, limit, gap);
                if width.max(height) < longest_side {
                    longest_side = width.max(height);
                    (layout.places, layout.width, layout.height) = (places, width, height);
                }
            }
        }
        layout
    }

    fn fits(&self, side: usize, area: usize) -> bool {
        self.width.max(self.height) <= side && self.width * self.height <= area
    }

    /// Cell width once a vision model has shrunk the picture.
    fn seen_cell(&self) -> f32 {
        self.cell as f32 * (LONGEST as f32 / self.width.max(self.height) as f32).min(1.0)
    }

    /// Space for row numbers left of a screen.
    fn gutter(&self, screen: &Screen) -> usize {
        if self.ruler { (digits(screen.rows) + 1) * self.cell } else { 0 }
    }

    /// Space above a screen: the label, then column numbers and ticks.
    fn header(&self) -> usize {
        let label = if self.labelled { self.label * 5 / 2 } else { 0 };
        let ruler = if self.ruler { self.cell * 3 } else { 0 };
        label + ruler
    }

    fn box_size(&self, screen: &Screen) -> (usize, usize) {
        (self.gutter(screen) + screen.cols * self.cell, self.header() + screen.rows * self.cell * 2)
    }
}

fn digits(rows: usize) -> usize {
    rows.saturating_sub(1).max(1).ilog10() as usize + 1
}

/// Boxes left to right, a new row when one would pass `limit`. Returns where
/// each goes and the size of the page, margins included.
fn wrap(boxes: &[(usize, usize)], order: &[usize], limit: usize, gap: usize) -> (Vec<(usize, usize)>, usize, usize) {
    let margin = gap / 2;
    let (mut x, mut y, mut row_height, mut width) = (0, 0, 0, 0);
    let mut places = vec![(0, 0); boxes.len()];
    for &i in order {
        let (w, h) = boxes[i];
        if x > 0 && x + w > limit {
            (x, y, row_height) = (0, y + row_height + gap, 0);
        }
        places[i] = (margin + x, margin + y);
        width = width.max(x + w);
        row_height = row_height.max(h);
        x += w + gap;
    }
    (places, width + 2 * margin, y + row_height + 2 * margin)
}

// ---------------------------------------------------------------- canvas

struct Canvas {
    pixmap: Pixmap,
    has_images: bool,
}

impl Canvas {
    fn new(width: usize, height: usize, color: Rgb) -> Canvas {
        let mut pixmap = Pixmap::new(width.max(1) as u32, height.max(1) as u32)
            .expect("canvas size is bounded by Layout");
        pixmap.fill(Color::from_rgba8(color[0], color[1], color[2], 255));
        Canvas { pixmap, has_images: false }
    }

    fn width(&self) -> usize {
        self.pixmap.width() as usize
    }

    fn fill(&mut self, x: usize, y: usize, w: usize, h: usize, color: Rgb) {
        let stride = self.width();
        let height = self.pixmap.height() as usize;
        if x >= stride || y >= height || w == 0 || h == 0 {
            return;
        }
        let w = w.min(stride - x);
        let h = h.min(height - y);
        let px = [color[0], color[1], color[2], 255];
        for row in self.pixmap.data_mut().chunks_exact_mut(stride * 4).skip(y).take(h) {
            for pixel in row.chunks_exact_mut(4).skip(x).take(w) {
                pixel.copy_from_slice(&px);
            }
        }
    }

    fn stamp(&mut self, x: usize, y: usize, stamp: &Stamp, color: Rgb) {
        let width = self.width();
        let data = self.pixmap.data_mut();
        for &(dx, dy, cover) in stamp {
            let (x, y) = (x as i32 + dx as i32, y as i32 + dy as i32);
            if x < 0 || y < 0 || x as usize >= width {
                continue;
            }
            let at = (y as usize * width + x as usize) * 4;
            let Some(pixel) = data.get_mut(at..at + 4) else { continue };
            for (old, new) in pixel[..3].iter_mut().zip(color) {
                *old = ((*old as u32 * (255 - cover as u32) + new as u32 * cover as u32 + 127) / 255) as u8;
            }
            pixel[3] = 255;
        }
    }

    fn text(&mut self, pen: &mut Pen, x: usize, y: usize, text: &str, color: Rgb) {
        for (i, ch) in text.chars().enumerate() {
            self.stamp(x + i * pen.w, y, pen.stamp(ch.encode_utf8(&mut [0; 4]), 1, false, false), color);
        }
    }

    /// Numbers for every row and every tenth column, ticks every five columns.
    /// `x`, `y` is the corner of the screen itself.
    fn ruler(&mut self, pen: &mut Pen, x: usize, y: usize, screen: &Screen) {
        let w = pen.w;
        for col in (0..screen.cols).step_by(5) {
            let long = col % 10 == 0;
            let tick = if long { w } else { w / 2 };
            self.fill(x + col * w + (w - 1) / 2, y - 1 - tick, 1, tick, RULER);
            // The first digit stands above the column; a number that would stick out is left out.
            let number = col.to_string();
            if long && col + number.len() <= screen.cols {
                self.text(pen, x + col * w, y - w * 3, &number, RULER);
            }
        }
        for row in 0..screen.rows {
            let number = row.to_string();
            self.text(pen, x - w / 2 - number.len() * w, y + row * w * 2, &number, RULER);
        }
    }

    fn placements(
        &mut self,
        screen_x: usize,
        screen_y: usize,
        cell_w: usize,
        cell_h: usize,
        screen: &Screen,
        z_filter: impl Fn(i32) -> bool,
    ) {
        if screen.placements.is_empty() || screen.cols == 0 || screen.rows == 0 || cell_w == 0 || cell_h == 0 {
            return;
        }
        let screen_w = screen.cols * cell_w;
        let screen_h = screen.rows * cell_h;
        for p in screen.placements.iter().filter(|p| z_filter(p.z_index)) {
            if self.draw_placement(screen_x, screen_y, screen_w, screen_h, cell_w, cell_h, p) {
                self.has_images = true;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_placement(
        &mut self,
        screen_x: usize,
        screen_y: usize,
        screen_w: usize,
        screen_h: usize,
        cell_w: usize,
        cell_h: usize,
        p: &Placement,
    ) -> bool {
        let img = &p.image;
        if img.width == 0 || img.height == 0 {
            return false;
        }
        let (sx, sy, sw, sh) = match p.src_rect {
            Some((x, y, w, h)) => {
                let x = x.min(img.width);
                let y = y.min(img.height);
                let w = if w == 0 { img.width - x } else { w.min(img.width - x) };
                let h = if h == 0 { img.height - y } else { h.min(img.height - y) };
                (x, y, w, h)
            }
            None => (0, 0, img.width, img.height),
        };
        if sw == 0 || sh == 0 {
            return false;
        }

        let cw = cell_w as f32;
        let ch = cell_h as f32;
        let x_off = p.x_offset as f32 * (cw / f32::from(CELL_PIXEL_W));
        let y_off = p.y_offset as f32 * (ch / f32::from(CELL_PIXEL_H));
        let box_x = screen_x as f32 + p.col as f32 * cw + x_off;
        let box_y = screen_y as f32 + p.row as f32 * ch + y_off;

        let (draw_x, draw_y, draw_w, draw_h) = match (p.fit_cols, p.fit_rows) {
            // Both `c` and `r` given: aspect-ratio-preserving fit centered inside `c×r` minus offsets (Ghostty letterboxing).
            (Some(c), Some(r)) => {
                let box_w = (c as f32 * cw - x_off).max(1.0);
                let box_h = (r as f32 * ch - y_off).max(1.0);
                let scale = (box_w / sw as f32).min(box_h / sh as f32);
                let dw = (sw as f32 * scale).max(1.0);
                let dh = (sh as f32 * scale).max(1.0);
                (box_x + (box_w - dw) * 0.5, box_y + (box_h - dh) * 0.5, dw, dh)
            }
            (Some(c), None) => {
                let dw = (c as f32 * cw - x_off).max(1.0);
                let dh = (dw * sh as f32 / sw as f32).max(1.0);
                (box_x, box_y, dw, dh)
            }
            (None, Some(r)) => {
                let dh = (r as f32 * ch - y_off).max(1.0);
                let dw = (dh * sw as f32 / sh as f32).max(1.0);
                (box_x, box_y, dw, dh)
            }
            (None, None) => {
                let scale = cw / f32::from(CELL_PIXEL_W);
                let dw = (sw as f32 * scale).max(1.0);
                let dh = (sh as f32 * scale).max(1.0);
                (box_x, box_y, dw, dh)
            }
        };

        // Strictly clip to the terminal viewport so images never bleed into borders, rulers, or sibling shots.
        let clip_x0 = screen_x as i32;
        let clip_y0 = screen_y as i32;
        let clip_x1 = (screen_x + screen_w) as i32;
        let clip_y1 = (screen_y + screen_h) as i32;
        let vis_x0 = (draw_x.floor() as i32).max(clip_x0);
        let vis_y0 = (draw_y.floor() as i32).max(clip_y0);
        let vis_x1 = ((draw_x + draw_w).ceil() as i32).min(clip_x1);
        let vis_y1 = ((draw_y + draw_h).ceil() as i32).min(clip_y1);
        if vis_x1 <= vis_x0 || vis_y1 <= vis_y0 {
            return false;
        }

        let Some(src) = build_premultiplied_mipmap(&img.rgba, img.width, sx, sy, sw, sh, draw_w, draw_h) else {
            return false;
        };
        let vis_w = (vis_x1 - vis_x0) as u32;
        let vis_h = (vis_y1 - vis_y0) as u32;
        let Some(mut clipped) = Pixmap::new(vis_w, vis_h) else { return false };

        let scale_x = draw_w / src.width() as f32;
        let scale_y = draw_h / src.height() as f32;
        let tx = draw_x - vis_x0 as f32;
        let ty = draw_y - vis_y0 as f32;
        let exact_1to1 = (scale_x - 1.0).abs() < 1e-3
            && (scale_y - 1.0).abs() < 1e-3
            && (tx - tx.round()).abs() < 1e-3
            && (ty - ty.round()).abs() < 1e-3;
        let paint = PixmapPaint {
            opacity: 1.0,
            blend_mode: BlendMode::Source,
            quality: if exact_1to1 { FilterQuality::Nearest } else { FilterQuality::Bilinear },
        };
        let transform = Transform::from_row(scale_x, 0.0, 0.0, scale_y, tx, ty);
        clipped.draw_pixmap(0, 0, src.as_ref(), &paint, transform, None);
        self.pixmap.draw_pixmap(
            vis_x0,
            vis_y0,
            clipped.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
        true
    }

    fn screen(&mut self, pen: &mut Pen, x: usize, y: usize, screen: &Screen) {
        let (w, h) = (pen.w, pen.h);
        let palette = &screen.palette;
        self.fill(x - 1, y - 1, screen.cols * w + 2, screen.rows * h + 2, FRAME);
        self.fill(x, y, screen.cols * w, screen.rows * h, palette.bg);
        let cells = || (0..screen.rows).flat_map(|r| (0..screen.cols).map(move |c| (r, c)));
        let cursor = screen.cursor.map(|(r, c)| {
            // The cursor covers all of a wide character, whichever half it is on.
            let second_half = c > 0 && screen.cell(r, c).is_some_and(|cell| cell.ch.is_empty());
            (r, if second_half { c - 1 } else { c })
        });

        // Kitty z < -2^30 sits behind non-default cell backgrounds.
        self.placements(x, y, w, h, screen, |z| z < -1_073_741_824);

        // Backgrounds first, so that no cell cuts off what leans out of its neighbour.
        for (r, c) in cells() {
            let Some(cell) = screen.cell(r, c) else { continue };
            let explicit_bg = cell.style.bg != CellColor::Default || cell.style.inverse;
            let (_, bg) = palette.drawn(&cell.style);
            if explicit_bg || bg != palette.bg {
                self.fill(x + c * w, y + r * h, w, h, bg);
            }
        }

        // Kitty -2^30 <= z < 0 sits above cell backgrounds, behind text glyphs.
        self.placements(x, y, w, h, screen, |z| (-1_073_741_824..0).contains(&z));

        for (r, c) in cells() {
            let Some(cell) = screen.cell(r, c) else { continue };
            if cell.ch.is_empty() {
                continue;
            }
            let (left, top, span) = (x + c * w, y + r * h, span(screen, r, c));
            let (mut fg, bg) = palette.drawn(&cell.style);
            if is_emoji(&cell.ch, span) {
                fg = cell.ch.chars().next().and_then(signal_color).unwrap_or(fg);
            }
            if cursor == Some((r, c)) {
                let block = if contrast(palette.cursor, bg) > 60 { palette.cursor } else { opposite(bg) };
                self.fill(left, top, span * w, h, block);
                fg = opposite(block);
            }
            if !cell.ch.trim().is_empty() {
                self.stamp(left, top, pen.stamp(&cell.ch, span, cell.style.bold, cell.style.italic), fg);
            }
            if cell.style.underline {
                self.fill(left, top + pen.baseline + (w / 5).max(1), span * w, pen.line, fg);
            }
            if cell.style.strike {
                self.fill(left, top + pen.baseline - w / 2, span * w, pen.line, fg);
            }
        }

        // Kitty z >= 0 sits above text glyphs.
        self.placements(x, y, w, h, screen, |z| z >= 0);
    }

    fn png(&self) -> Result<Vec<u8>, String> {
        let width = self.pixmap.width();
        let height = self.pixmap.height();
        let mut rgb = Vec::with_capacity((width as usize) * (height as usize) * 3);
        for px in self.pixmap.data().chunks_exact(4) {
            rgb.extend_from_slice(&px[..3]);
        }
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_compression(png::Compression::Default);
        // Flat text packs best unfiltered; photographic images compress much better with Sub.
        encoder.set_filter(if self.has_images {
            png::FilterType::Sub
        } else {
            png::FilterType::NoFilter
        });
        encoder
            .write_header()
            .and_then(|mut writer| writer.write_image_data(&rgb))
            .map_err(|e| format!("could not encode the picture: {e}"))?;
        Ok(out)
    }
}

/// Extracts `(sx, sy, sw, sh)` from straight RGBA into a premultiplied `Pixmap`,
/// applying progressive 2x box downsampling when shrinking sharply so high-res
/// images stay crisp without bilinear aliasing.
#[allow(clippy::too_many_arguments)]
fn build_premultiplied_mipmap(
    rgba: &[u8],
    img_w: u32,
    sx: u32,
    sy: u32,
    sw: u32,
    sh: u32,
    dst_w: f32,
    dst_h: f32,
) -> Option<Pixmap> {
    let mut cur_w = sw as usize;
    let mut cur_h = sh as usize;
    let mut cur = vec![0u8; cur_w * cur_h * 4];
    let stride = img_w as usize * 4;
    for row in 0..cur_h {
        let src_off = (sy as usize + row) * stride + sx as usize * 4;
        let dst_off = row * cur_w * 4;
        let src_row = rgba.get(src_off..src_off + cur_w * 4)?;
        let dst_row = &mut cur[dst_off..dst_off + cur_w * 4];
        for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
            let pm = ColorU8::from_rgba(s[0], s[1], s[2], s[3]).premultiply();
            d[0] = pm.red();
            d[1] = pm.green();
            d[2] = pm.blue();
            d[3] = pm.alpha();
        }
    }
    while cur_w > 1 && cur_w as f32 >= dst_w * 2.0 {
        let next_w = cur_w / 2;
        let odd_tail = cur_w % 2 == 1;
        let mut next = vec![0u8; next_w * cur_h * 4];
        for y in 0..cur_h {
            for x in 0..next_w {
                let a = (y * cur_w + x * 2) * 4;
                let b = a + 4;
                let d = (y * next_w + x) * 4;
                if odd_tail && x + 1 == next_w {
                    let c_idx = b + 4;
                    for ch in 0..4 {
                        next[d + ch] = ((cur[a + ch] as u16 + cur[b + ch] as u16 + cur[c_idx + ch] as u16 + 1) / 3) as u8;
                    }
                } else {
                    for ch in 0..4 {
                        next[d + ch] = (cur[a + ch] as u16 + cur[b + ch] as u16).div_ceil(2) as u8;
                    }
                }
            }
        }
        cur = next;
        cur_w = next_w;
    }
    while cur_h > 1 && cur_h as f32 >= dst_h * 2.0 {
        let next_h = cur_h / 2;
        let odd_tail = cur_h % 2 == 1;
        let mut next = vec![0u8; cur_w * next_h * 4];
        for y in 0..next_h {
            let r0 = (y * 2) * cur_w * 4;
            let r1 = (y * 2 + 1) * cur_w * 4;
            let d = y * cur_w * 4;
            if odd_tail && y + 1 == next_h {
                let r2 = (y * 2 + 2) * cur_w * 4;
                for i in 0..cur_w * 4 {
                    next[d + i] = ((cur[r0 + i] as u16 + cur[r1 + i] as u16 + cur[r2 + i] as u16 + 1) / 3) as u8;
                }
            } else {
                for i in 0..cur_w * 4 {
                    next[d + i] = (cur[r0 + i] as u16 + cur[r1 + i] as u16).div_ceil(2) as u8;
                }
            }
        }
        cur = next;
        cur_h = next_h;
    }
    let mut pixmap = Pixmap::new(cur_w as u32, cur_h as u32)?;
    pixmap.data_mut().copy_from_slice(&cur);
    Some(pixmap)
}

/// Columns the character at this cell takes: two when an empty cell follows.
fn span(screen: &Screen, row: usize, col: usize) -> usize {
    if screen.cell(row, col + 1).is_some_and(|next: &Cell| next.ch.is_empty()) { 2 } else { 1 }
}

fn brightness([r, g, b]: Rgb) -> i32 {
    (r as i32 * 299 + g as i32 * 587 + b as i32 * 114) / 1000
}

fn contrast(a: Rgb, b: Rgb) -> i32 {
    (brightness(a) - brightness(b)).abs()
}

fn opposite(color: Rgb) -> Rgb {
    if brightness(color) > 128 { [0; 3] } else { [255; 3] }
}

// ---------------------------------------------------------------- fonts

macro_rules! font {
    ($name:literal) => {
        include_bytes!(concat!("../assets/fonts/", $name, ".ttf"))
    };
}

const TEXT_FONTS: [&[u8]; 4] = [
    font!("JetBrainsMono-Regular"),
    font!("JetBrainsMono-Bold"),
    font!("JetBrainsMono-Italic"),
    font!("JetBrainsMono-BoldItalic"),
];
const SYMBOL_FONTS: [&[u8]; 2] = [font!("Symbols"), font!("Icons")];
const EMOJI_FONT: &[u8] = font!("NotoEmoji");

/// An outline with the baseline at 0, y pointing down, and the font size as unit.
struct Glyph {
    path: Path,
    bounds: Rect,
    advance: f32,
}

struct Fonts {
    /// Regular, bold, italic, bold italic.
    text: [Face<'static>; 4],
    symbols: [Face<'static>; 2],
    emoji: Face<'static>,
    /// Characters taken from fonts installed on this machine.
    system: HashMap<char, Glyph>,
}

impl Fonts {
    /// The fonts, and the characters none of them has.
    fn covering(shots: &[Shot]) -> (Fonts, BTreeSet<char>) {
        let parse = |data| Face::parse(data, 0).expect("a bundled font is valid");
        let mut fonts = Fonts {
            text: TEXT_FONTS.map(parse),
            symbols: SYMBOL_FONTS.map(parse),
            emoji: parse(EMOJI_FONT),
            system: HashMap::new(),
        };
        let cells = shots.iter().flat_map(|s| s.screen.cells.iter().map(|c| c.ch.as_str()));
        let labels = shots.iter().filter_map(|s| s.label.as_deref());
        let used: BTreeSet<char> = cells.chain(labels).flat_map(str::chars).collect();
        let mut lost: BTreeSet<char> = used
            .into_iter()
            .filter(|&c| !invisible(c) && shape(c, 8, 16).is_none() && fonts.bundled(c, false, false, false).is_none())
            .collect();
        if !lost.is_empty() {
            fonts.system = system_glyphs(&mut lost);
        }
        (fonts, lost)
    }

    fn bundled(&self, ch: char, bold: bool, italic: bool, emoji: bool) -> Option<Glyph> {
        let text = &self.text[bold as usize + 2 * italic as usize];
        let [symbols, icons] = &self.symbols;
        let order = if emoji { [&self.emoji, text, symbols, icons] } else { [text, symbols, icons, &self.emoji] };
        order.into_iter().find_map(|face| outline(face, ch))
    }
}

/// Searches the installed fonts once for all characters, and takes those it
/// finds out of `lost`. Fonts are read from disk, so this is the slow path.
fn system_glyphs(lost: &mut BTreeSet<char>) -> HashMap<char, Glyph> {
    let mut found = HashMap::new();
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    let mut faces: Vec<_> = db.faces().collect();
    // Upright, monospaced, medium weight looks most like a terminal. Fonts that
    // cover everything with crude shapes are the last resort.
    faces.sort_by_cached_key(|f| {
        let crude = f.post_script_name.contains("Unifont") || f.post_script_name.contains("LastResort");
        let slanted = f.style != fontdb::Style::Normal;
        (crude, slanted, !f.monospaced, f.weight.0.abs_diff(400), f.post_script_name.clone())
    });
    for face in faces {
        if lost.is_empty() {
            break;
        }
        // Private characters mean icons to a Nerd Font and anything to others.
        let icons = face.families.iter().any(|(name, _)| name.contains("Nerd Font") || name.contains(" NF"));
        db.with_face_data(face.id, |data, index| {
            let Ok(face) = Face::parse(data, index) else { return };
            lost.retain(|&ch| {
                let private = matches!(ch as u32, 0xe000..=0xf8ff | 0xf0000..);
                match outline(&face, ch).filter(|_| icons || !private) {
                    Some(glyph) => {
                        found.insert(ch, glyph);
                        false
                    }
                    None => true,
                }
            });
        });
    }
    found
}

/// `None` when the font lacks the character or only has a bitmap for it.
fn outline(face: &Face, ch: char) -> Option<Glyph> {
    struct Tracer(PathBuilder, f32);
    impl ttf_parser::OutlineBuilder for Tracer {
        fn move_to(&mut self, x: f32, y: f32) {
            self.0.move_to(x * self.1, -y * self.1);
        }
        fn line_to(&mut self, x: f32, y: f32) {
            self.0.line_to(x * self.1, -y * self.1);
        }
        fn quad_to(&mut self, a: f32, b: f32, x: f32, y: f32) {
            self.0.quad_to(a * self.1, -b * self.1, x * self.1, -y * self.1);
        }
        fn curve_to(&mut self, a: f32, b: f32, c: f32, d: f32, x: f32, y: f32) {
            self.0.cubic_to(a * self.1, -b * self.1, c * self.1, -d * self.1, x * self.1, -y * self.1);
        }
        fn close(&mut self) {
            self.0.close();
        }
    }
    let id = face.glyph_index(ch)?;
    let unit = 1.0 / face.units_per_em() as f32;
    let mut tracer = Tracer(PathBuilder::new(), unit);
    face.outline_glyph(id, &mut tracer)?;
    let path = tracer.0.finish()?;
    let bounds = path.compute_tight_bounds()?;
    Some(Glyph { path, bounds, advance: face.glyph_hor_advance(id).unwrap_or(0) as f32 * unit })
}

/// Characters that only control how others are drawn, or are blank.
fn invisible(ch: char) -> bool {
    ch.is_whitespace()
        || ch.is_control()
        || matches!(ch as u32,
            0xad | 0x34f | 0x61c | 0x115f..=0x1160 | 0x17b4..=0x17b5 | 0x180b..=0x180f | 0x200b..=0x200f
            | 0x202a..=0x202e | 0x2060..=0x206f | 0x3164 | 0xfe00..=0xfe0f | 0xfeff | 0xffa0
            | 0xe0000..=0xe0fff)
}

// ---------------------------------------------------------------- characters

/// Pixels of one character relative to its cell, with how much each is covered.
type Stamp = Vec<(i16, i16, u8)>;

/// Draws characters at one cell size and remembers them.
struct Pen<'a> {
    fonts: &'a Fonts,
    w: usize,
    h: usize,
    baseline: usize,
    /// Thickness of underlines and thin borders.
    line: usize,
    stamps: HashMap<(String, usize, bool, bool), Stamp>,
}

impl Pen<'_> {
    fn new(fonts: &Fonts, w: usize) -> Pen<'_> {
        Pen { fonts, w, h: 2 * w, baseline: (w * 31).div_ceil(20), line: thin(w), stamps: HashMap::new() }
    }

    fn stamp(&mut self, text: &str, span: usize, bold: bool, italic: bool) -> &Stamp {
        let key = (text.to_string(), span, bold, italic);
        if !self.stamps.contains_key(&key) {
            let stamp = self.draw(text, span, bold, italic);
            self.stamps.insert(key.clone(), stamp);
        }
        &self.stamps[&key]
    }

    fn draw(&self, text: &str, span: usize, bold: bool, italic: bool) -> Stamp {
        let mut visible = text.chars().filter(|&c| !invisible(c));
        let Some(base) = visible.next() else { return Stamp::new() };
        let (cell_w, cell_h) = (span * self.w, self.h);
        if let Some(mask) = shape(base, cell_w, cell_h) {
            return to_stamp(&mask, 0);
        }
        // Room around the cell for accents and slanted letters that lean out.
        let room = self.w / 2 + 1;
        let mut mask = blank(cell_w + 2 * room, cell_h + 2 * room);
        let mut emoji = is_emoji(text, span) && self.fonts.emoji.glyph_index(base).is_some();
        let mut lift = 0.0;
        for (i, mut ch) in std::iter::once(base).chain(visible).enumerate() {
            if let Some(solid) = solid_shape(ch).filter(|_| emoji) {
                (ch, emoji) = (solid, false);
            }
            let found = self.fonts.bundled(ch, bold, italic, emoji);
            let Some(glyph) = found.as_ref().or(self.fonts.system.get(&ch)) else {
                if i == 0 {
                    return to_stamp(&missing(cell_w, cell_h), 0);
                }
                continue;
            };
            let above = -glyph.bounds.bottom() > X_HEIGHT;
            let mut place = self.place(glyph, span, if above { lift } else { 0.0 });
            if i == 0 {
                // Accents are designed for small letters: lift them over a tall one.
                lift = (-glyph.bounds.top() - X_HEIGHT).max(0.0);
            }
            place = place.post_translate(room as f32, room as f32);
            // Only the text font has its own bold and italic, others are bent into shape.
            let plain = !emoji && self.fonts.text[0].glyph_index(ch).is_none();
            if plain && italic {
                place = place.pre_concat(Transform::from_skew(-0.2, 0.0));
            }
            mask.fill_path(&glyph.path, FillRule::Winding, true, place);
            if plain && bold {
                let edge = Stroke { width: 0.06, ..Stroke::default() };
                if let Some(edge) = glyph.path.stroke(&edge, place.sx) {
                    mask.fill_path(&edge, FillRule::Winding, true, place);
                }
            }
        }
        if self.w < 8 {
            // Strokes thinner than a pixel come out faint, so strengthen them.
            for cover in mask.data_mut() {
                *cover = ((*cover as f32 / 255.0).powf(0.7) * 255.0) as u8;
            }
        }
        to_stamp(&mask, room)
    }

    /// Puts a glyph into its cells: at its natural size when it fits, else
    /// shrunk and centred.
    fn place(&self, glyph: &Glyph, span: usize, lift: f32) -> Transform {
        let (width, height) = ((span * self.w) as f32, self.h as f32);
        let (size, baseline) = (self.w as f32 / ADVANCE, self.baseline as f32);
        let (bounds, advance) = (glyph.bounds, glyph.advance * size);
        if advance > 0.0 && advance <= width + 0.01 {
            return Transform::from_row(size, 0.0, 0.0, size, (width - advance) / 2.0, baseline);
        }
        let fit = (width / bounds.width()).min(height / bounds.height());
        let scale = size.min(fit);
        let x = width / 2.0 - (bounds.left() + bounds.width() / 2.0) * scale;
        let y = if advance == 0.0 && scale == size {
            baseline - lift * size
        } else {
            // Level with the middle of capital letters.
            baseline - CAPITAL / 2.0 * size - (bounds.top() + bounds.height() / 2.0) * scale
        };
        Transform::from_row(scale, 0.0, 0.0, scale, x, y)
    }
}

/// Proportions of the text font, with the font size as unit.
const ADVANCE: f32 = 0.6;
const X_HEIGHT: f32 = 0.55;
const CAPITAL: f32 = 0.73;

/// Coverage of `w` by `h` pixels, none so far.
fn blank(w: usize, h: usize) -> Mask {
    Mask::new(w.max(1) as u32, h.max(1) as u32).expect("cells are neither empty nor huge")
}

fn to_stamp(mask: &Mask, room: usize) -> Stamp {
    let width = mask.width() as usize;
    let at = |i: usize| ((i % width) as i16 - room as i16, (i / width) as i16 - room as i16);
    let covered = mask.data().iter().enumerate().filter(|(_, cover)| **cover > 0);
    covered.map(|(i, &cover)| (at(i).0, at(i).1, cover)).collect()
}

/// The box that stands for a character no font has.
fn missing(w: usize, h: usize) -> Mask {
    let mut mask = blank(w, h);
    let (x, y) = (w / 8, h / 6);
    fill(&mut mask, x, y, w - x, h - y, 255);
    fill(&mut mask, x + 1, y + 1, w - x - 1, h - y - 1, 0);
    mask
}

/// Whether an emoji shows as one: when it is wide or explicitly asks for it.
fn is_emoji(text: &str, span: usize) -> bool {
    span == 2 || text.contains('\u{fe0f}')
}

/// The emoji font has no colours, but some emoji are used for their colour.
fn signal_color(ch: char) -> Option<Rgb> {
    const SIGNALS: [(&str, Rgb); 9] = [
        ("🔴🟥❤❌⛔🚫🛑❗🚨", [0xe8, 0x48, 0x4e]),
        ("🟠🟧🧡🔥", [0xf5, 0x8f, 0x35]),
        ("🟡🟨💛⚠⚡⭐🌟✨💡🔔", [0xf7, 0xc9, 0x3f]),
        ("🟢🟩💚✅❎", [0x4c, 0xb8, 0x5a]),
        ("🔵🟦💙", [0x4a, 0x90, 0xe2]),
        ("🟣🟪💜", [0x9d, 0x6a, 0xd8]),
        ("🟤🟫🤎", [0x9a, 0x67, 0x4c]),
        ("⚫⬛🖤", [0x48, 0x4b, 0x52]),
        ("⚪⬜🤍", [0xec, 0xee, 0xf1]),
    ];
    SIGNALS.iter().find(|(emoji, _)| emoji.contains(ch)).map(|(_, color)| *color)
}

/// The emoji font draws coloured shapes as hatchings; these are the filled ones.
fn solid_shape(ch: char) -> Option<char> {
    match ch {
        '🔴' | '🟠' | '🟡' | '🟢' | '🔵' | '🟣' | '🟤' | '⚫' | '⚪' => Some('⬤'),
        '🟥' | '🟧' | '🟨' | '🟩' | '🟦' | '🟪' | '🟫' | '⬛' | '⬜' => Some('⬛'),
        '❤' | '🧡' | '💛' | '💚' | '💙' | '💜' | '🤎' | '🖤' | '🤍' => Some('❤'),
        _ => None,
    }
}

// ---------------------------------------------------------------- shapes

fn thin(w: usize) -> usize {
    (w / 8).max(1)
}

/// Pixels from the edge to `n` parts out of `of`.
fn part(n: usize, of: usize, size: usize) -> usize {
    (2 * n * size + of) / (2 * of)
}

fn fill(mask: &mut Mask, x0: usize, y0: usize, x1: usize, y1: usize, cover: u8) {
    let width = mask.width() as usize;
    for row in mask.data_mut().chunks_exact_mut(width).take(y1).skip(y0) {
        for pixel in row.iter_mut().take(x1).skip(x0) {
            *pixel = cover;
        }
    }
}

/// Weights of the lines going up, right, down and left from the centre of
/// U+2500 to U+257F: 1 light, 2 heavy, 3 double. Zeros are drawn differently.
const LINES: &str = "\
    0101 0202 1010 2020 0101 0202 1010 2020 0101 0202 1010 2020 0110 0210 0120 0220 \
    0011 0012 0021 0022 1100 1200 2100 2200 1001 1002 2001 2002 1110 1210 2110 1120 \
    2120 2210 1220 2220 1011 1012 2011 1021 2021 2012 1022 2022 0111 0112 0211 0212 \
    0121 0122 0221 0222 1101 1102 1201 1202 2101 2102 2201 2202 1111 1112 1211 1212 \
    2111 1121 2121 2112 2211 1122 1221 2212 1222 2122 2221 2222 0101 0202 1010 2020 \
    0303 3030 0310 0130 0330 0013 0031 0033 1300 3100 3300 1003 3001 3003 1310 3130 \
    3330 1013 3031 3033 0313 0131 0333 1303 3101 3303 1313 3131 3333 0110 0011 1001 \
    1100 0000 0000 0000 0001 1000 0100 0010 0002 2000 0200 0020 0201 1020 0102 2010 ";

/// Characters that must touch their neighbours, drawn to the exact pixel.
fn shape(ch: char, w: usize, h: usize) -> Option<Mask> {
    let code = ch as usize;
    if !matches!(code, 0x2500..=0x259f | 0x25e2..=0x25e5 | 0x2800..=0x28ff | 0xe0b0..=0xe0bf
        | 0x1cd00..=0x1cde5 | 0x1cea0 | 0x1cea3 | 0x1cea8 | 0x1ceab | 0x1fb00..=0x1fb3b | 0x1fb70..=0x1fb8b
        | 0x1fbe6..=0x1fbe7)
    {
        return None;
    }
    let mut mask = blank(w, h);
    let m = &mut mask;
    let (fw, fh) = (w as f32, h as f32);
    match code {
        0x2571..=0x2573 => {
            if ch != '╲' {
                stroke(m, &[(-fw, 2.0 * fh), (2.0 * fw, -fh)]);
            }
            if ch != '╱' {
                stroke(m, &[(-fw, -fh), (2.0 * fw, 2.0 * fh)]);
            }
        }
        0x256d..=0x2570 => arc(m, code),
        0x2500..=0x257f => {
            let at = (code - 0x2500) * 5;
            let arms = LINES.as_bytes()[at..at + 4].iter().map(|b| b - b'0').collect::<Vec<_>>();
            lines(m, [arms[0], arms[1], arms[2], arms[3]]);
            let dashes = match code {
                0x2504..=0x2507 => 3,
                0x2508..=0x250b => 4,
                0x254c..=0x254f => 2,
                _ => 0,
            };
            // Each dash ends in a gap, so that dashes stay even across cells.
            for i in 1..=dashes {
                if arms[0] > 0 {
                    let end = part(i, dashes, h);
                    fill(m, 0, end.saturating_sub((h / dashes / 3).max(1)), w, end, 0);
                } else {
                    let end = part(i, dashes, w);
                    fill(m, end.saturating_sub((w / dashes / 3).max(1)), 0, end, h, 0);
                }
            }
        }
        0x2580 => fill(m, 0, 0, w, h - part(1, 2, h), 255),
        0x2581..=0x2588 => fill(m, 0, h - part(code - 0x2580, 8, h).max(1), w, h, 255),
        0x2589..=0x258f => fill(m, 0, 0, part(0x2590 - code, 8, w).max(1), h, 255),
        0x2590 => fill(m, part(1, 2, w), 0, w, h, 255),
        0x2591..=0x2593 => fill(m, 0, 0, w, h, 64 * (code - 0x2590) as u8),
        0x2594 => fill(m, 0, 0, w, part(1, 8, h).max(1), 255),
        0x2595 => fill(m, w - part(1, 8, w).max(1), 0, w, h, 255),
        0x2596..=0x259f => mosaic(m, [4, 8, 1, 13, 9, 7, 11, 2, 6, 14][code - 0x2596], 2),
        0x25e2 => polygon(m, &[(fw, 0.0), (fw, fh), (0.0, fh)]),
        0x25e3 => polygon(m, &[(0.0, 0.0), (fw, fh), (0.0, fh)]),
        0x25e4 => polygon(m, &[(0.0, 0.0), (fw, 0.0), (0.0, fh)]),
        0x25e5 => polygon(m, &[(0.0, 0.0), (fw, 0.0), (fw, fh)]),
        0x2800..=0x28ff => braille(m, code - 0x2800),
        0xe0b0..=0xe0bf => powerline(m, code),
        // Two by four blocks, in the order of their bits. Patterns that have a
        // character elsewhere are left out of the range.
        0x1cd00..=0x1cde5 => {
            const ELSEWHERE: [usize; 26] = [
                0x00, 0x01, 0x02, 0x03, 0x05, 0x0a, 0x0f, 0x14, 0x28, 0x3f, 0x40, 0x50, 0x55, 0x5a,
                0x5f, 0x80, 0xa0, 0xa5, 0xaa, 0xaf, 0xc0, 0xf0, 0xf5, 0xfa, 0xfc, 0xff,
            ];
            mosaic(m, (0..256).filter(|b| !ELSEWHERE.contains(b)).nth(code - 0x1cd00)?, 4);
        }
        0x1cea8 => mosaic(m, 0x01, 4),
        0x1ceab => mosaic(m, 0x02, 4),
        0x1cea3 => mosaic(m, 0x40, 4),
        0x1cea0 => mosaic(m, 0x80, 4),
        0x1fbe6 => mosaic(m, 0x14, 4),
        0x1fbe7 => mosaic(m, 0x28, 4),
        // Two by three blocks, likewise without the left and right half.
        0x1fb00..=0x1fb3b => {
            mosaic(m, (1..63).filter(|b| ![0b010101, 0b101010].contains(b)).nth(code - 0x1fb00)?, 3);
        }
        // Eighths of a block: a column, a row, edges, then upper and right parts.
        0x1fb70..=0x1fb75 => {
            let x = part(code - 0x1fb6f, 8, w);
            fill(m, x, 0, x + part(1, 8, w).max(1), h, 255);
        }
        0x1fb76..=0x1fb7b => {
            let y = part(code - 0x1fb75, 8, h);
            fill(m, 0, y, w, y + part(1, 8, h).max(1), 255);
        }
        0x1fb7c..=0x1fb81 => {
            let (x, y) = (part(1, 8, w).max(1), part(1, 8, h).max(1));
            if matches!(code, 0x1fb7c | 0x1fb7d) {
                fill(m, 0, 0, x, h, 255);
            }
            if matches!(code, 0x1fb7e | 0x1fb7f) {
                fill(m, w - x, 0, w, h, 255);
            }
            if code != 0x1fb7c && code != 0x1fb7f {
                fill(m, 0, 0, w, y, 255);
            }
            if code != 0x1fb7d && code != 0x1fb7e {
                fill(m, 0, h - y, w, h, 255);
            }
            if code == 0x1fb81 {
                fill(m, 0, part(2, 8, h), w, part(3, 8, h), 255);
                fill(m, 0, part(4, 8, h), w, part(5, 8, h), 255);
            }
        }
        0x1fb82..=0x1fb86 => fill(m, 0, 0, w, part([2, 3, 5, 6, 7][code - 0x1fb82], 8, h), 255),
        0x1fb87..=0x1fb8b => fill(m, w - part([2, 3, 5, 6, 7][code - 0x1fb87], 8, w), 0, w, h, 255),
        _ => return None,
    }
    Some(mask)
}

/// Lines from the edges to the centre. A double line is a wide stroke with a
/// channel cut out of it, which gives the right corners where two of them meet.
fn lines(mask: &mut Mask, arms: [u8; 4]) {
    let (w, h) = (mask.width() as usize, mask.height() as usize);
    let t = thin(w);
    // On small cells there is only room for one pixel between double lines.
    let channel = if w < 8 { 0 } else { t };
    let extra = |weight: u8| match weight {
        2 => (t / 2).max(1),
        3 => channel + t,
        _ => 0,
    };
    // An arm is `wide` pixels wider than a light line on both sides. It ends
    // `reach` pixels after the near side of a light line through the centre.
    let arm = |mask: &mut Mask, side: usize, wide: usize, reach: usize, cover: u8| {
        let vertical = side == 0 || side == 2;
        let (near, start) = if vertical { ((h - t) / 2, (w - t) / 2) } else { ((w - t) / 2, (h - t) / 2) };
        let (a, b) = (start.saturating_sub(wide), start + t + wide);
        let from = (near + t).saturating_sub(reach);
        match side {
            0 => fill(mask, a, 0, b, near + reach, cover),
            1 => fill(mask, from, a, w, b, cover),
            2 => fill(mask, a, from, b, h, cover),
            _ => fill(mask, 0, a, near + reach, b, cover),
        }
    };
    let crossing = |side: usize| arms[(side + 1) % 4].max(arms[(side + 3) % 4]);
    for side in (0..4).filter(|&s| arms[s] > 0) {
        arm(mask, side, extra(arms[side]), t + extra(crossing(side)), 255);
    }
    for side in (0..4).filter(|&s| arms[s] == 3) {
        let reach = match (crossing(side), arms[(side + 2) % 4]) {
            (3, _) => t + channel,
            (_, 3) => t,
            // The line through the centre closes the channel.
            _ => 0,
        };
        arm(mask, side, channel, reach, 0);
    }
    // A single line that crosses a double one goes through its channel.
    for side in (0..4).filter(|&s| arms[s] == 1 && arms[(s + 2) % 4] == 1 && crossing(s) == 3) {
        arm(mask, side, 0, t, 255);
    }
}

/// Rounded corners ╭ ╮ ╯ ╰.
fn arc(mask: &mut Mask, code: usize) {
    let (w, h) = (mask.width() as usize, mask.height() as usize);
    let t = thin(w);
    let middle = |size: usize| ((size - t) / 2) as f32 + t as f32 / 2.0;
    let (x, y) = (middle(w), middle(h));
    let right = matches!(code, 0x256d | 0x2570);
    let down = matches!(code, 0x256d | 0x256e);
    let (edge_x, sx) = if right { (w as f32, 1.0) } else { (0.0, -1.0) };
    let (edge_y, sy) = if down { (h as f32, 1.0) } else { (0.0, -1.0) };
    // Straight again just before the edge, to meet the next line squarely.
    let radius = x.min(w as f32 - x) - 0.5;
    // How far the handles of a cubic curve reach to look like a circle.
    let handle = radius * (1.0 - 0.5523);
    let mut path = PathBuilder::new();
    path.move_to(edge_x, y);
    path.line_to(x + sx * radius, y);
    path.cubic_to(x + sx * handle, y, x, y + sy * handle, x, y + sy * radius);
    path.line_to(x, edge_y);
    stroke_path(mask, path.finish());
}

fn stroke(mask: &mut Mask, points: &[(f32, f32)]) {
    let mut path = PathBuilder::new();
    path.move_to(points[0].0, points[0].1);
    for &(x, y) in &points[1..] {
        path.line_to(x, y);
    }
    stroke_path(mask, path.finish());
}

fn stroke_path(mask: &mut Mask, path: Option<Path>) {
    let pen = Stroke { width: thin(mask.width() as usize) as f32, ..Stroke::default() };
    if let Some(outline) = path.and_then(|p| p.stroke(&pen, 1.0)) {
        mask.fill_path(&outline, FillRule::Winding, true, Transform::identity());
    }
}

fn polygon(mask: &mut Mask, points: &[(f32, f32)]) {
    let mut path = PathBuilder::new();
    path.move_to(points[0].0, points[0].1);
    for &(x, y) in &points[1..] {
        path.line_to(x, y);
    }
    path.close();
    if let Some(path) = path.finish() {
        mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
    }
}

/// Two columns of blocks; the lowest bit is the top left one, the next is right of it.
fn mosaic(mask: &mut Mask, bits: usize, rows: usize) {
    let (w, h) = (mask.width() as usize, mask.height() as usize);
    for i in (0..rows * 2).filter(|i| bits >> i & 1 == 1) {
        let (col, row) = (i % 2, i / 2);
        fill(mask, part(col, 2, w), part(row, rows, h), part(col + 1, 2, w), part(row + 1, rows, h), 255);
    }
}

fn braille(mask: &mut Mask, bits: usize) {
    let (w, h) = (mask.width() as f32, mask.height() as f32);
    // Left column, right column, then the two dots that were added below.
    const DOTS: [(f32, f32); 8] =
        [(1.0, 1.0), (1.0, 3.0), (1.0, 5.0), (3.0, 1.0), (3.0, 3.0), (3.0, 5.0), (1.0, 7.0), (3.0, 7.0)];
    let mut path = PathBuilder::new();
    for (i, (x, y)) in DOTS.iter().enumerate() {
        if bits >> i & 1 == 1 {
            path.push_circle(x * w / 4.0, y * h / 8.0, w * 0.17);
        }
    }
    if let Some(path) = path.finish() {
        mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
    }
}

/// Arrow heads, half circles and slopes that join the segments of a status line.
fn powerline(mask: &mut Mask, code: usize) {
    let (w, h) = (mask.width() as f32, mask.height() as f32);
    match code {
        0xe0b0 => polygon(mask, &[(0.0, 0.0), (w, h / 2.0), (0.0, h)]),
        0xe0b1 => stroke(mask, &[(0.0, 0.0), (w, h / 2.0), (0.0, h)]),
        0xe0b2 => polygon(mask, &[(w, 0.0), (0.0, h / 2.0), (w, h)]),
        0xe0b3 => stroke(mask, &[(w, 0.0), (0.0, h / 2.0), (w, h)]),
        0xe0b4..=0xe0b7 => {
            // An oval of which only one half lies inside the cell.
            let thin_line = code % 2 == 1;
            let inset = if thin_line { 0.5 } else { 0.0 };
            let left = if code < 0xe0b6 { -w } else { 0.0 };
            let oval = Rect::from_ltrb(left + inset, inset, left + 2.0 * w - inset, h - inset);
            let Some(oval) = oval.and_then(PathBuilder::from_oval) else { return };
            if thin_line {
                stroke_path(mask, Some(oval));
            } else {
                mask.fill_path(&oval, FillRule::Winding, true, Transform::identity());
            }
        }
        0xe0b8 => polygon(mask, &[(0.0, 0.0), (w, h), (0.0, h)]),
        0xe0ba => polygon(mask, &[(w, 0.0), (w, h), (0.0, h)]),
        0xe0bc => polygon(mask, &[(0.0, 0.0), (w, 0.0), (0.0, h)]),
        0xe0be => polygon(mask, &[(0.0, 0.0), (w, 0.0), (w, h)]),
        0xe0b9 | 0xe0bf => stroke(mask, &[(0.0, 0.0), (w, h)]),
        _ => stroke(mask, &[(0.0, h), (w, 0.0)]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::Style;
    use tui_test::CellColor;

    /// Lines of text as a screen; wide characters are followed by `\0`.
    fn screen(lines: &[&str]) -> Screen {
        let rows: Vec<Vec<String>> = lines
            .iter()
            .map(|line| {
                let mut row: Vec<String> = Vec::new();
                for ch in line.chars() {
                    match (ch, row.last_mut()) {
                        ('\0', _) => row.push(String::new()),
                        ('\u{300}'..='\u{36f}' | '\u{fe0f}' | '\u{200d}', Some(base)) => base.push(ch),
                        _ => row.push(ch.into()),
                    }
                }
                row
            })
            .collect();
        let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        let mut cells = Vec::new();
        for mut row in rows {
            row.resize(cols, " ".into());
            cells.extend(row.into_iter().map(|ch| Cell { ch, style: Style::default() }));
        }
        Screen { cols, rows: lines.len(), cells, ..Screen::default() }
    }

    fn sized(cols: usize, rows: usize) -> Screen {
        let line = "x".repeat(cols);
        screen(&vec![line.as_str(); rows])
    }

    struct Pixels {
        width: usize,
        height: usize,
        rgb: Vec<u8>,
    }

    impl Pixels {
        fn at(&self, x: usize, y: usize) -> Rgb {
            let i = (y * self.width + x) * 3;
            [self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]]
        }

        /// One cell of an unlabelled shot at the normal size of 10 by 20.
        fn cell(&self, row: usize, col: usize) -> Vec<Rgb> {
            let (left, top) = (10 + col * 10, 10 + row * 20);
            (0..200).map(|i| self.at(left + i % 10, top + i / 10)).collect()
        }
    }

    fn decode(image: &Image) -> Pixels {
        let mut reader = png::Decoder::new(image.png.as_slice()).read_info().unwrap();
        let mut rgb = vec![0; reader.output_buffer_size()];
        reader.next_frame(&mut rgb).unwrap();
        let (width, height) = (image.width as usize, image.height as usize);
        assert_eq!(rgb.len(), width * height * 3);
        Pixels { width, height, rgb }
    }

    fn one(screen: &Screen, options: &Options) -> Image {
        render(&[Shot { label: None, screen }], options).unwrap()
    }

    fn picture(lines: &[&str]) -> Pixels {
        decode(&one(&screen(lines), &Options::default()))
    }

    fn sheet(sizes: &[(usize, usize)], options: &Options) -> Image {
        let screens: Vec<Screen> = sizes.iter().map(|&(c, r)| sized(c, r)).collect();
        let shots: Vec<Shot> =
            screens.iter().map(|s| Shot { label: Some(format!("{}x{}", s.cols, s.rows)), screen: s }).collect();
        render(&shots, options).unwrap()
    }

    #[test]
    fn odd_screens_still_give_a_picture() {
        let mut short = sized(10, 5);
        short.cells.truncate(13);
        let mut lost_cursor = sized(4, 2);
        lost_cursor.cursor = Some((9, 9));
        let odd = screen(&["\u{301}a", "\u{200d}", "\u{fe0f}", "\0b", "\u{7}\u{1b}", "\u{10ffff}\0"]);
        for screen in [Screen::default(), short, lost_cursor, odd] {
            decode(&one(&screen, &Options::default()));
            decode(&one(&screen, &Options { ruler: true, ..Options::default() }));
        }
        for scale in [f32::NAN, -1.0, 0.0, 0.01, 1e9] {
            decode(&one(&sized(30, 10), &Options { scale, ..Options::default() }));
        }
        assert!(render(&[], &Options::default()).is_err());
    }

    #[test]
    fn characters_without_a_glyph_become_a_box_and_a_note() {
        let image = one(&screen(&["a\u{10fffd}b"]), &Options::default());
        assert!(image.notes[0].contains("U+10FFFD"), "{:?}", image.notes);
        let blank = picture(&["a b"]);
        let boxed = decode(&image);
        assert_ne!(boxed.cell(0, 1), blank.cell(0, 1));
        assert_eq!(boxed.cell(0, 2), blank.cell(0, 2));
    }

    #[test]
    fn bundled_fonts_cover_what_terminal_apps_use() {
        let (fonts, _) = Fonts::covering(&[]);
        let used = "Aé€Żфλ←↑→↓⇒➜❯✓✔✗✘•●○◉◐▲▼◀▶△◆◇■□★☆⚙⚠⚡⏎⌘⌥⇧⌫⏵⏸⟳∞≈≠①⬢♠♥☀☎🚀🔥✅❌👩💻🏽🇯\u{e0a0}\u{f07b}\u{e7a8}\u{f408}";
        let missing: String = used.chars().filter(|&c| fonts.bundled(c, true, true, false).is_none()).collect();
        assert_eq!(missing, "");
    }

    #[test]
    fn shapes_can_be_drawn_at_any_size() {
        let shapes: Vec<char> = ('\u{2500}'..='\u{1fbff}').filter(|&c| shape(c, 8, 16).is_some()).collect();
        assert_eq!(shapes.len(), 160 + 4 + 256 + 16 + 230 + 4 + 60 + 28 + 2);
        for w in (1..=LARGEST).chain([20, 40]) {
            for &ch in &shapes {
                let mask = shape(ch, w, 2 * w).unwrap();
                assert!(w < SMALLEST || ch == '\u{2800}' || mask.data().iter().any(|&c| c > 0), "{ch} at {w}");
            }
        }
    }

    #[test]
    fn lines_meet_at_every_edge() {
        // What a line character shows at each edge of its cell must be exactly
        // what a straight line of that weight shows there.
        let edge = |mask: &Mask, side: usize| -> Vec<u8> {
            let (w, h) = (mask.width() as usize, mask.height() as usize);
            match side {
                0 => (0..w).map(|x| mask.data()[x]).collect(),
                1 => (0..h).map(|y| mask.data()[y * w + w - 1]).collect(),
                2 => (0..w).map(|x| mask.data()[(h - 1) * w + x]).collect(),
                _ => (0..h).map(|y| mask.data()[y * w]).collect(),
            }
        };
        for w in SMALLEST..=2 * LARGEST {
            for (i, arms) in LINES.split_whitespace().enumerate() {
                let ch = char::from_u32(0x2500 + i as u32).unwrap();
                if "┄┅┆┇┈┉┊┋╌╍╎╏╱╲╳".contains(ch) {
                    continue;
                }
                let mask = shape(ch, w, 2 * w).unwrap();
                for (side, weight) in arms.bytes().enumerate() {
                    let straight = if side % 2 == 0 { [' ', '│', '┃', '║'] } else { [' ', '─', '━', '═'] };
                    let straight = straight[(weight - b'0') as usize];
                    let want = shape(straight, w, 2 * w).unwrap_or_else(|| blank(w, 2 * w));
                    let (got, want) = (edge(&mask, side), edge(&want, side));
                    // Curves may leave a trace of smoothing.
                    let same = got.iter().zip(&want).all(|(a, b)| a.abs_diff(*b) < 20);
                    assert!(same, "{ch} side {side} at width {w}: {got:?} is not {want:?}");
                }
            }
        }
    }

    #[test]
    fn a_border_is_one_unbroken_line() {
        for corners in ["┌─┐│└┘", "╭─╮│╰╯", "┏━┓┃┗┛", "╔═╗║╚╝"] {
            let c: Vec<char> = corners.chars().collect();
            let top: String = [c[0], c[1], c[1], c[2]].iter().collect();
            let side: String = [c[3], ' ', ' ', c[3]].iter().collect();
            let bottom: String = [c[4], c[1], c[1], c[5]].iter().collect();
            let image = picture(&[&top, &side, &side, &bottom]);
            let page = [Screen::default().palette.bg, PAGE, FRAME];
            // Walk over touching pixels from the top side; the whole border must be reached.
            let is_line = |x: usize, y: usize| !page.contains(&image.at(x, y));
            let all: BTreeSet<(usize, usize)> = (10..image.width - 10)
                .flat_map(|x| (10..image.height - 10).map(move |y| (x, y)))
                .filter(|&(x, y)| is_line(x, y))
                .collect();
            let start = *all.iter().find(|p| p.0 == 30).unwrap();
            let (mut seen, mut next) = (BTreeSet::from([start]), vec![start]);
            while let Some((x, y)) = next.pop() {
                for step in [(x + 1, y), (x - 1, y), (x, y + 1), (x, y - 1)] {
                    if all.contains(&step) && seen.insert(step) {
                        next.push(step);
                    }
                }
            }
            let reach = |f: fn(&(usize, usize)) -> usize| (seen.iter().map(f).min(), seen.iter().map(f).max());
            let extent = |f: fn(&(usize, usize)) -> usize| (all.iter().map(f).min(), all.iter().map(f).max());
            assert_eq!(reach(|p| p.0), extent(|p| p.0), "{corners}");
            assert_eq!(reach(|p| p.1), extent(|p| p.1), "{corners}");
        }
    }

    #[test]
    fn blocks_fill_their_cells_without_seams() {
        let image = picture(&["██▀▄", "██▄▀"]);
        let ink = Screen::default().palette.fg;
        for (row, col) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
            assert!(image.cell(row, col).iter().all(|&p| p == ink));
        }
        // An upper half and the lower half of its neighbour share no row and leave none out.
        let (upper, lower) = (image.cell(0, 2), image.cell(0, 3));
        assert!(upper.iter().zip(&lower).all(|(a, b)| (*a == ink) != (*b == ink)));
    }

    #[test]
    fn wide_and_joined_characters_stay_in_their_cells() {
        let plain = picture(&["x  y    z"]);
        let nothing = plain.cell(0, 1);
        // A wide character, then a joined pair laid out over two times two cells.
        let image = picture(&["x\u{4e2d}\0y👩\u{200d}\0💻\0z"]);
        for (col, ch) in [(0, 'x'), (3, 'y'), (8, 'z')] {
            assert_eq!(image.cell(0, col), plain.cell(0, col), "{ch} moved");
        }
        for col in [1, 2, 4, 5, 6, 7] {
            assert_ne!(image.cell(0, col), nothing, "column {col} is empty");
        }
        // An emoji in a single cell is shrunk instead of leaning on what follows.
        let image = picture(&["x⚙\u{fe0f}\u{20}y"]);
        assert_ne!(image.cell(0, 1), nothing);
        assert_eq!(image.cell(0, 2), nothing);
    }

    #[test]
    fn accents_are_drawn_on_their_letter() {
        let image = picture(&["e\u{301}e"]);
        assert_ne!(image.cell(0, 0), image.cell(0, 1));
        assert_eq!(image.width, 2 * 10 + 20);
    }

    #[test]
    fn every_attribute_shows() {
        let changes: [fn(&mut Style); 10] = [
            |_| {},
            |s| s.bold = true,
            |s| s.dim = true,
            |s| s.italic = true,
            |s| (s.bold, s.italic) = (true, true),
            |s| s.underline = true,
            |s| s.strike = true,
            |s| s.inverse = true,
            |s| s.fg = CellColor::Indexed(1),
            |s| s.bg = CellColor::Rgb(0, 0, 90),
        ];
        // The second one is not in the text font, which has real bold and italic.
        for text in ["m", "★"] {
            let looks = changes.map(|change| {
                let mut screen = screen(&[text]);
                change(&mut screen.cells[0].style);
                decode(&one(&screen, &Options::default())).cell(0, 0)
            });
            assert_eq!(looks.iter().collect::<BTreeSet<_>>().len(), looks.len(), "{text}");
        }
    }

    #[test]
    fn the_cursor_is_a_block_with_its_character_in_it() {
        let mut screen = screen(&["\u{4e2d}\0ab"]);
        let mut block = |at, inverse: bool| {
            screen.cursor = Some(at);
            screen.cells[2].style.inverse = inverse;
            decode(&one(&screen, &Options::default()))
        };
        // On either half of a wide character it covers both.
        assert_eq!(block((0, 0), false).rgb, block((0, 1), false).rgb);
        for inverse in [false, true] {
            let cell = block((0, 2), inverse).cell(0, 2);
            assert_ne!(cell, block((0, 3), inverse).cell(0, 2), "it cannot be seen");
            let brightness: Vec<i32> = cell.into_iter().map(brightness).collect();
            assert!(brightness.iter().max().unwrap() - brightness.iter().min().unwrap() > 150);
        }
    }

    #[test]
    fn the_ruler_points_at_rows_and_columns() {
        let mut screen = screen(&[" ".repeat(40).as_str(); 12]);
        let mark = [250, 0, 0];
        screen.cells[7 * 40 + 20].style.bg = CellColor::Rgb(250, 0, 0);
        let image = decode(&one(&screen, &Options { ruler: true, ..Options::default() }));
        let found = (0..image.width * image.height).find(|i| image.at(i % image.width, i / image.width) == mark);
        let (left, top) = (found.unwrap() % image.width, found.unwrap() / image.width);
        let screen_top = top - 7 * 20;
        let ticks: Vec<usize> = (0..image.width).filter(|&x| image.at(x, screen_top - 2) == RULER).collect();
        assert_eq!(ticks.len(), 8, "one every five columns");
        assert!((left..left + 10).contains(&ticks[4]), "the tick for column 20 is above it");
        // Rows 1 and 11 share their last digit, rows 1 and 7 do not.
        let digit = |row: usize| -> Vec<Rgb> {
            (0..200).map(|i| image.at(15 + 10 + i % 10, screen_top + row * 20 + i / 10)).collect()
        };
        assert_eq!(digit(1), digit(11));
        assert_ne!(digit(1), digit(7));
    }

    #[test]
    fn pictures_fit_what_a_vision_model_sees() {
        let normal = one(&sized(100, 30), &Options::default());
        assert_eq!((normal.width, normal.height), (1020, 620));
        let usual = sheet(&[(40, 12), (60, 18), (80, 24), (120, 40), (200, 60)], &Options::default());
        assert!(usual.width.max(usual.height) <= LONGEST as u32);
        assert!(usual.width * 2 > usual.height, "a tall column");
        assert_eq!(usual.notes, Vec::<String>::new());
        let many = sheet(&[(200, 60); 9], &Options::default());
        assert!(many.notes[0].contains("too small to read"), "{:?}", many.notes);
        let huge = sized(1000, 1000);
        let shots: Vec<Shot> = (0..4).map(|_| Shot { label: None, screen: &huge }).collect();
        let layout = Layout::choose(&shots, &Options { scale: 3.0, ..Options::default() });
        assert!(layout.fits(LONGEST_EVER, LARGEST_EVER));
    }

    #[test]
    fn a_label_longer_than_its_screen_is_cut() {
        assert_eq!(clip("before resize", 8), "before …");
        assert_eq!(clip("80x24", 5), "80x24");
        let small = sized(10, 3);
        let image = render(&[Shot { label: Some("a very long label".into()), screen: &small }], &Options::default());
        assert_eq!(image.unwrap().width, 120);
    }

    #[allow(clippy::too_many_arguments)]
    fn make_placement(
        id: u32,
        w: u32,
        h: u32,
        rgba: Vec<u8>,
        row: i32,
        col: i32,
        cols: u32,
        rows: u32,
        z_index: i32,
        seq: u64,
    ) -> Placement {
        let content_hash = crate::kitty::hash_image_content(w, h, &rgba);
        Placement {
            image_id: id,
            placement_id: 0,
            image: std::sync::Arc::new(crate::kitty::KittyImage {
                id,
                number: None,
                width: w,
                height: h,
                rgba: std::sync::Arc::from(rgba),
                content_hash,
            }),
            row,
            col,
            cols,
            rows,
            fit_cols: Some(cols),
            fit_rows: Some(rows),
            x_offset: 0,
            y_offset: 0,
            src_rect: None,
            z_index,
            seq,
        }
    }

    #[test]
    fn kitty_placement_renders_at_exact_cell_coordinates_with_letterboxing() {
        let mut s = screen(&["          "; 4]);
        // Square 20x20 pure red image inside 4x1 cells (40x20 px):
        // aspect-preserving fit centers it at x in [10..30) within the 40px box,
        // leaving transparent letterbox bars at cols 0 and 3 (pixels [0..10) and [30..40)).
        let red = [255u8, 0, 0, 255].repeat(20 * 20);
        s.placements.push(make_placement(1, 20, 20, red, 1, 2, 4, 1, 0, 1));
        let img = decode(&one(&s, &Options::default()));
        let bg = s.palette.bg;
        // Cell (1, 2) is the left letterbox column -> terminal background.
        assert!(img.cell(1, 2).iter().all(|&p| p == bg));
        // Cells (1, 3) and (1, 4) are the centered 20x20 red square -> pure red!
        assert!(img.cell(1, 3).iter().all(|&p| p == [255, 0, 0]));
        assert!(img.cell(1, 4).iter().all(|&p| p == [255, 0, 0]));
        // Cell (1, 5) is the right letterbox column -> terminal background.
        assert!(img.cell(1, 5).iter().all(|&p| p == bg));
        // Row 0 is untouched.
        assert!(img.cell(0, 3).iter().all(|&p| p == bg));
    }

    #[test]
    fn kitty_z_order_places_negative_behind_text_and_non_negative_above_text() {
        let mut s = screen(&["████"]);
        // Solid blue 10x20 image at (0, 0) with z=-1 (behind text) and (0, 2) with z=0 (above text).
        let blue = [0u8, 0, 255, 255].repeat(10 * 20);
        s.placements.push(make_placement(1, 10, 20, blue.clone(), 0, 0, 1, 1, -1, 1));
        s.placements.push(make_placement(2, 10, 20, blue, 0, 2, 1, 1, 0, 2));
        let img = decode(&one(&s, &Options::default()));
        let fg = s.palette.fg;
        // Cell (0, 0): full block █ covers the z=-1 image completely -> fg color!
        assert!(img.cell(0, 0).iter().all(|&p| p == fg));
        // Cell (0, 2): z=0 image sits above full block █ -> pure blue!
        assert!(img.cell(0, 2).iter().all(|&p| p == [0, 0, 255]));
    }

    #[test]
    fn kitty_alpha_blends_and_clips_strictly_to_screen_bounds() {
        let mut s = screen(&["    ", "    "]);
        // Semi-transparent white (alpha ~128) matching 5x2 cell aspect (50x40 px),
        // placed at row -1, col 1 so it overflows both the top edge and the right edge.
        let rgba = [255u8, 255, 255, 128].repeat(50 * 40);
        s.placements.push(make_placement(1, 50, 40, rgba, -1, 1, 5, 2, 0, 1));
        let img = decode(&one(&s, &Options::default()));
        // Screen top-left is at (10, 10); frame border is at y=9 and x=50 (10 + 4*10).
        // Border pixels MUST remain FRAME (no image bleed outside viewport!).
        assert_eq!(img.at(25, 9), FRAME);
        assert_eq!(img.at(50, 15), FRAME);
        // Visible clipped cell (0, 2) is blended between palette.bg and white.
        let px = img.cell(0, 2)[105];
        assert!(px[0] > s.palette.bg[0] + 80 && px[0] < 200, "unexpected blended pixel {px:?}");
        // Row 1 is below the image -> untouched background.
        assert!(img.cell(1, 2).iter().all(|&p| p == s.palette.bg));
    }

    #[test]
    fn kitty_source_crop_and_deep_z_behind_cell_background() {
        let mut s = screen(&["  "]);
        s.cells[0].style.bg = CellColor::Rgb(0, 200, 0);
        // 2x1 image: left pixel red, right pixel blue; crop to right pixel (x=1, y=0, w=1, h=1).
        let rgba = vec![255, 0, 0, 255, 0, 0, 255, 255];
        let mut p = make_placement(1, 2, 1, rgba, 0, 0, 2, 1, -1_073_741_825, 1);
        p.src_rect = Some((1, 0, 1, 1));
        // Fit into 1x1 -> actually 2x1 cells = 20x20 px, 1x1 square fills entire 20x20!
        s.placements.push(p);
        let img = decode(&one(&s, &Options::default()));
        // Cell (0, 0) has explicit green bg, which covers z < -2^30!
        assert!(img.cell(0, 0).iter().all(|&p| p == [0, 200, 0]));
        // Cell (0, 1) has default bg, so the cropped blue pixel shows through!
        assert!(img.cell(0, 1).iter().all(|&p| p == [0, 0, 255]));
    }
}
