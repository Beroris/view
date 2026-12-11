//! Drawing the file browser: the toolbar with its address and filter boxes, the sidebar, and
//! the files as a list or a grid. Everything is drawn from scratch each time something changes,
//! and only the rows in view are touched, so a folder of a hundred thousand files draws as
//! fast as one of ten.
//!
//! What moves is eased here too: the list on its way to where it was scrolled, highlights
//! coming and going, a folder's contents arriving. `paint` says whether anything is still on
//! its way, and is called again next frame if so.

use super::{Browser, Colors, Edit, Fades, Geo, Hit};
use crate::gfx::{Gpu, Texture, rect};
use crate::text::{Align, Text};
use crate::theme::Rgb;
use view_core::field::Field;
use view_core::settings::FilesSort;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::DirectWrite::IDWriteTextLayout;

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
        let (room, h) = (area.right - area.left, area.bottom - area.top);
        let f = self.text.format(self.px(13.0), 400, Align::Left, false)?;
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
        if field.has_selection() {
            let (a, b) = field.range();
            let (x0, x1) = (at(field.units(a)), at(field.units(b)));
            self.gpu.fill(rect(ox + x0, oy, x1 - x0, th), self.c.accent.d2d(if self.c.dark { 0.45 } else { 0.30 }));
        }
        self.gpu.text(&layout, ox, oy, self.c.text.d2d(1.0));
        if !field.has_selection() {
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
        Hit::Tab(i) => 4000 + i as u64,
        Hit::TabClose(i) => 5000 + i as u64,
        Hit::Crumb(i) => 1000 + i as u64,
        Hit::Place(i) => 2000 + i as u64,
        Hit::Drive(i) => 3000 + i as u64,
        _ => 0,
    }
}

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
    let g: Geo = b.geo();
    let motion = b.motion;
    let mut moving = false;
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
    let scroll = b.scroll_shown.clamp(0.0, g.max_scroll()).round();
    let visible = g.visible(scroll);
    b.ensure_icons(visible.clone());
    if g.grid && !b.virtual_dir() {
        // What's in view first, then the screenful below it, so it's there by the time it's scrolled to.
        let ahead = visible.start..(visible.end + visible.len()).min(b.rows.len());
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
    {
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
                if let Some(icon) = folder {
                    let size = px(16.0);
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
        gpu.stroke_round(r, px(6.0), 1.0, if on { c.accent.d2d(0.9) } else { c.edge.d2d(c.line) });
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
    gpu.stroke_round(path_box, px(6.0), 1.0, if editing_path { c.accent.d2d(0.9) } else { c.edge.d2d(c.line) });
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
        let mut y = g.top + px(2.0);
        // Where the window is, as a row's middle: the marker slides there.
        let mut mark_to = None;
        // A row's backing: lit under the mouse, more so for the place the window is showing.
        let backing = |fades: &mut Fades, r: D2D_RECT_F, here: bool, here_key: u64, hit: Hit| {
            let (on, over) = (fades.get(here_key, here, 180.0), lit(fades, hover, hit));
            let a = c.hover * (over + (1.5 - over) * on);
            if a > 0.0 {
                gpu.fill_round(r, px(6.0), c.edge.d2d(a));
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
            hits.push((r, Hit::Place(i)));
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
            // Network keeps its row below, so the drives stop a row short of the bottom.
            if r.bottom + px(46.0) > g.h {
                break;
            }
            let here = drive.root == b.dir;
            if here {
                mark_to = Some(y + px(27.0));
            }
            backing(fades, r, here, HERE_DRIVE | i as u64, Hit::Drive(i));
            let glyph = if drive.network { '\u{E8CE}' } else if drive.removable { '\u{E88E}' } else { '\u{EDA2}' };
            cx.glyph(glyph, rect(r.left + px(10.0), y, px(22.0), px(54.0)), 15.0, if here { c.text } else { c.dim }, 1.0);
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
            hits.push((r, Hit::Drive(i)));
            y += px(56.0);
        }
        // Other computers, and what they share.
        y += px(6.0);
        if y + px(42.0) <= g.h {
            cx.hairline_h(left + px(8.0), y, w - px(16.0));
            y += px(8.0);
            let r = rect(left, y, w, px(32.0));
            if network_here {
                mark_to = Some(y + px(16.0));
            }
            backing(fades, r, network_here, HERE_NETWORK, Hit::Network);
            cx.glyph('\u{E968}', rect(r.left + px(10.0), y, px(22.0), px(32.0)), 15.0, if network_here { c.text } else { c.dim }, 1.0);
            cx.label("Network", rect(r.left + px(42.0), y, w - px(50.0), px(32.0)), 13.0, if network_here { 500 } else { 400 }, Align::Left, c.text, 1.0);
            hits.push((r, Hit::Network));
        }
        // The marker: at the place the window is showing, and sliding there from the last one.
        b.side_mark = match (b.side_mark, mark_to) {
            (Some(at), Some(to)) if motion => {
                let (at, more) = ease(at, to, dt, 26.0);
                moving |= more;
                Some(at)
            }
            (_, to) => to,
        };
        if let Some(at) = b.side_mark {
            gpu.fill_round(rect(left, at.round() - px(7.0), px(3.0), px(14.0)), px(1.5), c.accent.d2d(1.0));
        }
    }

    // ---- The files ----
    // A panel a shade off the chrome, with a rounded corner where toolbar and sidebar meet.
    let radius = if g.side > 0.0 { px(8.0) } else { 0.0 };
    let panel = D2D_RECT_F { left: g.side, top: g.top, right: g.w + radius + 2.0, bottom: g.h + radius + 2.0 };
    gpu.fill_round(panel, radius, c.content.d2d(1.0));
    gpu.stroke_round(panel, radius, 1.0, c.edge.d2d(c.line));

    let (date_col, kind_col, size_col) = g.columns();
    let name_left = g.list.left + g.pad_x + px(42.0);
    let name_right = date_col.or(kind_col).map_or(size_col.0, |col| col.0) - px(12.0);
    if !g.grid {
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
        column("Size", FilesSort::Size, size_col.0, size_col.1, Align::Right);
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
        let fade = if it.hidden { 0.5 } else { 1.0 };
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
        if g.grid {
            let r = rect(cell.left + px(3.0), cell.top + px(3.0), g.cell_w - px(6.0), g.row_h - px(6.0));
            highlight(r, px(7.0));
            let t = px(96.0);
            let frame = rect((cell.left + (g.cell_w - t) / 2.0).round(), cell.top + px(10.0), t, t);
            let thumb = b.thumbs.get_aged(&it.path);
            let shown = thumb.as_ref().map_or(0.0, |(_, age)| fresh(*age, &mut moving));
            // The icon holds the place until the thumbnail has faded in over it.
            if shown < 1.0 {
                if let Some((icon, a)) = icon {
                    let i = px(48.0);
                    cx.picture(icon, rect(frame.left + (t - i) / 2.0, frame.top + (t - i) / 2.0, i, i), 0.0, fade * a * (1.0 - shown));
                }
            }
            if let Some((thumb, _)) = thumb {
                cx.picture(thumb, frame, px(4.0), fade * shown);
            }
            name_box = rect(cell.left + px(8.0), frame.bottom + px(6.0), g.cell_w - px(16.0), px(22.0));
            if renaming != Some(index) {
                cx.label(&it.name, name_box, 12.0, 400, Align::Center, c.text, fade);
            }
        } else {
            highlight(cell, px(5.0));
            let (top, hh) = (cell.top, cell.bottom - cell.top);
            if let Some((icon, a)) = icon {
                let i = px(20.0);
                cx.picture(icon, rect(cell.left + px(12.0), (top + (hh - i) / 2.0).round(), i, i), 0.0, fade * a);
            }
            name_box = rect(name_left, top + px(3.0), (name_right - name_left).max(1.0), hh - px(6.0));
            if renaming != Some(index) {
                cx.label(&it.name, rect(name_left, top, (name_right - name_left).max(1.0), hh), 13.0, 400, Align::Left, c.text, fade);
                // One found in a folder below says which, after its name.
                if let Some(place) = b.whereabouts(index) {
                    let from = name_left + cx.measure(&it.name, 13.0, 400) + px(12.0);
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
            if !it.dir && it.special.is_none() {
                cx.label(&crate::fileops::size_text(it.size), rect(size_col.0, top, size_col.1, hh), 12.0, 400, Align::Right, c.dim, 1.0);
            }
        }
        if let Some(Edit::Rename { item, field }) = &b.edit {
            if *item == index {
                let r = rect(name_box.left - px(6.0), name_box.top, name_box.right - name_box.left + px(6.0), name_box.bottom - name_box.top);
                gpu.fill_round(r, px(4.0), c.field.d2d(1.0));
                gpu.stroke_round(r, px(4.0), 1.0, c.accent.d2d(1.0));
                let area = rect(r.left + px(6.0), r.top, r.right - r.left - px(10.0), r.bottom - r.top);
                if let Some((layout, ox)) = cx.field(field, area, &mut b.field_scroll) {
                    field_hit = Some((layout, ox, area));
                }
            }
        }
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
    let line = rect(g.status.left + px(18.0), g.status.top + 1.0, g.status.right - g.status.left - px(36.0), g.status.bottom - g.status.top - 1.0);
    cx.label(&status, line, 12.0, 400, Align::Left, c.dim, 1.0);
    let said = fades.get(TOAST, b.toast.is_some(), 200.0);
    if let Some(toast) = &b.toast {
        let taken = cx.measure(&status, 12.0, 400) + px(24.0);
        cx.label(toast, rect(line.left + taken, line.top, (line.right - line.left - taken).max(1.0), line.bottom - line.top), 12.0, 500, Align::Right, c.text, said);
    }

    b.hits = hits;
    b.field_hit = field_hit;
    moving
}
