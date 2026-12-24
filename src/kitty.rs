//! Kitty Graphics Protocol state machine (Ghostty-compatible).
//!
//! Supports per-screen isolated graphics storage (main vs alternate screen),
//! image transmission (`a=t`, `a=T`, chunked `m=1`/`m=0`, `f=100` PNG,
//! `f=24` RGB, `f=32` RGBA, `o=z` zlib, `t=d` direct, `t=f`/`t=t` file),
//! capability queries (`a=q`), placement (`a=p`, `a=T`), deletion (`a=d`),
//! scrollback retention, margin-aware scrolling, and spec-compliant APC replies.

use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use base64::{alphabet, Engine as _};
use flate2::read::ZlibDecoder;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

/// Virtual terminal cell pixel metrics (matching `src/image.rs` 1:2 aspect ratio).
pub const CELL_PIXEL_W: u16 = 10;
pub const CELL_PIXEL_H: u16 = 20;

/// Default primary-screen scrollback lines retained by `AlacrittyEmu` (`Profile::default()`).
#[cfg(test)]
const DEFAULT_SCROLLBACK_LINES: usize = 10_000;

/// Safety limits so a buggy or adversarial app cannot exhaust memory.
const MAX_ENCODED_PAYLOAD_BYTES: usize = 96 * 1024 * 1024;
const MAX_RAW_FILE_BYTES: usize = 64 * 1024 * 1024;
const MAX_DECODED_IMAGE_BYTES: usize = 64 * 1024 * 1024;
const MAX_IMAGE_DIM: u32 = 16_384;
const MAX_STORE_BYTES: usize = 256 * 1024 * 1024;
const MAX_PLACEMENTS_PER_SCREEN: usize = 2048;
const MAX_CELL_SPAN: u32 = 10_000;

const BASE64_LENIENT: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// A decoded RGBA8 image stored in a screen's Kitty graphics image table.
#[derive(Clone, Debug)]
pub struct KittyImage {
    pub id: u32,
    pub number: Option<u32>,
    pub width: u32,
    pub height: u32,
    /// Straight-alpha RGBA8 pixels (`width * height * 4` bytes).
    pub rgba: Arc<[u8]>,
    /// Cached digest of `(width, height, rgba)` for fast cross-session content comparison.
    pub content_hash: u64,
}

impl KittyImage {
    pub fn content_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.rgba, &other.rgba)
            || (self.content_hash == other.content_hash
                && self.width == other.width
                && self.height == other.height
                && self.rgba == other.rgba)
    }
}

pub fn hash_image_content(width: u32, height: u32, rgba: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    width.hash(&mut h);
    height.hash(&mut h);
    rgba.hash(&mut h);
    h.finish()
}

/// One active placement of an image on a terminal screen.
#[derive(Clone, Debug)]
pub struct Placement {
    pub image_id: u32,
    pub placement_id: u32,
    pub image: Arc<KittyImage>,
    /// Top-left cell (0-based; may be negative when scrolled into scrollback).
    pub row: i32,
    pub col: i32,
    /// Resolved cell span used for hit-testing, scrolling, and reporting.
    pub cols: u32,
    pub rows: u32,
    /// Explicit cell counts requested via `c=` and `r=`, if any.
    pub fit_cols: Option<u32>,
    pub fit_rows: Option<u32>,
    /// Sub-cell offset in virtual terminal pixels (`X`, `Y`).
    pub x_offset: u32,
    pub y_offset: u32,
    /// Source crop rectangle in pixels `(x, y, w, h)`. `None` = full image.
    pub src_rect: Option<(u32, u32, u32, u32)>,
    /// Draw order: `< -2^30` behind cell backgrounds, `< 0` behind text, `>= 0` above text.
    pub z_index: i32,
    /// Insertion order for stable tie-breaking at equal `(z_index, image_id)`.
    pub seq: u64,
}

impl PartialEq for Placement {
    fn eq(&self, other: &Self) -> bool {
        self.image_id == other.image_id
            && self.placement_id == other.placement_id
            && self.row == other.row
            && self.col == other.col
            && self.cols == other.cols
            && self.rows == other.rows
            && self.fit_cols == other.fit_cols
            && self.fit_rows == other.fit_rows
            && self.x_offset == other.x_offset
            && self.y_offset == other.y_offset
            && self.src_rect == other.src_rect
            && self.z_index == other.z_index
            && self.image.content_eq(&other.image)
    }
}

impl Eq for Placement {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisualKey {
    pub row: i32,
    pub col: i32,
    pub cols: u32,
    pub rows: u32,
    pub src_rect: Option<(u32, u32, u32, u32)>,
    pub z_index: i32,
    pub content_hash: u64,
}

impl Placement {
    /// Visual identity ignoring internal placement IDs (for `replay` / `sizes` checks).
    pub fn visual_key(&self) -> VisualKey {
        VisualKey {
            row: self.row,
            col: self.col,
            cols: self.cols,
            rows: self.rows,
            src_rect: self.src_rect,
            z_index: self.z_index,
            content_hash: self.image.content_hash,
        }
    }

    /// Whether this placement covers terminal cell `(row, col)` (0-based).
    pub fn covers(&self, row: i32, col: i32) -> bool {
        row >= self.row
            && row < self.row.saturating_add(self.rows as i32)
            && col >= self.col
            && col < self.col.saturating_add(self.cols as i32)
    }

    /// Whether this placement covers terminal row `row` (0-based).
    pub fn covers_row(&self, row: usize) -> bool {
        let r = row as i32;
        r >= self.row && r < self.row.saturating_add(self.rows as i32)
    }

    /// Whether this placement intersects the visible screen `(cols, rows)`.
    pub fn is_visible(&self, screen_cols: usize, screen_rows: usize) -> bool {
        self.rows > 0
            && self.cols > 0
            && self.row < screen_rows as i32
            && self.row.saturating_add(self.rows as i32) > 0
            && self.col < screen_cols as i32
            && self.col.saturating_add(self.cols as i32) > 0
    }
}

/// Cursor adjustment requested when a placement runs with `C=0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorMove {
    /// Lines to scroll the terminal emulator up before moving the cursor.
    pub scroll_up: u32,
    /// Target 0-based physical `(col, row)` cursor position after the placement.
    pub col: u16,
    pub row: u16,
}

/// Output produced by handling a single Kitty Graphics APC command.
#[derive(Debug, Default)]
pub struct CommandOutcome {
    /// APC response bytes to write back to the PTY (empty if suppressed or not applicable).
    pub reply: Vec<u8>,
    /// Cursor movement / scrolling to apply to the underlying VT emulator (`C=0`).
    pub cursor_move: Option<CursorMove>,
}

/// Parsed Kitty Graphics control key-value map with presence tracking.
#[derive(Clone, Debug, Default)]
struct ControlParams {
    action: Option<char>,
    format: Option<u32>,
    medium: Option<char>,
    compression: Option<char>,
    width: u32,
    height: u32,
    size: Option<usize>,
    offset: usize,
    image_id: u32,
    image_number: u32,
    placement_id: u32,
    src_x: u32,
    src_y: u32,
    src_w: u32,
    src_h: u32,
    x_offset: u32,
    y_offset: u32,
    cols: u32,
    rows: u32,
    cursor_movement: u32,
    z_index: i32,
    more: Option<u32>,
    quiet: Option<u32>,
    delete: Option<char>,
    // Track explicit presence of optional/extension keys for strict validation.
    has_id: bool,
    has_num: bool,
    has_pid: bool,
    has_dims: bool,
    has_size_or_offset: bool,
    has_placement_keys: bool,
    unicode_placeholder: bool,
    relative_placement: bool,
    feature_query: bool,
}

impl ControlParams {
    fn more_chunks(&self) -> bool {
        self.more == Some(1)
    }

    fn effective_quiet(&self) -> u32 {
        self.quiet.unwrap_or(0)
    }

    /// True if the command only specifies continuation metadata (`m`, optional `q`,
    /// or matching `i`/`I` without starting a new upload's format/medium/dims).
    fn is_continuation_header(&self, pending: &PendingUpload) -> bool {
        if self.has_dims || self.format.is_some() || self.medium.is_some()
            || self.compression.is_some() || self.has_size_or_offset
            || self.has_placement_keys || self.unicode_placeholder
            || self.relative_placement || self.delete.is_some()
        {
            return false;
        }
        if let Some(a) = self.action {
            let expected = pending.params.action.unwrap_or('t');
            if a != expected {
                return false;
            }
        }
        if self.has_id && self.image_id != pending.params.image_id {
            return false;
        }
        if self.has_num && self.image_number != pending.params.image_number {
            return false;
        }
        if self.has_pid && self.placement_id != pending.params.placement_id {
            return false;
        }
        true
    }
}

struct PendingUpload {
    params: ControlParams,
    payload_b64: Vec<u8>,
    overflowed: bool,
    /// If this upload replaces an existing explicit image ID on the active screen.
    replacing_id: Option<u32>,
}

/// Independent graphics storage for one terminal screen (main or alternate).
struct ScreenGraphics {
    images: HashMap<u32, Arc<KittyImage>>,
    image_order: VecDeque<u32>,
    store_bytes: usize,
    /// Maps image number `I` to ordered list of surviving image IDs (oldest -> newest).
    number_to_ids: HashMap<u32, Vec<u32>>,
    placements: Vec<Placement>,
    pending_upload: Option<PendingUpload>,
    next_auto_id: u32,
}

impl Default for ScreenGraphics {
    fn default() -> Self {
        Self {
            images: HashMap::new(),
            image_order: VecDeque::new(),
            store_bytes: 0,
            number_to_ids: HashMap::new(),
            placements: Vec::new(),
            pending_upload: None,
            // High range avoids colliding with low app-chosen IDs (1, 2, 3...).
            next_auto_id: 0x8000_0000,
        }
    }
}

impl ScreenGraphics {
    fn clear_all(&mut self) {
        self.images.clear();
        self.image_order.clear();
        self.store_bytes = 0;
        self.number_to_ids.clear();
        self.placements.clear();
        self.pending_upload = None;
    }

    fn alloc_auto_id(&mut self) -> u32 {
        loop {
            let id = self.next_auto_id;
            self.next_auto_id = self.next_auto_id.wrapping_add(1);
            if self.next_auto_id == 0 {
                self.next_auto_id = 0x8000_0000;
            }
            if id != 0 && !self.images.contains_key(&id) {
                return id;
            }
        }
    }

    fn latest_id_for_number(&self, number: u32) -> Option<u32> {
        self.number_to_ids.get(&number)?.last().copied()
    }

    fn remove_image(&mut self, id: u32) {
        if let Some(old) = self.images.remove(&id) {
            self.store_bytes = self.store_bytes.saturating_sub(old.rgba.len());
            if let Some(num) = old.number {
                if let Some(ids) = self.number_to_ids.get_mut(&num) {
                    ids.retain(|&x| x != id);
                    if ids.is_empty() {
                        self.number_to_ids.remove(&num);
                    }
                }
            }
            self.image_order.retain(|&x| x != id);
        }
    }

    fn drop_image_and_placements(&mut self, id: u32) {
        self.placements.retain(|p| p.image_id != id);
        self.remove_image(id);
    }

    fn abort_pending_upload(&mut self) {
        if let Some(pending) = self.pending_upload.take() {
            if let Some(old_id) = pending.replacing_id {
                self.drop_image_and_placements(old_id);
            }
        }
    }

    fn store_image(&mut self, image: Arc<KittyImage>) {
        let id = image.id;
        if self.images.contains_key(&id) {
            self.drop_image_and_placements(id);
        }
        let bytes = image.rgba.len();
        if let Some(num) = image.number {
            self.number_to_ids.entry(num).or_default().push(id);
        }
        self.images.insert(id, image);
        self.image_order.push_back(id);
        self.store_bytes = self.store_bytes.saturating_add(bytes);
        self.enforce_store_quota(id);
    }

    fn enforce_store_quota(&mut self, protect_id: u32) {
        if self.store_bytes <= MAX_STORE_BYTES {
            return;
        }
        let referenced: HashSet<u32> = self.placements.iter().map(|p| p.image_id).collect();
        let unreferenced: Vec<u32> = self
            .image_order
            .iter()
            .copied()
            .filter(|&id| id != protect_id && !referenced.contains(&id))
            .collect();
        for id in unreferenced {
            if self.store_bytes <= MAX_STORE_BYTES {
                return;
            }
            self.remove_image(id);
        }
        while self.store_bytes > MAX_STORE_BYTES {
            let Some(oldest) = self.image_order.iter().copied().find(|&id| id != protect_id) else {
                break;
            };
            self.drop_image_and_placements(oldest);
        }
    }
}

/// Per-terminal Kitty Graphics state with separate main and alternate screen storage.
pub struct KittyState {
    screen_cols: u16,
    screen_rows: u16,
    scrollback_limit: usize,
    alt_screen: bool,
    main: ScreenGraphics,
    alt: ScreenGraphics,
    next_seq: u64,
}

impl KittyState {
    #[cfg(test)]
    pub fn new(cols: u16, rows: u16) -> Self {
        Self::with_scrollback(cols, rows, DEFAULT_SCROLLBACK_LINES)
    }

    pub fn with_scrollback(cols: u16, rows: u16, scrollback_limit: usize) -> Self {
        Self {
            screen_cols: cols.max(1),
            screen_rows: rows.max(1),
            scrollback_limit,
            alt_screen: false,
            main: ScreenGraphics::default(),
            alt: ScreenGraphics::default(),
            next_seq: 1,
        }
    }

    pub fn resize(&mut self, cols: u16, rows: u16, main_row_shift: i32) {
        self.screen_cols = cols.max(1);
        self.screen_rows = rows.max(1);
        if main_row_shift != 0 {
            let min_row = -(self.scrollback_limit.min(i32::MAX as usize) as i32);
            for p in &mut self.main.placements {
                p.row = p.row.saturating_add(main_row_shift);
            }
            self.main
                .placements
                .retain(|p| p.row.saturating_add(p.rows as i32) > min_row);
        }
    }

    pub fn on_alt_screen_change(&mut self, now_alt: bool) {
        if self.alt_screen == now_alt {
            return;
        }
        self.alt_screen = now_alt;
        // Entering or leaving the alternate screen starts/cleans alt storage completely,
        // while preserving main screen images, placements, and pending uploads untouched.
        self.alt.clear_all();
    }

    /// Clear visible placements on the active screen (`CSI 2 J`).
    pub fn clear_active_screen(&mut self) {
        let rows = self.screen_rows as i32;
        if self.alt_screen {
            self.alt.placements.clear();
        } else {
            // Preserve placements already scrolled off into scrollback (`row + rows <= 0`).
            self.main
                .placements
                .retain(|p| p.row.saturating_add(p.rows as i32) <= 0 || p.row >= rows);
        }
    }

    /// Clear placements in scrollback history (`CSI 3 J`).
    pub fn clear_scrollback(&mut self) {
        self.main
            .placements
            .retain(|p| p.row.saturating_add(p.rows as i32) > 0);
    }

    /// Full terminal reset (`ESC c` / RIS).
    pub fn reset(&mut self) {
        self.alt_screen = false;
        self.main.clear_all();
        self.alt.clear_all();
    }

    /// Whether the active screen currently has any placements (visible or in scrollback).
    pub fn active_has_placements(&self) -> bool {
        !self.active_screen().placements.is_empty()
    }

    /// Shift placements on the active screen up by `lines` (whole-screen scroll up).
    pub fn scroll_up(&mut self, lines: usize) {
        if lines == 0 {
            return;
        }
        let delta = lines.min(i32::MAX as usize) as i32;
        let retain_above = if self.alt_screen {
            0
        } else {
            -(self.scrollback_limit.min(i32::MAX as usize) as i32)
        };
        let placements = &mut self.active_screen_mut().placements;
        for p in placements.iter_mut() {
            p.row = p.row.saturating_sub(delta);
        }
        placements.retain(|p| p.row.saturating_add(p.rows as i32) > retain_above);
    }

    /// Shift placements within a scrolling region `[top..=bottom]` (0-based inclusive).
    /// Placements scrolled past a fixed margin are clipped or removed so they never
    /// bleed into a fixed header or footer outside the scrolling region.
    pub fn scroll_region(&mut self, top: usize, bottom: usize, delta_rows: i32) {
        if delta_rows == 0 || top > bottom {
            return;
        }
        let screen_rows = self.screen_rows as usize;
        let full_screen = top == 0 && bottom + 1 >= screen_rows;
        if full_screen && delta_rows < 0 {
            self.scroll_up(delta_rows.unsigned_abs() as usize);
            return;
        }
        let (top_i, bot_i) = (top as i32, bottom as i32);
        let placements = &mut self.active_screen_mut().placements;
        placements.retain_mut(|p| {
            let p_start = p.row;
            let p_end = p.row.saturating_add(p.rows as i32) - 1;
            // Completely outside the scrolling region: untouched.
            if p_end < top_i || p_start > bot_i {
                return true;
            }
            let new_start = p_start.saturating_add(delta_rows);
            let new_end = p_end.saturating_add(delta_rows);
            // Clipped bounds inside the scrolling region.
            let vis_start = new_start.max(top_i);
            let vis_end = new_end.min(bot_i);
            if vis_start > vis_end {
                return false;
            }
            if vis_start == new_start && vis_end == new_end {
                p.row = new_start;
                return true;
            }
            // Partially crossed a fixed scroll margin: clip cell span and source rect proportionally.
            let old_rows = p.rows.max(1);
            let trim_top = (vis_start - new_start).max(0) as u32;
            let kept_rows = (vis_end - vis_start + 1) as u32;
            let (sx, sy, sw, sh) = p.src_rect.unwrap_or((0, 0, p.image.width, p.image.height));
            let new_sy = sy.saturating_add(((u64::from(sh) * u64::from(trim_top)) / u64::from(old_rows)) as u32);
            let new_sh = ((u64::from(sh) * u64::from(kept_rows)) / u64::from(old_rows)).max(1) as u32;
            let new_sh = new_sh.min(p.image.height.saturating_sub(new_sy));
            if new_sh == 0 {
                return false;
            }
            p.row = vis_start;
            p.rows = kept_rows;
            if p.fit_rows.is_some() {
                p.fit_rows = Some(kept_rows);
            }
            p.src_rect = Some((sx, new_sy, sw, new_sh));
            true
        });
    }

    /// Active visible placements sorted in Kitty paint order `(z_index, image_id, seq)`.
    pub fn active_placements(&self) -> Vec<Placement> {
        let (cols, rows) = (self.screen_cols as usize, self.screen_rows as usize);
        let mut out: Vec<Placement> = self
            .active_screen()
            .placements
            .iter()
            .filter(|p| p.is_visible(cols, rows))
            .cloned()
            .collect();
        out.sort_by_key(|p| (p.z_index, p.image_id, p.seq));
        out
    }

    fn active_screen(&self) -> &ScreenGraphics {
        if self.alt_screen {
            &self.alt
        } else {
            &self.main
        }
    }

    fn active_screen_mut(&mut self) -> &mut ScreenGraphics {
        if self.alt_screen {
            &mut self.alt
        } else {
            &mut self.main
        }
    }

    /// Process a complete Kitty Graphics APC body (bytes after `\x1b_G` and before `\x1b\\`).
    /// `cursor` is the 0-based terminal cursor `(col, row)`.
    /// `scroll_region` is the current 0-based inclusive `(top, bottom)` scrolling margins.
    pub fn handle_apc(
        &mut self,
        body: &[u8],
        cursor: (u16, u16),
        scroll_region: (usize, usize),
    ) -> CommandOutcome {
        let (ctrl_bytes, payload) = match body.iter().position(|&b| b == b';') {
            Some(sep) => (&body[..sep], &body[sep + 1..]),
            None => (body, &[][..]),
        };

        let (params, parse_err) = parse_control(ctrl_bytes);
        if let Some(msg) = parse_err {
            return CommandOutcome {
                reply: format_cmd_reply(&params, None, Err(&msg), params.action == Some('q')),
                cursor_move: None,
            };
        }

        // Validate `m` parameter value (only 0 or 1 are valid per Kitty spec).
        if let Some(m) = params.more.filter(|&m| m > 1) {
            let _ = m;
            return CommandOutcome {
                reply: format_cmd_reply(&params, None, Err("EINVAL:invalid m value"), params.action == Some('q')),
                cursor_move: None,
            };
        }

        // Mutual exclusion of `i` and `I` applies to all Kitty actions.
        if params.image_id > 0 && params.image_number > 0 {
            return CommandOutcome {
                reply: format_cmd_reply(
                    &params,
                    None,
                    Err("EINVAL:cannot specify both i and I"),
                    params.action == Some('q'),
                ),
                cursor_move: None,
            };
        }

        // Feature query (`a=q` or `e=`): never disturbs an in-progress upload or replaces images.
        if params.action == Some('q') {
            return self.handle_query(&params, payload);
        }

        // Every delete command (`a=d`) aborts any incomplete chunked upload first.
        if params.action == Some('d') {
            self.active_screen_mut().abort_pending_upload();
            return self.handle_delete(&params, cursor);
        }

        // Continuation of an active chunked upload on the active screen.
        if let Some(pending) = self.active_screen().pending_upload.as_ref() {
            if params.is_continuation_header(pending) {
                return self.handle_continuation(params, payload, cursor, scroll_region);
            }
            // A conflicting transmit/command abandons the incomplete upload (and cleans up replacement).
            if matches!(params.action, None | Some('t') | Some('T')) {
                self.active_screen_mut().abort_pending_upload();
            }
        } else if params.action.is_none()
            && params.format.is_none()
            && params.medium.is_none()
            && !params.has_dims
            && !params.has_id
            && !params.has_num
            && params.more.is_some()
        {
            // Orphaned continuation chunk after an aborted/deleted upload: ignore cleanly.
            return CommandOutcome::default();
        }

        // Unsupported feature checks before mutating state.
        if params.unicode_placeholder {
            return CommandOutcome {
                reply: format_cmd_reply(&params, None, Err("ENOTSUP:unicode placeholders not supported"), false),
                cursor_move: None,
            };
        }
        if params.relative_placement {
            return CommandOutcome {
                reply: format_cmd_reply(&params, None, Err("ENOTSUP:relative placements not supported"), false),
                cursor_move: None,
            };
        }

        let action = params.action.unwrap_or('t');
        match action {
            't' | 'T' => {
                let replacing_id = (params.image_id > 0
                    && self.active_screen().images.contains_key(&params.image_id))
                .then_some(params.image_id);
                if params.more_chunks() {
                    let mut buf = Vec::new();
                    let overflowed = append_b64(&mut buf, payload);
                    self.active_screen_mut().pending_upload = Some(PendingUpload {
                        params,
                        payload_b64: buf,
                        overflowed,
                        replacing_id,
                    });
                    return CommandOutcome::default();
                }
                self.finish_transmit(params, payload, replacing_id, cursor, scroll_region)
            }
            'p' => self.handle_place(&params, cursor, scroll_region),
            'f' | 'a' | 'c' => CommandOutcome {
                reply: format_cmd_reply(&params, None, Err("ENOTSUP:animations not supported"), false),
                cursor_move: None,
            },
            _ => CommandOutcome {
                reply: format_cmd_reply(&params, None, Err("EINVAL:unsupported action"), false),
                cursor_move: None,
            },
        }
    }

    fn handle_continuation(
        &mut self,
        chunk: ControlParams,
        payload: &[u8],
        cursor: (u16, u16),
        scroll_region: (usize, usize),
    ) -> CommandOutcome {
        let Some(mut pending) = self.active_screen_mut().pending_upload.take() else {
            return CommandOutcome::default();
        };
        // Per Ghostty semantics: nonzero `q` overrides, omitted or 0 inherits previous `q`.
        if let Some(q) = chunk.quiet.filter(|&q| q > 0) {
            pending.params.quiet = Some(q);
        }
        if !pending.overflowed && append_b64(&mut pending.payload_b64, payload) {
            pending.overflowed = true;
            pending.payload_b64.clear();
        }
        if chunk.more_chunks() {
            self.active_screen_mut().pending_upload = Some(pending);
            return CommandOutcome::default();
        }
        if pending.overflowed {
            if let Some(old_id) = pending.replacing_id {
                self.active_screen_mut().drop_image_and_placements(old_id);
            }
            return CommandOutcome {
                reply: format_cmd_reply(&pending.params, None, Err("EFBIG:image payload too large"), false),
                cursor_move: None,
            };
        }
        self.finish_transmit(
            pending.params,
            &pending.payload_b64,
            pending.replacing_id,
            cursor,
            scroll_region,
        )
    }

    fn handle_query(&self, params: &ControlParams, payload: &[u8]) -> CommandOutcome {
        if params.unicode_placeholder || params.relative_placement || params.feature_query {
            return CommandOutcome {
                reply: format_cmd_reply(params, None, Err("ENOTSUP:unsupported feature"), true),
                cursor_move: None,
            };
        }
        let result = decode_image_data(params, payload).map(|_| ());
        let reply = match result {
            Ok(()) => format_cmd_reply(params, None, Ok(()), true),
            Err(err) => format_cmd_reply(params, None, Err(&err), true),
        };
        CommandOutcome { reply, cursor_move: None }
    }

    fn finish_transmit(
        &mut self,
        params: ControlParams,
        payload_b64: &[u8],
        replacing_id: Option<u32>,
        cursor: (u16, u16),
        scroll_region: (usize, usize),
    ) -> CommandOutcome {
        let place_immediately = params.action == Some('T');
        let (width, height, rgba) = match decode_image_data(&params, payload_b64) {
            Ok(decoded) => decoded,
            Err(err) => {
                // Failed replacement removes stale image & placements (matching Ghostty).
                if let Some(old_id) = replacing_id {
                    self.active_screen_mut().drop_image_and_placements(old_id);
                }
                return CommandOutcome {
                    reply: format_cmd_reply(&params, None, Err(&err), false),
                    cursor_move: None,
                };
            }
        };

        let assigned_id = if params.image_id > 0 {
            params.image_id
        } else {
            self.active_screen_mut().alloc_auto_id()
        };
        let content_hash = hash_image_content(width, height, &rgba);
        let image = Arc::new(KittyImage {
            id: assigned_id,
            number: (params.image_number > 0).then_some(params.image_number),
            width,
            height,
            rgba: Arc::from(rgba),
            content_hash,
        });

        self.active_screen_mut().store_image(image);

        let cursor_move = if place_immediately {
            match self.place_image(assigned_id, &params, cursor, scroll_region) {
                Ok(cm) => cm,
                Err(err) => {
                    return CommandOutcome {
                        reply: format_cmd_reply(&params, Some(assigned_id), Err(&err), false),
                        cursor_move: None,
                    };
                }
            }
        } else {
            None
        };

        let reply = format_cmd_reply(&params, Some(assigned_id), Ok(()), false);
        CommandOutcome { reply, cursor_move }
    }

    fn handle_place(
        &mut self,
        params: &ControlParams,
        cursor: (u16, u16),
        scroll_region: (usize, usize),
    ) -> CommandOutcome {
        let image_id = if params.image_id > 0 {
            Some(params.image_id)
        } else if params.image_number > 0 {
            self.active_screen().latest_id_for_number(params.image_number)
        } else {
            None
        };
        let Some(id) = image_id.filter(|id| self.active_screen().images.contains_key(id)) else {
            return CommandOutcome {
                reply: format_cmd_reply(params, None, Err("ENOENT:image not found"), false),
                cursor_move: None,
            };
        };
        match self.place_image(id, params, cursor, scroll_region) {
            Ok(cursor_move) => CommandOutcome {
                reply: format_cmd_reply(params, Some(id), Ok(()), false),
                cursor_move,
            },
            Err(err) => CommandOutcome {
                reply: format_cmd_reply(params, Some(id), Err(&err), false),
                cursor_move: None,
            },
        }
    }

    fn place_image(
        &mut self,
        image_id: u32,
        params: &ControlParams,
        cursor: (u16, u16),
        scroll_region: (usize, usize),
    ) -> Result<Option<CursorMove>, String> {
        let image = self
            .active_screen()
            .images
            .get(&image_id)
            .cloned()
            .ok_or_else(|| "ENOENT:image not found".to_string())?;

        // Source crop rectangle (default: full image).
        let sx = params.src_x.min(image.width);
        let sy = params.src_y.min(image.height);
        let avail_w = image.width.saturating_sub(sx);
        let avail_h = image.height.saturating_sub(sy);
        let sw = if params.src_w == 0 { avail_w } else { params.src_w.min(avail_w) };
        let sh = if params.src_h == 0 { avail_h } else { params.src_h.min(avail_h) };
        if sw == 0 || sh == 0 {
            return Err("EINVAL:empty source rectangle".into());
        }
        let src_rect = if sx == 0 && sy == 0 && sw == image.width && sh == image.height {
            None
        } else {
            Some((sx, sy, sw, sh))
        };

        let x_offset = params.x_offset.min(u32::from(CELL_PIXEL_W.saturating_sub(1)));
        let y_offset = params.y_offset.min(u32::from(CELL_PIXEL_H.saturating_sub(1)));
        let fit_cols = (params.cols > 0).then_some(params.cols.min(MAX_CELL_SPAN));
        let fit_rows = (params.rows > 0).then_some(params.rows.min(MAX_CELL_SPAN));

        let cell_w = f64::from(CELL_PIXEL_W);
        let cell_h = f64::from(CELL_PIXEL_H);
        let (cols, rows) = match (fit_cols, fit_rows) {
            (Some(c), Some(r)) => (c, r),
            (Some(c), None) => {
                let avail_px_w = (f64::from(c) * cell_w - f64::from(x_offset)).max(1.0);
                let px_h = avail_px_w * f64::from(sh) / f64::from(sw);
                let r = ((px_h + f64::from(y_offset)) / cell_h).ceil().max(1.0) as u32;
                (c, r.min(MAX_CELL_SPAN))
            }
            (None, Some(r)) => {
                let avail_px_h = (f64::from(r) * cell_h - f64::from(y_offset)).max(1.0);
                let px_w = avail_px_h * f64::from(sw) / f64::from(sh);
                let c = ((px_w + f64::from(x_offset)) / cell_w).ceil().max(1.0) as u32;
                (c.min(MAX_CELL_SPAN), r)
            }
            (None, None) => {
                let c = sw.saturating_add(x_offset).div_ceil(u32::from(CELL_PIXEL_W)).max(1);
                let r = sh.saturating_add(y_offset).div_ceil(u32::from(CELL_PIXEL_H)).max(1);
                (c.min(MAX_CELL_SPAN), r.min(MAX_CELL_SPAN))
            }
        };

        let (cur_col, cur_row) = (cursor.0, cursor.1);
        let (screen_cols, screen_rows) = (self.screen_cols, self.screen_rows);
        let mut place_row = i32::from(cur_row);
        let place_col = i32::from(cur_col);
        let mut cursor_move = None;

        if params.cursor_movement == 0 {
            let (reg_top, reg_bottom) = scroll_region;
            let in_region = usize::from(cur_row) >= reg_top && usize::from(cur_row) <= reg_bottom;
            let bottom_limit = if in_region {
                (reg_bottom + 1).min(usize::from(screen_rows)) as i32
            } else {
                i32::from(screen_rows)
            };
            let bottom = place_row.saturating_add(rows as i32);
            let mut total_scroll = 0u32;
            if bottom > bottom_limit {
                let overflow = (bottom - bottom_limit) as u32;
                if in_region && (reg_top > 0 || reg_bottom + 1 < usize::from(screen_rows)) {
                    self.scroll_region(reg_top, reg_bottom, -(overflow as i32));
                } else {
                    self.scroll_up(overflow as usize);
                }
                place_row = bottom_limit - rows as i32;
                total_scroll = total_scroll.saturating_add(overflow);
            }
            let end_col = u32::from(cur_col).saturating_add(cols);
            let last_row = place_row
                .saturating_add(rows as i32 - 1)
                .clamp(0, bottom_limit - 1) as u32;
            let (new_col, new_row) = if end_col >= u32::from(screen_cols) {
                if last_row as i32 + 1 >= bottom_limit {
                    if in_region && (reg_top > 0 || reg_bottom + 1 < usize::from(screen_rows)) {
                        self.scroll_region(reg_top, reg_bottom, -1);
                    } else {
                        self.scroll_up(1);
                    }
                    place_row = place_row.saturating_sub(1);
                    total_scroll = total_scroll.saturating_add(1);
                    (0u16, (bottom_limit - 1).max(0) as u16)
                } else {
                    (0u16, (last_row + 1) as u16)
                }
            } else {
                (end_col as u16, last_row as u16)
            };
            cursor_move = Some(CursorMove {
                scroll_up: total_scroll,
                col: new_col,
                row: new_row,
            });
        }

        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        let placement = Placement {
            image_id,
            placement_id: params.placement_id,
            image,
            row: place_row,
            col: place_col,
            cols,
            rows,
            fit_cols,
            fit_rows,
            x_offset,
            y_offset,
            src_rect,
            z_index: params.z_index,
            seq,
        };

        let list = &mut self.active_screen_mut().placements;
        if placement.placement_id > 0 {
            list.retain(|p| !(p.image_id == placement.image_id && p.placement_id == placement.placement_id));
        }
        if list.len() >= MAX_PLACEMENTS_PER_SCREEN {
            list.remove(0);
        }
        list.push(placement);
        Ok(cursor_move)
    }

    fn handle_delete(&mut self, params: &ControlParams, cursor: (u16, u16)) -> CommandOutcome {
        let code = params.delete.unwrap_or('a');
        let free = code.is_ascii_uppercase();
        let kind = code.to_ascii_lowercase();
        let screen_cols = self.screen_cols as usize;
        let screen_rows = self.screen_rows as usize;
        let mut candidate_free_ids: HashSet<u32> = HashSet::new();

        match kind {
            'a' => {
                // Delete all visible placements on the active screen.
                let screen = self.active_screen_mut();
                screen.placements.retain(|p| {
                    let visible = p.is_visible(screen_cols, screen_rows);
                    if visible {
                        candidate_free_ids.insert(p.image_id);
                    }
                    !visible
                });
                if free {
                    // `d=A`: also free unreferenced images in the active screen's storage.
                    for &id in screen.images.keys() {
                        candidate_free_ids.insert(id);
                    }
                }
            }
            'i' => {
                let target_id = params.image_id;
                let target_pid = params.placement_id;
                if target_id > 0 {
                    self.active_screen_mut().placements.retain(|p| {
                        let matched = p.image_id == target_id && (target_pid == 0 || p.placement_id == target_pid);
                        if matched {
                            candidate_free_ids.insert(p.image_id);
                        }
                        !matched
                    });
                    if free && target_pid == 0 {
                        candidate_free_ids.insert(target_id);
                    }
                }
            }
            'n' => {
                let target_num = params.image_number;
                let target_pid = params.placement_id;
                // Per Kitty spec: `d=n`/`d=N` targets ONLY the newest surviving image with number `I`.
                if let Some(newest_id) = (target_num > 0)
                    .then(|| self.active_screen().latest_id_for_number(target_num))
                    .flatten()
                {
                    self.active_screen_mut().placements.retain(|p| {
                        let matched = p.image_id == newest_id && (target_pid == 0 || p.placement_id == target_pid);
                        if matched {
                            candidate_free_ids.insert(p.image_id);
                        }
                        !matched
                    });
                    if free && target_pid == 0 {
                        candidate_free_ids.insert(newest_id);
                    }
                }
            }
            'c' => {
                let (col, row) = (i32::from(cursor.0), i32::from(cursor.1));
                self.active_screen_mut().placements.retain(|p| {
                    let matched = p.covers(row, col);
                    if matched {
                        candidate_free_ids.insert(p.image_id);
                    }
                    !matched
                });
            }
            'p' | 'q' => {
                let Ok(col) = one_based_coord(params.src_x) else {
                    return CommandOutcome::default();
                };
                let Ok(row) = one_based_coord(params.src_y) else {
                    return CommandOutcome::default();
                };
                let match_z = kind == 'q';
                let z = params.z_index;
                self.active_screen_mut().placements.retain(|p| {
                    let matched = p.covers(row, col) && (!match_z || p.z_index == z);
                    if matched {
                        candidate_free_ids.insert(p.image_id);
                    }
                    !matched
                });
            }
            'x' => {
                let Ok(col) = one_based_coord(params.src_x) else {
                    return CommandOutcome::default();
                };
                self.active_screen_mut().placements.retain(|p| {
                    let matched = p.is_visible(screen_cols, screen_rows)
                        && col >= p.col
                        && col < p.col.saturating_add(p.cols as i32);
                    if matched {
                        candidate_free_ids.insert(p.image_id);
                    }
                    !matched
                });
            }
            'y' => {
                let Ok(row) = one_based_coord(params.src_y) else {
                    return CommandOutcome::default();
                };
                self.active_screen_mut().placements.retain(|p| {
                    let matched = p.is_visible(screen_cols, screen_rows)
                        && row >= p.row
                        && row < p.row.saturating_add(p.rows as i32);
                    if matched {
                        candidate_free_ids.insert(p.image_id);
                    }
                    !matched
                });
            }
            'z' => {
                let z = params.z_index;
                self.active_screen_mut().placements.retain(|p| {
                    let matched = p.is_visible(screen_cols, screen_rows) && p.z_index == z;
                    if matched {
                        candidate_free_ids.insert(p.image_id);
                    }
                    !matched
                });
            }
            'r' => {
                let (from, to) = (params.src_x, params.src_y);
                if from <= to && to > 0 {
                    let screen = self.active_screen_mut();
                    screen.placements.retain(|p| {
                        let matched = (from..=to).contains(&p.image_id);
                        if matched {
                            candidate_free_ids.insert(p.image_id);
                        }
                        !matched
                    });
                    if free {
                        for &id in screen.images.keys() {
                            if (from..=to).contains(&id) {
                                candidate_free_ids.insert(id);
                            }
                        }
                    }
                }
            }
            'f' => {}
            _ => {
                return CommandOutcome {
                    reply: format_cmd_reply(params, None, Err("EINVAL:unsupported delete selector"), false),
                    cursor_move: None,
                };
            }
        }

        if free && !candidate_free_ids.is_empty() {
            let screen = self.active_screen_mut();
            let still_referenced: HashSet<u32> = screen.placements.iter().map(|p| p.image_id).collect();
            for id in candidate_free_ids {
                if !still_referenced.contains(&id) {
                    screen.remove_image(id);
                }
            }
        }

        CommandOutcome::default()
    }
}

/// Converts a 1-based Kitty coordinate (`0` defaults to `1` per Kitty spec) to 0-based `i32`.
fn one_based_coord(raw: u32) -> Result<i32, ()> {
    let one_based = if raw == 0 { 1 } else { raw };
    i32::try_from(one_based - 1).map_err(|_| ())
}

fn append_b64(dest: &mut Vec<u8>, chunk: &[u8]) -> bool {
    for &b in chunk {
        if b.is_ascii_whitespace() {
            continue;
        }
        if dest.len() >= MAX_ENCODED_PAYLOAD_BYTES {
            return true;
        }
        dest.push(b);
    }
    false
}

/// Parses control keys while always preserving response metadata (`i`, `I`, `p`, `q`, `a`)
/// so quiet suppression and identifiers remain accurate even when another key is malformed.
fn parse_control(ctrl: &[u8]) -> (ControlParams, Option<String>) {
    let mut out = ControlParams::default();
    if ctrl.is_empty() {
        return (out, None);
    }
    let Ok(text) = std::str::from_utf8(ctrl) else {
        return (out, Some("EINVAL:non-utf8 control data".to_string()));
    };
    let mut first_err: Option<String> = None;
    let mut record = |err: String| {
        if first_err.is_none() {
            first_err = Some(err);
        }
    };
    for part in text.split(',') {
        if part.is_empty() {
            continue;
        }
        let Some((k, v)) = part.split_once('=') else {
            record("EINVAL:malformed control key".to_string());
            continue;
        };
        let parse_u32 = |v: &str| v.parse::<u32>().map_err(|_| format!("EINVAL:invalid value for {k}"));
        let parse_char = |v: &str| {
            let mut chars = v.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii() => Ok(c),
                _ => Err(format!("EINVAL:invalid value for {k}")),
            }
        };
        match k {
            "a" => match parse_char(v) {
                Ok(c) => out.action = Some(c),
                Err(e) => record(e),
            },
            "f" => match parse_u32(v) {
                Ok(n) => out.format = Some(n),
                Err(e) => record(e),
            },
            "t" => match parse_char(v) {
                Ok(c) => out.medium = Some(c),
                Err(e) => record(e),
            },
            "o" => match parse_char(v) {
                Ok(c) => out.compression = Some(c),
                Err(e) => record(e),
            },
            "s" => match parse_u32(v) {
                Ok(n) => {
                    out.width = n;
                    out.has_dims = true;
                }
                Err(e) => record(e),
            },
            "v" => match parse_u32(v) {
                Ok(n) => {
                    out.height = n;
                    out.has_dims = true;
                }
                Err(e) => record(e),
            },
            "S" => match v.parse::<usize>() {
                Ok(n) => {
                    out.size = Some(n);
                    out.has_size_or_offset = true;
                }
                Err(_) => record("EINVAL:invalid value for S".to_string()),
            },
            "O" => match v.parse::<usize>() {
                Ok(n) => {
                    out.offset = n;
                    out.has_size_or_offset = true;
                }
                Err(_) => record("EINVAL:invalid value for O".to_string()),
            },
            "i" => match parse_u32(v) {
                Ok(n) => {
                    out.image_id = n;
                    out.has_id = true;
                }
                Err(e) => record(e),
            },
            "I" => match parse_u32(v) {
                Ok(n) => {
                    out.image_number = n;
                    out.has_num = true;
                }
                Err(e) => record(e),
            },
            "p" => match parse_u32(v) {
                Ok(n) => {
                    out.placement_id = n;
                    out.has_pid = true;
                }
                Err(e) => record(e),
            },
            "x" => match parse_u32(v) {
                Ok(n) => {
                    out.src_x = n;
                    out.has_placement_keys = true;
                }
                Err(e) => record(e),
            },
            "y" => match parse_u32(v) {
                Ok(n) => {
                    out.src_y = n;
                    out.has_placement_keys = true;
                }
                Err(e) => record(e),
            },
            "w" => match parse_u32(v) {
                Ok(n) => {
                    out.src_w = n;
                    out.has_placement_keys = true;
                }
                Err(e) => record(e),
            },
            "h" => match parse_u32(v) {
                Ok(n) => {
                    out.src_h = n;
                    out.has_placement_keys = true;
                }
                Err(e) => record(e),
            },
            "X" => match parse_u32(v) {
                Ok(n) => {
                    out.x_offset = n;
                    out.has_placement_keys = true;
                }
                Err(e) => record(e),
            },
            "Y" => match parse_u32(v) {
                Ok(n) => {
                    out.y_offset = n;
                    out.has_placement_keys = true;
                }
                Err(e) => record(e),
            },
            "c" => match parse_u32(v) {
                Ok(n) => {
                    out.cols = n;
                    out.has_placement_keys = true;
                }
                Err(e) => record(e),
            },
            "r" => match parse_u32(v) {
                Ok(n) => {
                    out.rows = n;
                    out.has_placement_keys = true;
                }
                Err(e) => record(e),
            },
            "C" => match parse_u32(v) {
                Ok(n) => {
                    out.cursor_movement = n;
                    out.has_placement_keys = true;
                }
                Err(e) => record(e),
            },
            "z" => match v.parse::<i32>() {
                Ok(n) => {
                    out.z_index = n;
                    out.has_placement_keys = true;
                }
                Err(_) => record("EINVAL:invalid value for z".to_string()),
            },
            "m" => match parse_u32(v) {
                Ok(n) => out.more = Some(n),
                Err(e) => record(e),
            },
            "q" => match parse_u32(v) {
                Ok(n) => out.quiet = Some(n),
                Err(e) => record(e),
            },
            "d" => match parse_char(v) {
                Ok(c) => out.delete = Some(c),
                Err(e) => record(e),
            },
            "U" => match parse_u32(v) {
                Ok(n) => {
                    if n != 0 {
                        out.unicode_placeholder = true;
                    }
                }
                Err(e) => record(e),
            },
            "P" | "Q" => match parse_u32(v) {
                Ok(n) => {
                    if n != 0 {
                        out.relative_placement = true;
                    }
                }
                Err(e) => record(e),
            },
            "e" => {
                out.feature_query = true;
            }
            _ => {}
        }
    }
    (out, first_err)
}

fn decode_b64_clean(payload: &[u8]) -> Result<Vec<u8>, String> {
    if payload.len() > MAX_ENCODED_PAYLOAD_BYTES {
        return Err("EFBIG:image payload too large".into());
    }
    if payload.iter().any(u8::is_ascii_whitespace) {
        let cleaned: Vec<u8> = payload.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
        BASE64_LENIENT
            .decode(cleaned)
            .map_err(|_| "EINVAL:invalid base64 payload".to_string())
    } else {
        BASE64_LENIENT
            .decode(payload)
            .map_err(|_| "EINVAL:invalid base64 payload".to_string())
    }
}

fn read_transmission_bytes(params: &ControlParams, payload_b64: &[u8]) -> Result<Vec<u8>, String> {
    let medium = params.medium.unwrap_or('d');
    match medium {
        'd' => decode_b64_clean(payload_b64),
        'f' | 't' => {
            let path_bytes = decode_b64_clean(payload_b64)?;
            let path_str = std::str::from_utf8(&path_bytes)
                .map_err(|_| "EINVAL:non-utf8 file path".to_string())?;
            let path = Path::new(path_str);
            // Must be a regular file (never open FIFOs/devices that can block).
            let meta = std::fs::metadata(path).map_err(|_| "ENOENT:failed to open image file".to_string())?;
            if !meta.is_file() {
                return Err("EINVAL:not a regular file".into());
            }
            if let Some(declared) = params.size.filter(|&s| s > MAX_RAW_FILE_BYTES) {
                let _ = declared;
                return Err("EFBIG:image file too large".into());
            }
            let mut file = std::fs::File::open(path).map_err(|_| "ENOENT:failed to open image file".to_string())?;
            if params.offset > 0 {
                file.seek(SeekFrom::Start(params.offset as u64))
                    .map_err(|_| "EIO:failed to seek image file".to_string())?;
            }
            let buf = if let Some(exact) = params.size.filter(|&s| s > 0) {
                let mut exact_buf = vec![0u8; exact];
                file.read_exact(&mut exact_buf)
                    .map_err(|_| "ENODATA:image file shorter than declared size".to_string())?;
                exact_buf
            } else {
                let mut buf = Vec::new();
                file.take((MAX_RAW_FILE_BYTES + 1) as u64)
                    .read_to_end(&mut buf)
                    .map_err(|_| "EIO:failed to read image file".to_string())?;
                if buf.len() > MAX_RAW_FILE_BYTES {
                    return Err("EFBIG:image file too large".into());
                }
                buf
            };
            if medium == 't' && is_safe_temp_graphics_path(path) {
                let _ = std::fs::remove_file(path);
            }
            Ok(buf)
        }
        's' => Err("ENOTSUP:shared memory transmission is not supported".into()),
        _ => Err("EINVAL:unsupported transmission medium".into()),
    }
}

/// Per Kitty Graphics Protocol security spec, only unlink `t=t` files under a
/// temp directory whose path contains `tty-graphics-protocol`.
fn is_safe_temp_graphics_path(path: &Path) -> bool {
    let Some(s) = path.to_str() else { return false };
    if !s.contains("tty-graphics-protocol") {
        return false;
    }
    let Ok(canon) = std::fs::canonicalize(path) else { return false };
    let tmp = std::fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    let slash_tmp = std::fs::canonicalize("/tmp").unwrap_or_else(|_| Path::new("/tmp").to_path_buf());
    canon.starts_with(&tmp) || canon.starts_with(&slash_tmp)
}

fn decode_image_data(params: &ControlParams, payload_b64: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut raw = read_transmission_bytes(params, payload_b64)?;

    match params.compression {
        None => {}
        Some('z') => {
            let decoder = ZlibDecoder::new(Cursor::new(&raw));
            let mut decompressed = Vec::new();
            decoder
                .take((MAX_DECODED_IMAGE_BYTES + 1) as u64)
                .read_to_end(&mut decompressed)
                .map_err(|_| "EINVAL:invalid zlib stream".to_string())?;
            if decompressed.len() > MAX_DECODED_IMAGE_BYTES {
                return Err("EFBIG:decompressed image too large".into());
            }
            raw = decompressed;
        }
        Some(_) => return Err("EINVAL:unsupported compression".into()),
    }

    let format = params.format.unwrap_or(32);
    match format {
        100 => decode_png(&raw),
        32 => {
            let (w, h) = validate_dims(params.width, params.height)?;
            let needed = (w as usize) * (h as usize) * 4;
            if raw.len() < needed {
                return Err("ENODATA:insufficient RGBA pixel data".into());
            }
            raw.truncate(needed);
            Ok((w, h, raw))
        }
        24 => {
            let (w, h) = validate_dims(params.width, params.height)?;
            let pixels = (w as usize) * (h as usize);
            let needed = pixels * 3;
            if raw.len() < needed {
                return Err("ENODATA:insufficient RGB pixel data".into());
            }
            let mut rgba = Vec::with_capacity(pixels * 4);
            for rgb in raw[..needed].chunks_exact(3) {
                rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            Ok((w, h, rgba))
        }
        _ => Err("EINVAL:unsupported image format".into()),
    }
}

fn validate_dims(w: u32, h: u32) -> Result<(u32, u32), String> {
    if w == 0 || h == 0 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
        return Err("EINVAL:invalid image dimensions".into());
    }
    let bytes = u64::from(w) * u64::from(h) * 4;
    if bytes > MAX_DECODED_IMAGE_BYTES as u64 {
        return Err("EFBIG:image dimensions too large".into());
    }
    Ok((w, h))
}

fn decode_png(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(
        png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA,
    );
    let mut reader = decoder
        .read_info()
        .map_err(|_| "EINVAL:invalid PNG header".to_string())?;
    let info = reader.info();
    let (w, h) = validate_dims(info.width, info.height)?;
    let out_size = reader.output_buffer_size();
    if out_size > MAX_DECODED_IMAGE_BYTES {
        return Err("EFBIG:PNG output buffer too large".into());
    }
    let mut buf = vec![0u8; out_size];
    let frame = reader
        .next_frame(&mut buf)
        .map_err(|_| "EINVAL:corrupt PNG image data".to_string())?;
    let data = &buf[..frame.buffer_size()];
    let rgba = match frame.color_type {
        png::ColorType::Rgba => data.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for rgb in data.chunks_exact(3) {
                out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for ga in data.chunks_exact(2) {
                out.extend_from_slice(&[ga[0], ga[0], ga[0], ga[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for &g in data {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::Indexed => return Err("EINVAL:unexpanded indexed PNG".into()),
    };
    if rgba.len() != (w as usize) * (h as usize) * 4 {
        return Err("EINVAL:unexpected PNG pixel count".into());
    }
    Ok((w, h, rgba))
}

/// Centralized Kitty APC reply formatter honoring quiet flags and anonymous-command suppression.
fn format_cmd_reply(
    params: &ControlParams,
    resolved_id: Option<u32>,
    result: Result<(), &str>,
    is_query: bool,
) -> Vec<u8> {
    let quiet = params.effective_quiet();
    if quiet >= 2 || (quiet == 1 && result.is_ok()) {
        return Vec::new();
    }
    let has_identity = params.image_id > 0 || params.image_number > 0;
    // Per Kitty & Ghostty spec: anonymous non-query commands emit no response (neither OK nor error).
    if !is_query && !has_identity {
        return Vec::new();
    }
    let id = resolved_id.or_else(|| (params.image_id > 0).then_some(params.image_id));
    let number = (params.image_number > 0).then_some(params.image_number);
    let pid = (params.placement_id > 0).then_some(params.placement_id);
    let mut keys = Vec::new();
    if let Some(id) = id {
        keys.push(format!("i={id}"));
    }
    if let Some(num) = number {
        keys.push(format!("I={num}"));
    }
    if let Some(pid) = pid {
        keys.push(format!("p={pid}"));
    }
    let msg = match result {
        Ok(()) => "OK",
        Err(err) => err,
    };
    format!("\x1b_G{};{msg}\x1b\\", keys.join(",")).into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(rgba).unwrap();
        out
    }

    fn full_reg(k: &KittyState) -> (usize, usize) {
        (0, k.screen_rows.saturating_sub(1) as usize)
    }

    #[test]
    fn query_responds_ok_and_respects_quiet_and_mutual_exclusion() {
        let mut k = KittyState::new(80, 24);
        let reg = full_reg(&k);
        let out = k.handle_apc(b"i=31,s=1,v=1,a=q,t=d,f=24;AAAA", (0, 0), reg);
        assert_eq!(out.reply, b"\x1b_Gi=31;OK\x1b\\");
        assert!(k.active_placements().is_empty());

        let quiet = k.handle_apc(b"i=31,s=1,v=1,a=q,t=d,f=24,q=1;AAAA", (0, 0), reg);
        assert!(quiet.reply.is_empty());

        let bad = k.handle_apc(b"i=31,s=1,v=1,a=q,t=d,f=32,q=1;AAAA", (0, 0), reg);
        assert!(String::from_utf8_lossy(&bad.reply).contains("ENODATA"));

        let silent_bad = k.handle_apc(b"i=31,s=1,v=1,a=q,t=d,f=32,q=2;AAAA", (0, 0), reg);
        assert!(silent_bad.reply.is_empty());

        // Malformed control key with q=2 must STILL stay silent!
        let malformed_silent = k.handle_apc(b"i=31,s=notanumber,q=2;AAAA", (0, 0), reg);
        assert!(malformed_silent.reply.is_empty());

        // Both i and I on query must fail.
        let both = k.handle_apc(b"i=31,I=10,s=1,v=1,a=q,t=d,f=24;AAAA", (0, 0), reg);
        assert!(String::from_utf8_lossy(&both.reply).contains("EINVAL"));

        // Anonymous failed upload must stay silent (no unsolicited error reply).
        let anon_fail = k.handle_apc(b"a=T,f=32,s=1,v=1;AAAA", (0, 0), reg);
        assert!(anon_fail.reply.is_empty());
    }

    #[test]
    fn chunked_png_transmit_place_and_delete() {
        let mut k = KittyState::new(80, 24);
        let reg = full_reg(&k);
        let png = make_png(2, 2, &[
            255, 0, 0, 255,   0, 255, 0, 255,
            0, 0, 255, 255,   255, 255, 0, 128,
        ]);
        let b64 = BASE64_LENIENT.encode(&png);
        let mid = (b64.len() / 2) & !3;
        let first = format!("a=t,i=7,f=100,t=d,m=1;{}", &b64[..mid]);
        let second = format!("m=0;{}", &b64[mid..]);
        assert!(k.handle_apc(first.as_bytes(), (0, 0), reg).reply.is_empty());
        assert_eq!(k.handle_apc(second.as_bytes(), (0, 0), reg).reply, b"\x1b_Gi=7;OK\x1b\\");
        assert!(k.active_placements().is_empty());

        let placed = k.handle_apc(b"a=p,i=7,p=3,c=10,r=5,C=1,z=-1,q=2", (4, 2), reg);
        assert!(placed.reply.is_empty());
        assert!(placed.cursor_move.is_none());
        let active = k.active_placements();
        assert_eq!(active.len(), 1);
        assert_eq!((active[0].row, active[0].col, active[0].cols, active[0].rows, active[0].z_index), (2, 4, 10, 5, -1));

        // Replacing same (i, p) moves it without duplicating.
        k.handle_apc(b"a=p,i=7,p=3,c=8,r=4,C=1,q=2", (12, 6), reg);
        let active = k.active_placements();
        assert_eq!(active.len(), 1);
        assert_eq!((active[0].row, active[0].col, active[0].cols, active[0].rows), (6, 12, 8, 4));

        // Lowercase d=i deletes placement but keeps stored image for re-placing.
        k.handle_apc(b"a=d,d=i,i=7,p=3,q=2", (0, 0), reg);
        assert!(k.active_placements().is_empty());
        let again = k.handle_apc(b"a=p,i=7,p=4,c=6,r=3,C=1", (0, 0), reg);
        assert_eq!(again.reply, b"\x1b_Gi=7,p=4;OK\x1b\\");
        assert_eq!(k.active_placements().len(), 1);

        // Uppercase d=I deletes placement AND frees image data.
        k.handle_apc(b"a=d,d=I,i=7,q=2", (0, 0), reg);
        assert!(k.active_placements().is_empty());
        let missing = k.handle_apc(b"a=p,i=7,c=6,r=3,C=1", (0, 0), reg);
        assert!(String::from_utf8_lossy(&missing.reply).contains("ENOENT"));
    }

    #[test]
    fn delete_aborts_pending_upload_and_failed_replacement_clears_old_image() {
        let mut k = KittyState::new(40, 10);
        let reg = full_reg(&k);
        let png = make_png(1, 1, &[255, 0, 0, 255]);
        let b64 = BASE64_LENIENT.encode(&png);
        let mid = (b64.len() / 2) & !3;

        // Start chunked upload, send a=d,d=A, then send trailing m=0 -> must NOT resurrect image!
        k.handle_apc(format!("a=T,i=3,f=100,c=2,r=1,C=1,m=1;{}", &b64[..mid]).as_bytes(), (0, 0), reg);
        k.handle_apc(b"a=d,d=A,q=2", (0, 0), reg);
        k.handle_apc(format!("m=0;{}", &b64[mid..]).as_bytes(), (0, 0), reg);
        assert!(k.active_placements().is_empty());

        // Upload valid image i=5, then attempt failed replacement of i=5 -> old i=5 must be gone!
        k.handle_apc(format!("a=T,i=5,f=100,c=2,r=1,C=1,q=2;{b64}").as_bytes(), (0, 0), reg);
        assert_eq!(k.active_placements().len(), 1);
        let fail = k.handle_apc(b"a=T,i=5,f=32,s=1,v=1;AAAA", (0, 0), reg);
        assert!(String::from_utf8_lossy(&fail.reply).contains("ENODATA"));
        assert!(k.active_placements().is_empty());
    }

    #[test]
    fn alt_screen_has_independent_image_storage_and_scrollback_retains_on_resize() {
        let mut k = KittyState::new(40, 10);
        let reg = full_reg(&k);
        let red = BASE64_LENIENT.encode([255u8, 0, 0, 255]);
        let blue = BASE64_LENIENT.encode([0u8, 0, 255, 255]);

        // Place i=7 (red) on main screen at row 3.
        k.handle_apc(format!("a=T,i=7,f=32,s=1,v=1,c=4,r=2,C=1,q=2;{red}").as_bytes(), (2, 3), reg);
        assert_eq!(k.active_placements().len(), 1);

        // Enter alt screen and reuse SAME ID i=7 with blue!
        k.on_alt_screen_change(true);
        assert!(k.active_placements().is_empty());
        k.handle_apc(format!("a=T,i=7,f=32,s=1,v=1,c=5,r=3,C=1,q=2;{blue}").as_bytes(), (1, 1), reg);
        assert_eq!(&*k.active_placements()[0].image.rgba, &[0, 0, 255, 255]);

        // Leave alt screen: main screen's red i=7 MUST STILL BE INTACT!
        k.on_alt_screen_change(false);
        assert_eq!(k.active_placements().len(), 1);
        assert_eq!(&*k.active_placements()[0].image.rgba, &[255, 0, 0, 255]);

        // Scroll off screen into scrollback, then resize taller (pulling back from scrollback).
        k.scroll_up(5); // row 3 -> -2 (rows=2 -> offscreen, retained in scrollback!)
        assert!(k.active_placements().is_empty());
        k.resize(40, 14, 4); // history decreased by 4 -> row -2 + 4 = 2!
        assert_eq!(k.active_placements().len(), 1);
        assert_eq!(k.active_placements()[0].row, 2);
    }

    #[test]
    fn placement_equality_compares_pixel_content_across_sessions() {
        let mut k1 = KittyState::new(40, 10);
        let mut k2 = KittyState::new(40, 10);
        let reg = full_reg(&k1);
        let red = BASE64_LENIENT.encode([255u8, 0, 0, 255]);
        let blue = BASE64_LENIENT.encode([0u8, 0, 255, 255]);
        k1.handle_apc(format!("a=T,i=1,f=32,s=1,v=1,c=2,r=1,C=1,q=2;{red}").as_bytes(), (0, 0), reg);
        k2.handle_apc(format!("a=T,i=1,f=32,s=1,v=1,c=2,r=1,C=1,q=2;{blue}").as_bytes(), (0, 0), reg);
        assert_ne!(k1.active_placements(), k2.active_placements());

        let mut k3 = KittyState::new(40, 10);
        k3.handle_apc(format!("a=T,i=1,f=32,s=1,v=1,c=2,r=1,C=1,q=2;{red}").as_bytes(), (0, 0), reg);
        assert_eq!(k1.active_placements(), k3.active_placements());
    }

    #[test]
    fn equal_z_sorts_by_image_id_and_delete_by_number_targets_newest() {
        let mut k = KittyState::new(40, 20);
        let reg = full_reg(&k);
        let red = BASE64_LENIENT.encode([255u8, 0, 0, 255]);
        let green = BASE64_LENIENT.encode([0u8, 255, 0, 255]);

        // Transmit ID 9 then ID 7 at equal z=0 -> lower image_id (7) paints below higher (9).
        k.handle_apc(format!("a=T,i=9,f=32,s=1,v=1,c=2,r=1,C=1,q=2;{red}").as_bytes(), (0, 0), reg);
        k.handle_apc(format!("a=T,i=7,f=32,s=1,v=1,c=2,r=1,C=1,q=2;{green}").as_bytes(), (0, 0), reg);
        let ids: Vec<u32> = k.active_placements().iter().map(|p| p.image_id).collect();
        assert_eq!(ids, vec![7, 9]);

        // Two images with same number I=42: deleting newest (`d=N,I=42`) leaves older surviving!
        k.handle_apc(format!("a=T,I=42,f=32,s=1,v=1,c=2,r=1,C=1,q=2;{red}").as_bytes(), (5, 0), reg);
        k.handle_apc(format!("a=T,I=42,f=32,s=1,v=1,c=2,r=1,C=1,q=2;{green}").as_bytes(), (8, 0), reg);
        k.handle_apc(b"a=d,d=N,I=42,q=2", (0, 0), reg);
        // Re-placing I=42 now resolves to the surviving older red image!
        k.handle_apc(b"a=p,I=42,c=2,r=1,C=1,q=2", (12, 0), reg);
        let at12 = k.active_placements().into_iter().find(|p| p.col == 12).unwrap();
        assert_eq!(&*at12.image.rgba, &[255, 0, 0, 255]);
    }

    #[test]
    fn scroll_region_clips_at_margins_and_unsupported_features_return_error() {
        let mut k = KittyState::new(40, 10);
        let px1 = BASE64_LENIENT.encode([10u8, 20, 30, 255]);
        let px3 = BASE64_LENIENT.encode([10u8, 20, 30, 255].repeat(3));
        // Image spanning rows 2..5 inside scroll region [2..=7].
        k.handle_apc(format!("a=T,i=1,f=32,s=1,v=3,c=2,r=3,C=1,q=2;{px3}").as_bytes(), (0, 2), (2, 7));
        // Scroll region up by 2 rows -> rows 2..5 shifted to 0..3 -> clipped to top margin row 2 (1 row kept)!
        k.scroll_region(2, 7, -2);
        let p = &k.active_placements()[0];
        assert_eq!((p.row, p.rows), (2, 1));
        // Scroll 1 more -> disappears cleanly without ever touching header rows 0..1!
        k.scroll_region(2, 7, -1);
        assert!(k.active_placements().is_empty());

        // Unsupported virtual placement (`U=1`) must NOT place anything and returns ENOTSUP.
        let virt = k.handle_apc(format!("a=T,i=2,U=1,f=32,s=1,v=1,c=2,r=1;{px1}").as_bytes(), (0, 0), (0, 9));
        assert!(String::from_utf8_lossy(&virt.reply).contains("ENOTSUP"));
        assert!(k.active_placements().is_empty());
    }

    #[test]
    fn zlib_and_temp_file_transmission_with_exact_size_work() {
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;

        let mut k = KittyState::new(40, 10);
        let reg = full_reg(&k);
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&[10, 20, 30, 40, 50, 60]).unwrap();
        let compressed = enc.finish().unwrap();
        let cmd = format!("a=T,i=9,f=24,s=2,v=1,o=z,c=2,r=1,C=1;{}", BASE64_LENIENT.encode(compressed));
        assert_eq!(k.handle_apc(cmd.as_bytes(), (0, 0), reg).reply, b"\x1b_Gi=9;OK\x1b\\");
        assert_eq!(&*k.active_placements()[0].image.rgba, &[10, 20, 30, 255, 40, 50, 60, 255]);

        // Temp file (`t=t`) with exact S=len reads & safely removes temp file.
        let path = std::env::temp_dir().join(format!("tty-graphics-protocol-test-{}.png", std::process::id()));
        let png = make_png(1, 1, &[12, 34, 56, 255]);
        std::fs::write(&path, &png).unwrap();
        // Short read check: declaring S > file len fails with ENODATA.
        let bad_size = format!(
            "a=T,i=10,f=100,t=f,S={},c=2,r=1,C=1;{}",
            png.len() + 10,
            BASE64_LENIENT.encode(path.to_str().unwrap())
        );
        assert!(String::from_utf8_lossy(&k.handle_apc(bad_size.as_bytes(), (0, 0), reg).reply).contains("ENODATA"));
        // Exact S succeeds and unlinks safe temp file.
        let cmd = format!(
            "a=T,i=10,f=100,t=t,S={},c=2,r=1,C=1;{}",
            png.len(),
            BASE64_LENIENT.encode(path.to_str().unwrap())
        );
        assert_eq!(k.handle_apc(cmd.as_bytes(), (0, 0), reg).reply, b"\x1b_Gi=10;OK\x1b\\");
        assert!(!path.exists(), "safe temp file should be unlinked");
    }
}
