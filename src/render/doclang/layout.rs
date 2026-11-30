//! Spatial layout for DocLang export: flat extracted items are grouped
//! into lines and merged into paragraph-like blocks in reading order, and
//! each block picks up its semantic kind from the PDF structure tree (or a
//! conservative font-size heuristic when the document is untagged).
//!
//! List regions are recognized geometrically: a run of lines whose first
//! item is or begins with a marker glyph (`•`, `-`, `1.`, `a)`, `(iv)`)
//! becomes a `<list>` piece — markers are preserved, deeper indentation
//! nests lists, and a run that fails validation falls back to `<text>`.
//!
//! Item coordinates stay in PDF space (bottom-left origin) here; the
//! markup stage normalizes them into DocLang locations.

use pdf_inspector::TextItem;
use pdf_inspector::types::ItemType;
use std::collections::HashMap;

/// A bounding box in PDF space: `[x0, y0, x1, y1]`, bottom-left origin.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BBox {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl BBox {
    /// The item's box (x/y are the PDF lower-left origin already).
    pub fn of(item: &TextItem) -> BBox {
        BBox { x0: item.x, y0: item.y, x1: item.x + item.width, y1: item.y + item.height }
    }

    pub(crate) fn union(&mut self, other: BBox) {
        self.x0 = self.x0.min(other.x0);
        self.y0 = self.y0.min(other.y0);
        self.x1 = self.x1.max(other.x1);
        self.y1 = self.y1.max(other.y1);
    }

    /// True when `point` falls inside the box.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }
}

/// One laid-out element of a page, in reading order.
pub(crate) enum Piece {
    /// A block of merged text lines, emitted as `<text>`, `<heading>`, or
    /// `<footnote>`.
    Text(TextBlock),
    /// An AcroForm field item (text carries `name: value`), emitted as a
    /// `<field_item>`; consecutive fields nest under one `<field_region>`.
    Field(TextItem),
    /// An image placeholder item, emitted as `<picture>`. `name` is the
    /// XObject resource name pdf-inspector records in `[Image: name]`.
    /// `full_page` is set by the caller once the page context is known
    /// (dominant image → `full_page_image` label + `pages/` part).
    Picture { item: TextItem, name: String, full_page: bool },
    /// A detected list region, emitted as `<list>` with `<ldiv>` items.
    List(ListBlock),
    /// A detected table region, emitted as `<table>` with OTSL cell tokens.
    Table(TableBlock),
}

impl Piece {
    pub fn bbox(&self) -> BBox {
        match self {
            Piece::Text(b) => b.bbox,
            Piece::List(b) => b.bbox,
            Piece::Table(b) => b.bbox,
            Piece::Field(i) | Piece::Picture { item: i, .. } => BBox::of(i),
        }
    }
}

/// A paragraph-like block of same-role lines.
pub(crate) struct TextBlock {
    /// Items in reading order (lines top-down, items left-right).
    pub items: Vec<TextItem>,
    /// Heading level when the block classifies as a heading.
    pub level: Option<u8>,
    /// Emitted as `<footnote>` instead of `<text>`.
    pub footnote: bool,
    /// Supplementary content (page numbers, artifacts): `<layer
    /// value="furniture"/>`.
    pub furniture: bool,
    /// The block's union box.
    pub bbox: BBox,
}

/// A detected list block; emitted as `<list>` (`class="ordered"` when the
/// markers count).
pub(crate) struct ListBlock {
    /// Ordered markers (`1.`, `a)`, `iv.`) vs bullet glyphs.
    pub ordered: bool,
    /// Items in reading order.
    pub items: Vec<ListItem>,
    /// The block's union box, including nested lists.
    pub bbox: BBox,
}

/// One list item: its marker, the text pieces that follow it, and any
/// nested list the item carries.
pub(crate) struct ListItem {
    /// The marker text as printed (`•`, `1.`, `a)`).
    pub marker: String,
    /// The marker's box (estimated for markers fused into the body item).
    pub marker_bbox: BBox,
    /// Item text after the marker, in reading order.
    pub body: Vec<TextItem>,
    /// Lists nested inside this item, in reading order.
    pub nested: Vec<ListBlock>,
}

/// A detected table region; emitted as `<table>` with OTSL cell tokens.
pub(crate) struct TableBlock {
    /// Grid cells in row-major order. Span-continuation cells
    /// (`lcel`/`ucel`/`xcel`) hold no items — their content lives in the
    /// span's leading cell.
    pub cells: Vec<Vec<TableCell>>,
    /// The block's union box.
    pub bbox: BBox,
}

/// One grid cell: an OTSL token plus the text items inside it.
pub(crate) struct TableCell {
    /// The OTSL separator token emitted before the cell's content.
    pub token: CellToken,
    /// Cell content in reading order (empty for `ecel` and continuations).
    pub items: Vec<TextItem>,
    /// The cell's grid box (continuations keep their own box).
    pub bbox: BBox,
}

/// OTSL cell-token flavor emitted before a cell's content.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum CellToken {
    /// `fcel`: filled body cell.
    Fcel,
    /// `ecel`: empty body cell.
    Ecel,
    /// `ched`: column-header cell.
    Ched,
    /// `rhed`: row-header cell.
    Rhed,
    /// `corn`: corner cell of a double-header table.
    Corn,
    /// `lcel`: continuation of a horizontal span.
    Lcel,
    /// `ucel`: continuation of a vertical span.
    Ucel,
    /// `xcel`: continuation of a two-direction span.
    Xcel,
}

/// One extracted line (items sharing a baseline).
struct Line {
    items: Vec<TextItem>,
    bbox: BBox,
}

/// Structure-tree role lookup keyed by `(page, mcid)`.
pub(crate) type Roles = HashMap<(u32, i64), String>;

/// The link-annotation boxes of a page: `(bbox, uri)`.
pub(crate) fn link_rects(items: &[TextItem]) -> Vec<(BBox, String)> {
    items
        .iter()
        .filter_map(|i| match &i.item_type {
            ItemType::Link(uri) => Some((BBox::of(i), uri.clone())),
            _ => None,
        })
        .collect()
}

#[derive(Debug, Clone, Copy)]
struct VerticalSep {
    x: f32,
}

fn detect_vertical_rules(
    rules: &[crate::render::doclang::tables::Rule],
    textish: &[TextItem],
    initial_pieces: &[Piece],
) -> Vec<VerticalSep> {
    let mut v_seps: Vec<VerticalSep> = Vec::new();
    let mut min_x = f32::MAX;
    let mut max_x = f32::MIN;
    for it in textish {
        min_x = min_x.min(it.x);
        max_x = max_x.max(it.x + it.width);
    }
    let content_w = max_x - min_x;
    for r in rules {
        if !r.vertical {
            continue;
        }
        let len = r.hi - r.lo;
        if len < 30.0 {
            continue;
        }
        let inside_table = initial_pieces.iter().any(|p| {
            if let Piece::Table(t) = p {
                t.bbox.contains(r.pos, (r.lo + r.hi) / 2.0)
            } else {
                false
            }
        });
        if inside_table {
            continue;
        }
        let y_lo = r.lo - 15.0;
        let y_hi = r.hi + 15.0;
        let has_left = textish.iter().any(|it| {
            let mid_y = it.y + it.height * 0.5;
            mid_y >= y_lo
                && mid_y <= y_hi
                && (it.x + it.width) <= r.pos + 5.0
                && it.x >= r.pos - 400.0
        });
        let has_right = textish.iter().any(|it| {
            let mid_y = it.y + it.height * 0.5;
            mid_y >= y_lo
                && mid_y <= y_hi
                && it.x >= r.pos - 5.0
                && (it.x + it.width) <= r.pos + 400.0
        });
        if !has_left || !has_right {
            continue;
        }
        let crossing_count = textish
            .iter()
            .filter(|it| {
                let mid_y = it.y + it.height * 0.5;
                mid_y >= r.lo
                    && mid_y <= r.hi
                    && it.x < r.pos - 5.0
                    && (it.x + it.width) > r.pos + 5.0
                    && it.width <= 0.5 * content_w
            })
            .count();
        if crossing_count <= 1 {
            v_seps.push(VerticalSep { x: r.pos });
        }
    }
    v_seps
}

fn detect_whitespace_gutters(textish: &[TextItem]) -> Vec<VerticalSep> {
    if textish.len() < 4 {
        return Vec::new();
    }
    let mut min_x = f32::MAX;
    let mut max_x = f32::MIN;
    for it in textish {
        min_x = min_x.min(it.x);
        max_x = max_x.max(it.x + it.width);
    }
    let total_w = max_x - min_x;
    if total_w < 100.0 {
        return Vec::new();
    }
    let content_w = total_w;

    let mut best_sep: Option<VerticalSep> = None;
    let mut best_score = 0.0f32;

    let mut candidate_x = min_x + 0.25 * total_w;
    while candidate_x <= min_x + 0.75 * total_w {
        let mut left_items: Vec<&TextItem> = Vec::new();
        let mut right_items: Vec<&TextItem> = Vec::new();

        let mut max_left_x = f32::MIN;
        let mut min_right_x = f32::MAX;

        for it in textish {
            let x0 = it.x;
            let x1 = it.x + it.width;
            if x1 <= candidate_x {
                max_left_x = max_left_x.max(x1);
                left_items.push(it);
            } else if x0 >= candidate_x {
                min_right_x = min_right_x.min(x0);
                right_items.push(it);
            }
        }

        if left_items.len() >= 2 && right_items.len() >= 2 && min_right_x > max_left_x {
            let gap_w = min_right_x - max_left_x;
            if gap_w >= 12.0 {
                let left_y_min = left_items.iter().map(|it| it.y).fold(f32::MAX, f32::min);
                let left_y_max =
                    left_items.iter().map(|it| it.y + it.height).fold(f32::MIN, f32::max);
                let right_y_min = right_items.iter().map(|it| it.y).fold(f32::MAX, f32::min);
                let right_y_max =
                    right_items.iter().map(|it| it.y + it.height).fold(f32::MIN, f32::max);

                let overlap_y0 = left_y_min.max(right_y_min);
                let overlap_y1 = left_y_max.min(right_y_max);

                if overlap_y1 - overlap_y0 >= 25.0 {
                    let crossing = textish.iter().any(|it| {
                        let y0 = it.y;
                        let y1 = it.y + it.height;
                        let y_overlap = y0 < overlap_y1 && y1 > overlap_y0;
                        y_overlap
                            && it.x < min_right_x
                            && (it.x + it.width) > max_left_x
                            && it.width <= 0.5 * content_w
                    });
                    if !crossing {
                        let split_x = (max_left_x + min_right_x) * 0.5;
                        let score = (overlap_y1 - overlap_y0) * gap_w.min(50.0);
                        if score > best_score {
                            best_score = score;
                            best_sep = Some(VerticalSep { x: split_x });
                        }
                    }
                }
            }
        }
        candidate_x += 5.0;
    }

    best_sep.into_iter().collect()
}

fn layout_text_stream(
    items: Vec<TextItem>,
    roles: &Roles,
    tagged: bool,
    hints: &crate::DoclangHints,
    median: f32,
) -> Vec<Piece> {
    if items.is_empty() {
        return Vec::new();
    }
    let mut pieces = Vec::new();
    let mut run: Vec<(Line, Option<Marker>)> = Vec::new();
    let mut run_prev: Option<BBox> = None;
    let mut run_indent = 0.0f32;
    for line in lines(items) {
        let probe = if hints.lists { probe_marker(&line) } else { None };
        match probe {
            Some(marker) => {
                if let Some(prev) = run_prev
                    && prev.y0 - line.bbox.y1 > 1.5 * line_height(&line)
                {
                    flush_run(&mut run, &mut pieces, roles, tagged, median);
                }
                run_indent = marker.indent_x;
                run_prev = Some(line.bbox);
                run.push((line, Some(marker)));
            }
            None => {
                let continues = run_prev.is_some_and(|prev| {
                    let gap = prev.y0 - line.bbox.y1;
                    line.bbox.x0 > run_indent + INDENT_TOL
                        && gap <= 1.5 * line_height(&line)
                        && gap >= -line_height(&line)
                });
                if continues {
                    run_prev = Some(line.bbox);
                    run.push((line, None));
                } else {
                    flush_run(&mut run, &mut pieces, roles, tagged, median);
                    run_prev = None;
                    merge_line(&mut pieces, line, roles, tagged, median);
                }
            }
        }
    }
    flush_run(&mut run, &mut pieces, roles, tagged, median);
    pieces
}

/// Lay out one page's items into pieces in reading order. `tagged` tells
/// whether the document carries a structure tree at all; untagged pages get
/// the font-size heading heuristic. `hints` gate list detection; `tables`
/// carries this page's tagged tables and drawn rules for table detection.
pub(crate) fn layout(
    items: Vec<TextItem>,
    roles: &Roles,
    tagged: bool,
    hints: &crate::DoclangHints,
    tables: &super::tables::TableCtx,
) -> Vec<Piece> {
    let median = median_font(&items);
    let mut textish: Vec<TextItem> = Vec::new();
    let mut initial_pieces: Vec<Piece> = Vec::new();
    for item in items {
        match &item.item_type {
            ItemType::Image => {
                let name = item
                    .text
                    .strip_prefix("[Image: ")
                    .and_then(|s| s.strip_suffix(']'))
                    .unwrap_or("")
                    .to_string();
                initial_pieces.push(Piece::Picture { item, name, full_page: false });
            }
            ItemType::FormField => initial_pieces.push(Piece::Field(item)),
            ItemType::Link(_) => {}
            ItemType::Text => textish.push(item),
        }
    }
    if hints.tables {
        for block in super::tables::detect(&mut textish, tables) {
            initial_pieces.push(Piece::Table(block));
        }
    }

    let v_seps = {
        let rules_seps = detect_vertical_rules(tables.rules, &textish, &initial_pieces);
        if !rules_seps.is_empty() { rules_seps } else { detect_whitespace_gutters(&textish) }
    };

    if v_seps.is_empty() {
        let mut pieces = initial_pieces;
        let mut text_pieces = layout_text_stream(textish, roles, tagged, hints, median);
        pieces.append(&mut text_pieces);
        sort_pieces(&mut pieces);
        return pieces;
    }

    banded_layout(textish, initial_pieces, v_seps[0].x, roles, tagged, hints, median)
}

/// Tolerance around the column gutter when deciding whether a box crosses it.
const GUTTER_TOL: f32 = 5.0;

/// A full-width element separating columnar bands: a text line crossing the
/// gutter, or a non-text piece (table, picture, field) spanning it.
enum WideUnit {
    Text { y0: f32, y1: f32, items: Vec<TextItem> },
    Piece { y0: f32, y1: f32, piece: Piece },
}

impl WideUnit {
    fn center_y(&self) -> f32 {
        match self {
            WideUnit::Text { y0, y1, .. } | WideUnit::Piece { y0, y1, .. } => (y0 + y1) * 0.5,
        }
    }
}

/// True when a box spans the gutter or covers most of the text width —
/// either way it reads as a full-width band separator, not column content.
fn crosses_gutter(b: BBox, split_x: f32, content_w: f32) -> bool {
    (b.x0 < split_x - GUTTER_TOL && b.x1 > split_x + GUTTER_TOL)
        || (content_w > 0.0 && b.x1 - b.x0 > 0.75 * content_w)
}

/// Maximum horizontal gap, in points, between the left and right runs of a
/// line for it to still count as one continuous full-width text. Column
/// gutters are wider than a word space, so a two-column row keeps a clean
/// gap at the gutter while a heading flowing across it does not.
const WIDE_LINE_MAX_GAP: f32 = 6.0;

/// True when a line reads as full-width content rather than a pair of
/// column fragments sharing a baseline. `lines()` merges items on the same
/// baseline across the gutter, so the line box alone always spans the page:
/// the test looks at where the ink actually is.
fn line_is_wide(line: &Line, split_x: f32, content_w: f32) -> bool {
    let straddles = line
        .items
        .iter()
        .any(|it| it.x < split_x - GUTTER_TOL && it.x + it.width > split_x + GUTTER_TOL);
    if straddles {
        return true;
    }
    let mut left_max = f32::MIN;
    let mut right_min = f32::MAX;
    let mut has_left = false;
    let mut has_right = false;
    for it in &line.items {
        if it.x + it.width * 0.5 <= split_x {
            has_left = true;
            left_max = left_max.max(it.x + it.width);
        } else {
            has_right = true;
            right_min = right_min.min(it.x);
        }
    }
    has_left
        && has_right
        && right_min - left_max < WIDE_LINE_MAX_GAP
        && line.bbox.x1 - line.bbox.x0 > 0.5 * content_w
}

fn sort_pieces(pieces: &mut [Piece]) {
    pieces.sort_by(|a, b| {
        let (a, b) = (a.bbox(), b.bbox());
        b.y1.partial_cmp(&a.y1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.x0.partial_cmp(&b.x0).unwrap_or(std::cmp::Ordering::Equal))
    });
}

fn flush_wide_text(
    pending: &mut Vec<TextItem>,
    out: &mut Vec<Piece>,
    roles: &Roles,
    tagged: bool,
    hints: &crate::DoclangHints,
    median: f32,
) {
    if pending.is_empty() {
        return;
    }
    let mut pieces = layout_text_stream(std::mem::take(pending), roles, tagged, hints, median);
    sort_pieces(&mut pieces);
    out.append(&mut pieces);
}

/// Emit one columnar band: when both sides of the gutter carry content the
/// band reads left-then-right (right-then-left for RTL); otherwise it is a
/// full-width section and keeps plain top-down order.
#[allow(clippy::too_many_arguments)]
fn emit_band(
    items: Vec<TextItem>,
    pieces: Vec<Piece>,
    split_x: f32,
    is_rtl: bool,
    roles: &Roles,
    tagged: bool,
    hints: &crate::DoclangHints,
    median: f32,
    out: &mut Vec<Piece>,
) {
    if items.is_empty() && pieces.is_empty() {
        return;
    }

    let side_of = |x0: f32, x1: f32| -> usize {
        if x1 <= split_x + GUTTER_TOL {
            0
        } else if x0 >= split_x - GUTTER_TOL {
            1
        } else {
            usize::from((x0 + x1) * 0.5 > split_x)
        }
    };

    let mut sides: [Vec<TextItem>; 2] = [Vec::new(), Vec::new()];
    let mut side_pieces: [Vec<Piece>; 2] = [Vec::new(), Vec::new()];
    for it in items {
        sides[side_of(it.x, it.x + it.width)].push(it);
    }
    for piece in pieces {
        let b = piece.bbox();
        side_pieces[side_of(b.x0, b.x1)].push(piece);
    }

    let has_left = !sides[0].is_empty() || !side_pieces[0].is_empty();
    let has_right = !sides[1].is_empty() || !side_pieces[1].is_empty();
    let two_sided = has_left && has_right;

    if !two_sided {
        let mut all_items = std::mem::take(&mut sides[0]);
        all_items.append(&mut sides[1]);
        let mut all = layout_text_stream(all_items, roles, tagged, hints, median);
        all.append(&mut side_pieces[0]);
        all.append(&mut side_pieces[1]);
        sort_pieces(&mut all);
        out.append(&mut all);
        return;
    }

    let mut streams: [Vec<Piece>; 2] = [Vec::new(), Vec::new()];
    for side in 0..2 {
        let mut stream =
            layout_text_stream(std::mem::take(&mut sides[side]), roles, tagged, hints, median);
        stream.append(&mut side_pieces[side]);
        sort_pieces(&mut stream);
        streams[side] = stream;
    }
    if is_rtl {
        out.append(&mut streams[1]);
        out.append(&mut streams[0]);
    } else {
        out.append(&mut streams[0]);
        out.append(&mut streams[1]);
    }
}

/// Lay out a page that has a vertical column gutter.
///
/// The page is split into three vertical zones: above and below the region
/// where both columns carry content (single-stream, top-down) and the column
/// region itself. Inside the column region, full-width lines and pieces act
/// as band separators emitted at their true vertical position; each gap
/// between separators is a band that is split left/right only when it
/// actually carries content on both sides of the gutter.
#[allow(clippy::too_many_arguments)]
fn banded_layout(
    textish: Vec<TextItem>,
    initial_pieces: Vec<Piece>,
    split_x: f32,
    roles: &Roles,
    tagged: bool,
    hints: &crate::DoclangHints,
    median: f32,
) -> Vec<Piece> {
    let mut min_x = f32::MAX;
    let mut max_x = f32::MIN;
    for it in &textish {
        min_x = min_x.min(it.x);
        max_x = max_x.max(it.x + it.width);
    }
    let content_w = max_x - min_x;

    // Group into lines once, flag the full-width ones, and measure the
    // vertical overlap of the two column sides from the columnar lines.
    let page_lines = lines(textish);
    let classified: Vec<(bool, Line)> = page_lines
        .into_iter()
        .map(|line| (line_is_wide(&line, split_x, content_w), line))
        .collect();

    let mut left_lo = f32::MAX;
    let mut left_hi = f32::MIN;
    let mut right_lo = f32::MAX;
    let mut right_hi = f32::MIN;
    for (wide, line) in &classified {
        if *wide {
            continue;
        }
        for it in &line.items {
            let (lo, hi) = if it.x + it.width * 0.5 <= split_x {
                (&mut left_lo, &mut left_hi)
            } else {
                (&mut right_lo, &mut right_hi)
            };
            *lo = lo.min(it.y);
            *hi = hi.max(it.y + it.height);
        }
    }
    // The column region is where both sides vertically overlap.
    let col_y0 = left_lo.max(right_lo);
    let col_y1 = left_hi.min(right_hi);

    let mut units: Vec<WideUnit> = Vec::new();
    let mut band_items: Vec<TextItem> = Vec::new();
    let mut top_items: Vec<TextItem> = Vec::new();
    let mut bottom_items: Vec<TextItem> = Vec::new();

    let columnar = col_y1 > col_y0;
    let zone_of = |y0: f32, y1: f32| -> u8 {
        if !columnar {
            return 1;
        }
        let mid = (y0 + y1) * 0.5;
        if mid > col_y1 {
            0
        } else if mid < col_y0 {
            2
        } else {
            1
        }
    };

    for (wide, line) in classified {
        match (zone_of(line.bbox.y0, line.bbox.y1), wide) {
            (0, _) => top_items.extend(line.items),
            (2, _) => bottom_items.extend(line.items),
            (1, true) => {
                units.push(WideUnit::Text { y0: line.bbox.y0, y1: line.bbox.y1, items: line.items })
            }
            (1, false) => band_items.extend(line.items),
            _ => unreachable!(),
        }
    }

    let mut top_pieces: Vec<Piece> = Vec::new();
    let mut bottom_pieces: Vec<Piece> = Vec::new();
    let mut pending_pieces: Vec<(f32, Piece)> = Vec::new();
    for piece in initial_pieces {
        let b = piece.bbox();
        match (zone_of(b.y0, b.y1), crosses_gutter(b, split_x, content_w)) {
            (0, _) => top_pieces.push(piece),
            (2, _) => bottom_pieces.push(piece),
            (1, true) => units.push(WideUnit::Piece { y0: b.y0, y1: b.y1, piece }),
            (1, false) => pending_pieces.push(((b.y0 + b.y1) * 0.5, piece)),
            _ => unreachable!(),
        }
    }

    // PDF y grows upward: sort separators top-down.
    units.sort_by(|a, b| {
        b.center_y().partial_cmp(&a.center_y()).unwrap_or(std::cmp::Ordering::Equal)
    });
    let centers: Vec<f32> = units.iter().map(WideUnit::center_y).collect();
    let band_index =
        |mid_y: f32| -> usize { centers.iter().position(|&c| mid_y > c).unwrap_or(centers.len()) };

    let mut bands: Vec<(Vec<TextItem>, Vec<Piece>)> =
        (0..=units.len()).map(|_| (Vec::new(), Vec::new())).collect();
    for it in band_items {
        let mid_y = it.y + it.height * 0.5;
        bands[band_index(mid_y)].0.push(it);
    }
    for (mid_y, piece) in pending_pieces {
        bands[band_index(mid_y)].1.push(piece);
    }

    let is_rtl = {
        let mut rtl = 0;
        let mut ltr = 0;
        for it in bands.iter().flat_map(|(items, _)| items) {
            for ch in it.text.chars() {
                if ('\u{0600}'..='\u{06FF}').contains(&ch)
                    || ('\u{0590}'..='\u{05FF}').contains(&ch)
                {
                    rtl += 1;
                } else if ch.is_alphabetic() {
                    ltr += 1;
                }
            }
        }
        rtl > ltr
    };

    let mut out: Vec<Piece> = Vec::new();

    // Above the column region: plain top-down stream.
    let mut top_out = layout_text_stream(top_items, roles, tagged, hints, median);
    top_out.append(&mut top_pieces);
    sort_pieces(&mut top_out);
    out.append(&mut top_out);

    // Column region: bands separated by full-width units.
    let mut middle: Vec<Piece> = Vec::new();
    let mut pending_text: Vec<TextItem> = Vec::new();
    let band_empty = |band: &(Vec<TextItem>, Vec<Piece>)| band.0.is_empty() && band.1.is_empty();

    for (i, unit) in units.into_iter().enumerate() {
        if !band_empty(&bands[i]) {
            flush_wide_text(&mut pending_text, &mut middle, roles, tagged, hints, median);
            let (items, pieces) = std::mem::take(&mut bands[i]);
            emit_band(items, pieces, split_x, is_rtl, roles, tagged, hints, median, &mut middle);
        }
        match unit {
            WideUnit::Text { items, .. } => pending_text.extend(items),
            WideUnit::Piece { piece, .. } => {
                flush_wide_text(&mut pending_text, &mut middle, roles, tagged, hints, median);
                middle.push(piece);
            }
        }
    }
    let last_band = bands.len() - 1;
    if !band_empty(&bands[last_band]) {
        flush_wide_text(&mut pending_text, &mut middle, roles, tagged, hints, median);
        let (items, pieces) = std::mem::take(&mut bands[last_band]);
        emit_band(items, pieces, split_x, is_rtl, roles, tagged, hints, median, &mut middle);
    }
    flush_wide_text(&mut pending_text, &mut middle, roles, tagged, hints, median);
    out.append(&mut middle);

    // Below the column region: plain top-down stream.
    let mut bottom_out = layout_text_stream(bottom_items, roles, tagged, hints, median);
    bottom_out.append(&mut bottom_pieces);
    sort_pieces(&mut bottom_out);
    out.append(&mut bottom_out);

    out
}

/// Group items into lines by baseline proximity, each line sorted
/// left-to-right, lines produced top-down.
fn lines(mut items: Vec<TextItem>) -> Vec<Line> {
    items.sort_by(|a, b| {
        b.y.partial_cmp(&a.y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
    });
    let mut lines: Vec<Line> = Vec::new();
    for item in items {
        let bbox = BBox::of(&item);
        let fits = lines.last_mut().is_some_and(|line| {
            let base = line.items.first().map(|i| i.y).unwrap_or(item.y);
            (item.y - base).abs() <= 0.5 * item.height.max(line_height(line)).max(1.0)
        });
        if fits {
            let line = lines.last_mut().unwrap();
            line.bbox.union(bbox);
            line.items.push(item);
        } else {
            lines.push(Line { items: vec![item], bbox });
        }
    }
    for line in &mut lines {
        line.items.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal));
    }
    lines
}

fn line_height(line: &Line) -> f32 {
    line.items.iter().map(|i| i.height).fold(0.0_f32, f32::max)
}

/// Merge a line into the trailing text block when it reads as a
/// continuation, else start a new piece.
fn merge_line(pieces: &mut Vec<Piece>, line: Line, roles: &Roles, tagged: bool, median: f32) {
    let cls = classify(&line.items, roles, tagged, median);
    if let Some(Piece::Text(block)) = pieces.last_mut() {
        let gap = block.bbox.y0 - line.bbox.y1;
        // Furniture merges only with furniture — ordinary content must
        // never land inside an Artifact block's `<layer value="furniture"/>`.
        let same_kind = block.level == cls.level
            && block.footnote == cls.footnote
            && block.furniture == cls.furniture;
        // A continuation sits directly below the block and shares its
        // column; overlapping or side-by-side lines (multi-column text,
        // captions) start a new piece instead.
        let overlapping_x = line.bbox.x0 < block.bbox.x1 && line.bbox.x1 > block.bbox.x0;
        if same_kind && gap > 0.0 && gap <= 1.5 * line_height(&line) && overlapping_x {
            block.bbox.union(line.bbox);
            block.items.extend(line.items);
            return;
        }
    }
    pieces.push(Piece::Text(TextBlock {
        items: line.items,
        level: cls.level,
        footnote: cls.footnote,
        furniture: cls.furniture,
        bbox: line.bbox,
    }));
}

struct Classified {
    level: Option<u8>,
    footnote: bool,
    furniture: bool,
}

/// Semantic kind for a line: structure-tree roles win; when the document
/// is untagged a font-size heuristic catches display headings.
fn classify(items: &[TextItem], roles: &Roles, tagged: bool, median: f32) -> Classified {
    let mut level = None;
    let mut footnote = false;
    let mut furniture = false;
    for item in items {
        let Some(role) = item.mcid.and_then(|m| roles.get(&(item.page, m))) else {
            continue;
        };
        match role.as_str() {
            "Title" => level = Some(1),
            r if r.starts_with('H') => {
                if let Ok(n) = r[1..].parse::<u8>() {
                    let n = n.clamp(1, 6);
                    level = Some(level.map_or(n, |l: u8| l.min(n)));
                }
            }
            "Note" => footnote = true,
            "Artifact" => furniture = true,
            _ => {}
        }
    }
    if level.is_none() && !footnote && !furniture && !tagged {
        level = heuristic_heading(items, median);
    }
    Classified { level, footnote, furniture }
}

/// Untagged-document fallback: a line set markedly larger than the page's
/// median text is probably a heading.
fn heuristic_heading(items: &[TextItem], median: f32) -> Option<u8> {
    let size = items.iter().map(|i| i.font_size).fold(0.0_f32, f32::max);
    let ratio = size / median.max(1.0);
    if ratio >= 1.8 {
        Some(1)
    } else if ratio >= 1.4 {
        Some(2)
    } else {
        None
    }
}

/// Median font size of real text items on a page (heading heuristic base).
fn median_font(items: &[TextItem]) -> f32 {
    let mut sizes: Vec<f32> = items
        .iter()
        .filter(|i| i.font_size > 0.5 && matches!(i.item_type, ItemType::Text))
        .map(|i| i.font_size)
        .collect();
    if sizes.is_empty() {
        return 12.0;
    }
    sizes.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    sizes[sizes.len() / 2]
}

// ---- List detection -----------------------------------------------------

/// Indent tolerance assigning a marker to a nesting level (points).
const INDENT_TOL: f32 = 3.0;

/// Unambiguous bullet glyphs.
const BULLETS: &[char] = &['•', '◦', '▪', '▫', '‣', '·', '∙', '●', '○', '□', '■'];

/// ASCII/dash glyphs that count as bullets only when space-separated —
/// they are too common mid-word otherwise.
const SOFT_BULLETS: &[char] = &['-', '–', '—', '*'];

/// Marker flavor: bulleted or counted.
#[derive(Clone, Copy, PartialEq)]
enum ListKind {
    Bullet,
    Ordered,
}

/// A line's leading list marker and the items after it.
struct Marker {
    kind: ListKind,
    /// Ordering candidates: `i` counts as both alpha 9 and roman 1; the
    /// sequence check keeps whichever fits the run.
    ordinals: Vec<u32>,
    /// The marker as printed (`•`, `1.`, `a)`).
    text: String,
    /// Marker box (estimated for markers fused into the body item).
    bbox: BBox,
    /// The marker's left edge; the indent-level key.
    indent_x: f32,
    /// The line's items with the marker split off.
    body: Vec<TextItem>,
}

/// The marker at a line's start, if the first item is or begins with one.
fn probe_marker(line: &Line) -> Option<Marker> {
    let first = line.items.first()?;
    let text = first.text.trim_start();
    if text.is_empty() {
        return None;
    }
    // Standalone marker: the whole first item is the marker glyph.
    if let Some((kind, ordinals)) = classify_marker(text) {
        let body = if line.items.len() > 1 { line.items[1..].to_vec() } else { Vec::new() };
        return Some(Marker {
            kind,
            ordinals,
            text: text.to_string(),
            bbox: BBox::of(first),
            indent_x: first.x,
            body,
        });
    }
    // Fused marker: the marker is a prefix of the item (`1.First`).
    let (marker_len, kind, ordinals) = marker_prefix(text)?;
    let marker = &text[..marker_len];
    // No measurement of the marker's drawn width; estimate from glyphs.
    let est_w = (marker.chars().count() as f32 * first.font_size.max(1.0) * 0.55).min(first.width);
    let mut body_item = first.clone();
    body_item.text = text[marker_len..].trim_start().to_string();
    let mut body = vec![body_item];
    body.extend(line.items[1..].iter().cloned());
    Some(Marker {
        kind,
        ordinals,
        text: marker.to_string(),
        bbox: BBox { x0: first.x, y0: first.y, x1: first.x + est_w, y1: first.y + first.height },
        indent_x: first.x,
        body,
    })
}

/// The marker a whole-item text spells (`•`, `1.`, `(a)`), if any.
fn classify_marker(text: &str) -> Option<(ListKind, Vec<u32>)> {
    if text.chars().count() == 1 {
        let c = text.chars().next()?;
        if BULLETS.contains(&c) || SOFT_BULLETS.contains(&c) {
            return Some((ListKind::Bullet, Vec::new()));
        }
    }
    ordered_token(text).map(|o| (ListKind::Ordered, o))
}

/// The marker prefix inside a fused item (`1.First` → `1.` + `First`).
/// Returns the marker's byte length, kind, and ordinal candidates.
fn marker_prefix(text: &str) -> Option<(usize, ListKind, Vec<u32>)> {
    let c = text.chars().next()?;
    if BULLETS.contains(&c)
        || (SOFT_BULLETS.contains(&c) && text[c.len_utf8()..].starts_with(char::is_whitespace))
    {
        return Some((c.len_utf8(), ListKind::Bullet, Vec::new()));
    }
    // Parenthesized ordered markers fused to their text: `(iv)Next`.
    if c == '(' {
        let close = text.find(')')?;
        let rest = &text[close + 1..];
        return if rest.is_empty() {
            None
        } else {
            ordered_token(&text[..=close]).map(|o| (close + 1, ListKind::Ordered, o))
        };
    }
    let token_len: usize =
        text.chars().take_while(|c| c.is_ascii_alphanumeric()).map(char::len_utf8).sum();
    if token_len == 0 {
        return None;
    }
    let term = text[token_len..].chars().next()?;
    if term != '.' && term != ')' {
        return None;
    }
    let end = token_len + term.len_utf8();
    let rest = &text[end..];
    // `1.5` decimals and version strings are not markers; an empty tail
    // means the item is a standalone marker (handled above).
    if rest.is_empty() || rest.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        return None;
    }
    ordered_token(&text[..end]).map(|o| (end, ListKind::Ordered, o))
}

/// Ordinal candidates for a whole-token ordered marker (`1.`, `a)`, `(iv)`).
fn ordered_token(text: &str) -> Option<Vec<u32>> {
    let inner = text
        .strip_prefix('(')
        .and_then(|t| t.strip_suffix(')'))
        .or_else(|| text.strip_suffix('.'))
        .or_else(|| text.strip_suffix(')'))?;
    if inner.is_empty() {
        return None;
    }
    if inner.chars().all(|c| c.is_ascii_digit()) {
        return inner.parse::<u32>().ok().filter(|n| (1..=9_999).contains(n)).map(|n| vec![n]);
    }
    if inner.chars().count() == 1 {
        let c = inner.chars().next()?.to_ascii_lowercase();
        if !c.is_ascii_lowercase() {
            return None;
        }
        let alpha = c as u32 - 'a' as u32 + 1;
        return Some(match roman(&inner.to_ascii_lowercase()) {
            Some(r) if r != alpha => vec![alpha, r],
            _ => vec![alpha],
        });
    }
    roman(&inner.to_ascii_lowercase()).map(|r| vec![r])
}

/// Decode a roman numeral; `None` for non-roman letters.
fn roman(text: &str) -> Option<u32> {
    let mut total = 0u32;
    let mut prev = 0u32;
    for c in text.chars() {
        let v = match c {
            'i' => 1,
            'v' => 5,
            'x' => 10,
            'l' => 50,
            'c' => 100,
            'd' => 500,
            'm' => 1000,
            _ => return None,
        };
        // Subtractive notation: a smaller value before a larger subtracts.
        total = total.saturating_add(v).saturating_sub(if v > prev { 2 * prev } else { 0 });
        prev = v;
    }
    (1..=3999).contains(&total).then_some(total)
}

/// Marker-style family for sequence validation: decimal, alpha, and roman
/// counts restart independently but may resume across other styles.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum OrdinalFamily {
    Decimal,
    Alpha,
    Roman,
}

/// The family an ordered marker's token belongs to.
fn ordinal_family(text: &str) -> OrdinalFamily {
    let inner = if let Some(t) = text.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
        t
    } else {
        text.strip_suffix('.').or_else(|| text.strip_suffix(')')).unwrap_or(text)
    };
    if inner.chars().all(|c| c.is_ascii_digit()) {
        OrdinalFamily::Decimal
    } else if inner.chars().count() == 1 {
        OrdinalFamily::Alpha
    } else {
        OrdinalFamily::Roman
    }
}

/// A run reads as a list when ≥2 markers share its shallowest indent and
/// its ordered markers count plausibly: each family's ordinals may
/// continue (`n+1`), repeat, or restart — but never skip forward.
fn valid_run(run: &[(Line, Option<Marker>)]) -> bool {
    let Some(min_indent) =
        run.iter().filter_map(|(_, p)| p.as_ref()).map(|m| m.indent_x).reduce(f32::min)
    else {
        return false;
    };
    let top: Vec<&Marker> = run
        .iter()
        .filter_map(|(_, p)| p.as_ref())
        .filter(|m| (m.indent_x - min_indent).abs() <= INDENT_TOL)
        .collect();
    if top.len() < 2 {
        return false;
    }
    // Ambiguous markers keep every plausible ordinal (`(i)` is alpha 9
    // and roman 1); committing to one — e.g. the minimum — would break
    // alpha runs like `(i) (j) (k)` and roman runs like `(i) (ii)`.
    let mut last: HashMap<OrdinalFamily, Vec<u32>> = HashMap::new();
    for marker in top.iter().filter(|m| m.kind == ListKind::Ordered) {
        let family = ordinal_family(&marker.text);
        let reached: Vec<u32> = match last.get(&family) {
            None => marker.ordinals.clone(),
            Some(prevs) => marker
                .ordinals
                .iter()
                .copied()
                .filter(|n| prevs.iter().any(|p| *n <= p + 1))
                .collect(),
        };
        if reached.is_empty() {
            return false;
        }
        last.insert(family, reached);
    }
    true
}

/// A list block under construction at one indent level.
struct OpenLevel {
    indent_x: f32,
    kind: ListKind,
    block: ListBlock,
}

impl OpenLevel {
    fn new(marker: Marker) -> OpenLevel {
        let bbox = marker.bbox;
        OpenLevel {
            indent_x: marker.indent_x,
            kind: marker.kind,
            block: ListBlock {
                ordered: marker.kind == ListKind::Ordered,
                items: vec![item_of(marker)],
                bbox,
            },
        }
    }
}

fn item_of(marker: Marker) -> ListItem {
    ListItem {
        marker: marker.text,
        marker_bbox: marker.bbox,
        body: marker.body,
        nested: Vec::new(),
    }
}

/// Close the deepest open level: attach it to its parent item, or emit it
/// as a top-level `<list>` piece.
fn close_level(stack: &mut Vec<OpenLevel>, pieces: &mut Vec<Piece>) {
    let Some(top) = stack.pop() else { return };
    match stack.last_mut() {
        Some(parent) => {
            parent.block.bbox.union(top.block.bbox);
            if let Some(item) = parent.block.items.last_mut() {
                item.nested.push(top.block);
            }
        }
        None => pieces.push(Piece::List(top.block)),
    }
}

/// Close a list run: validate it, then emit `<list>` pieces or fall back
/// to paragraph blocks.
fn flush_run(
    run: &mut Vec<(Line, Option<Marker>)>,
    pieces: &mut Vec<Piece>,
    roles: &Roles,
    tagged: bool,
    median: f32,
) {
    if run.is_empty() {
        return;
    }
    if valid_run(run) {
        emit_list_pieces(std::mem::take(run), pieces);
    } else {
        for (line, _) in run.drain(..) {
            merge_line(pieces, line, roles, tagged, median);
        }
    }
}

/// Emit a validated run as `<list>` pieces: same-indent markers extend the
/// open list, deeper indents nest under the current item, shallower ones
/// close levels, and a marker-kind change at a level splits the list.
fn emit_list_pieces(run: Vec<(Line, Option<Marker>)>, pieces: &mut Vec<Piece>) {
    // stack[0] is the top-level block; deeper entries nest into the item
    // above them when closed.
    let mut stack: Vec<OpenLevel> = Vec::new();
    for (line, probe) in run {
        match probe {
            None => {
                if let Some(item) = stack.last_mut().and_then(|l| l.block.items.last_mut()) {
                    item.body.extend(line.items);
                }
            }
            Some(marker) => {
                let indent = marker.indent_x;
                match stack.iter().position(|l| (l.indent_x - indent).abs() <= INDENT_TOL) {
                    Some(lvl) => {
                        while stack.len() > lvl + 1 {
                            close_level(&mut stack, pieces);
                        }
                        if stack[lvl].kind == marker.kind {
                            stack[lvl].block.items.push(item_of(marker));
                        } else {
                            // Same indent, new marker style → adjacent list.
                            close_level(&mut stack, pieces);
                            stack.push(OpenLevel::new(marker));
                        }
                    }
                    None => {
                        // A dedent past the root ends the run's list.
                        if stack.first().is_some_and(|root| indent < root.indent_x - INDENT_TOL) {
                            while !stack.is_empty() {
                                close_level(&mut stack, pieces);
                            }
                        }
                        stack.push(OpenLevel::new(marker));
                    }
                }
            }
        }
        if let Some(top) = stack.last_mut() {
            top.block.bbox.union(line.bbox);
        }
    }
    while !stack.is_empty() {
        close_level(&mut stack, pieces);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(text: &str, x: f32, y: f32) -> TextItem {
        TextItem {
            text: text.to_string(),
            x,
            y,
            width: text.len() as f32 * 6.0,
            height: 12.0,
            rotation: 0.0,
            advance_known: true,
            font: "F1".into(),
            font_tag: "F1".into(),
            legacy_symbol_rewrite: false,
            font_size: 12.0,
            page: 1,
            is_bold: false,
            is_italic: false,
            font_weight: None,
            bold_source: None,
            fixed_pitch: None,
            fill_color: None,
            stroke_color: None,
            render_mode: None,
            is_underline: false,
            is_strikeout: false,
            item_type: ItemType::Text,
            mcid: None,
            baseline_shift: 0.0,
        }
    }

    /// One (text, x) per line, 14pt apart, top-down.
    fn lay(lines: &[(&str, f32)]) -> Vec<Piece> {
        let items: Vec<TextItem> = lines
            .iter()
            .enumerate()
            .map(|(i, (t, x))| item(t, *x, 700.0 - i as f32 * 14.0))
            .collect();
        let tables = crate::render::doclang::tables::TableCtx {
            tagged: &[],
            rules: &[],
            ruled: false,
            page: 1,
        };
        layout(items, &Roles::new(), false, &crate::DoclangHints::default(), &tables)
    }

    fn first_list(pieces: &[Piece]) -> &ListBlock {
        pieces
            .iter()
            .find_map(|p| match p {
                Piece::List(l) => Some(l),
                _ => None,
            })
            .expect("no list piece")
    }

    #[test]
    fn ordered_markers_build_a_list() {
        let pieces = lay(&[("1.First", 50.0), ("2.Second", 50.0), ("3.Third", 50.0)]);
        let list = first_list(&pieces);
        assert!(list.ordered);
        assert_eq!(list.items.len(), 3);
        assert_eq!(list.items[0].marker, "1.");
        assert_eq!(list.items[2].body[0].text, "Third");
    }

    #[test]
    fn bullets_build_an_unordered_list() {
        let pieces = lay(&[("•One", 50.0), ("•Two", 50.0)]);
        let list = first_list(&pieces);
        assert!(!list.ordered);
        assert_eq!(list.items[0].marker, "•");
    }

    #[test]
    fn deeper_indent_nests_under_the_item() {
        let pieces = lay(&[
            ("•Outer one", 50.0),
            ("◦Inner one", 80.0),
            ("◦Inner two", 80.0),
            ("•Outer two", 50.0),
        ]);
        let list = first_list(&pieces);
        assert_eq!(list.items.len(), 2);
        let nested = &list.items[0].nested;
        assert_eq!(nested.len(), 1);
        assert_eq!(nested[0].items.len(), 2);
    }

    #[test]
    fn two_columns_with_vertical_rule_preserve_reading_order() {
        let items = vec![
            item("Main Title", 50.0, 750.0),
            item("Left line 1", 50.0, 700.0),
            item("Left line 2", 50.0, 680.0),
            item("Right line 1", 300.0, 700.0),
            item("Right line 2", 300.0, 680.0),
        ];
        let vrule = crate::render::doclang::tables::Rule {
            vertical: true,
            pos: 200.0,
            lo: 650.0,
            hi: 720.0,
        };
        let rules = vec![vrule];
        let tables = crate::render::doclang::tables::TableCtx {
            tagged: &[],
            rules: &rules,
            ruled: true,
            page: 1,
        };
        let pieces = layout(items, &Roles::new(), false, &crate::DoclangHints::default(), &tables);

        let texts: Vec<String> = pieces
            .iter()
            .filter_map(|p| match p {
                Piece::Text(b) => {
                    Some(b.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>().join(" "))
                }
                _ => None,
            })
            .collect();

        // Must read Title -> Left column -> Right column
        assert_eq!(texts.len(), 3, "expected 3 distinct blocks, got {texts:?}");
        assert!(texts[0].contains("Main Title"), "first must be title, got {:?}", texts[0]);
        assert!(
            texts[1].contains("Left line 1") && texts[1].contains("Left line 2"),
            "second must be left column, got {:?}",
            texts[1]
        );
        assert!(
            !texts[1].contains("Right"),
            "left column must not contain right column text, got {:?}",
            texts[1]
        );
        assert!(
            texts[2].contains("Right line 1") && texts[2].contains("Right line 2"),
            "third must be right column, got {:?}",
            texts[2]
        );
        assert!(
            !texts[2].contains("Left"),
            "right column must not contain left column text, got {:?}",
            texts[2]
        );
    }

    #[test]
    fn two_columns_with_gutter_preserve_reading_order() {
        let items = vec![
            item("Header across top", 50.0, 750.0),
            item("Col A line 1", 50.0, 700.0),
            item("Col A line 2", 50.0, 680.0),
            item("Col B line 1", 320.0, 700.0),
            item("Col B line 2", 320.0, 680.0),
        ];
        let rules = Vec::new();
        let tables = crate::render::doclang::tables::TableCtx {
            tagged: &[],
            rules: &rules,
            ruled: false,
            page: 1,
        };
        let pieces = layout(items, &Roles::new(), false, &crate::DoclangHints::default(), &tables);

        let texts: Vec<String> = pieces
            .iter()
            .filter_map(|p| match p {
                Piece::Text(b) => {
                    Some(b.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>().join(" "))
                }
                _ => None,
            })
            .collect();

        assert_eq!(texts.len(), 3, "expected 3 distinct blocks, got {texts:?}");
        assert!(texts[0].contains("Header"), "first must be header, got {:?}", texts[0]);
        assert!(texts[1].contains("Col A line 1"), "second must be column A, got {:?}", texts[1]);
        assert!(
            !texts[1].contains("Col B"),
            "column A must not contain column B text, got {:?}",
            texts[1]
        );
        assert!(texts[2].contains("Col B line 1"), "third must be column B, got {:?}", texts[2]);
    }

    #[test]
    fn a_paragraph_between_markers_splits_lists() {
        let pieces = lay(&[
            ("1.One", 50.0),
            ("2.Two", 50.0),
            ("Plain paragraph.", 50.0),
            ("3.Three", 50.0),
            ("4.Four", 50.0),
        ]);
        let lists = pieces.iter().filter(|p| matches!(p, Piece::List(_))).count();
        assert_eq!(lists, 2);
    }

    #[test]
    fn parenthesized_alpha_run_starting_at_i_stays_a_list() {
        // `(i)` is both alpha 9 and roman 1; the run must keep the
        // alpha reading so `(j) (k)` continue it.
        let pieces = lay(&[("(i)ninth", 50.0), ("(j)tenth", 50.0), ("(k)eleventh", 50.0)]);
        let list = first_list(&pieces);
        assert_eq!(list.items.len(), 3);
        assert_eq!(list.items[0].marker, "(i)");
    }

    #[test]
    fn a_lone_marker_stays_text() {
        let pieces = lay(&[("Regular text.", 50.0), ("1.Only line", 50.0), ("More text.", 50.0)]);
        assert!(pieces.iter().all(|p| !matches!(p, Piece::List(_))));
    }

    #[test]
    fn decimal_numbers_are_not_markers() {
        let pieces = lay(&[("Version 1.5 shipped", 50.0), ("then 1.6 followed", 50.0)]);
        assert!(pieces.iter().all(|p| !matches!(p, Piece::List(_))));
    }

    #[test]
    fn marker_styles_split_into_adjacent_lists() {
        let pieces =
            lay(&[("1.One", 50.0), ("2.Two", 50.0), ("•Bullet a", 50.0), ("•Bullet b", 50.0)]);
        let lists = pieces.iter().filter(|p| matches!(p, Piece::List(_))).count();
        assert_eq!(lists, 2);
    }
}
