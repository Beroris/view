//! The screen for editing a text file: the text, with the file's name and what can be done over
//! it, the find, replace and line bar under it, and where the caret is along the bottom.

use super::*;
use crate::editing::{Act, EditBar, EditBarKind};

/// Where the text starts, as on the page it's read on, and the strip along the bottom, in DIPs.
const TOP: f32 = 56.0;
const STRIP: f32 = 30.0;
/// The height of each row of the bar.
const ROW: f32 = 38.0;

fn bar_height(bar: Option<EditBarKind>, s: f32) -> f32 {
    match bar {
        None => 0.0,
        Some(EditBarKind::Replace) => (ROW * 2.0 * s).round(),
        Some(_) => (ROW * s).round(),
    }
}

/// The part of the window the text has, given the bar that's open. It ends above the bar, so no
/// line is ever under it.
pub fn text_area(w: f32, h: f32, s: f32, bar: Option<EditBarKind>) -> D2D_RECT_F {
    let top = (TOP * s).round();
    let under = (STRIP * s).round() + if bar.is_some() { bar_height(bar, s) + (20.0 * s).round() } else { 0.0 };
    rect(0.0, top, w, (h - top - under).max(1.0))
}

pub(super) fn edit_text(app: &mut App, gpu: &mut Gpu, cw: f32, ch: f32) {
    let Some(edit) = app.peek.as_ref().and_then(|k| k.edit.as_ref()) else { return };
    let (editor, changed, form) = (edit.editor.clone(), edit.changed, edit.draft.saved().form);
    let kind = edit.bar.as_ref().map(|b| b.kind);
    let (p, s) = (app.palette, app.scale());
    app.ui.solid = true;
    let scene = gpu.begin_scene();
    gpu.clear(p.panel.d2d(1.0));
    let area = text_area(cw, ch, s, kind);
    editor.place(&app.text, &p, s, area);
    editor.draw(gpu, &app.text, &p, area);
    let line = p.edge.d2d(p.edge_alpha);
    // Something has gone up under the name.
    if editor.share() > 0.0 {
        gpu.fill(rect(0.0, area.top - 1.0, cw, 1.0), line);
    }
    let strip = rect(0.0, ch - (STRIP * s).round(), cw, (STRIP * s).round());
    gpu.fill(rect(0.0, strip.top, cw, 1.0), line);
    if scene {
        gpu.end_scene();
    }
    status(app, gpu, strip, &editor, form);
    top(app, gpu, cw, changed, &editor);
    bar(app, gpu, cw, strip.top, &editor);
    caption_buttons(app, gpu, cw, 1.0);
    if let Some((msg, _)) = &app.toast {
        let msg = msg.clone();
        toast(app, gpu, cw, &msg);
    }
}

/// The caret's place on the left, and how the file is written on the right.
fn status(app: &mut App, gpu: &Gpu, r: D2D_RECT_F, editor: &crate::editing::TextEditor, form: view_core::text_form::Form) {
    let cx = Ctx { text: &app.text, s: app.scale() };
    let p = app.palette;
    let h = r.bottom - r.top;
    let pad = cx.px(8.0);
    let (line, column) = editor.caret();
    let (a, b) = editor.selection();
    let mut place = format!("Line {line}, column {column}");
    if b > a {
        place.push_str(&format!("  ·  {} selected", b - a));
    }
    let encoding = if form.mark && form.encoding != view_core::text_form::Encoding::Utf8Bom { format!("{} with BOM", form.encoding.name()) } else { form.encoding.name().to_string() };
    let wrap = if app.settings.text_wrap { "Wrap on" } else { "Wrap off" };
    let mut targets = Vec::new();
    let mut item = |x: f32, text: &str, act: Option<Act>| {
        let w = (measure(&cx, text, 12.0, 400) + pad * 2.0).round();
        let b = rect(x, r.top + cx.px(4.0), w, h - cx.px(8.0));
        let mut ink = p.dim;
        if let Some(act) = act {
            let hit = Hit::Button(Cmd::Text(act));
            hover_fill(gpu, &app.ui, &p, b, hit, (b.bottom - b.top) / 2.0, 1.0, false);
            if app.ui.hover == Some(hit) {
                ink = p.text;
            }
            targets.push((b, hit, act));
        }
        label(&cx, gpu, text, b, 12.0, 400, Align::Center, ink, 1.0);
        w
    };
    let left = cx.px(20.0);
    let used = left + item(left, &place, Some(Act::Line));
    let mut x = r.right - cx.px(20.0);
    // In a narrow window the least useful go first.
    for (text, act) in [(wrap, Some(Act::Wrap)), (form.line_ending.name(), None), (encoding.as_str(), None)] {
        let w = (measure(&cx, text, 12.0, 400) + pad * 2.0).round();
        if x - w < used {
            break;
        }
        x -= w;
        item(x, text, act);
    }
    for (b, hit, act) in targets {
        app.ui.targets.push((b, hit));
        app.ui.tips.push((b, Cmd::Text(act)));
    }
}

/// Undo, redo and find on the left, the name in the middle, and Save and Done by the window's
/// own buttons.
fn top(app: &mut App, gpu: &mut Gpu, cw: f32, changed: bool, editor: &crate::editing::TextEditor) {
    let s = app.scale();
    let p = app.palette;
    let name = app.folder.current().map(|e| e.name.clone()).unwrap_or_default();
    let (h, mid) = ((PILL * s).round(), (TITLE / 2.0 * s).round());
    let y = (mid - h / 2.0).round();
    let mut right = cw - (CAPTION_W * s).round() * 3.0 - (10.0 * s).round();
    for (text, act, main) in [("Done", Act::Done, false), ("Save", Act::Save, changed)] {
        let cx = Ctx { text: &app.text, s };
        let w = (measure(&cx, text, 12.5, 600) + cx.px(28.0)).round();
        let r = rect(right - w, y, w, h);
        let hit = Hit::Button(Cmd::Text(act));
        let (hovered, pressed) = (app.ui.hover == Some(hit), app.ui.pressed == Some(hit));
        let ink = if main {
            gpu.fill_round(r, h / 2.0, p.accent.d2d(if pressed { 0.8 } else if hovered { 0.9 } else { 1.0 }));
            p.accent.ink()
        } else {
            gpu.fill_round(r, h / 2.0, p.hover.d2d(p.hover_alpha * if pressed { 2.0 } else if hovered { 1.5 } else { 0.8 }));
            p.text
        };
        label(&cx, gpu, text, r, 12.5, 600, Align::Center, ink, if act == Act::Save && !changed { 0.45 } else { 1.0 });
        app.ui.targets.push((r, hit));
        app.ui.tips.push((r, Cmd::Text(act)));
        right = r.left - cx.px(6.0);
    }
    let cx = Ctx { text: &app.text, s };
    let mut left = cx.px(14.0);
    if cw > cx.px(620.0) {
        for (act, glyph, on) in [(Act::Undo, '\u{E7A7}', editor.can_undo()), (Act::Redo, '\u{E7A6}', editor.can_redo()), (Act::Find, '\u{E721}', true)] {
            let r = rect(left, y, h, h);
            let hit = Hit::Button(Cmd::Text(act));
            if on {
                hover_fill(gpu, &app.ui, &p, r, hit, h / 2.0, 1.0, false);
                app.ui.targets.push((r, hit));
                app.ui.tips.push((r, Cmd::Text(act)));
            }
            icon(&cx, gpu, glyph, r, 13.0, p.text, if on { 0.9 } else { 0.3 }, false);
            left += h + cx.px(2.0);
        }
        left += cx.px(10.0);
    }
    // The name keeps to the window's middle until there's no room for it there. It isn't a
    // button, so the window can be held by it.
    let dot = if changed { cx.px(14.0) } else { 0.0 };
    let room = (right - cx.px(8.0) - left - dot).max(0.0);
    let w = measure(&cx, &name, 13.0, 600).ceil().min(room);
    let x = ((cw - w) / 2.0).round().min(right - cx.px(8.0) - w).max(left + dot);
    if changed {
        gpu.fill_circle(x - cx.px(10.0), mid, cx.px(3.0), p.accent.d2d(1.0));
    }
    label(&cx, gpu, &name, rect(x, y, w + cx.px(2.0), h), 13.0, 600, Align::Left, p.text, 1.0);
}

fn bar(app: &mut App, gpu: &mut Gpu, cw: f32, floor: f32, editor: &crate::editing::TextEditor) {
    app.ui.edit_fields = [None, None];
    let Some(EditBar { kind, fields, scroll, at, active, case, .. }) = app.peek.as_ref().and_then(|k| k.edit.as_ref()).and_then(|e| e.bar.as_ref()) else { return };
    let (kind, fields, mut scroll, at, active, case) = (*kind, fields.clone(), *scroll, *at, *active, *case);
    let (p, s) = (app.palette, app.scale());
    let cx = Ctx { text: &app.text, s };
    let row = cx.px(ROW);
    let h = bar_height(Some(kind), s);
    let w = cx.px(if kind == EditBarKind::Line { 260.0 } else { 460.0 }).min(cw - cx.px(24.0)).round();
    let r = rect(((cw - w) / 2.0).round(), floor - h - cx.px(10.0), w, h);
    glass_box(gpu, &p, r, row / 2.0, s, 1.0);
    let b = cx.px(30.0);
    let by = r.top + (row - b) / 2.0;
    let count = editor.find_count();
    let some = count.is_some_and(|(_, n)| n > 0);
    let mut targets = Vec::new();

    // The buttons of the first row, from the right.
    let mut right = r.right - cx.px(4.0);
    let mut buttons = vec![(Act::CloseBar, '\u{E8BB}', 8.5, true)];
    if kind != EditBarKind::Line {
        buttons.extend([(Act::Next, '\u{E70D}', 10.0, some), (Act::Previous, '\u{E70E}', 10.0, some)]);
    }
    for (act, glyph, size, on) in buttons {
        let br = rect(right - b, by, b, b);
        let hit = Hit::Button(Cmd::Text(act));
        hover_fill(gpu, &app.ui, &p, br, hit, b / 2.0, 1.0, false);
        icon(&cx, gpu, glyph, br, size, p.text, if on { 1.0 } else { 0.35 }, false);
        targets.push((br, hit));
        right -= b;
    }
    if kind != EditBarKind::Line {
        let br = rect(right - b, by, b, b);
        let hit = Hit::Button(Cmd::Text(Act::Case));
        hover_fill(gpu, &app.ui, &p, br, hit, b / 2.0, 1.0, case);
        label(&cx, gpu, "Aa", br, 12.0, 600, Align::Center, p.text, if case { 1.0 } else { 0.6 });
        targets.push((br, hit));
        right -= b;
    }
    let status = match (kind, count) {
        (EditBarKind::Line, _) => format!("of {}", editor.lines()),
        _ if fields[0].is_empty() => String::new(),
        (_, Some((_, 0))) => "Not found".into(),
        (_, Some((Some(i), n))) => format!("{i} of {n}"),
        (_, Some((None, n))) => format!("{n} found"),
        _ => String::new(),
    };
    let gap = cx.px(8.0);
    if !status.is_empty() {
        let sw = measure(&cx, &status, 12.0, 500).ceil();
        label(&cx, gpu, &status, rect(right - gap - sw, r.top, sw + cx.px(2.0), row), 12.0, 500, Align::Left, p.dim, 1.0);
        right -= sw + gap;
    }
    right -= gap;
    let mut left = r.left + cx.px(16.0);
    if kind == EditBarKind::Line {
        let lead = measure(&cx, "Go to line", 13.0, 500);
        label(&cx, gpu, "Go to line", rect(left, r.top, lead + cx.px(2.0), row), 13.0, 500, Align::Left, p.dim, 1.0);
        left += lead + cx.px(10.0);
    } else {
        icon(&cx, gpu, '\u{E721}', rect(left, r.top, cx.px(14.0), row), 11.0, p.dim, 1.0, false);
        left += cx.px(24.0);
    }
    let mut boxes = [None, None];
    let area = rect(left, r.top, (right - left).max(cx.px(20.0)), row);
    let hint = if kind == EditBarKind::Line { "" } else { "Find in this file" };
    let drawn = text_box(&cx, gpu, &p, area, &fields[0], scroll[0], hint, active && at == 0);
    if active && at == 0 {
        drawn.place_typing(app.hwnd);
    }
    (boxes[0], scroll[0]) = (drawn.layout, drawn.scroll);
    targets.push((area, Hit::EditField(0)));

    if kind == EditBarKind::Replace {
        let y = r.top + row;
        gpu.fill(rect(r.left + cx.px(16.0), y, w - cx.px(32.0), 1.0), p.edge.d2d(p.edge_alpha));
        let mut right = r.right - cx.px(6.0);
        for (text, act) in [("Replace all", Act::ReplaceAll), ("Replace", Act::ReplaceOne)] {
            let bw = (measure(&cx, text, 12.5, 600) + cx.px(22.0)).round();
            let br = rect(right - bw, y + (row - cx.px(28.0)) / 2.0, bw, cx.px(28.0));
            let hit = Hit::Button(Cmd::Text(act));
            hover_fill(gpu, &app.ui, &p, br, hit, cx.px(14.0), 1.0, false);
            label(&cx, gpu, text, br, 12.5, 600, Align::Center, p.text, if some { 1.0 } else { 0.35 });
            targets.push((br, hit));
            right = br.left - cx.px(2.0);
        }
        let area = rect(left, y, (right - gap - left).max(cx.px(20.0)), row);
        let drawn = text_box(&cx, gpu, &p, area, &fields[1], scroll[1], "Replace with", active && at == 1);
        if active && at == 1 {
            drawn.place_typing(app.hwnd);
        }
        (boxes[1], scroll[1]) = (drawn.layout, drawn.scroll);
        targets.push((area, Hit::EditField(1)));
    }
    for (r, hit) in targets {
        app.ui.targets.push((r, hit));
        if let Hit::Button(cmd) = hit {
            app.ui.tips.push((r, cmd));
        }
    }
    app.ui.edit_fields = boxes;
    if let Some(bar) = app.peek.as_mut().and_then(|k| k.edit.as_mut()).and_then(|e| e.bar.as_mut()) {
        bar.scroll = scroll;
    }
}
