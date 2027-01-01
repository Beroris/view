//! Drawing the file browser: the toolbar with its address and filter boxes, the sidebar, and
//! the files as a list or a grid. Everything is drawn from scratch each time something changes,
//! and only the rows in view are touched, so a folder of a hundred thousand files draws as
//! fast as one of ten.
//!
//! What moves is eased here too: the list on its way to where it was scrolled, highlights
//! coming and going, a folder's contents arriving. `paint` says whether anything is still on
//! its way, and is called again next frame if so.

use super::more::{Ctl, KEYS, PAGES, Push, Sheet};
use super::{Browser, Colors, Edit, Fades, Geo, Hit, Item};
use crate::gfx::{Gpu, Texture, rect};
use crate::text::{Align, Text};
use crate::theme::Rgb;
use view_core::field::Field;
use view_core::settings::FilesSort;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::DirectWrite::IDWriteTextLayout;

#[path = "files_sheets.rs"]
mod sheets;

struct Cx<'a> {
    gpu: &'a Gpu,
    text: &'a Text,
    s: f32,
    c: Colors,
}

impl Cx<'_> {
    fn px(&self, dip: f32) -> f32 {
        (dip * self.s).round()
    }

    /// One line of text, middled in `r` and cut short with an ellipsis if it's too long.
    #[allow(clippy::too_many_arguments)]
    fn label(&self, s: &str, r: D2D_RECT_F, size: f32, weight: u32, align: Align, c: Rgb, a: f32) {
        if s.is_empty() || r.right <= r.left {
            return;
        }
        let Some(f) = self.text.format(self.px(size), weight, align, false) else { return };
        let Some(l) = self.text.layout(s, &f, r.right - r.left, r.bottom - r.top) else { return };
        let (_, th) = Text::size(&l);
        self.gpu.text(&l, r.left, (r.top + ((r.bottom - r.top) - th) / 2.0).round(), c.d2d(a));
    }

    fn measure(&self, s: &str, size: f32, weight: u32) -> f32 {
        let Some(f) = self.text.format(self.px(size), weight, Align::Left, false) else { return 0.0 };
        self.text.layout(s, &f, 10_000.0, 100.0).map_or(0.0, |l| Text::size(&l).0)
    }

    /// A symbol from Windows' icon font, middled in `r`.
    fn glyph(&self, g: char, r: D2D_RECT_F, size: f32, c: Rgb, a: f32) {
        let Some(f) = self.text.icons(self.px(size)) else { return };
        let mut buf = [0u8; 4];
        let Some(l) = self.text.layout(g.encode_utf8(&mut buf), &f, r.right - r.left, r.bottom - r.top) else { return };
        let (_, th) = Text::size(&l);
        self.gpu.text(&l, r.left, r.top + ((r.bottom - r.top) - th) / 2.0, c.d2d(a));
    }

    /// A toolbar button: its symbol, lit as far as `lit` when the mouse is on it, faint when it
    /// can't be used.
    fn button(&self, r: D2D_RECT_F, g: char, lit: f32, enabled: bool) {
        if lit > 0.0 && enabled {
            self.gpu.fill_round(r, self.px(6.0), self.c.edge.d2d(self.c.hover * 1.4 * lit));
        }
        self.glyph(g, r, 15.0, self.c.text, if enabled { 0.9 } else { 0.28 });
    }

    fn hairline_h(&self, x: f32, y: f32, w: f32) {
        self.gpu.fill(rect(x, y, w, 1.0), self.c.edge.d2d(self.c.line));
    }

    /// A picture fitted inside `r` without stretching.
    fn picture(&self, t: &Texture, r: D2D_RECT_F, radius: f32, a: f32) {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let k = (w / t.width.max(1) as f32).min(h / t.height.max(1) as f32);
        let (dw, dh) = ((t.width as f32 * k).round(), (t.height as f32 * k).round());
        let dest = rect((r.left + (w - dw) / 2.0).round(), (r.top + (h - dh) / 2.0).round(), dw, dh);
        self.gpu.draw_texture_round(t, dest, radius, a);
    }

    /// A text box's text, selection and caret, scrolled sideways to keep the caret in view.
    /// Returns the layout and where its left edge is, for the mouse.
    fn field(&self, field: &Field, area: D2D_RECT_F, scroll: &mut f32) -> Option<(IDWriteTextLayout, f32)> {
        self.field_sized(field, area, scroll, 13.0, true)
    }

    /// The same at another size, or for a box that isn't the one being typed in, which has no
    /// caret and shows nothing selected.
    fn field_sized(&self, field: &Field, area: D2D_RECT_F, scroll: &mut f32, size: f32, typing: bool) -> Option<(IDWriteTextLayout, f32)> {
        let (room, h) = (area.right - area.left, area.bottom - area.top);
        let f = self.text.format(self.px(size), 400, Align::Left, false)?;
        let layout = self.text.layout(&field.text(), &f, 100_000.0, h)?;
        let (full, th) = Text::size(&layout);
        let at = |units: u32| {
            let (mut x, mut y) = (0.0f32, 0.0f32);
            let mut m = windows::Win32::Graphics::DirectWrite::DWRITE_HIT_TEST_METRICS::default();
            unsafe {
                let _ = layout.HitTestTextPosition(units, false, &mut x, &mut y, &mut m);
            }
            x
        };
        let caret = at(field.units(field.caret));
        let edge = self.px(3.0);
        if caret - *scroll > room - edge {
            *scroll = caret - room + edge;
        }
        if caret - *scroll < 0.0 {
            *scroll = caret;
        }
        *scroll = scroll.clamp(0.0, (full - room + edge).max(0.0));
        let (ox, oy) = (area.left - *scroll, (area.top + (h - th) / 2.0).round());
        self.gpu.clip(area);
        if typing && field.has_selection() {
            let (a, b) = field.range();
            let (x0, x1) = (at(field.units(a)), at(field.units(b)));
            self.gpu.fill(rect(ox + x0, oy, x1 - x0, th), self.c.accent.d2d(if self.c.dark { 0.45 } else { 0.30 }));
        }
        self.gpu.text(&layout, ox, oy, self.c.text.d2d(1.0));
        if typing && !field.has_selection() {
            let ch = self.px(18.0);
            self.gpu.fill(rect((ox + caret).round().min(area.right - self.px(2.0)), area.top + (h - ch) / 2.0, self.px(1.5).max(1.0), ch), self.c.text.d2d(1.0));
        }
        self.gpu.unclip();
        Some((layout, ox))
    }
}

// What each fade is filed under: the mouse on a file, a file being selected, and the sidebar's
// rows showing where the window is. Files go by their place in the folder, not on screen.
const ON_ROW: u64 = 1 << 32;
const SELECTED: u64 = 2 << 32;
const HERE_PLACE: u64 = 3 << 32;
const HERE_DRIVE: u64 = 4 << 32;
const HERE_NETWORK: u64 = 5 << 32;
const TOAST: u64 = 6 << 32;
const HERE_TAB: u64 = 7 << 32;
const HERE_PIN: u64 = 8 << 32;
const OPTION: u64 = 9 << 32;
const HERE_PAGE: u64 = 10 << 32;
const COPYING: u64 = 11 << 32;
const WAY: u64 = 12 << 32;
const HERE_OPEN: u64 = 13 << 32;

/// What the mouse being on something is filed under.
fn hover_key(hit: Hit) -> u64 {
    match hit {
        Hit::Back => 1,
        Hit::Forward => 2,
        Hit::Up => 3,
        Hit::Refresh => 4,
        Hit::More => 5,
        Hit::ViewToggle => 6,
        Hit::ClearFilter => 7,
        Hit::Scroll => 8,
        Hit::Network => 9,
        Hit::NewTab => 10,
        Hit::PaneToggle => 11,
        Hit::SheetClose => 12,
        Hit::Kind => 13,
        Hit::Accept => 14,
        Hit::Cancel => 15,
        Hit::StopCopy => 16,
        Hit::SheetOk => 17,
        Hit::SheetCancel => 18,
        Hit::Admin => 19,
        Hit::Way(i) => 8300 + i as u64,
        Hit::Pin(i) => 6000 + i as u64,
        Hit::Open(i) => 6500 + i as u64,
        Hit::Opt(o) => 7000 + o as u64,
        Hit::Nav(i) => 8000 + i as u64,
        Hit::Choice(c) => 8100 + c as u64,
        Hit::Push(p) => 8200 + p as u64,
        Hit::Tab(i) => 4000 + i as u64,
        Hit::TabClose(i) => 5000 + i as u64,
        Hit::Crumb(i) => 1000 + i as u64,
        Hit::Place(i) => 2000 + i as u64,
        Hit::Drive(i) => 3000 + i as u64,
        _ => 0,
    }
}

/// The outline of a box that's typed in: a hairline, and while it's the one being typed in, a
/// single slightly thicker line in the accent colour, eased in and out. Nothing is drawn
/// outside the box: a second, fainter band around it read as two outlines.
fn field_ring(gpu: &Gpu, fades: &mut Fades, c: &Colors, s: f32, r: D2D_RECT_F, radius: f32, key: u64, focused: bool) {
    let v = fades.get(key, focused, 220.0);
    gpu.stroke_round(r, radius, 1.0, c.edge.d2d(c.line * (1.0 - v)));
    if v > 0.0 {
        gpu.stroke_round(r, radius, 1.0 + 0.5 * s * v, c.accent.d2d(0.75 * v));
    }
}

/// What the text boxes' rings are eased under: the address box, the search box, a new name.
const RING_PATH: u64 = 20;
const RING_SEARCH: u64 = 21;
const RING_NAME: u64 = 22;
const RING_PICK: u64 = 23;
/// And, from here on, the boxes in a sheet.
const RING_SHEET: u64 = 24;

/// How lit something is by the mouse being on it.
fn lit(fades: &mut Fades, hover: Option<Hit>, hit: Hit) -> f32 {
    fades.get(hover_key(hit), hover == Some(hit), 160.0)
}

/// A step from `at` towards `to`, quick at first and gentler as it gets there. True while
/// there's further to go.
fn ease(at: f32, to: f32, dt: f32, rate: f32) -> (f32, bool) {
    if (to - at).abs() < 0.5 { (to, false) } else { (at + (to - at) * (1.0 - (-dt * rate).exp()), true) }
}

/// Draws the window. True if something in it is still moving, and it should be drawn again.
pub fn paint(b: &mut Browser, gpu: &Gpu, fades: &mut Fades, dt: f32) -> bool {
    // A picker's name box says what's selected.
    b.pick_sync();
    let g: Geo = b.geo();
    let motion = b.motion;
    let mut moving = false;
    b.pane_sync(&g);
    b.scroll = b.scroll.clamp(0.0, g.max_scroll());
    // The list follows where it's been scrolled to, except under the scroll bar's thumb, which
    // it has to stay stuck to.
    if !motion || matches!(b.press, Some(super::Press::Thumb { .. })) {
        b.scroll_shown = b.scroll;
    } else {
        let (at, more) = ease(b.scroll_shown, b.scroll, dt, 22.0);
        b.scroll_shown = at;
        moving |= more;
    }
    // The settings page is scrolled the same way.
    if b.prefs.up {
        b.prefs.scroll = b.prefs.scroll.clamp(0.0, b.prefs.max);
        if motion {
            let (at, more) = ease(b.prefs.shown, b.prefs.scroll, dt, 22.0);
            b.prefs.shown = at;
            moving |= more;
        } else {
            b.prefs.shown = b.prefs.scroll;
        }
    }
    let scroll = b.scroll_shown.clamp(0.0, g.max_scroll()).round();
    let visible = g.visible(scroll);
    b.ensure_icons(visible.clone());
    // Windows has other programs' code draw some of these: not with an administrator's rights.
    if g.grid && !b.virtual_dir() && !crate::util::admin_window() {
        // What's in view first, then the screenful below it, so it's there by the time it's scrolled to.
        let ahead = visible.start..(visible.end + crate::thumbs::Thumbs::room_ahead(visible.len(), visible.len())).min(b.rows.len());
        let mut changing = false;
        for row in ahead.clone() {
            let it = &b.items[b.rows[row]];
            changing |= b.thumbs.stamp(&it.path, (it.size, it.modified));
        }
        if changing {
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::SetTimer(Some(b.hwnd), super::TIMER_THUMBS, crate::thumbs::SETTLE.as_millis() as u32, None);
            }
        }
        let wanted: Vec<&std::path::Path> = ahead.map(|row| b.items[b.rows[row]].path.as_path()).collect();
        b.thumbs.want(b.hwnd, wanted.into_iter());
    }
    // A folder's contents come in over a few frames: up from below when going deeper, down
    // from above when coming back, and from under a veil of the background either way.
    let (rise, veil) = match b.arrive {
        Some((since, heading)) if motion && since.elapsed().as_secs_f32() < 0.14 => {
            let left = (1.0 - since.elapsed().as_secs_f32() / 0.14).powi(3);
            moving = true;
            ((left * 10.0 * g.s * heading).round(), left * 0.9)
        }
        _ => {
            b.arrive = None;
            (0.0, 0.0)
        }
    };
    // Something that's just arrived (an icon, a thumbnail) fades in rather than pops.
    let fresh = |seconds: f32, moving: &mut bool| {
        if !motion || seconds >= 0.12 {
            1.0
        } else {
            *moving = true;
            seconds / 0.12
        }
    };
    let crumbs = b.crumbs();
    let network_here = b.dir.to_string_lossy().starts_with("\\\\");
    let c = b.colors;
    let cx = Cx { gpu, text: &b.text, s: g.s, c };
    let px = |d: f32| cx.px(d);
    let hover = b.hover;
    let mut hits: Vec<(D2D_RECT_F, Hit)> = Vec::new();
    let mut field_hit = None;

    gpu.begin();
    gpu.clear(c.chrome.d2d(1.0));

    // ---- The tabs ----
    // As wide as there's room for, up to a point: each with its folder's name, and a cross
    // to close it on the one showing and the one under the mouse.
    if g.strip > 0.0 {
        let n = b.tabs.len();
        let (th, ty, plus) = (px(30.0), px(6.0), px(30.0));
        let tw = ((g.w - px(20.0) - plus) / n as f32).clamp(px(36.0), px(200.0)).floor();
        let folder = b.kinds.get(crate::fileops::KIND_FOLDER).and_then(|k| k.icon.as_ref());
        let mut tx = px(8.0);
        for i in 0..n {
            let here = i == b.tab;
            let r = rect(tx, ty, tw - px(2.0), th);
            let on_close = lit(fades, hover, Hit::TabClose(i));
            let (on, over) = (fades.get(HERE_TAB | i as u64, here, 160.0), lit(fades, hover, Hit::Tab(i)).max(on_close));
            let a = c.hover * (over + (1.7 - over) * on);
            if a > 0.0 {
                gpu.fill_round(r, px(6.0), c.edge.d2d(a));
            }
            let mut left = r.left + px(10.0);
            if tw > px(90.0) {
                let size = px(16.0);
                if b.tabs[i].settings {
                    // The settings' tab has a cog where a folder's has a folder.
                    cx.glyph('\u{E713}', rect(left + px(1.0), ty, size, th), 13.0, if here { c.text } else { c.dim }, 1.0);
                } else if let Some(glyph) = b.tab_glyph(i) {
                    // A folder the sidebar lists has the sidebar's icon for it.
                    cx.glyph(glyph, rect(left, ty, size, th), 14.0, if here { c.text } else { c.dim }, 1.0);
                } else if let Some(icon) = folder {
                    cx.picture(icon, rect(left, (ty + (th - size) / 2.0).round(), size, size), 0.0, 0.6 + 0.4 * on);
                }
                left += px(24.0);
            }
            let closable = n > 1 && tw > px(70.0) && (here || hover == Some(Hit::Tab(i)) || hover == Some(Hit::TabClose(i)));
            let close = rect(r.right - px(25.0), ty + px(5.0), px(20.0), th - px(10.0));
            let text_right = if closable { close.left - px(2.0) } else { r.right - px(8.0) };
            cx.label(&b.tab_name(i), rect(left, ty, (text_right - left).max(1.0), th), 12.5, if here { 500 } else { 400 }, Align::Left, if here { c.text } else { c.dim }, 1.0);
            hits.push((r, Hit::Tab(i)));
            if closable {
                if on_close > 0.0 {
                    gpu.fill_round(close, px(4.0), c.edge.d2d(c.hover * 1.8 * on_close));
                }
                cx.glyph('\u{E711}', close, 8.5, c.dim, 1.0);
                hits.push((close, Hit::TabClose(i)));
            }
            tx += tw;
        }
        let r = rect(tx + px(2.0), ty, plus, th);
        let v = lit(fades, hover, Hit::NewTab);
        if v > 0.0 {
            gpu.fill_round(r, px(6.0), c.edge.d2d(c.hover * 1.4 * v));
        }
        cx.glyph('\u{E710}', r, 11.0, c.text, 0.85);
        hits.push((r, Hit::NewTab));
    }

    // ---- The settings, in place of everything a folder has under the tabs ----
    if b.prefs.up {
        let (max, reveal) = settings(&cx, b, &g, fades, hover, &mut hits);
        if let Some(which) = b.sheet {
            sheet(b, gpu, &g, fades, &mut hits, which);
        }
        b.prefs.max = max;
        if let (true, Some(to)) = (std::mem::take(&mut b.prefs.reveal), reveal) {
            b.prefs.scroll = to.clamp(0.0, max);
            moving = true;
        }
        b.hits = hits;
        b.field_hit = None;
        return moving;
    }

    // ---- The toolbar ----
    let bh = px(34.0);
    let by = (g.strip + (g.top - g.strip - bh) / 2.0 - px(2.0)).round();
    let mut x = px(8.0);
    for (hit, glyph, enabled) in [(Hit::Back, '\u{E72B}', !b.back.is_empty()), (Hit::Forward, '\u{E72A}', !b.forward.is_empty()), (Hit::Up, '\u{E74A}', crate::fileops::parent(&b.dir).is_some()), (Hit::Refresh, '\u{E72C}', true)] {
        let r = rect(x, by, bh, bh);
        cx.button(r, glyph, lit(fades, hover, hit), enabled);
        if enabled {
            hits.push((r, hit));
        }
        x += bh + px(2.0);
    }
    let mut right = g.w - px(8.0);
    let more = rect(right - bh, by, bh, bh);
    cx.button(more, '\u{E712}', lit(fades, hover, Hit::More), true);
    hits.push((more, Hit::More));
    right -= bh + px(2.0);
    // The preview pane: lit while it's open.
    if !crate::util::admin_window() {
        let pane_button = rect(right - bh, by, bh, bh);
        if b.settings.files.preview {
            gpu.fill_round(pane_button, px(6.0), c.edge.d2d(c.hover * 1.5));
        }
        cx.button(pane_button, '\u{E90C}', lit(fades, hover, Hit::PaneToggle), true);
        hits.push((pane_button, Hit::PaneToggle));
        right -= bh + px(2.0);
    }
    let toggle = rect(right - bh, by, bh, bh);
    cx.button(toggle, if g.grid { '\u{EA37}' } else { '\u{F0E2}' }, lit(fades, hover, Hit::ViewToggle), true);
    hits.push((toggle, Hit::ViewToggle));
    right -= bh + px(8.0);

    // The filter box: there to show what's been typed, since typing anywhere filters.
    let fw = if g.w > px(900.0) { px(220.0) } else if g.w > px(620.0) { px(150.0) } else { 0.0 };
    if fw > 0.0 {
        let r = rect(right - fw, by, fw, bh);
        let on = !b.filter.is_empty();
        gpu.fill_round(r, px(6.0), c.field.d2d(1.0));
        field_ring(gpu, fades, &c, g.s, r, px(6.0), RING_SEARCH, on || b.search_lit);
        cx.glyph('\u{E721}', rect(r.left + px(6.0), r.top, px(24.0), bh), 13.0, c.dim, 1.0);
        let text = rect(r.left + px(32.0), r.top, fw - px(32.0) - if on { px(30.0) } else { px(8.0) }, bh);
        if on {
            cx.label(&b.filter.text(), text, 13.0, 400, Align::Left, c.text, 1.0);
            let clear = rect(r.right - px(28.0), r.top + px(4.0), px(24.0), bh - px(8.0));
            let v = lit(fades, hover, Hit::ClearFilter);
            if v > 0.0 {
                gpu.fill_round(clear, px(5.0), c.edge.d2d(c.hover * 1.6 * v));
            }
            cx.glyph('\u{E711}', clear, 10.0, c.dim, 1.0);
            hits.push((r, Hit::FilterBox));
            hits.push((clear, Hit::ClearFilter));
        } else {
            cx.label("Type to search", text, 13.0, 400, Align::Left, c.dim, 0.8);
            hits.push((r, Hit::FilterBox));
        }
        right -= fw + px(8.0);
    }

    // The address box: the way here as steps to click, or the path as text to type over.
    let path_box = rect(x + px(6.0), by, (right - x - px(6.0)).max(px(40.0)), bh);
    let editing_path = matches!(b.edit, Some(Edit::Path(_)));
    gpu.fill_round(path_box, px(6.0), c.field.d2d(1.0));
    field_ring(gpu, fades, &c, g.s, path_box, px(6.0), RING_PATH, editing_path);
    if let Some(Edit::Path(field)) = &b.edit {
        let area = rect(path_box.left + px(10.0), path_box.top, path_box.right - path_box.left - px(20.0), bh);
        if let Some((layout, ox)) = cx.field(field, area, &mut b.field_scroll) {
            field_hit = Some((layout, ox, area));
        }
    } else {
        hits.push((path_box, Hit::PathBox));
        let (pad, chevron) = (px(8.0), px(14.0));
        let widths: Vec<f32> = crumbs.iter().enumerate().map(|(i, (name, _))| cx.measure(name, 13.0, if i + 1 == crumbs.len() { 500 } else { 400 }).ceil() + pad * 2.0).collect();
        let room = path_box.right - path_box.left - px(8.0);
        // Too long to fit: the nearest folders matter most, so the far end gives way.
        let mut first = 0;
        let total = |from: usize| widths[from..].iter().sum::<f32>() + chevron * (widths.len() - from).saturating_sub(1) as f32 + if from > 0 { px(26.0) } else { 0.0 };
        while first + 1 < widths.len() && total(first) > room {
            first += 1;
        }
        let mut cx_x = path_box.left + px(4.0);
        let inner = rect(path_box.left + px(2.0), path_box.top, path_box.right - path_box.left - px(4.0), bh);
        gpu.clip(inner);
        if first > 0 {
            cx.label("…", rect(cx_x + px(6.0), by, px(20.0), bh), 13.0, 400, Align::Left, c.dim, 1.0);
            cx_x += px(26.0);
        }
        for (i, (name, _)) in crumbs.iter().enumerate().skip(first) {
            let last = i + 1 == crumbs.len();
            let r = rect(cx_x, by + px(4.0), widths[i], bh - px(8.0));
            // The folder you're in doesn't light up: it isn't somewhere to go.
            let v = if last { 0.0 } else { lit(fades, hover, Hit::Crumb(i)) };
            if v > 0.0 {
                gpu.fill_round(r, px(5.0), c.edge.d2d(c.hover * 1.6 * v));
            }
            cx.label(name, rect(r.left + pad, r.top, widths[i] - pad * 2.0 + 2.0, r.bottom - r.top), 13.0, if last { 500 } else { 400 }, Align::Left, if last || hover == Some(Hit::Crumb(i)) { c.text } else { c.dim }, 1.0);
            // The folder you're in isn't somewhere to go: a click there is for typing a path.
            if !last {
                hits.push((r, Hit::Crumb(i)));
            }
            cx_x += widths[i];
            if !last {
                cx.glyph('\u{E76C}', rect(cx_x, by, chevron, bh), 8.0, c.dim, 0.8);
                cx_x += chevron;
            }
        }
        gpu.unclip();
    }

    // ---- The sidebar ----
    if g.side > 0.0 {
        let (left, w) = (px(8.0), g.side - px(16.0));
        let view = D2D_RECT_F { left: 0.0, top: g.top, right: g.side, bottom: g.h };
        gpu.clip(view);
        // Taller than the window, it scrolls.
        let scroll = b.side_scroll.min(b.side_max).round();
        let mut y = g.top + px(2.0) - scroll;
        // Only as much of a row as shows can be clicked.
        let seen = |r: D2D_RECT_F| D2D_RECT_F { top: r.top.max(view.top), bottom: r.bottom.min(view.bottom), ..r };
        let mut focused = None;
        // Where the window is, as a row's middle: the marker slides there.
        let mut mark_to = None;
        // A row's backing: lit under the mouse, more so for the place the window is showing.
        let keyboard = b.side_focus.and_then(|at| b.side_targets().into_iter().nth(at)).map(|(hit, _)| hit);
        let mut backing = |fades: &mut Fades, r: D2D_RECT_F, here: bool, here_key: u64, hit: Hit| {
            let (on, over) = (fades.get(here_key, here, 180.0), lit(fades, hover, hit));
            let a = c.hover * (over + (1.5 - over) * on);
            if a > 0.0 {
                gpu.fill_round(r, px(6.0), c.edge.d2d(a));
            }
            // Where the keyboard is, when it's in the sidebar.
            if keyboard == Some(hit) {
                focused = Some(r);
                gpu.stroke_round(rect(r.left + 1.0, r.top + 1.0, r.right - r.left - 2.0, r.bottom - r.top - 2.0), px(6.0), px(1.5), c.accent.d2d(1.0));
            }
        };
        for (i, place) in b.places.iter().enumerate() {
            let r = rect(left, y, w, px(32.0));
            let here = place.path == b.dir;
            if here {
                mark_to = Some(y + px(16.0));
            }
            backing(fades, r, here, HERE_PLACE | i as u64, Hit::Place(i));
            cx.glyph(place.glyph, rect(r.left + px(10.0), y, px(22.0), px(32.0)), 15.0, if here { c.text } else { c.dim }, 1.0);
            cx.label(place.name, rect(r.left + px(42.0), y, w - px(50.0), px(32.0)), 13.0, if here { 500 } else { 400 }, Align::Left, c.text, 1.0);
            hits.push((seen(r), Hit::Place(i)));
            y += px(34.0);
        }
        // In a picker, the folders open in View's own windows: most often one of them is where
        // the file is wanted.
        let open = b.open_folders();
        if !open.is_empty() {
            y += px(6.0);
            cx.hairline_h(left + px(8.0), y, w - px(16.0));
            y += px(8.0);
            cx.label("Open in View", rect(left + px(12.0), y, w - px(20.0), px(24.0)), 11.5, 500, Align::Left, c.dim, 1.0);
            y += px(26.0);
        }
        for (i, dir) in open.iter().enumerate() {
            let r = rect(left, y, w, px(32.0));
            let here = *dir == b.dir;
            if here {
                mark_to = Some(y + px(16.0));
            }
            backing(fades, r, here, HERE_OPEN | i as u64, Hit::Open(i));
            if let Some(icon) = b.kinds.get(crate::fileops::KIND_FOLDER).and_then(|k| k.icon.as_ref()) {
                cx.picture(icon, rect(r.left + px(13.0), y + px(8.0), px(16.0), px(16.0)), 0.0, 1.0);
            }
            // Two of the same name are told apart by what they're in.
            let mut name = super::place_name(dir);
            if open.iter().filter(|d| super::place_name(d) == name).count() > 1 {
                if let Some(parent) = dir.parent() {
                    name = format!("{name} ({})", super::place_name(parent));
                }
            }
            cx.label(&name, rect(r.left + px(42.0), y, w - px(50.0), px(32.0)), 13.0, if here { 500 } else { 400 }, Align::Left, c.text, 1.0);
            hits.push((seen(r), Hit::Open(i)));
            y += px(34.0);
        }
        // Folders the user has pinned, under the same heading as Windows gives them.
        let pins = b.pins();
        if !pins.is_empty() {
            y += px(6.0);
            cx.hairline_h(left + px(8.0), y, w - px(16.0));
            y += px(8.0);
            cx.label("Pinned", rect(left + px(12.0), y, w - px(20.0), px(24.0)), 11.5, 500, Align::Left, c.dim, 1.0);
            y += px(26.0);
        }
        for (i, pin) in pins.iter().enumerate() {
            let r = rect(left, y, w, px(32.0));
            let here = *pin == b.dir;
            if here {
                mark_to = Some(y + px(16.0));
            }
            backing(fades, r, here, HERE_PIN | i as u64, Hit::Pin(i));
            cx.glyph(super::PIN_GLYPH, rect(r.left + px(10.0), y, px(22.0), px(32.0)), 15.0, if here { c.text } else { c.dim }, 1.0);
            cx.label(&super::place_name(pin), rect(r.left + px(42.0), y, w - px(50.0), px(32.0)), 13.0, if here { 500 } else { 400 }, Align::Left, c.text, 1.0);
            hits.push((seen(r), Hit::Pin(i)));
            y += px(34.0);
        }
        if !b.drives.is_empty() {
            y += px(6.0);
            cx.hairline_h(left + px(8.0), y, w - px(16.0));
            y += px(8.0);
            cx.label("Drives", rect(left + px(12.0), y, w - px(20.0), px(24.0)), 11.5, 500, Align::Left, c.dim, 1.0);
            y += px(26.0);
        }
        for (i, drive) in b.drives.iter().enumerate() {
            let r = rect(left, y, w, px(54.0));
            let here = drive.root == b.dir;
            if here {
                mark_to = Some(y + px(27.0));
            }
            backing(fades, r, here, HERE_DRIVE | i as u64, Hit::Drive(i));
            cx.glyph(super::drive_glyph(drive), rect(r.left + px(10.0), y, px(22.0), px(54.0)), 15.0, if here { c.text } else { c.dim }, 1.0);
            let (tx, tw) = (r.left + px(42.0), w - px(54.0));
            cx.label(&drive.label, rect(tx, y + px(5.0), tw, px(20.0)), 13.0, if here { 500 } else { 400 }, Align::Left, c.text, 1.0);
            if drive.total > 0 {
                let used = 1.0 - drive.free as f32 / drive.total as f32;
                let bar = rect(tx, y + px(27.0), tw, px(3.0));
                gpu.fill_round(bar, px(1.5), c.edge.d2d(0.12));
                // Nearly full is worth noticing.
                let fill = if used > 0.92 { Rgb(0xE5, 0x48, 0x4D) } else { c.accent };
                gpu.fill_round(rect(bar.left, bar.top, (tw * used.clamp(0.0, 1.0)).max(px(3.0)), px(3.0)), px(1.5), fill.d2d(1.0));
                cx.label(&format!("{} free", crate::fileops::size_text(drive.free)), rect(tx, y + px(32.0), tw, px(18.0)), 11.0, 400, Align::Left, c.dim, 1.0);
            }
            hits.push((seen(r), Hit::Drive(i)));
            y += px(56.0);
        }
        // Other computers, and what they share.
        y += px(6.0);
        cx.hairline_h(left + px(8.0), y, w - px(16.0));
        y += px(8.0);
        let r = rect(left, y, w, px(32.0));
        if network_here {
            mark_to = Some(y + px(16.0));
        }
        backing(fades, r, network_here, HERE_NETWORK, Hit::Network);
        cx.glyph(super::NETWORK_GLYPH, rect(r.left + px(10.0), y, px(22.0), px(32.0)), 15.0, if network_here { c.text } else { c.dim }, 1.0);
        cx.label("Network", rect(r.left + px(42.0), y, w - px(50.0), px(32.0)), 13.0, if network_here { 500 } else { 400 }, Align::Left, c.text, 1.0);
        hits.push((seen(r), Hit::Network));
        y += px(40.0);
        let max = (y + scroll - g.h).max(0.0);
        if (max - b.side_max).abs() > 0.5 {
            b.side_max = max;
            moving = true;
        }
        b.side_scroll = b.side_scroll.clamp(0.0, max);
        if let Some(r) = focused.filter(|_| std::mem::take(&mut b.side_reveal)) {
            let to = if r.top < view.top { b.side_scroll - (view.top - r.top) - px(2.0) } else if r.bottom > view.bottom { b.side_scroll + (r.bottom - view.bottom) + px(6.0) } else { b.side_scroll };
            let to = to.clamp(0.0, max);
            moving |= to != b.side_scroll;
            b.side_scroll = to;
        }
        // The marker: at the place the window is showing, and sliding there from the last one.
        b.side_mark = match (b.side_mark, mark_to.map(|at| at + scroll)) {
            (Some(at), Some(to)) if motion => {
                let (at, more) = ease(at, to, dt, 26.0);
                moving |= more;
                Some(at)
            }
            (_, to) => to,
        };
        if let Some(at) = b.side_mark {
            gpu.fill_round(rect(left, at.round() - scroll - px(7.0), px(3.0), px(14.0)), px(1.5), c.accent.d2d(1.0));
        }
        // With more than fits, a thin bar says so.
        if max > 0.0 {
            let tall = view.bottom - view.top - px(4.0);
            let thumb = (tall * tall / (tall + max)).max(px(24.0));
            gpu.fill_round(rect(g.side - px(5.0), view.top + px(2.0) + (tall - thumb) * b.side_scroll / max, px(2.0), thumb), px(1.0), c.edge.d2d(0.22));
        }
        gpu.unclip();
    }

    // ---- The files ----
    // A panel a shade off the chrome, with a rounded corner where toolbar and sidebar meet.
    let radius = if g.side > 0.0 { px(8.0) } else { 0.0 };
    let panel = D2D_RECT_F { left: g.side, top: g.top, right: g.w + radius + 2.0, bottom: g.h + radius + 2.0 };
    gpu.fill_round(panel, radius, c.content.d2d(1.0));
    gpu.stroke_round(panel, radius, 1.0, c.edge.d2d(c.line));

    let (date_col, kind_col, size_col) = g.columns();
    let compact = !g.grid && g.row_h < px(30.0);
    let name_left = g.list.left + g.pad_x + if compact { px(36.0) } else { px(42.0) };
    let name_right = g.name_right();
    if g.header.bottom > g.header.top {
        let f = &b.settings.files;
        let (top, hh) = (g.header.top, g.header.bottom - g.header.top);
        let mut column = |label: &str, key: FilesSort, x: f32, w: f32, align: Align| {
            let r = rect(x, top, w, hh);
            let on = f.sort == key;
            let lit = on || hover == Some(Hit::Header(key));
            cx.label(label, r, 12.0, 500, align, if lit { c.text } else { c.dim }, 1.0);
            if on {
                let lw = cx.measure(label, 12.0, 500);
                let ax = if align == Align::Right { r.right - lw - px(18.0) } else { r.left + lw + px(4.0) };
                cx.glyph(if f.descending { '\u{E70D}' } else { '\u{E70E}' }, rect(ax, top, px(14.0), hh), 8.0, c.dim, 1.0);
            }
            hits.push((rect(x - px(6.0), top, w + px(6.0), hh), Hit::Header(key)));
        };
        column("Name", FilesSort::Name, name_left, (name_right - name_left).max(1.0), Align::Left);
        if let Some((x, w)) = date_col {
            column("Date modified", FilesSort::Modified, x, w - px(12.0), Align::Left);
        }
        if let Some((x, w)) = kind_col {
            column("Type", FilesSort::Kind, x, w - px(12.0), Align::Left);
        }
        if let Some((x, w)) = size_col {
            column("Size", FilesSort::Size, x, w, Align::Right);
        }
        cx.hairline_h(g.list.left + 1.0, g.header.bottom - 1.0, g.list.right - g.list.left);
    }

    gpu.clip(g.list);
    let selected_alpha = if c.dark { 0.34 } else { 0.20 };
    let renaming = match &b.edit {
        Some(Edit::Rename { item, .. }) => Some(*item),
        _ => None,
    };
    for row in visible {
        let index = b.rows[row];
        let it = &b.items[index];
        let cell = g.cell(row, scroll - rise);
        let selected = b.selected.contains(&index);
        let fade = if it.hidden || (!b.cut.is_empty() && b.cut.contains(&it.path.to_string_lossy().to_lowercase())) { 0.5 } else { 1.0 };
        let kind = b.kinds.get(it.kind_key());
        // Its own icon if it has one, its kind's otherwise; either fades in when it turns up.
        let icon = match b.file_icons.get(&it.path).and_then(Option::as_ref) {
            Some((icon, born)) => Some((icon, fresh(born.elapsed().as_secs_f32(), &mut moving))),
            None => kind.and_then(|k| Some((k.icon.as_ref()?, fresh(k.born.map_or(1.0, |at| at.elapsed().as_secs_f32()), &mut moving)))),
        };
        // The highlights ease in and out: the selection's over the mouse's.
        let over = fades.get(ON_ROW | index as u64, hover == Some(Hit::Row(row)), 140.0);
        let picked = fades.get(SELECTED | index as u64, selected, 110.0);
        let highlight = |r: D2D_RECT_F, radius: f32| {
            if over > 0.0 && picked < 1.0 {
                gpu.fill_round(r, radius, c.edge.d2d(c.hover * over * (1.0 - picked)));
            }
            if picked > 0.0 {
                gpu.fill_round(r, radius, c.accent.d2d(selected_alpha * picked));
            }
        };
        let name_box;
        let band = g.band(row);
        if band.cards {
            // One of Home's folders or drives: a card, with where the folder is or how full
            // the drive is under its name.
            let r = rect(cell.left + px(4.0), cell.top + px(4.0), band.cell_w - px(8.0), band.row_h - px(8.0));
            gpu.fill_round(r, px(8.0), c.edge.d2d(c.hover * 0.5));
            highlight(r, px(8.0));
            let i = px(28.0);
            if let Some((icon, a)) = icon {
                cx.picture(icon, rect(r.left + px(14.0), (r.top + (r.bottom - r.top - i) / 2.0).round(), i, i), 0.0, a);
            }
            let (tx, tw) = (r.left + px(54.0), (r.right - r.left - px(68.0)).max(1.0));
            let drive = b.drives.iter().find(|d| d.root == it.path).filter(|d| it.special.is_some() && d.total > 0);
            name_box = rect(tx, r.top + px(if drive.is_some() { 8.0 } else { 11.0 }), tw, px(20.0));
            cx.label(&it.name, name_box, 13.0, 500, Align::Left, c.text, 1.0);
            match drive {
                Some(d) => {
                    let used = 1.0 - d.free as f32 / d.total as f32;
                    let bar = rect(tx, r.top + px(32.0), tw, px(3.0));
                    gpu.fill_round(bar, px(1.5), c.edge.d2d(0.12));
                    // Nearly full is worth noticing.
                    let fill = if used > 0.92 { Rgb(0xE5, 0x48, 0x4D) } else { c.accent };
                    gpu.fill_round(rect(bar.left, bar.top, (tw * used.clamp(0.0, 1.0)).max(px(3.0)), px(3.0)), px(1.5), fill.d2d(1.0));
                    cx.label(&format!("{} free of {}", crate::fileops::size_text(d.free), crate::fileops::size_text(d.total)), rect(tx, r.top + px(38.0), tw, px(18.0)), 11.5, 400, Align::Left, c.dim, 1.0);
                }
                None => {
                    // How much is in it, counted when Home was read: one less than its size.
                    let said = match it.size {
                        0 => String::new(),
                        1 => "Empty".to_string(),
                        2 => "1 item".to_string(),
                        n if n > 1000 => "999+ items".to_string(),
                        n => format!("{} items", n - 1),
                    };
                    cx.label(&said, rect(tx, r.top + px(30.0), tw, px(18.0)), 11.5, 400, Align::Left, c.dim, 1.0);
                }
            }
        } else if g.grid {
            let r = rect(cell.left + px(3.0), cell.top + px(3.0), g.cell_w - px(6.0), g.row_h - px(6.0));
            highlight(r, px(7.0));
            let t = g.thumb;
            let frame = rect((cell.left + (g.cell_w - t) / 2.0).round(), cell.top + px(10.0), t, t);
            let thumb = b.thumbs.get_aged(&it.path);
            let shown = thumb.as_ref().map_or(0.0, |(_, age)| fresh(*age, &mut moving));
            // The icon holds the place until the thumbnail has faded in over it.
            if shown < 1.0 {
                if let Some((icon, a)) = icon {
                    let i = (t / 2.0).clamp(px(32.0), px(96.0)).round();
                    cx.picture(icon, rect((frame.left + (t - i) / 2.0).round(), (frame.top + (t - i) / 2.0).round(), i, i), 0.0, fade * a * (1.0 - shown));
                }
            }
            if let Some((thumb, _)) = thumb {
                cx.picture(thumb, frame, px(4.0), fade * shown);
            }
            name_box = rect(cell.left + px(8.0), frame.bottom + px(6.0), g.cell_w - px(16.0), px(22.0));
            if renaming != Some(index) {
                cx.label(b.shown_name(it), name_box, 12.0, 400, Align::Center, c.text, fade);
            }
        } else {
            highlight(cell, px(5.0));
            let (top, hh) = (cell.top, cell.bottom - cell.top);
            if let Some((icon, a)) = icon {
                let i = if compact { px(16.0) } else { px(20.0) };
                cx.picture(icon, rect(cell.left + px(12.0), (top + (hh - i) / 2.0).round(), i, i), 0.0, fade * a);
            }
            name_box = rect(name_left, top + px(3.0), (name_right - name_left).max(1.0), hh - px(6.0));
            if renaming != Some(index) {
                let name = b.shown_name(it);
                cx.label(name, rect(name_left, top, (name_right - name_left).max(1.0), hh), 13.0, 400, Align::Left, c.text, fade);
                // One found in a folder below says which, after its name.
                if let Some(place) = b.whereabouts(index) {
                    let from = name_left + cx.measure(name, 13.0, 400) + px(12.0);
                    if name_right - from > px(40.0) {
                        cx.label(&place, rect(from, top, name_right - from, hh), 12.0, 400, Align::Left, c.dim, 0.85);
                    }
                }
            }
            if let Some((x, w)) = date_col {
                cx.label(it.date(), rect(x, top, w - px(12.0), hh), 12.0, 400, Align::Left, c.dim, 1.0);
            }
            if let Some((x, w)) = kind_col {
                cx.label(kind.map_or("", |k| k.type_name.as_str()), rect(x, top, w - px(12.0), hh), 12.0, 400, Align::Left, c.dim, 1.0);
            }
            if let Some((x, w)) = size_col {
                // A folder's size is only known once it's been counted, if that's wanted at all.
                let size = if it.dir { b.sizes.known.get(&it.path).copied() } else { Some(it.size) };
                if let Some(size) = size.filter(|_| it.special.is_none()) {
                    cx.label(&crate::fileops::size_text(size), rect(x, top, w, hh), 12.0, 400, Align::Right, c.dim, 1.0);
                }
            }
        }
        if let Some(Edit::Rename { item, field }) = &b.edit {
            if *item == index {
                let r = rect(name_box.left - px(6.0), name_box.top, name_box.right - name_box.left + px(6.0), name_box.bottom - name_box.top);
                gpu.fill_round(r, px(4.0), c.field.d2d(1.0));
                field_ring(gpu, fades, &c, g.s, r, px(4.0), RING_NAME, true);
                let area = rect(r.left + px(6.0), r.top, r.right - r.left - px(10.0), r.bottom - r.top);
                if let Some((layout, ox)) = cx.field(field, area, &mut b.field_scroll) {
                    field_hit = Some((layout, ox, area));
                }
            }
        }
    }
    // The headings a folder sorted by date is split under: what the group is, how many are
    // in it, and a rule out to the edge.
    for (i, r) in g.heads(scroll - rise) {
        let Some(group) = b.groups.get(i) else { continue };
        let left = g.list.left + g.pad_x + px(if g.grid { 6.0 } else { 12.0 });
        let line = D2D_RECT_F { left, top: r.top + px(6.0), right: g.list.right - px(26.0), bottom: r.bottom };
        cx.label(&group.label, line, 12.5, 600, Align::Left, c.text, 0.92);
        let mut at = left + cx.measure(&group.label, 12.5, 600) + px(8.0);
        let count = group.len.to_string();
        cx.label(&count, D2D_RECT_F { left: at, ..line }, 12.0, 400, Align::Left, c.dim, 0.9);
        at += cx.measure(&count, 12.0, 400) + px(12.0);
        if line.right > at {
            gpu.fill(rect(at, ((line.top + line.bottom) / 2.0).round(), line.right - at, 1.0), c.edge.d2d(c.line));
        }
    }
    // The box being dragged over the files, in the selection's colour.
    if let Some(r) = b.boxed() {
        let r = D2D_RECT_F { left: r.left.round(), top: r.top.round(), right: r.right.round(), bottom: r.bottom.round() };
        gpu.fill_round(r, px(3.0), c.accent.d2d(if c.dark { 0.14 } else { 0.10 }));
        gpu.stroke_round(r, px(3.0), 1.0, c.accent.d2d(0.75));
    }
    if veil > 0.0 {
        // Clear of the panel's rounded corner, which the grid starts right under.
        gpu.fill(D2D_RECT_F { top: g.list.top + if g.grid { px(8.0) } else { 0.0 }, left: g.list.left + 1.0, ..g.list }, c.content.d2d(veil));
    }
    // A slow folder shows it's being read: a short bar crossing the top, over and over.
    if (b.loading && b.loading_shown) || b.searching || b.finding.is_some() {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let lw = g.list.right - g.list.left;
        let (bar, at) = (lw * 0.28, if motion { (START.get_or_init(std::time::Instant::now).elapsed().as_secs_f32() / 1.3).fract() } else { 0.5 });
        gpu.fill_round(rect(g.list.left + (lw + bar) * at - bar, g.list.top, bar, px(2.0)), px(1.0), c.accent.d2d(0.9));
        moving |= motion;
    }
    gpu.unclip();

    // What there is to say when there's nothing to show.
    let note = if let Some(e) = &b.error {
        Some(e.clone())
    } else if b.loading {
        b.loading_shown.then(|| "Loading…".to_string())
    } else if !b.rows.is_empty() {
        None
    } else if b.finding.is_some() {
        Some("Searching…".to_string())
    } else if !b.filter.is_empty() {
        Some(if b.sought.is_empty() { format!("Nothing here matches “{}”", b.filter.text()) } else { format!("Nothing here or in the folders below matches “{}”", b.filter.text()) })
    } else if b.searching {
        Some("Looking for computers…".to_string())
    } else if let Some(place) = crate::fileops::net(&b.dir) {
        Some(match place {
            crate::fileops::Net::Root => "Windows can't see any computers on the network. Type one's name in the address bar, like \\\\name, to go to it.".to_string(),
            crate::fileops::Net::Server(name) => format!("{name} isn't sharing any folders"),
        })
    } else {
        Some("This folder is empty".to_string())
    };
    if let Some(note) = note {
        let mid = (g.list.top + g.list.bottom) / 2.0;
        cx.label(&note, rect(g.list.left + px(24.0), mid - px(30.0), g.list.right - g.list.left - px(48.0), px(24.0)), 13.0, 400, Align::Center, c.dim, 1.0 - veil);
        if b.needs_admin() {
            // With the shield Windows puts on what asks for permission.
            let says = "Open as administrator";
            let tw = cx.measure(says, 13.0, 500).ceil();
            let w = tw + px(56.0);
            let r = rect(((g.list.left + g.list.right - w) / 2.0).round(), mid.round() + px(6.0), w, px(32.0));
            // In a window too short for it, it stays off the bar below.
            if r.bottom <= g.list.bottom && r.left >= g.list.left {
                let over = if b.admin_asked { 0.0 } else { lit(fades, hover, Hit::Admin) };
                let a = (1.0 - veil) * if b.admin_asked { 0.4 } else { 1.0 };
                gpu.fill_round(r, px(6.0), c.edge.d2d((0.05 + c.hover * over) * a));
                gpu.stroke_round(r, px(6.0), 1.0, c.edge.d2d(c.line * 1.4 * a));
                cx.glyph('\u{EA18}', rect(r.left + px(16.0), r.top, px(16.0), px(32.0)), 14.0, c.text, a);
                cx.label(says, rect(r.left + px(40.0), r.top, tw + px(2.0), px(32.0)), 13.0, 500, Align::Left, c.text, a);
                hits.push((r, Hit::Admin));
            }
        }
    }

    if let Some((track, thumb)) = g.scroll_bar(scroll) {
        // Thin until it's reached for, then it fattens up to be caught.
        let held = matches!(b.press, Some(super::Press::Thumb { .. }));
        let wide = fades.get(hover_key(Hit::Scroll), held || hover == Some(Hit::Scroll), 220.0);
        let w = px(3.0) + px(3.0) * wide;
        let bar = rect(thumb.right - w - px(3.0), thumb.top + px(2.0), w, thumb.bottom - thumb.top - px(4.0));
        gpu.fill_round(bar, w / 2.0, c.edge.d2d(0.24 + 0.18 * wide));
        hits.push((track, Hit::Scroll));
    }

    // ---- The status bar ----
    cx.hairline_h(g.status.left + 1.0, g.status.top, g.status.right - g.status.left);
    let shown = b.rows.len();
    let total = b.items[..b.here].iter().filter(|it| b.settings.files.hidden || !it.hidden).count();
    let items = |n: usize| if n == 1 { "1 item".to_string() } else { format!("{n} items") };
    let mut status = if b.loading || b.error.is_some() {
        String::new()
    } else if !b.sought.is_empty() {
        // A search: how many are the folder's own, and how many were found below it.
        let below = b.rows.iter().filter(|&&i| i >= b.here).count();
        let more = if b.found_total > below && below >= crate::search::CAP { "+" } else { "" };
        let mut s = format!("{} here  ·  {below}{more} in the folders below", shown - below);
        if b.finding.is_some() {
            s.push_str("  ·  searching…");
        } else if b.by_everything {
            s.push_str("  ·  searched with Everything");
        }
        s
    } else if shown != total {
        format!("{shown} of {}", items(total))
    } else {
        items(total)
    };
    if !b.selected.is_empty() {
        status.push_str(&format!("  ·  {} selected", b.selected.len()));
        // The grid has no room to say where a found file is, so the one selected says it here.
        if let (true, Some(place)) = (g.grid && b.selected.len() == 1, b.selected.iter().next().and_then(|&i| b.whereabouts(i))) {
            status.push_str(&format!("  ·  in {place}"));
        }
        if b.selected.iter().all(|&i| !b.items[i].dir) {
            status.push_str(&format!("  ·  {}", crate::fileops::size_text(b.selected.iter().map(|&i| b.items[i].size).sum())));
        }
    }
    let mut line = rect(g.status.left + px(18.0), g.status.top + 1.0, g.status.right - g.status.left - px(36.0), g.status.bottom - g.status.top - 1.0);
    // Files being copied: how far along, as a line along the top of the bar, and in words at the
    // right, with a cross to stop it.
    let news = b.copy_news();
    let seen = fades.get(COPYING, news.is_some(), 200.0);
    if let Some((along, says)) = &news {
        let bar = rect(g.status.left + 1.0, g.status.top, g.status.right - g.status.left - 1.0, px(2.0));
        gpu.fill(rect(bar.left, bar.top, ((bar.right - bar.left) * along).round(), px(2.0)), c.accent.d2d(seen));
        let size = px(22.0);
        let cross = rect(line.right - size + px(6.0), ((line.top + line.bottom - size) / 2.0).round(), size, size);
        let v = lit(fades, hover, Hit::StopCopy);
        if v > 0.0 {
            gpu.fill_round(cross, px(5.0), c.edge.d2d(c.hover * 1.4 * v));
        }
        cx.glyph('\u{E711}', cross, 10.0, c.text, (0.7 + 0.3 * v) * seen);
        hits.push((cross, Hit::StopCopy));
        // As wide as it needs to be, but never over what the bar says of the folder.
        let room = (cross.left - px(6.0) - line.left).max(1.0);
        let wide = (cx.measure(says, 12.0, 400) + 2.0).min(room);
        cx.label(says, rect(cross.left - px(6.0) - wide, line.top, wide, line.bottom - line.top), 12.0, 400, Align::Right, c.text, seen);
        line.right = (cross.left - px(6.0) - wide - px(16.0)).max(line.left);
    }
    cx.label(&status, line, 12.0, 400, Align::Left, c.dim, 1.0);
    let said = fades.get(TOAST, b.toast.is_some(), 200.0);
    if let Some(toast) = &b.toast {
        let taken = cx.measure(&status, 12.0, 400) + px(24.0);
        cx.label(toast, rect(line.left + taken, line.top, (line.right - line.left - taken).max(1.0), line.bottom - line.top), 12.0, 500, Align::Right, c.text, said);
    }

    if g.pane > 0.0 {
        pane(&cx, b, &g, &mut hits);
    }
    if let Some(which) = b.sheet {
        sheet(b, gpu, &g, fades, &mut hits, which);
    }
    if b.pick.is_some() {
        let state = (b.pick_ready(), b.pick_folder(), b.edit.is_some());
        let cx = Cx { gpu, text: &b.text, s: g.s, c };
        if let Some(pick) = b.pick.as_deref_mut() {
            pick_bar(&cx, pick, &g, fades, hover, &mut hits, state);
        }
    }

    b.hits = hits;
    b.field_hit = field_hit;
    moving
}

/// A picker's bar along the foot of the window, laid out as Windows' own dialogs are: the
/// name, the kinds of file to show, and then the button that picks and Cancel at the far end.
/// `state` is whether there's anything for the button to pick, the folder a folder picker
/// would pick, and whether another text box is being typed in.
fn pick_bar(cx: &Cx, pick: &mut super::picking::Pick, g: &Geo, fades: &mut Fades, hover: Option<Hit>, hits: &mut Vec<(D2D_RECT_F, Hit)>, (ready, folder, editing): (bool, Option<std::path::PathBuf>, bool)) {
    use super::picking::Mode;
    let (gpu, c) = (cx.gpu, cx.c);
    let px = |d: f32| cx.px(d);
    let bar = rect(0.0, g.h, g.w, g.foot);
    gpu.fill(bar, c.chrome.d2d(1.0));
    cx.hairline_h(0.0, g.h, g.w);
    hits.push((bar, Hit::Foot));
    let (pad, bh, gap) = (px(14.0), px(32.0), px(8.0));
    let y = (g.h + (g.foot - bh) / 2.0).round();
    let mut right = g.w - pad;

    // Cancel, as quiet as the browser's other buttons.
    let cw = (cx.measure("Cancel", 13.0, 500).ceil() + px(32.0)).max(px(84.0));
    let cancel = rect(right - cw, y, cw, bh);
    let over = lit(fades, hover, Hit::Cancel);
    gpu.fill_round(cancel, px(6.0), c.edge.d2d(0.05 + c.hover * over));
    gpu.stroke_round(cancel, px(6.0), 1.0, c.edge.d2d(c.line * 1.4));
    cx.label("Cancel", cancel, 13.0, 500, Align::Center, c.text, 1.0);
    hits.push((cancel, Hit::Cancel));
    right -= cw + gap;

    // The button that picks, in the accent colour: the one thing the window is up for.
    let ow = (cx.measure(pick.ok(), 13.0, 600).ceil() + px(36.0)).max(px(92.0));
    let accept = rect(right - ow, y, ow, bh);
    let over = lit(fades, hover, Hit::Accept);
    let can = fades.get(RING_PICK + 1, ready, 140.0);
    gpu.fill_round(accept, px(6.0), c.accent.d2d(0.35 + 0.65 * can));
    if over > 0.0 {
        gpu.fill_round(accept, px(6.0), c.accent.ink().d2d(0.10 * over * can));
    }
    cx.label(pick.ok(), accept, 13.0, 600, Align::Center, c.accent.ink(), 0.55 + 0.45 * can);
    hits.push((accept, Hit::Accept));
    right -= ow + gap + px(4.0);

    // The kinds of file to show, in a box that opens a list of them.
    if let Some(kind) = pick.kind_name() {
        let kw = (cx.measure(kind, 13.0, 400).ceil() + px(46.0)).clamp(px(130.0), px(280.0)).min(((right - pad) * 0.42).round());
        if kw >= px(110.0) {
            let button = rect(right - kw, y, kw, bh);
            let over = lit(fades, hover, Hit::Kind);
            gpu.fill_round(button, px(6.0), c.edge.d2d(0.05 + c.hover * over));
            gpu.stroke_round(button, px(6.0), 1.0, c.edge.d2d(c.line * 1.4));
            cx.label(kind, rect(button.left + px(12.0), y, kw - px(40.0), bh), 13.0, 400, Align::Left, c.text, 1.0);
            cx.glyph('\u{E70D}', rect(button.right - px(26.0), y, px(14.0), bh), 9.0, c.dim, 1.0);
            hits.push((button, Hit::Kind));
            right -= kw + gap;
        }
    }

    // What the name box is called, where there's room to say, and the box.
    let mut left = pad;
    let lw = cx.measure(pick.label(), 12.5, 400).ceil();
    if right - left - lw - px(10.0) >= px(200.0) {
        cx.label(pick.label(), rect(left, y, lw + 2.0, bh), 12.5, 400, Align::Left, c.dim, 1.0);
        left += lw + px(10.0);
    }
    let name = rect(left, y, (right - left).max(px(40.0)), bh);
    let area = rect(name.left + px(10.0), name.top, name.right - name.left - px(20.0), bh);
    let typing = pick.typing && !editing && pick.req.mode != Mode::Folder;
    gpu.fill_round(name, px(6.0), c.field.d2d(1.0));
    field_ring(gpu, fades, &c, g.s, name, px(6.0), RING_PICK, typing);
    pick.name_hit = None;
    if pick.req.mode == Mode::Folder {
        // Not somewhere to type: it says which folder the button would pick.
        // By its name, as the list has it: the way to it is in the address box.
        match folder {
            Some(folder) => cx.label(&folder.file_name().map_or(folder.to_string_lossy(), |name| name.to_string_lossy()), area, 13.0, 400, Align::Left, c.text, 1.0),
            None => cx.label("Pick a folder", area, 13.0, 400, Align::Left, c.dim, 0.8),
        }
        return;
    }
    if typing {
        if let Some((layout, ox)) = cx.field(&pick.name, area, &mut pick.scroll) {
            pick.name_hit = Some((layout, ox, area));
        }
    } else if pick.name.is_empty() {
        cx.label(if pick.req.mode == Mode::Save { "Type a name" } else { "Pick a file, or type its name" }, area, 13.0, 400, Align::Left, c.dim, 0.8);
    } else {
        cx.label(&pick.name.text(), area, 13.0, 400, Align::Left, c.text, 1.0);
    }
    hits.push((name, Hit::Name));
}

/// The preview pane's own drawing: its edge, and under the viewer's window, what's known about
/// what's selected.
fn pane(cx: &Cx, b: &Browser, g: &Geo, hits: &mut Vec<(D2D_RECT_F, Hit)>) {
    let (gpu, c) = (cx.gpu, cx.c);
    let px = |d: f32| cx.px(d);
    let left = g.w - g.pane;
    gpu.fill(rect(left, g.top + 1.0, 1.0, g.h - g.top), c.edge.d2d(c.line));
    hits.push((rect(left + 1.0, g.top, g.pane, g.h - g.top), Hit::Pane));
    hits.push((rect(left - px(3.0), g.top, px(7.0), g.h - g.top), Hit::Divider));
    let (x, w) = (left + px(18.0), g.pane - px(36.0));
    let mid = ((g.top + g.h) / 2.0).round();
    // From what's selected, not by going through every row: this is drawn every frame.
    let picked: Vec<&Item> = b.selected.iter().filter_map(|&i| b.items.get(i)).collect();
    match picked[..] {
        [] => cx.label("Select a file to preview", rect(x, mid - px(12.0), w, px(24.0)), 13.0, 400, Align::Center, c.dim, 1.0),
        [it] => {
            // Under the viewer's window: the name, what kind of file it is, and the rest in
            // two columns, what each thing is and then what it says.
            let mut y = g.h - b.pane_details_h(g);
            // Where the viewer would be, if it has stopped: why there's nothing there.
            if let Some(why) = b.pane_note() {
                cx.label(why, rect(x, ((g.top + y) / 2.0).round() - px(12.0), w, px(24.0)), 13.0, 400, Align::Center, c.dim, 1.0);
            }
            cx.hairline_h(x, y, w);
            y += px(12.0);
            cx.label(&it.name, rect(x, y, w, px(22.0)), 14.0, 600, Align::Left, c.text, 1.0);
            y += px(21.0);
            cx.label(b.kinds.get(it.kind_key()).map_or("", |k| k.type_name.as_str()), rect(x, y, w, px(20.0)), 12.0, 400, Align::Left, c.dim, 1.0);
            y += px(27.0);
            // A folder has a size only once it's been counted.
            let size = if it.dir { b.sizes.known.get(&it.path).copied() } else { Some(it.size) };
            // A drive on Home says how full it is instead; nothing there has a date but the files.
            let drive = b.drives.iter().find(|d| it.special.is_some() && d.root == it.path && d.total > 0);
            let mut rows: Vec<(&str, String)> = match drive {
                Some(d) => vec![("Free", crate::fileops::size_text(d.free)), ("Used", crate::fileops::size_text(d.total.saturating_sub(d.free))), ("Size", crate::fileops::size_text(d.total))],
                None => size.map(|s| ("Size", crate::fileops::size_text(s))).into_iter().collect(),
            };
            if it.modified.is_some() {
                rows.push(("Modified", it.date().to_string()));
            }
            rows.extend(b.pane.details.iter().take(6).map(|(label, value)| (*label, value.clone())));
            for (label, value) in rows {
                cx.label(label, rect(x, y, px(84.0), px(22.0)), 12.0, 400, Align::Left, c.dim, 1.0);
                cx.label(&value, rect(x + px(88.0), y, w - px(88.0), px(22.0)), 12.0, 400, Align::Left, c.text, 1.0);
                y += px(22.0);
            }
        }
        _ => {
            // Several: how many, and how much they come to.
            let files = picked.iter().filter(|it| !it.dir).count();
            let folders = picked.len() - files;
            let count = |n: usize, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
            cx.label(&count(picked.len(), "item", "items"), rect(x, mid - px(36.0), w, px(30.0)), 20.0, 600, Align::Center, c.text, 1.0);
            let parts: Vec<String> = [(files, "file", "files"), (folders, "folder", "folders")].into_iter().filter(|(n, ..)| *n > 0).map(|(n, one, many)| count(n, one, many)).collect();
            cx.label(&parts.join("  ·  "), rect(x, mid, w, px(22.0)), 12.5, 400, Align::Center, c.dim, 1.0);
            if files > 0 {
                let total: u64 = picked.iter().filter(|it| !it.dir).map(|it| it.size).sum();
                cx.label(&crate::fileops::size_text(total), rect(x, mid + px(22.0), w, px(22.0)), 12.5, 400, Align::Center, c.dim, 1.0);
            }
        }
    }
}

/// Where each group of keys goes when they're set in `cols` columns, each group whole and the
/// columns about as tall as one another: its column and how far down that is. With them, how
/// tall the tallest column comes to.
fn keys_placed(cx: &Cx, cols: usize) -> (Vec<(usize, f32)>, f32) {
    let (line, section) = (cx.px(28.0), cx.px(40.0));
    let heights: Vec<f32> = KEYS.iter().map(|(_, keys)| section + keys.len() as f32 * line + cx.px(6.0)).collect();
    let mut placed: Vec<(usize, f32)> = Vec::new();
    let (mut col, mut down, mut tallest) = (0usize, 0.0f32, 0.0f32);
    let even = heights.iter().sum::<f32>() / cols as f32;
    for h in &heights {
        if down > 0.0 && col + 1 < cols && down + h / 2.0 > even {
            col += 1;
            down = 0.0;
        }
        placed.push((col, down));
        down += h;
        tallest = tallest.max(down);
    }
    (placed, tallest)
}

/// Every key, in columns `colw` wide from `left`: what each does on the left, and the keys
/// for it on the right, each in a cap of its own.
fn keys_drawn(cx: &Cx, left: f32, top: f32, colw: f32, placed: &[(usize, f32)]) {
    let (gpu, c) = (cx.gpu, cx.c);
    let px = |d: f32| cx.px(d);
    let (line, section) = (px(28.0), px(40.0));
    for ((name, keys), &(col, down)) in KEYS.iter().zip(placed) {
        let x = left + col as f32 * colw;
        let mut y = top + down;
        cx.label(name, rect(x + px(12.0), y + px(12.0), colw - px(24.0), px(24.0)), 11.5, 600, Align::Left, c.dim, 1.0);
        y += section;
        for (key, what) in *keys {
            let mut right = x + colw - px(12.0);
            for combo in key.split("  ").collect::<Vec<_>>().into_iter().rev() {
                let w = cx.measure(combo, 11.5, 500).ceil() + px(14.0);
                let cap = rect(right - w, y + px(4.0), w, line - px(8.0));
                gpu.fill_round(cap, px(5.0), c.edge.d2d(0.07));
                gpu.stroke_round(cap, px(5.0), 1.0, c.edge.d2d(0.10));
                cx.label(combo, cap, 11.5, 500, Align::Center, c.text, 0.92);
                right -= w + px(4.0);
            }
            cx.label(what, rect(x + px(12.0), y, (right - x - px(18.0)).max(1.0), line), 12.5, 400, Align::Left, c.text, 0.9);
            y += line;
        }
    }
}

/// How far down something is, thinly, at the right-hand edge of what's scrolled.
fn scroll_mark(cx: &Cx, body: D2D_RECT_F, right: f32, content: f32, scroll: f32, max: f32) {
    if max <= 0.0 {
        return;
    }
    let (view, track) = (body.bottom - body.top, body.bottom - body.top - cx.px(8.0));
    let thumb = (track * view / content).max(cx.px(30.0));
    cx.gpu.fill_round(rect(right - cx.px(7.0), body.top + cx.px(4.0) + (track - thumb) * (scroll / max), cx.px(3.0), thumb), cx.px(1.5), cx.c.edge.d2d(0.25));
}

/// Whichever sheet is up over the window.
fn sheet(b: &mut Browser, gpu: &Gpu, g: &Geo, fades: &mut Fades, hits: &mut Vec<(D2D_RECT_F, Hit)>, which: Sheet) {
    // What the sheet is about is taken out while it's drawn: it keeps where it had got to.
    let (mut jump, mut batch) = (std::mem::take(&mut b.jump), b.batch.take());
    let (mut fields, mut scroll) = (Vec::new(), b.sheet_scroll);
    let cx = Cx { gpu, text: &b.text, s: g.s, c: b.colors };
    let max = match (which, &mut batch) {
        (Sheet::Go, _) => sheets::go(&cx, b, &mut jump, g, &mut scroll, &mut fields, hits),
        (Sheet::Rename, Some(batch)) => sheets::rename(&cx, batch, g, fades, b.hover, scroll, &mut fields, hits),
        _ => keys(&cx, b, g, fades, b.hover, hits),
    };
    (b.jump, b.batch, b.sheet_fields) = (jump, batch, fields);
    b.sheet_max = max;
    b.sheet_scroll = scroll.clamp(0.0, max);
}

/// The sheet of keys, up over the window with the rest dimmed behind it. Returns how far down
/// it can be scrolled.
fn keys(cx: &Cx, b: &Browser, g: &Geo, fades: &mut Fades, hover: Option<Hit>, hits: &mut Vec<(D2D_RECT_F, Hit)>) -> f32 {
    let (gpu, c) = (cx.gpu, cx.c);
    let px = |d: f32| cx.px(d);
    gpu.fill(rect(0.0, 0.0, g.w, g.h), Rgb(0, 0, 0).d2d(if c.dark { 0.5 } else { 0.28 }));
    hits.push((rect(0.0, 0.0, g.w, g.h), Hit::SheetOut));
    let cw = px(920.0).min(g.w - px(32.0));
    let head = px(54.0);
    // In as many columns as fit.
    let cols = if cw > px(800.0) { 3 } else if cw > px(540.0) { 2 } else { 1 };
    let (placed, tallest) = keys_placed(cx, cols);
    let content = tallest + px(10.0);
    let ch = (head + 1.0 + content + px(6.0)).ceil().min(g.h - px(40.0));
    let card = rect(((g.w - cw) / 2.0).round(), ((g.h - ch) / 2.0).round(), cw, ch);
    gpu.fill_round(card, px(10.0), c.field.d2d(1.0));
    gpu.stroke_round(card, px(10.0), 1.0, c.edge.d2d(c.line * 1.6));
    hits.push((card, Hit::SheetIn));
    cx.label("Keyboard shortcuts", rect(card.left + px(24.0), card.top, cw - px(90.0), head), 16.0, 600, Align::Left, c.text, 1.0);
    let close = rect(card.right - px(44.0), card.top + px(12.0), px(30.0), px(30.0));
    let v = lit(fades, hover, Hit::SheetClose);
    if v > 0.0 {
        gpu.fill_round(close, px(6.0), c.edge.d2d(c.hover * 1.6 * v));
    }
    cx.glyph('\u{E711}', close, 10.0, c.dim, 1.0);
    hits.push((close, Hit::SheetClose));
    cx.hairline_h(card.left + 1.0, card.top + head, cw - 2.0);
    let body = D2D_RECT_F { left: card.left, top: card.top + head + 1.0, right: card.right, bottom: card.bottom - px(6.0) };
    let max = (content - (body.bottom - body.top)).max(0.0);
    let scroll = b.sheet_scroll.clamp(0.0, max).round();
    gpu.clip(body);
    keys_drawn(cx, card.left + px(12.0), body.top - scroll, ((cw - px(24.0)) / cols as f32).floor(), &placed);
    gpu.unclip();
    scroll_mark(cx, body, card.right, content, scroll, max);
    max
}

/// What "Report a problem" says, as its two sentences: what's filled in, and that nothing is
/// posted yet.
fn two_lines(ctl: Ctl, hint: &str) -> Option<(&str, &str)> {
    let (first, rest) = hint.split_once(". ").filter(|_| matches!(ctl, Ctl::Push(Push::Report, _)))?;
    Some((&hint[..first.len() + 1], rest))
}

/// The settings, filling the window under the tabs: the pages listed down the left, where the
/// sidebar is with a folder showing, and the page chosen beside them, its rows in groups, each
/// row with its switch, list or button at the far end. Returns how far down the page can be
/// scrolled, and how far down it would have to be to show the row the keyboard is on.
fn settings(cx: &Cx, b: &Browser, g: &Geo, fades: &mut Fades, hover: Option<Hit>, hits: &mut Vec<(D2D_RECT_F, Hit)>) -> (f32, Option<f32>) {
    let (gpu, c) = (cx.gpu, cx.c);
    let px = |d: f32| cx.px(d);
    let top = g.strip;
    let side = if g.w > px(600.0) { px(super::SIDEBAR) } else { px(150.0) };
    let page = b.prefs.page.min(PAGES.len() - 1);
    let ring = |r: D2D_RECT_F, radius: f32| gpu.stroke_round(rect(r.left + 1.0, r.top + 1.0, r.right - r.left - 2.0, r.bottom - r.top - 2.0), radius, px(1.5), c.accent.d2d(1.0));

    // ---- The pages ----
    let (left, w) = (px(8.0), side - px(16.0));
    cx.label("Settings", rect(left + px(12.0), top + px(14.0), w - px(20.0), px(28.0)), 17.0, 600, Align::Left, c.text, 1.0);
    let mut y = top + px(54.0);
    for (i, (name, glyph, _)) in PAGES.iter().enumerate() {
        let r = rect(left, y, w, px(32.0));
        let here = i == page;
        let (on, over) = (fades.get(HERE_PAGE | i as u64, here, 180.0), lit(fades, hover, Hit::Nav(i)));
        let a = c.hover * (over + (1.5 - over) * on);
        if a > 0.0 {
            gpu.fill_round(r, px(6.0), c.edge.d2d(a));
        }
        if on > 0.0 {
            gpu.fill_round(rect(left, y + px(9.0), px(3.0), px(14.0)), px(1.5), c.accent.d2d(on));
        }
        if here && b.prefs.keys && b.prefs.focus.is_none() {
            ring(r, px(6.0));
        }
        cx.glyph(*glyph, rect(r.left + px(10.0), y, px(22.0), px(32.0)), 15.0, if here { c.text } else { c.dim }, 1.0);
        cx.label(name, rect(r.left + px(42.0), y, w - px(50.0), px(32.0)), 13.0, if here { 500 } else { 400 }, Align::Left, c.text, 1.0);
        hits.push((r, Hit::Nav(i)));
        y += px(34.0);
    }
    if y + px(20.0) < g.h - px(38.0) {
        cx.label(concat!("View ", env!("CARGO_PKG_VERSION")), rect(left + px(12.0), g.h - px(38.0), w - px(20.0), px(24.0)), 11.5, 400, Align::Left, c.dim, 0.9);
    }

    // ---- The page ----
    // On the same panel the files are on, a shade off the chrome.
    let radius = px(8.0);
    let panel = D2D_RECT_F { left: side, top, right: g.w + radius + 2.0, bottom: g.h + radius + 2.0 };
    gpu.fill_round(panel, radius, c.content.d2d(1.0));
    gpu.stroke_round(panel, radius, 1.0, c.edge.d2d(c.line));
    let body = D2D_RECT_F { left: side + 1.0, top: top + 1.0, right: g.w, bottom: g.h };
    let room = g.w - side;
    let pad = if room > px(560.0) { px(36.0) } else { px(18.0) };
    let (name, _, groups) = PAGES[page];
    // The keys are wider than a column of rows is comfortable to read.
    let cw = (room - pad * 2.0).min(px(if groups.is_empty() { 960.0 } else { 720.0 })).max(px(120.0));
    let x = side + pad;
    let scroll = b.prefs.shown.round();
    let mut reveal = None;
    gpu.clip(body);
    let mut y = body.top + px(26.0) - scroll;
    cx.label(name, rect(x, y, cw, px(32.0)), 22.0, 600, Align::Left, c.text, 1.0);
    y += px(48.0);
    let row_h = px(60.0);
    let mut n = 0usize;
    for (group, rows) in groups {
        cx.label(group, rect(x + px(2.0), y, cw, px(22.0)), 12.0, 600, Align::Left, c.dim, 1.0);
        y += px(28.0);
        let card = rect(x, y, cw, rows.len() as f32 * row_h);
        gpu.fill_round(card, px(8.0), c.field.d2d(1.0));
        gpu.stroke_round(card, px(8.0), 1.0, c.edge.d2d(c.line));
        for (k, &(ctl, title, hint)) in rows.iter().enumerate() {
            let r = rect(x, y, cw, row_h);
            // Only as much of a row as shows takes the mouse.
            let seen = |r: D2D_RECT_F| D2D_RECT_F { top: r.top.max(body.top), bottom: r.bottom.min(body.bottom), ..r };
            if k > 0 {
                cx.hairline_h(x + px(16.0), y, cw - px(32.0));
            }
            let end = r.right - px(16.0);
            let text_right;
            match ctl {
                Ctl::Switch(opt) => {
                    // The whole row is its switch.
                    let over = lit(fades, hover, Hit::Opt(opt));
                    if over > 0.0 {
                        gpu.fill_round(rect(r.left + px(3.0), r.top + px(3.0), cw - px(6.0), row_h - px(6.0)), px(6.0), c.edge.d2d(c.hover * over));
                    }
                    // The knob slides across, and the track fills with the accent.
                    let on = fades.get(OPTION | opt as u64, b.opt(opt), 150.0);
                    let track = rect(end - px(38.0), y + ((row_h - px(20.0)) / 2.0).round(), px(38.0), px(20.0));
                    gpu.fill_round(track, px(10.0), c.edge.d2d(0.18 * (1.0 - on)));
                    if on > 0.0 {
                        gpu.fill_round(track, px(10.0), c.accent.d2d(on));
                    }
                    let knob = if on > 0.5 { c.accent.ink() } else { c.text };
                    gpu.fill_circle(track.left + px(10.0) + px(18.0) * on, track.top + px(10.0), px(7.0), knob.d2d(0.95));
                    text_right = track.left;
                    if seen(r).bottom > seen(r).top {
                        hits.push((seen(r), Hit::Opt(opt)));
                    }
                }
                Ctl::Choice(choice) => {
                    // A box with the answer chosen in it, as wide as the longest of them needs.
                    let (names, now) = b.choice(choice);
                    let widest = names.iter().map(|name| cx.measure(name, 13.0, 400)).fold(0.0f32, f32::max).ceil();
                    let bw = (widest + px(46.0)).max(px(132.0)).min(cw * 0.5);
                    let button = rect(end - bw, y + ((row_h - px(32.0)) / 2.0).round(), bw, px(32.0));
                    let over = lit(fades, hover, Hit::Choice(choice));
                    gpu.fill_round(button, px(6.0), c.edge.d2d(0.05 + c.hover * over));
                    gpu.stroke_round(button, px(6.0), 1.0, c.edge.d2d(c.line * 1.4));
                    cx.label(names[now.min(names.len() - 1)], rect(button.left + px(12.0), button.top, bw - px(40.0), px(32.0)), 13.0, 400, Align::Left, c.text, 1.0);
                    cx.glyph('\u{E70D}', rect(button.right - px(26.0), button.top, px(14.0), px(32.0)), 9.0, c.dim, 1.0);
                    text_right = button.left;
                    if seen(button).bottom > seen(button).top {
                        hits.push((seen(button), Hit::Choice(choice)));
                    }
                }
                Ctl::Push(push, says) => {
                    let says = b.push_says(push, says);
                    let bw = cx.measure(says, 13.0, 500).ceil() + px(32.0);
                    let button = rect(end - bw, y + ((row_h - px(32.0)) / 2.0).round(), bw, px(32.0));
                    let can = b.can_push(push);
                    let over = if can { lit(fades, hover, Hit::Push(push)) } else { 0.0 };
                    gpu.fill_round(button, px(6.0), c.edge.d2d(0.05 + c.hover * over));
                    gpu.stroke_round(button, px(6.0), 1.0, c.edge.d2d(c.line * 1.4));
                    cx.label(says, button, 13.0, 500, Align::Center, c.text, if can { 1.0 } else { 0.4 });
                    text_right = button.left;
                    if can && seen(button).bottom > seen(button).top {
                        hits.push((seen(button), Hit::Push(push)));
                    }
                }
            }
            // What it's called, and under that what it means.
            let hint = b.row_hint(ctl, hint);
            let (tx, tw) = (r.left + px(16.0), (text_right - r.left - px(32.0)).max(1.0));
            if hint.is_empty() {
                cx.label(title, rect(tx, y, tw, row_h), 13.5, 500, Align::Left, c.text, 1.0);
            } else if let Some((first, rest)) = two_lines(ctl, &hint).filter(|_| cx.measure(&hint, 12.0, 400) > tw) {
                // All of this one has to be read, so in a narrow window it takes two lines.
                cx.label(title, rect(tx, y + px(3.0), tw, px(21.0)), 13.5, 500, Align::Left, c.text, 1.0);
                cx.label(first, rect(tx, y + px(23.0), tw, px(16.0)), 12.0, 400, Align::Left, c.dim, 1.0);
                cx.label(rest, rect(tx, y + px(39.0), tw, px(16.0)), 12.0, 400, Align::Left, c.dim, 1.0);
            } else {
                cx.label(title, rect(tx, y + px(10.0), tw, px(21.0)), 13.5, 500, Align::Left, c.text, 1.0);
                cx.label(&hint, rect(tx, y + px(31.0), tw, px(18.0)), 12.0, 400, Align::Left, c.dim, 1.0);
            }
            if b.prefs.focus == Some(n) {
                if b.prefs.keys {
                    ring(r, px(8.0));
                }
                // Where the page would have to be for all of this row to show.
                let (at, view) = (y + scroll - body.top, body.bottom - body.top);
                if r.top < body.top + px(8.0) {
                    reveal = Some(at - px(16.0));
                } else if r.bottom > body.bottom - px(8.0) {
                    reveal = Some(at + row_h - view + px(16.0));
                }
            }
            y += row_h;
            n += 1;
        }
        y += px(22.0);
    }
    if groups.is_empty() {
        let cols = if cw > px(880.0) { 3 } else if cw > px(520.0) { 2 } else { 1 };
        let (placed, tallest) = keys_placed(cx, cols);
        let card = rect(x, y, cw, tallest + px(14.0));
        gpu.fill_round(card, px(8.0), c.field.d2d(1.0));
        gpu.stroke_round(card, px(8.0), 1.0, c.edge.d2d(c.line));
        keys_drawn(cx, x + px(6.0), y, ((cw - px(12.0)) / cols as f32).floor(), &placed);
        y += tallest + px(36.0);
    }
    gpu.unclip();
    let content = y + scroll - body.top + px(4.0);
    let max = (content - (body.bottom - body.top)).max(0.0).round();
    scroll_mark(cx, body, g.w, content, scroll, max);

    // What the window has to say, in a pill at the foot of the page, there being no status bar.
    let said = fades.get(TOAST, b.toast.is_some(), 200.0);
    if let Some(toast) = &b.toast {
        let tw = (cx.measure(toast, 12.5, 500).ceil() + px(32.0)).min(room - px(24.0));
        let pill = rect((side + (room - tw) / 2.0).round(), g.h - px(52.0), tw, px(34.0));
        gpu.fill_round(pill, px(17.0), c.field.d2d(said));
        gpu.stroke_round(pill, px(17.0), 1.0, c.edge.d2d(c.line * 1.6 * said));
        cx.label(toast, rect(pill.left + px(16.0), pill.top, tw - px(32.0), px(34.0)), 12.5, 500, Align::Center, c.text, said);
    }
    (max, reveal)
}

#[cfg(test)]
mod tests {
    use super::{Ctl, Push, two_lines};

    #[test]
    fn only_the_report_row_takes_two_lines_and_they_hold_all_of_it() {
        let hint = view_core::report::hint("1.9.0", "Windows 11 (build 26200)");
        let lines = two_lines(Ctl::Push(Push::Report, ""), &hint);
        assert_eq!(lines, Some(("Fills in only View 1.9.0 and Windows 11 (build 26200).", "Nothing is posted until you press Submit.")));
        assert_eq!(two_lines(Ctl::Push(Push::Update, ""), &hint), None);
    }
}
