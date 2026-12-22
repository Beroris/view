//! Drawing the two sheets that are typed in: the Ctrl+K box and the one that renames several
//! files at once.

use super::super::going::{Jump, Purpose};
use super::super::renaming::{Batch, WAYS};
use super::*;

type Fields = Vec<(usize, IDWriteTextLayout, f32, D2D_RECT_F)>;

/// A key's cap and what it does, for the foot of a sheet. Returns where the next one goes.
fn key_hint(cx: &Cx, x: f32, r: D2D_RECT_F, key: &str, says: &str) -> f32 {
    let (px, c) = (|d: f32| cx.px(d), cx.c);
    let (kw, sw) = (cx.measure(key, 11.0, 500).ceil() + px(12.0), cx.measure(says, 11.5, 400).ceil() + 2.0);
    if x + kw + px(6.0) + sw > r.right {
        return r.right;
    }
    let h = px(19.0);
    let cap = rect(x, ((r.top + r.bottom - h) / 2.0).round(), kw, h);
    cx.gpu.fill_round(cap, px(4.0), c.edge.d2d(0.07));
    cx.gpu.stroke_round(cap, px(4.0), 1.0, c.edge.d2d(0.10));
    cx.label(key, cap, 11.0, 500, Align::Center, c.text, 0.9);
    cx.label(says, rect(cap.right + px(6.0), r.top, sw, r.bottom - r.top), 11.5, 400, Align::Left, c.dim, 1.0);
    cap.right + px(6.0) + sw + px(14.0)
}

fn behind(cx: &Cx, g: &Geo, hits: &mut Vec<(D2D_RECT_F, Hit)>, card: D2D_RECT_F) {
    let (gpu, c) = (cx.gpu, cx.c);
    gpu.fill(rect(0.0, 0.0, g.w, g.h), Rgb(0, 0, 0).d2d(if c.dark { 0.5 } else { 0.28 }));
    hits.push((rect(0.0, 0.0, g.w, g.h), Hit::SheetOut));
    gpu.fill_round(card, cx.px(10.0), c.field.d2d(1.0));
    gpu.stroke_round(card, cx.px(10.0), 1.0, c.edge.d2d(c.line * 1.6));
    hits.push((card, Hit::SheetIn));
}

/// A path that's too long for its place without the start of it: the folders nearest are what
/// tell one from another.
fn shortened(cx: &Cx, path: &str, room: f32) -> String {
    let mut out = path.to_string();
    let mut rest = path;
    while cx.measure(&out, 12.0, 400) > room {
        let Some(at) = rest.find('\\') else { break };
        rest = &rest[at + 1..];
        out = format!("…\\{rest}");
    }
    out
}

/// The Ctrl+K box: what's typed, the folders that fit it, and the keys that act on them. It
/// hangs from near the top, so that the line being typed in stays put as the list under it
/// grows and shrinks.
pub fn go(cx: &Cx, b: &Browser, jump: &mut Jump, g: &Geo, scrolled: &mut f32, fields: &mut Fields, hits: &mut Vec<(D2D_RECT_F, Hit)>) -> f32 {
    let (gpu, c) = (cx.gpu, cx.c);
    let px = |d: f32| cx.px(d);
    let (row, head, foot) = (px(38.0), px(52.0), px(36.0));
    let cw = px(620.0).min(g.w - px(32.0));
    let top = (g.h * 0.13).round().clamp(px(16.0), px(110.0));
    let n = jump.found.len();
    let most = (((g.h - top - head - foot - px(28.0)) / row).floor() as usize).clamp(1, 9);
    let lines = n.clamp(1, most);
    let body_h = lines as f32 * row + px(12.0);
    let card = rect(((g.w - cw) / 2.0).round(), top, cw, head + body_h + foot);
    behind(cx, g, hits, card);

    // ---- What's typed ----
    let line = rect(card.left, card.top, cw, head);
    let (icon, asks) = match (jump.purpose, jump.files.len()) {
        (Purpose::Go, _) => ('\u{E721}', "Go to a folder, or type a path".to_string()),
        (Purpose::Copy, 1) => ('\u{E8C8}', "Copy it to which folder?".to_string()),
        (Purpose::Copy, k) => ('\u{E8C8}', format!("Copy {k} items to which folder?")),
        (Purpose::Move, 1) => ('\u{E8DE}', "Move it to which folder?".to_string()),
        (Purpose::Move, k) => ('\u{E8DE}', format!("Move {k} items to which folder?")),
    };
    cx.glyph(icon, rect(line.left + px(14.0), line.top, px(24.0), head), 15.0, c.dim, 1.0);
    let area = rect(line.left + px(48.0), line.top + px(8.0), cw - px(64.0), head - px(16.0));
    if jump.field.is_empty() {
        cx.label(&asks, rect(area.left + px(3.0), area.top, area.right - area.left, area.bottom - area.top), 15.0, 400, Align::Left, c.dim, 0.85);
    }
    if let Some((layout, ox)) = cx.field_sized(&jump.field, area, &mut jump.field_scroll, 15.0, true) {
        fields.push((0, layout, ox, area));
        hits.push((area, Hit::SheetField(0)));
    }
    cx.hairline_h(card.left + 1.0, line.bottom, cw - 2.0);

    // ---- The folders ----
    let body = rect(card.left, line.bottom + 1.0, cw, body_h - 1.0);
    let max = ((n as f32 - lines as f32) * row).max(0.0);
    if std::mem::take(&mut jump.reveal) {
        let y = jump.at as f32 * row;
        *scrolled = scrolled.min(y).max(y + row - lines as f32 * row).max(0.0);
    }
    let scroll = scrolled.clamp(0.0, max).round();
    if n == 0 {
        let says = if jump.waiting { "" } else { "No folder like that. A whole path works too, such as D:\\Photos" };
        cx.label(says, body, 13.0, 400, Align::Center, c.dim, 1.0);
    }
    let folder = b.kinds.get(crate::fileops::KIND_FOLDER).and_then(|k| k.icon.as_ref());
    gpu.clip(body);
    for (i, k) in jump.found.iter().enumerate().skip((scroll / row) as usize).take(lines + 1) {
        let r = rect(card.left + px(6.0), body.top + px(5.0) + i as f32 * row - scroll, cw - px(12.0), row);
        let on = i == jump.at;
        if on {
            gpu.fill_round(r, px(6.0), c.accent.d2d(if c.dark { 0.26 } else { 0.16 }));
        }
        let pic = rect(r.left + px(10.0), r.top, px(20.0), row);
        match (k.glyph, folder) {
            (Some(glyph), _) => cx.glyph(glyph, pic, 15.0, c.text, 0.9),
            (None, Some(icon)) => cx.picture(icon, rect(pic.left, (r.top + (row - px(18.0)) / 2.0).round(), px(18.0), px(18.0)), 0.0, 1.0),
            _ => {}
        }
        let (left, right) = (r.left + px(42.0), r.right - px(12.0));
        // The name as far as it needs, and where it is after it, as much as fits.
        let nw = (cx.measure(&k.name, 13.5, 500).ceil() + 2.0).min((right - left) * 0.7);
        cx.label(&k.name, rect(left, r.top, nw, row), 13.5, 500, Align::Left, c.text, 1.0);
        let room = right - left - nw - px(10.0);
        cx.label(&shortened(cx, &k.within, room), rect(left + nw + px(10.0), r.top, room, row), 12.0, 400, Align::Left, c.dim, 0.95);
        hits.push((D2D_RECT_F { top: r.top.max(body.top), bottom: r.bottom.min(body.bottom), ..r }, Hit::GoRow(i)));
    }
    gpu.unclip();
    scroll_mark(cx, body, card.right, n as f32 * row, scroll, max);

    // ---- The keys ----
    cx.hairline_h(card.left + 1.0, card.bottom - foot, cw - 2.0);
    let foot = rect(card.left + px(14.0), card.bottom - foot, cw - px(28.0), foot);
    let does = match jump.purpose {
        Purpose::Go => "Open",
        Purpose::Copy => "Copy here",
        Purpose::Move => "Move here",
    };
    let mut x = key_hint(cx, foot.left, foot, "Enter", does);
    if jump.purpose == Purpose::Go && b.pick.is_none() {
        x = key_hint(cx, x, foot, "Ctrl+Enter", "New tab");
    }
    x = key_hint(cx, x, foot, "Tab", "Look inside");
    key_hint(cx, x, foot, "Esc", "Close");
    max
}

/// The sheet that renames several files: how, the two boxes for it, and every name as it is
/// and as it would be.
#[allow(clippy::too_many_arguments)]
pub fn rename(cx: &Cx, batch: &mut Batch, g: &Geo, fades: &mut Fades, hover: Option<Hit>, scrolled: f32, fields: &mut Fields, hits: &mut Vec<(D2D_RECT_F, Hit)>) -> f32 {
    let (gpu, c) = (cx.gpu, cx.c);
    let px = |d: f32| cx.px(d);
    let (row, foot) = (px(30.0), px(60.0));
    let cw = px(720.0).min(g.w - px(32.0));
    let n = batch.names.len();
    let top_h = px(186.0);
    let ch = (top_h + (n as f32 * row + px(12.0)).max(px(110.0)) + foot).min(g.h - px(40.0)).max(top_h + foot + row);
    let card = rect(((g.w - cw) / 2.0).round(), ((g.h - ch) / 2.0).round().max(px(8.0)), cw, ch);
    behind(cx, g, hits, card);
    let (left, right) = (card.left + px(24.0), card.right - px(24.0));
    cx.label(&format!("Rename {n} items"), rect(left, card.top + px(4.0), cw - px(100.0), px(50.0)), 16.0, 600, Align::Left, c.text, 1.0);
    let close = rect(card.right - px(44.0), card.top + px(14.0), px(30.0), px(30.0));
    let v = lit(fades, hover, Hit::SheetClose);
    if v > 0.0 {
        gpu.fill_round(close, px(6.0), c.edge.d2d(c.hover * 1.6 * v));
    }
    cx.glyph('\u{E711}', close, 10.0, c.dim, 1.0);
    hits.push((close, Hit::SheetClose));

    // ---- The ways, side by side ----
    let widths: Vec<f32> = WAYS.iter().map(|(name, _)| cx.measure(name, 12.5, 500).ceil() + px(28.0)).collect();
    let bar = rect(left, card.top + px(56.0), widths.iter().sum::<f32>() + px(6.0), px(34.0));
    gpu.fill_round(bar, px(7.0), c.edge.d2d(0.06));
    let mut x = bar.left + px(3.0);
    for (i, (name, _)) in WAYS.iter().enumerate() {
        let r = rect(x, bar.top + px(3.0), widths[i], px(28.0));
        let on = fades.get(super::WAY | i as u64, i == batch.way, 160.0);
        let over = lit(fades, hover, Hit::Way(i));
        gpu.fill_round(r, px(5.0), c.edge.d2d((c.hover * over).max(0.13 * on)));
        cx.label(name, r, 12.5, 500, Align::Center, if i == batch.way { c.text } else { c.dim }, 1.0);
        hits.push((r, Hit::Way(i)));
        x += widths[i];
    }
    if batch.way == 0 {
        // A small switch at the end of the same line.
        let tw = cx.measure("Match case", 12.5, 400).ceil() + 2.0;
        let track = rect(right - px(32.0), bar.top + px(8.0), px(32.0), px(18.0));
        let label = rect(track.left - px(10.0) - tw, bar.top, tw, px(34.0));
        if label.left > bar.right + px(8.0) {
            let on = fades.get(super::WAY | 8, batch.case, 150.0);
            gpu.fill_round(track, px(9.0), c.edge.d2d(0.18 * (1.0 - on)));
            if on > 0.0 {
                gpu.fill_round(track, px(9.0), c.accent.d2d(on));
            }
            gpu.fill_circle(track.left + px(9.0) + px(14.0) * on, track.top + px(9.0), px(6.0), if on > 0.5 { c.accent.ink() } else { c.text }.d2d(0.95));
            cx.label("Match case", label, 12.5, 400, Align::Left, c.text, 0.95);
            if batch.on == 2 {
                gpu.stroke_round(rect(label.left - px(8.0), bar.top + px(2.0), track.right - label.left + px(14.0), px(30.0)), px(6.0), px(1.5), c.accent.d2d(1.0));
            }
            hits.push((rect(label.left, bar.top, track.right - label.left, px(34.0)), Hit::Case));
        }
    }

    // ---- The two boxes ----
    let gap = px(14.0);
    // A number needs less room than a name.
    let first = if batch.way == 2 { ((right - left - gap) * 0.74).round() } else { ((right - left - gap) / 2.0).round() };
    for which in 0..2 {
        let (x, w) = if which == 0 { (left, first) } else { (left + first + gap, right - left - first - gap) };
        cx.label(WAYS[batch.way].1[which], rect(x + px(1.0), bar.bottom + px(12.0), w, px(18.0)), 11.5, 500, Align::Left, c.dim, 1.0);
        let r = rect(x, bar.bottom + px(33.0), w, px(34.0));
        let on = batch.on == which;
        gpu.fill_round(r, px(6.0), c.content.d2d(1.0));
        field_ring(gpu, fades, &c, g.s, r, px(6.0), super::RING_SHEET + which as u64, on);
        let area = rect(r.left + px(10.0), r.top, w - px(20.0), px(34.0));
        let mut scroll = batch.scrolls[which];
        if let Some((layout, ox)) = cx.field_sized(batch.field(which), area, &mut scroll, 13.0, on) {
            fields.push((which, layout, ox, r));
        }
        batch.scrolls[which] = scroll;
        if batch.way == 2 && which == 0 && batch.field(0).is_empty() {
            cx.label("Holiday ###  gives  Holiday 001", rect(area.left + px(4.0), area.top, w - px(24.0), px(34.0)), 13.0, 400, Align::Left, c.dim, 0.7);
        }
        hits.push((r, Hit::SheetField(which)));
    }

    // ---- The names ----
    let body = D2D_RECT_F { left: card.left, top: card.top + top_h, right: card.right, bottom: card.bottom - foot };
    gpu.fill(D2D_RECT_F { left: body.left + 1.0, right: body.right - 1.0, ..body }, c.content.d2d(1.0));
    cx.hairline_h(card.left + 1.0, body.top, cw - 2.0);
    let content = n as f32 * row + px(12.0);
    let max = (content - (body.bottom - body.top)).max(0.0);
    let scroll = scrolled.clamp(0.0, max).round();
    let half = ((right - left - px(36.0)) / 2.0).round();
    let bad = if c.dark { Rgb(0xF2, 0x6D, 0x6D) } else { Rgb(0xC4, 0x2B, 0x2B) };
    gpu.clip(D2D_RECT_F { top: body.top + 1.0, ..body });
    for (i, (was, change)) in batch.names.iter().zip(&batch.changes).enumerate().skip((scroll / row) as usize).take(((body.bottom - body.top) / row) as usize + 2) {
        let y = body.top + px(6.0) + i as f32 * row - scroll;
        let same = change.to == was.name && change.trouble.is_none();
        cx.label(&was.name, rect(left, y, half, row), 12.5, 400, Align::Left, c.dim, if same { 0.8 } else { 1.0 });
        if same {
            continue;
        }
        cx.glyph('\u{E72A}', rect(left + half, y, px(36.0), row), 9.5, c.dim, 0.9);
        let mut room = half;
        if let Some(trouble) = change.trouble {
            let says = trouble.says();
            let tw = cx.measure(says, 11.5, 500).ceil() + 2.0;
            cx.label(says, rect(right - tw, y, tw, row), 11.5, 500, Align::Right, bad, 1.0);
            room -= tw + px(12.0);
        }
        cx.label(&change.to, rect(left + half + px(36.0), y, room.max(1.0), row), 12.5, 500, Align::Left, if change.trouble.is_some() { bad } else { c.text }, 1.0);
    }
    gpu.unclip();
    scroll_mark(cx, body, card.right, content, scroll, max);

    // ---- The buttons ----
    cx.hairline_h(card.left + 1.0, body.bottom, cw - 2.0);
    let (ready, stuck) = batch.counts();
    let mut x = right;
    let names = |k: usize| if k == 1 { "1 item".to_string() } else { format!("{k} items") };
    let go = if ready == 0 { "Rename".to_string() } else { format!("Rename {}", names(ready)) };
    for (label, hit, main) in [(go.as_str(), Hit::SheetOk, true), ("Cancel", Hit::SheetCancel, false)] {
        let w = (cx.measure(label, 13.0, 500).ceil() + px(32.0)).max(px(88.0));
        let r = rect(x - w, body.bottom + px(14.0), w, px(32.0));
        let can = !main || ready > 0;
        let over = if can { lit(fades, hover, hit) } else { 0.0 };
        if main && can {
            gpu.fill_round(r, px(6.0), c.accent.d2d(1.0 - 0.12 * over));
            cx.label(label, r, 13.0, 500, Align::Center, c.accent.ink(), 1.0);
        } else {
            gpu.fill_round(r, px(6.0), c.edge.d2d(0.06 + c.hover * over));
            gpu.stroke_round(r, px(6.0), 1.0, c.edge.d2d(c.line * 1.2));
            cx.label(label, r, 13.0, 500, Align::Center, c.text, if can { 1.0 } else { 0.4 });
        }
        if can {
            hits.push((r, hit));
        }
        x -= w + px(8.0);
    }
    let (says, colour) = if stuck > 0 {
        (if stuck == 1 { "1 can't be renamed like this".to_string() } else { format!("{stuck} can't be renamed like this") }, bad)
    } else if ready == 0 {
        (["Type what to look for in the names", "Type what to add to each name", "Type a name. # is where the number goes"][batch.way].to_string(), c.dim)
    } else {
        ("Ctrl+Z puts the old names back".to_string(), c.dim)
    };
    cx.label(&says, rect(left, body.bottom, (x - left - px(8.0)).max(1.0), foot), 12.0, 400, Align::Left, colour, 1.0);
    max
}
