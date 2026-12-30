//! Editing a text file in its own window: Windows' text editor drawn by View (`rich.rs`), with
//! View's line numbers, colours, selection and find. What the window does with it is in
//! `text_edit.rs`, and how the rest of it looks in `text_screen.rs`.

use crate::doc::syntax;
use crate::gfx::{Gpu, rect};
use crate::rich::{BLINK, Services, Shared};
use crate::text::Text;
use crate::theme::{Palette, Rgb};
use crate::util::trace;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use view_core::draft::Draft;
use view_core::draft_steps::Goal;
use view_core::field::Field;
use view_core::kind::{Lang, TextKind};
use view_core::recovery::{self, Copy, Owner};
use view_core::text_find::{self, Range};
use view_core::textfile::{self, Token};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE;
use windows::Win32::Graphics::DirectWrite::DWRITE_LINE_SPACING_METHOD_UNIFORM;
use windows::Win32::Graphics::Gdi::{DEFAULT_CHARSET, GetDC, GetDeviceCaps, LOGPIXELSY, ReleaseDC};
use windows::Win32::UI::Controls::RichEdit::*;
use windows::Win32::UI::Controls::{EM_CANUNDO, EM_CHARFROMPOS, EM_EMPTYUNDOBUFFER, EM_GETFIRSTVISIBLELINE, EM_GETLINECOUNT, EM_LINEINDEX, EM_LINESCROLL, EM_POSFROMCHAR, EM_SCROLLCARET, EM_UNDO};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BSTR;

/// The biggest file that can be edited. Bigger ones can be read.
pub const MOST: u64 = 10 << 20;
/// The most text that's coloured, in UTF-16 units, and the most that's coloured again on every
/// key rather than once typing pauses.
const COLOUR_MOST: usize = 1 << 20;
const COLOUR_NOW: usize = 60_000;
/// Colouring the text again, after typing pauses.
const RECOLOUR: usize = 0x7002;

/// What can be asked of the editor, from a key, a button or the menu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    Save,
    /// Back to reading, asking first about changes that aren't saved.
    Done,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    Find,
    Replace,
    ReplaceOne,
    ReplaceAll,
    /// Whether capitals matter to the find.
    Case,
    Next,
    Previous,
    CloseBar,
    Line,
    Wrap,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EditBarKind {
    Find,
    Replace,
    Line,
}

/// The bar under the text, to find, replace or go to a line.
pub struct EditBar {
    pub kind: EditBarKind,
    /// What's looked for or the line to go to, and what goes in its place.
    pub fields: [Field; 2],
    /// How far each is scrolled left, in pixels, to keep its caret in the box.
    pub scroll: [f32; 2],
    /// The box typing goes in.
    pub at: usize,
    /// Typing goes in the bar, not the text.
    pub active: bool,
    pub case: bool,
    /// A Chinese, Japanese or Korean word is being put together in the bar, so Esc is for that.
    pub composing: bool,
}

/// How a file's text is coloured.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Look {
    None,
    Json,
    Code(Lang),
}

impl Look {
    /// How a file of this kind is coloured, and whether its lines are numbered, as they are when
    /// it's read.
    pub fn of(kind: TextKind, text: &str) -> (Look, bool) {
        match kind {
            TextKind::Plain => match view_core::kind::from_shebang(text.lines().next().unwrap_or("")) {
                Some(lang) => (Look::Code(lang), true),
                None => (Look::None, false),
            },
            TextKind::Json => (Look::Json, true),
            TextKind::Code(lang) => (Look::Code(lang), true),
            TextKind::Markdown | TextKind::Table(_) => (Look::None, true),
        }
    }
}

/// The sizes of the page, in pixels.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
struct Page {
    scale: f32,
    size: f32,
    line: f32,
    char_w: f32,
    left: f32,
    /// How wide the line numbers are, with the room after them.
    gutter: f32,
}

/// A row on screen: a line, or a part of one that's wrapped.
struct Row {
    from: usize,
    next: usize,
    y: f32,
}

pub struct Finding {
    pub query: String,
    pub case: bool,
    pub hits: Vec<Range>,
    /// Where the caret was when the find began: typing looks from there.
    from: usize,
}

pub struct TextEditor {
    shared: Rc<Shared>,
    services: Services,
    look: Look,
    numbers: bool,
    page: Cell<Page>,
    /// The dots per inch the control works in, which turn pixels into the units it's told.
    dpi: Cell<f32>,
    dark: Cell<bool>,
    ink: Cell<Rgb>,
    /// The text as it is, with a carriage return after each line, and where each line starts.
    text: RefCell<Vec<u16>>,
    starts: RefCell<Vec<usize>>,
    spans: RefCell<Vec<(usize, usize, Token)>>,
    /// The spans are from before the last change.
    stale: Cell<bool>,
    /// The part of the text that has its colours.
    coloured: Cell<Range>,
    composing: Cell<bool>,
    /// The text has changed and the window hasn't been told, by [`TextEditor::sync`].
    untold: Cell<bool>,
    focus: Cell<bool>,
    /// The mouse is held down in the text.
    pub held: Cell<bool>,
    /// The scroll bar's thumb is held, this far down it.
    pub thumb: Cell<Option<f32>>,
    /// The scroll bar's track: its top, its length and the thumb's.
    track: Cell<Option<(f32, f32, f32)>>,
    pub finding: RefCell<Option<Finding>>,
}

/// Every character that ends or moves a line, or that the control has its own use for, comes back
/// changed: the text is read back and compared before it's trusted with a file.
fn to_units(text: &str) -> Vec<u16> {
    text.encode_utf16().map(|u| if u == 10 { 13 } else { u }).collect()
}

fn to_text(units: &[u16]) -> String {
    char::decode_utf16(units.iter().copied()).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).map(|c| if c == '\r' { '\n' } else { c }).collect()
}

fn line_starts(units: &[u16]) -> Vec<usize> {
    std::iter::once(0).chain(units.iter().enumerate().filter(|(_, u)| **u == 13).map(|(i, _)| i + 1)).collect()
}

impl TextEditor {
    /// An editor holding `contents`. None if Windows' editor can't be had, or doesn't hold that
    /// text exactly: saving what it holds would then change the file by itself.
    pub fn new(hwnd: HWND, text: &Text, p: &Palette, s: f32, area: D2D_RECT_F, contents: &str, (look, numbers): (Look, bool), wrap: bool) -> Option<TextEditor> {
        let shared = Rc::new(Shared::default());
        shared.hwnd.set(hwnd);
        shared.bits.set(TXTBIT_RICHTEXT | TXTBIT_MULTILINE | TXTBIT_D2DDWRITE | TXTBIT_DISABLEDRAG | if wrap { TXTBIT_WORDWRAP } else { 0 });
        let dpi = unsafe {
            let dc = GetDC(Some(hwnd));
            let dpi = GetDeviceCaps(Some(dc), LOGPIXELSY) as f32;
            ReleaseDC(Some(hwnd), dc);
            dpi.max(48.0)
        };
        let services = Services::new(shared.clone()).inspect_err(|e| trace(&format!("no text editor: {e:?}"))).ok()?;
        let units = to_units(contents);
        let ed = TextEditor {
            shared,
            services,
            look,
            numbers,
            page: Cell::default(),
            dpi: Cell::new(dpi),
            dark: Cell::new(p.dark),
            ink: Cell::new(p.text),
            starts: RefCell::new(line_starts(&units)),
            text: RefCell::new(units),
            spans: RefCell::default(),
            stale: Cell::new(true),
            coloured: Cell::new((0, 0)),
            composing: Cell::new(false),
            untold: Cell::new(false),
            focus: Cell::new(false),
            held: Cell::new(false),
            thumb: Cell::new(None),
            track: Cell::new(None),
            finding: RefCell::new(None),
        };
        ed.page.set(ed.measure(text, s));
        ed.set_formats();
        ed.set_body(area);
        ed.services.activate();
        ed.send(EM_EXLIMITTEXT, 0, i32::MAX as isize);
        // The keyboard stays the one that's picked, whatever the text round the caret is in.
        let options = ed.send(EM_GETLANGOPTIONS, 0, 0) as u32;
        ed.send(EM_SETLANGOPTIONS, 0, (options & !IMF_AUTOKEYBOARD) as isize);
        ed.send(EM_SETEVENTMASK, 0, ENM_CHANGE as isize);
        let sample: Vec<u16> = "0\r0".encode_utf16().collect();
        ed.quietly(|| ed.put((0, -1), &sample));
        ed.apply_formats();
        ed.calibrate();
        ed.load(contents).then_some(ed)
    }

    /// Hold `contents` in place of what's there, with nothing to undo. False if it isn't held
    /// exactly.
    pub fn load(&self, contents: &str) -> bool {
        let units = to_units(contents);
        self.send(EM_SETUNDOLIMIT, 0, 0);
        self.quietly(|| self.put((0, -1), &units));
        let held = self.read() == units;
        if !held {
            trace("the text editor changed the text it was given");
        }
        *self.starts.borrow_mut() = line_starts(&units);
        *self.text.borrow_mut() = units;
        self.stale.set(true);
        self.apply_formats();
        self.send(EM_SETUNDOLIMIT, 1000, 0);
        self.send(EM_EMPTYUNDOBUFFER, 0, 0);
        self.select((0, 0));
        self.shared.changed.set(false);
        self.untold.set(false);
        self.find_again();
        held
    }

    fn send(&self, msg: u32, wp: usize, lp: isize) -> isize {
        self.services.send(msg, WPARAM(wp), LPARAM(lp)).map_or(0, |r| r.0)
    }

    /// A message for the window, handed on. None if the control has no answer to it.
    pub fn pass(&self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_IME_STARTCOMPOSITION => self.composing.set(true),
            WM_IME_ENDCOMPOSITION => self.composing.set(false),
            // Chinese and Japanese letters that another program types, such as one for dictation.
            // RichEdit shows them as empty boxes: it looks for a font that has them only when
            // text is put in or a keyboard for the language is on.
            WM_CHAR if !self.composing.get() && (0x2E80..0xA000).contains(&wp.0) => {
                self.insert(&to_text(&[wp.0 as u16]));
                return Some(LRESULT(0));
            }
            _ => {}
        }
        self.services.send(msg, wp, lp)
    }

    pub fn provider(&self) -> Option<windows::Win32::UI::Accessibility::IRawElementProviderSimple> {
        self.services.provider()
    }

    pub fn timer(&self, id: usize) -> bool {
        if id == RECOLOUR {
            let _ = unsafe { KillTimer(Some(self.shared.hwnd.get()), RECOLOUR) };
            self.find_spans();
            let _ = unsafe { windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.shared.hwnd.get()), None, false) };
            return true;
        }
        self.services.timer(id)
    }

    pub fn has_focus(&self) -> bool {
        self.focus.get()
    }

    /// Give the text the keyboard, or take it away.
    pub fn set_focus(&self, on: bool) {
        if self.focus.replace(on) == on {
            return;
        }
        self.send(if on { WM_SETFOCUS } else { WM_KILLFOCUS }, 0, 0);
        // View draws the selection. The control shows its own again each time it gets the keyboard.
        self.send(EM_HIDESELECTION, 1, 0);
        if on {
            self.services.focused();
        } else {
            let _ = unsafe { KillTimer(Some(self.shared.hwnd.get()), BLINK) };
        }
    }

    // ---- Sizes ----

    fn measure(&self, text: &Text, s: f32) -> Page {
        // The same as the page the file is read on, so nothing moves when editing starts.
        let size = (12.5 * s).round();
        let char_w = text.mono(size, true).and_then(|f| text.layout("0000000000", &f, 1e5, 1e5)).map_or(size * 0.6, |l| Text::size(&l).0 / 10.0);
        let digits = self.starts.borrow().len().to_string().len() as f32;
        let (left, gutter) = if self.numbers { ((28.0 * s).round() - 10.0 * s, (digits * char_w + (22.0 * s).round()).round()) } else { ((28.0 * s).round(), 0.0) };
        let (family, _) = text.mono_family();
        let mut chars = self.shared.chars.get();
        let face = unsafe { family.as_wide() };
        let n = face.len().min(chars.Base.szFaceName.len() - 1);
        chars.Base.szFaceName = Default::default();
        chars.Base.szFaceName[..n].copy_from_slice(&face[..n]);
        self.shared.chars.set(chars);
        Page { scale: s, size, line: (size * 1.55).round(), char_w, left, gutter }
    }

    fn set_formats(&self) {
        let page = self.page.get();
        let twips = |px: f32| (px * 1440.0 / self.dpi.get()).round() as i32;
        let mut c = self.shared.chars.get();
        c.Base.cbSize = size_of::<CHARFORMAT2W>() as u32;
        c.Base.dwMask = CFM_FACE | CFM_SIZE | CFM_COLOR | CFM_CHARSET;
        c.Base.yHeight = twips(page.size);
        c.Base.crTextColor = COLORREF(self.ink.get().colorref());
        c.Base.bCharSet = DEFAULT_CHARSET;
        self.shared.chars.set(c);
        let mut p = PARAFORMAT2::default();
        p.Base.cbSize = size_of::<PARAFORMAT2>() as u32;
        p.Base.dwMask = PFM_LINESPACING | PFM_TABSTOPS;
        p.bLineSpacingRule = 4;
        p.dyLineSpacing = twips(page.line);
        p.Base.cTabCount = 32;
        let mut stops = [0u32; 32];
        for (i, t) in stops.iter_mut().enumerate() {
            *t = twips(page.char_w * 4.0 * (i + 1) as f32) as u32;
        }
        p.Base.rgxTabs = stops;
        self.shared.para.set(p);
    }

    /// Give all the text the size and colour it starts with. The code's colours go back on after.
    fn apply_formats(&self) {
        let (chars, para) = (self.shared.chars.get(), self.shared.para.get());
        let (selection, top) = (self.selection(), self.first_row());
        self.quietly(|| {
            for scope in [SCF_DEFAULT, SCF_ALL] {
                self.send(EM_SETCHARFORMAT, scope as usize, &chars as *const _ as isize);
            }
            self.select_raw(0, -1);
            self.send(EM_SETPARAFORMAT, 0, &para as *const _ as isize);
            self.select(selection);
            self.scroll_to(top);
        });
        self.coloured.set((0, 0));
    }

    /// The control turns the sizes it's told into pixels by the screen's dots per inch, and which
    /// screen's isn't said. So it's asked how far apart two rows came out.
    fn calibrate(&self) {
        if self.row_count() < 2 {
            return;
        }
        let second = self.send(EM_LINEINDEX, 1, 0).max(0) as usize;
        let got = self.at(second).1 - self.at(0).1;
        let want = self.page.get().line;
        trace(&format!("text editor: scale {}, {} dpi, lines {want} px and came out {got}", self.page.get().scale, self.dpi.get()));
        if got > 1.0 && (got / want - 1.0).abs() > 0.06 {
            self.dpi.set(self.dpi.get() * got / want);
            self.set_formats();
            self.apply_formats();
        }
    }

    fn set_body(&self, area: D2D_RECT_F) {
        let page = self.page.get();
        let left = (page.left + page.gutter).round() as i32;
        let body = RECT { left, top: area.top as i32, right: (area.right as i32 - (28.0 * page.scale).round() as i32).max(left + 40), bottom: (area.bottom as i32).max(area.top as i32 + 1) };
        if self.shared.body.get() != body {
            self.shared.body.set(body);
            self.services.moved();
        }
    }

    pub fn body(&self) -> RECT {
        self.shared.body.get()
    }

    /// Before each frame: follow the window's size and scale, the theme, and the numbers' width.
    pub fn place(&self, text: &Text, p: &Palette, s: f32, area: D2D_RECT_F) {
        self.shared.busy.set(true);
        let page = self.measure(text, s);
        let was = self.page.replace(page);
        let inked = self.dark.replace(p.dark) != p.dark || self.ink.replace(p.text) != p.text;
        let top = self.first_row();
        self.set_body(area);
        if (was.scale, was.size) != (page.scale, page.size) || inked {
            self.set_formats();
            self.apply_formats();
            if was.scale != page.scale {
                self.calibrate();
            }
            self.scroll_to(top);
        }
        self.shared.busy.set(false);
        self.colour();
    }

    // ---- The text ----

    /// Do something to the text that isn't a change to it: nothing to undo, or to save.
    fn quietly(&self, f: impl FnOnce()) {
        let was = self.shared.busy.replace(true);
        unsafe {
            let _ = self.services.tom.Undo(tomSuspend.0);
            let _ = self.services.tom.Freeze();
            f();
            let _ = self.services.tom.Unfreeze();
            let _ = self.services.tom.Undo(tomResume.0);
        }
        self.shared.busy.set(was);
    }

    /// Put `units` where `range` is, as one change. To the end, for a range that ends at -1.
    fn put(&self, (from, to): (i32, i32), units: &[u16]) {
        let to = if to < 0 { self.length() as i32 } else { to };
        let done = unsafe { self.services.tom.Range(from, to).and_then(|r| r.SetText(&BSTR::from_wide(units))) };
        if let Err(e) = done {
            trace(&format!("text not put in: {e:?}"));
        }
    }

    fn length(&self) -> usize {
        let ask = GETTEXTLENGTHEX { flags: GETTEXTLENGTHEX_FLAGS(GTL_PRECISE.0 | GTL_NUMCHARS.0), codepage: 1200 };
        self.send(EM_GETTEXTLENGTHEX, &ask as *const _ as usize, 0).max(0) as usize
    }

    fn read(&self) -> Vec<u16> {
        let mut units = vec![0u16; self.length() + 1];
        let ask = GETTEXTEX { cb: (units.len() * 2) as u32, flags: GT_DEFAULT, codepage: 1200, ..Default::default() };
        let got = self.send(EM_GETTEXTEX, &ask as *const _ as usize, units.as_mut_ptr() as isize).max(0) as usize;
        units.truncate(got);
        units
    }

    /// Take in what's been typed. True if the text has changed in any way since this last said so.
    pub fn sync(&self) -> bool {
        self.take_in();
        self.untold.take()
    }

    /// Whether a word is being put together with an input method, as for Japanese.
    pub fn is_composing(&self) -> bool {
        self.composing.get()
    }

    /// Take in a word that's still being put together too. The control says nothing of it until
    /// it's finished, but it's on the page.
    pub fn settle(&self) {
        if self.composing.get() {
            self.shared.changed.set(true);
        }
        self.take_in();
    }

    /// Read the text again if the control changed it. The editor does this for itself, so it must
    /// not use up the answer the window is waiting for: that's how the window knows there's
    /// something to save.
    fn take_in(&self) {
        if !self.shared.changed.take() {
            return;
        }
        let now = self.read();
        if now == *self.text.borrow() {
            return;
        }
        *self.starts.borrow_mut() = line_starts(&now);
        *self.text.borrow_mut() = now;
        self.stale.set(true);
        self.untold.set(true);
        self.find_again();
    }

    pub fn is(&self, units: &[u16]) -> bool {
        *self.text.borrow() == units
    }

    pub fn units(&self) -> Vec<u16> {
        self.text.borrow().clone()
    }

    pub fn text(&self) -> String {
        to_text(&self.text.borrow())
    }

    /// Replace part of the text, as one step to undo, and leave the caret after it.
    fn replace(&self, (from, to): Range, units: &[u16]) {
        self.put((from as i32, to as i32), units);
        self.shared.changed.set(true);
        self.select((from + units.len(), from + units.len()));
        self.take_in();
    }

    /// Put `text` in place of the selection.
    pub fn insert(&self, text: &str) {
        self.take_in();
        self.replace(self.selection(), &to_units(&text.replace("\r\n", "\n")));
        self.reveal(false);
    }

    /// Swap all of the text for `text`. It can be undone, back to what was there.
    pub fn insert_all(&self, text: &str) {
        // Not borrowed any more by the time it's replaced, which changes it.
        let end = self.text.borrow().len();
        self.replace((0, end), &to_units(text));
        self.select((0, 0));
    }

    pub fn selection(&self) -> Range {
        let mut r = CHARRANGE::default();
        self.send(EM_EXGETSEL, 0, &mut r as *mut _ as isize);
        let end = self.text.borrow().len();
        ((r.cpMin.max(0) as usize).min(end), (r.cpMax.max(0) as usize).min(end))
    }

    pub fn has_selection(&self) -> bool {
        let (a, b) = self.selection();
        a < b
    }

    pub fn selected(&self) -> String {
        let (a, b) = self.selection();
        to_text(&self.text.borrow()[a..b])
    }

    fn select_raw(&self, from: i32, to: i32) {
        let range = CHARRANGE { cpMin: from, cpMax: to };
        self.send(EM_EXSETSEL, 0, &range as *const _ as isize);
    }

    pub fn select(&self, (from, to): Range) {
        self.select_raw(from as i32, to as i32);
    }

    pub fn select_all(&self) {
        self.select((0, self.text.borrow().len()));
    }

    pub fn can_undo(&self) -> bool {
        self.send(EM_CANUNDO, 0, 0) != 0
    }

    pub fn can_redo(&self) -> bool {
        self.send(EM_CANREDO, 0, 0) != 0
    }

    pub fn undo(&self, redo: bool) {
        self.send(if redo { EM_REDO } else { EM_UNDO }, 0, 0);
        self.shared.changed.set(true);
        self.reveal(false);
    }

    /// End the step that's being typed, so undo stops here: at what was just saved.
    pub fn end_step(&self) {
        self.send(EM_STOPGROUPTYPING, 0, 0);
    }

    /// Put the editor aside, holding `saved`, for editing the same file again with all there is
    /// to undo. Text that wasn't to be saved goes as one more step, so undo brings that back too.
    /// False if it doesn't hold `saved` exactly.
    pub fn rest(&self, saved: &[u16]) -> bool {
        self.set_focus(false);
        let _ = unsafe { KillTimer(Some(self.shared.hwnd.get()), RECOLOUR) };
        self.composing.set(false);
        self.held.set(false);
        self.thumb.set(None);
        self.end_find();
        // Losing the keyboard ends a word that was being put together, which may change it.
        self.shared.changed.set(true);
        self.take_in();
        if !self.is(saved) {
            self.insert_all(&to_text(saved));
        }
        self.end_step();
        self.untold.set(false);
        self.services.set_away(true);
        self.is(saved)
    }

    /// Take the editor up again after `rest`, whether or not the window has the keyboard.
    pub fn resume(&self) {
        self.services.set_away(false);
    }

    pub fn set_wrap(&self, on: bool) {
        self.services.set_bit(TXTBIT_WORDWRAP, on);
        self.reveal(true);
    }

    /// The line the caret is on and how far along it is, both from 1.
    pub fn caret(&self) -> (usize, usize) {
        let (_, at) = self.selection();
        let (text, starts) = (self.text.borrow(), self.starts.borrow());
        let line = starts.partition_point(|&s| s <= at).max(1);
        (line, text[starts[line - 1].min(at)..at].iter().filter(|u| !(0xDC00..0xE000).contains(*u)).count() + 1)
    }

    pub fn lines(&self) -> usize {
        self.starts.borrow().len()
    }

    /// Put the caret at the start of a line, counted from 1, and show it.
    pub fn go_to_line(&self, number: usize) {
        let at = self.starts.borrow()[number.clamp(1, self.lines()) - 1];
        self.select((at, at));
        self.reveal(true);
    }

    // ---- Rows and scrolling ----

    fn at(&self, unit: usize) -> (f32, f32) {
        let mut p = POINTL::default();
        self.send(EM_POSFROMCHAR, &mut p as *mut _ as usize, unit as isize);
        (p.x as f32, p.y as f32)
    }

    fn first_row(&self) -> usize {
        self.send(EM_GETFIRSTVISIBLELINE, 0, 0).max(0) as usize
    }

    fn row_count(&self) -> usize {
        self.send(EM_GETLINECOUNT, 0, 0).max(1) as usize
    }

    /// How many rows fit on screen.
    fn room(&self) -> usize {
        let b = self.body();
        (((b.bottom - b.top) as f32 / self.page.get().line.max(1.0)) as usize).max(1)
    }

    fn scroll_to(&self, row: usize) {
        let by = row as isize - self.first_row() as isize;
        if by != 0 {
            self.send(EM_LINESCROLL, 0, by);
        }
    }

    pub fn scroll_rows(&self, by: isize) {
        self.scroll_to(self.first_row().saturating_add_signed(by).min(self.most_top()));
    }

    /// Just under the caret.
    pub fn caret_point(&self) -> (i32, i32) {
        let (x, y) = self.shared.caret.get();
        (x, y + self.shared.caret_size.get().1)
    }

    /// Bring the caret into view if it isn't: into the middle, or just far enough.
    pub fn reveal(&self, middle: bool) {
        let (_, at) = self.selection();
        let row = self.send(EM_EXLINEFROMCHAR, 0, at as isize).max(0) as usize;
        let (top, room) = (self.first_row(), self.room());
        if row < top || row + 1 > top + room {
            self.scroll_to(if middle { row.saturating_sub(room / 2) } else if row < top { row } else { row + 1 - room });
        }
        // Without wrapping, a long line runs off to the side.
        if self.shared.bits.get() & TXTBIT_WORDWRAP == 0 {
            self.send(EM_SCROLLCARET, 0, 0);
        }
    }

    pub fn sideways(&self, right: bool) {
        for _ in 0..3 {
            self.send(WM_HSCROLL, if right { SB_LINERIGHT.0 } else { SB_LINELEFT.0 } as usize, 0);
        }
    }

    /// How far down the text is scrolled, as a share of it.
    pub fn share(&self) -> f32 {
        self.first_row() as f32 / self.row_count() as f32
    }

    pub fn scroll_to_share(&self, share: f32) {
        self.scroll_to((share * self.row_count() as f32).round().max(0.0) as usize);
    }

    /// Whether a point is where the scroll bar is taken hold of.
    pub fn over_bar(&self, x: f32, right: f32) -> bool {
        self.track.get().is_some() && x >= right - 14.0 * self.page.get().scale
    }

    /// Take hold of the scroll bar. A press beside the thumb brings the thumb there first.
    pub fn hold_bar(&self, y: f32) {
        let Some((top, length, thumb)) = self.track.get() else { return };
        let at = top + (length - thumb) * self.bar_share();
        self.thumb.set(Some(if (at..at + thumb).contains(&y) { y - at } else { thumb / 2.0 }));
        self.drag_bar(y);
    }

    pub fn drag_bar(&self, y: f32) {
        let (Some((top, length, thumb)), Some(held)) = (self.track.get(), self.thumb.get()) else { return };
        let share = ((y - held - top) / (length - thumb).max(1.0)).clamp(0.0, 1.0);
        self.scroll_to((share * self.most_top() as f32).round() as usize);
    }

    /// The furthest down the top row can be.
    fn most_top(&self) -> usize {
        self.row_count().saturating_sub(self.room())
    }

    fn bar_share(&self) -> f32 {
        (self.first_row() as f32 / self.most_top().max(1) as f32).clamp(0.0, 1.0)
    }

    /// A press of the right button outside the selection puts the caret there first.
    pub fn right_press(&self, x: i32, y: i32) {
        let p = POINTL { x, y };
        let at = self.send(EM_CHARFROMPOS, 0, &p as *const _ as isize).max(0) as usize;
        let (a, b) = self.selection();
        if at < a || at >= b.max(a + 1) {
            self.select((at, at));
        }
    }

    // ---- Finding ----

    pub fn find(&self, query: &str, case: bool) {
        let from = self.finding.borrow().as_ref().map_or(self.selection().0, |f| f.from);
        *self.finding.borrow_mut() = Some(Finding { query: query.into(), case, hits: Vec::new(), from });
        self.find_again();
        let hit = self.finding.borrow().as_ref().and_then(|f| text_find::step(&f.hits, from, true).map(|i| f.hits[i]));
        self.select(hit.unwrap_or((from, from)));
        self.reveal(true);
    }

    fn find_again(&self) {
        if let Some(f) = self.finding.borrow_mut().as_mut() {
            f.hits = text_find::find_all(&self.text.borrow(), &to_units(&f.query), f.case);
        }
    }

    /// The next find looks from where the caret is now.
    pub fn find_from_here(&self) {
        let at = self.selection().0;
        if let Some(f) = self.finding.borrow_mut().as_mut() {
            f.from = at;
        }
    }

    pub fn end_find(&self) {
        self.finding.replace(None);
    }

    pub fn find_step(&self, forward: bool) {
        let (a, b) = self.selection();
        let mut finding = self.finding.borrow_mut();
        let Some(f) = finding.as_mut() else { return };
        let Some(i) = text_find::step(&f.hits, if forward { b } else { a }, forward) else { return };
        let hit = f.hits[i];
        f.from = hit.0;
        drop(finding);
        self.select(hit);
        self.reveal(true);
    }

    /// Which match is selected, if one is, and how many there are.
    pub fn find_count(&self) -> Option<(Option<usize>, usize)> {
        let sel = self.selection();
        self.finding.borrow().as_ref().map(|f| (f.hits.binary_search(&sel).ok().map(|i| i + 1), f.hits.len()))
    }

    /// Replace the match that's selected and go to the next. With none selected, just go.
    pub fn replace_one(&self, with: &str) {
        if self.find_count().is_some_and(|(at, _)| at.is_some()) {
            self.replace(self.selection(), &to_units(with));
        }
        self.find_step(true);
    }

    /// Replace every match, as one step to undo. How many there were.
    pub fn replace_all(&self, with: &str) -> usize {
        let hits = self.finding.borrow().as_ref().map(|f| f.hits.clone()).unwrap_or_default();
        let change = text_find::replace_all(&self.text.borrow(), &hits, &to_units(with));
        if let Some((range, units)) = change {
            self.replace(range, &units);
            self.reveal(true);
        }
        hits.len()
    }

    // ---- Colours ----

    fn find_spans(&self) {
        self.stale.set(false);
        self.coloured.set((0, 0));
        let text = self.text();
        let spans = match self.look {
            Look::None => Vec::new(),
            Look::Json => textfile::highlight_json(&text),
            Look::Code(lang) => textfile::highlight(&text, lang),
        };
        // Bytes to UTF-16 units, walked once: the spans are in order.
        let (mut byte, mut unit) = (0usize, 0usize);
        let mut to_unit = |to: usize| {
            if to > byte {
                unit += text[byte..to].encode_utf16().count();
                byte = to;
            }
            unit
        };
        *self.spans.borrow_mut() = spans.iter().map(|s| (to_unit(s.start), to_unit(s.end), s.token)).collect();
    }

    /// Colour what's on screen, and a page either side, if it isn't yet.
    fn colour(&self) {
        if self.look == Look::None || self.composing.get() || self.text.borrow().len() > COLOUR_MOST {
            return;
        }
        if self.stale.get() {
            if self.text.borrow().len() <= COLOUR_NOW || self.spans.borrow().is_empty() {
                self.find_spans();
            } else {
                unsafe { SetTimer(Some(self.shared.hwnd.get()), RECOLOUR, 150, None) };
                return;
            }
        }
        let (top, room, rows) = (self.first_row(), self.room(), self.row_count());
        let start = |row: usize| if row >= rows { self.text.borrow().len() } else { self.send(EM_LINEINDEX, row, 0).max(0) as usize };
        let (a, b) = self.coloured.get();
        if start(top) >= a && start(top + room + 1) <= b && b > a {
            return;
        }
        let (from, to) = (start(top.saturating_sub(room)), start(top + room * 2 + 1));
        let spans = self.spans.borrow();
        let first = spans.partition_point(|s| s.1 <= from);
        self.quietly(|| {
            let paint = |a: usize, b: usize, c: Rgb| unsafe {
                let _ = self.services.tom.Range(a as i32, b as i32).and_then(|r| r.GetFont()).and_then(|f| f.SetForeColor(c.colorref() as i32));
            };
            paint(from, to, self.ink.get());
            for &(a, b, token) in spans[first..].iter().take_while(|s| s.0 < to) {
                paint(a.max(from), b.min(to), syntax(token, self.dark.get()));
            }
        });
        self.coloured.set((from, to));
    }

    // ---- Drawing ----

    fn rows(&self) -> Vec<Row> {
        let (bottom, count, end) = (self.body().bottom as f32, self.row_count(), self.text.borrow().len());
        let mut out = Vec::new();
        let mut from = self.send(EM_LINEINDEX, self.first_row(), 0).max(0) as usize;
        for row in self.first_row()..count {
            let y = self.at(from).1;
            if y > bottom {
                break;
            }
            let next = if row + 1 < count { self.send(EM_LINEINDEX, row + 1, 0).max(0) as usize } else { end + 1 };
            out.push(Row { from, next, y });
            from = next;
        }
        out
    }

    /// Boxes behind a stretch of the text, one for each row it's on. With `ends`, the end of a
    /// line that's in it shows too. View draws these itself: RichEdit turns its selection's
    /// colours inside out on a dark page, and drops the code's.
    fn boxes(&self, rows: &[Row], (a, b): Range, ends: bool, out: &mut Vec<D2D_RECT_F>) {
        let page = self.page.get();
        let text = self.text.borrow();
        for row in rows.iter().skip(rows.partition_point(|r| r.next <= a)).take_while(|r| r.from < b) {
            let left = self.at(a.max(row.from)).0;
            let right = if b < row.next {
                self.at(b).0
            } else {
                // The row's end is on the next row, so it's found from the letter before.
                let last = row.next - 1;
                let line_end = text.get(last).is_none_or(|u| *u == 13);
                self.at(last.min(text.len())).0 + if !line_end || (ends && last < text.len()) { page.char_w } else { 0.0 }
            };
            if right > left {
                out.push(rect(left, row.y, right - left, page.line));
            }
        }
    }

    pub fn draw(&self, gpu: &Gpu, text: &Text, p: &Palette, area: D2D_RECT_F) {
        self.shared.busy.set(true);
        let (page, body) = (self.page.get(), self.body());
        let s = page.scale;
        let rows = self.rows();
        let selection = self.selection();
        let (mut hits, mut current, mut selected) = (Vec::new(), Vec::new(), Vec::new());
        if let (Some(f), Some(first), Some(last)) = (self.finding.borrow().as_ref(), rows.first(), rows.last()) {
            for hit in f.hits[f.hits.partition_point(|h| h.1 <= first.from)..].iter().take_while(|h| h.0 < last.next) {
                self.boxes(&rows, *hit, false, if *hit == selection { &mut current } else { &mut hits });
            }
        }
        if current.is_empty() {
            self.boxes(&rows, selection, true, &mut selected);
        }

        if let (true, Some(f)) = (self.numbers, text.mono(page.size, true)) {
            let starts = self.starts.borrow();
            let here = starts.partition_point(|&at| at <= selection.1);
            gpu.clip(D2D_RECT_F { left: 0.0, top: body.top as f32, right: page.left + page.gutter, bottom: body.bottom as f32 });
            for row in &rows {
                let Ok(i) = starts.binary_search(&row.from) else { continue };
                if let Some(l) = text.layout(&(i + 1).to_string(), &f, page.gutter - (14.0 * s).round(), 1e5) {
                    unsafe {
                        let _ = l.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, page.line, (page.line * 0.78).round());
                        let _ = l.SetTextAlignment(windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT_TRAILING);
                    }
                    // The caret's line has its number up in full.
                    let a = if i + 1 == here { p.text.d2d(0.9) } else { p.dim.d2d(0.75) };
                    gpu.text(&l, page.left, row.y, a);
                }
            }
            gpu.unclip();
        }

        let edge = (2.0 * s).round();
        gpu.clip(D2D_RECT_F { left: body.left as f32 - edge, top: body.top as f32, right: body.right as f32 + edge, bottom: body.bottom as f32 });
        let (found, found_now) = (Rgb(255, 196, 0).d2d(if p.dark { 0.42 } else { 0.5 }), Rgb(255, 140, 0).d2d(if p.dark { 0.75 } else { 0.7 }));
        for (boxes, colour) in [(hits, found), (current, found_now)] {
            for r in boxes {
                gpu.fill_round(D2D_RECT_F { left: r.left - s, right: r.right + s, ..r }, 2.0 * s, colour);
            }
        }
        for r in selected {
            gpu.fill(r, p.accent.d2d(if p.dark { 0.42 } else { 0.28 }));
        }
        if let Err(e) = self.services.draw(&gpu.dc) {
            trace(&format!("text not drawn: {e:?}"));
        }
        unsafe { gpu.dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE) };
        gpu.reset_transform();
        if self.focus.get() && self.shared.caret_on.get() && self.shared.blink_on.get() {
            let ((x, y), (_, h)) = (self.shared.caret.get(), self.shared.caret_size.get());
            gpu.fill(rect(x as f32, y as f32, (1.5 * s).round().max(1.0), h as f32), p.accent.d2d(1.0));
        }
        gpu.unclip();

        // The scroll bar, where a file that's being read has it.
        let (total, room) = (self.row_count(), self.room());
        self.track.set(None);
        if total > room {
            let (top, length) = (body.top as f32, (body.bottom - body.top) as f32 - 8.0 * s);
            let thumb = (length * room as f32 / total as f32).max(28.0 * s);
            self.track.set(Some((top, length, thumb)));
            let held = self.thumb.get().is_some();
            let w = if held { 5.0 } else { 3.0 } * s;
            let y = top + (length - thumb) * self.bar_share();
            gpu.fill_round(rect(area.right - 7.0 * s - (w - 3.0 * s) / 2.0, y, w, thumb), w / 2.0, p.text.d2d(if held { 0.55 } else { 0.35 }));
        }
        self.shared.busy.set(false);
    }
}

/// What happens once the text is saved, or let go.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum After {
    /// Back to reading.
    Read,
    /// Close the window.
    Close,
}

/// A text file that's being edited.
pub struct Editing {
    pub editor: Rc<TextEditor>,
    pub draft: Draft,
    /// The text as it was last saved, as the editor counts it.
    pub saved: Vec<u16>,
    pub changed: bool,
    /// The file isn't what it was, after a failed save or before this was recovered: this text may
    /// be the only whole one, so it counts as unsaved whatever it says.
    pub adrift: bool,
    pub goal: Goal,
    pub after: After,
    pub keeper: Keeper,
    /// A recovery copy is to be written in a moment.
    pub keep_soon: bool,
    /// It's been said that there can't be one.
    pub told: bool,
    pub bar: Option<EditBar>,
    /// The first half of a character typed in the bar.
    pub high: Option<u16>,
    /// A key that's down and did something else, such as starting this or answering a question,
    /// so the letter it makes and its repeats aren't typing.
    pub deaf: Option<u16>,
}

enum Job {
    /// Keep a copy. Once it's safe, the one it came from can go.
    Keep(Box<Copy>, Option<Owner>),
    Forget,
    Wait(Sender<()>),
}

/// Keeps the recovery copy of a file that's being edited, off the window's thread. One thing
/// after another, so a copy is never written after it was to be deleted.
pub struct Keeper {
    folder: PathBuf,
    path: String,
    pub owner: Owner,
    line: Option<(Sender<Job>, std::thread::JoinHandle<()>)>,
    /// A copy couldn't be written.
    pub trouble: Arc<AtomicBool>,
}

impl Keeper {
    pub fn new(folder: PathBuf, path: String, owner: Owner) -> Keeper {
        Keeper { folder, path, owner, line: None, trouble: Arc::default() }
    }

    fn send(&mut self, job: Job) {
        if self.line.is_none() {
            let (send, take) = channel();
            let (folder, path, owner, trouble) = (self.folder.clone(), self.path.clone(), self.owner, self.trouble.clone());
            let thread = std::thread::Builder::new().name("recovery copy".into()).spawn(move || {
                for job in take {
                    match job {
                        Job::Keep(copy, from) => {
                            let kept = copy.keep(&folder);
                            trouble.store(kept.is_err(), Ordering::Relaxed);
                            if let (Ok(()), Some(from)) = (kept, from) {
                                let _ = recovery::forget(&folder, &path, from);
                            }
                        }
                        Job::Forget => {
                            let _ = recovery::forget(&folder, &path, owner);
                        }
                        Job::Wait(done) => drop(done.send(())),
                    }
                }
            });
            match thread {
                Ok(thread) => self.line = Some((send, thread)),
                Err(_) => return self.trouble.store(true, Ordering::Relaxed),
            }
        }
        if let Some((line, _)) = &self.line {
            let _ = line.send(job);
        }
    }

    pub fn keep(&mut self, text: String, draft: &Draft, from: Option<Owner>) {
        let copy = Copy { path: self.path.clone(), text, form: draft.saved().form, owner: self.owner, was: draft.mark() };
        self.send(Job::Keep(Box::new(copy), from));
    }

    pub fn forget(&mut self) {
        if self.line.is_some() {
            self.send(Job::Forget);
        }
    }

    /// Wait for the copy to be on the disk. False if it isn't, or not in time.
    pub fn finish(&mut self) -> bool {
        if self.line.is_none() {
            return false;
        }
        let (done, wait) = channel();
        self.send(Job::Wait(done));
        wait.recv_timeout(std::time::Duration::from_secs(4)).is_ok() && !self.trouble.load(Ordering::Relaxed)
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        if let Some((line, thread)) = self.line.take() {
            drop(line);
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::w;

    fn font(ed: &TextEditor, at: usize) -> String {
        unsafe { ed.services.tom.Range(at as i32, at as i32 + 1).and_then(|r| r.GetFont()).and_then(|f| f.GetName()) }.unwrap().to_string()
    }

    /// An editor holding `contents`, and what it needs to be kept with.
    fn editor(contents: &str) -> (TextEditor, Text, HWND) {
        let window = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WS_OVERLAPPED, 0, 0, 800, 600, None, None, None, None) }.unwrap();
        let text = Text::new().unwrap();
        let ed = TextEditor::new(window, &text, &crate::theme::palette(&Default::default()), 1.0, rect(0.0, 0.0, 800.0, 600.0), contents, (Look::None, false), true).unwrap();
        (ed, text, window)
    }

    #[test]
    fn the_window_hears_of_every_kind_of_change() {
        let (ed, _text, window) = editor("cat dog cat");
        assert!(!ed.sync(), "just opened");
        let heard = |what: &str, change: &dyn Fn()| {
            change();
            assert!(ed.sync(), "{what}");
            assert!(!ed.sync(), "{what}, told twice");
        };
        heard("a typed letter", &|| { ed.pass(WM_CHAR, WPARAM(b'x' as usize), LPARAM(1)); });
        heard("a typed Japanese letter", &|| { ed.pass(WM_CHAR, WPARAM(0x3042), LPARAM(1)); });
        heard("Enter", &|| ed.insert("\n"));
        heard("Tab", &|| ed.insert("\t"));
        heard("a paste", &|| ed.insert("more"));
        ed.select((0, 2));
        heard("a cut", &|| ed.insert(""));
        heard("undo", &|| ed.undo(false));
        heard("redo", &|| ed.undo(true));
        ed.find("cat", false);
        heard("replace all", &|| assert!(ed.replace_all("cow") > 0));
        ed.find("cow", false);
        ed.find_from_here();
        ed.find_step(true);
        heard("replace one", &|| ed.replace_one("hen"));
        heard("text brought back", &|| ed.insert_all("other"));
        // A word an input method hasn't finished: it's there, and nothing was said.
        ed.pass(WM_IME_STARTCOMPOSITION, WPARAM(0), LPARAM(0));
        ed.quietly(|| ed.put((0, 0), &to_units("\u{306b}")));
        assert!(!ed.sync(), "not said yet");
        heard("an unfinished word", &|| ed.settle());
        assert!(ed.text().starts_with('\u{306b}'));
        ed.pass(WM_IME_ENDCOMPOSITION, WPARAM(0), LPARAM(0));
        assert!(!ed.is_composing());
        ed.select_all();
        assert!(!ed.sync(), "selecting changes nothing");
        assert!(ed.load("new") && !ed.sync(), "read from the file again");
        drop(ed);
        let _ = unsafe { DestroyWindow(window) };
    }

    #[test]
    fn undo_reaches_back_past_a_save_and_past_leaving() {
        let (ed, text, window) = editor("one");
        let (palette, area) = (crate::theme::palette(&Default::default()), rect(0.0, 0.0, 800.0, 600.0));
        let kind = |s: &str| s.bytes().for_each(|b| { ed.pass(WM_CHAR, WPARAM(b as usize), LPARAM(1)); });
        let undo = |redo: bool| { ed.undo(redo); ed.sync(); ed.text() };
        ed.select((3, 3));
        kind("ab");
        ed.sync();
        // Saved, and typed on.
        let saved = ed.units();
        ed.end_step();
        kind("cd");
        ed.sync();
        assert_eq!(undo(false), "oneab", "back to what was saved, and no further");
        assert!(ed.is(&saved));
        assert_eq!(undo(false), "one");
        assert!(!ed.is(&saved));
        assert_eq!(undo(true), "oneab");
        // Left, and come back to at another size.
        assert!(ed.rest(&saved) && !ed.sync() && !ed.has_focus());
        ed.place(&text, &palette, 1.5, area);
        ed.set_wrap(false);
        assert!(ed.is(&saved) && ed.can_undo());
        assert_eq!(undo(false), "one");
        assert_eq!(undo(true), "oneab");
        // Left without saving: the file's text again, and what was typed is a step back.
        kind("x");
        ed.sync();
        assert!(ed.rest(&saved) && ed.is(&saved));
        assert_eq!(undo(false), "oneabx");
        assert_eq!(undo(true), "oneab");
        // Left in the middle of a word from an input method.
        ed.pass(WM_IME_STARTCOMPOSITION, WPARAM(0), LPARAM(0));
        assert!(ed.rest(&saved) && !ed.is_composing());
        // Read again after another program changed it: nothing to undo onto the new words.
        assert!(ed.load("theirs") && !ed.can_undo() && !ed.can_redo());
        drop(ed);
        let _ = unsafe { DestroyWindow(window) };
    }

    #[test]
    fn letters_the_page_font_lacks_get_one_that_has_them() {
        let (ed, text, window) = editor("a\u{3042}");
        let (palette, area) = (crate::theme::palette(&Default::default()), rect(0.0, 0.0, 800.0, 600.0));
        // Read from a file.
        assert_ne!(font(&ed, 1), font(&ed, 0));
        // At another size.
        ed.place(&text, &palette, 1.5, area);
        assert_ne!(font(&ed, 1), font(&ed, 0));
        // Pasted, then typed by a program.
        ed.select((2, 2));
        ed.insert("\u{65e5}");
        ed.pass(WM_CHAR, WPARAM(0x3044), LPARAM(1));
        ed.pass(WM_CHAR, WPARAM(b'b' as usize), LPARAM(1));
        ed.sync();
        assert_eq!(ed.text(), "a\u{3042}\u{65e5}\u{3044}b");
        assert_ne!(font(&ed, 2), font(&ed, 0));
        assert_ne!(font(&ed, 3), font(&ed, 0));
        assert_eq!(font(&ed, 4), font(&ed, 0));
        drop(ed);
        let _ = unsafe { DestroyWindow(window) };
    }
}
