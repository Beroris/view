//! The trial's window: View's title, line numbers and find bar round an editor hosted either way.

use crate::host::{BLINK, Services, Shared};
use crate::gfx::{self, Gpu, rect};
use crate::text::{Align, Text};
use crate::theme::{self, Palette, Rgb};
use crate::util::Wide;
use std::cell::{Cell, OnceCell, RefCell};
use std::io::Write;
use view_core::settings::{Settings, Theme};
use view_core::textfile::{self, Span, Token};
use view_core::kind::Lang;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE;
use windows::Win32::Graphics::DirectWrite::DWRITE_LINE_SPACING_METHOD_UNIFORM;
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, LoadLibraryW};
use windows::Win32::UI::Accessibility::{UiaReturnRawElementProvider, UiaRootObjectId};
use windows::Win32::UI::Controls::RichEdit::*;
use windows::Win32::UI::Controls::{EM_GETFIRSTVISIBLELINE, EM_GETLINECOUNT, EM_LINEINDEX, EM_POSFROMCHAR, EM_SETMARGINS};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, w};

/// From Microsoft's notes on RichEditD2D: asks a RichEdit window to draw through Direct2D.
const EM_SWITCHTOD2D: u32 = WM_USER + 389;

pub fn note(what: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(std::env::temp_dir().join("editor-hosting.txt")) {
        let _ = writeln!(f, "{what}");
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Window,
    Switched,
    Drawn,
}

struct App {
    hwnd: HWND,
    name: String,
    mode: Mode,
    bar: bool,
    text: Text,
    palette: Palette,
    scale: f32,
    gpu: RefCell<Gpu>,
    shared: &'static Shared,
    child: Cell<HWND>,
    services: OnceCell<Services>,
    /// Where each line starts, in UTF-16 units.
    starts: RefCell<Vec<i32>>,
    ready: Cell<bool>,
}

thread_local! {
    static APP: Cell<Option<&'static App>> = const { Cell::new(None) };
}

/// The same sizes as View's text page.
struct Page {
    size: f32,
    line: f32,
    char_w: f32,
    left: f32,
    gutter: f32,
}

impl App {
    fn px(&self, dip: f32) -> f32 {
        (dip * self.scale).round()
    }

    fn page(&self) -> Page {
        let size = self.px(12.5);
        let char_w = self.text.mono(size, true).and_then(|f| self.text.layout("0000000000", &f, 1e5, 1e5)).map_or(size * 0.6, |l| Text::size(&l).0 / 10.0);
        let digits = self.starts.borrow().len().max(1).to_string().len() as f32;
        Page { size, line: (size * 1.55).round(), char_w, left: self.px(28.0) - 10.0 * self.scale, gutter: (digits * char_w + self.px(22.0)).round() }
    }

    fn place(&self) {
        let mut c = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut c) };
        let p = self.page();
        let body = RECT { left: (p.left + p.gutter) as i32, top: self.px(56.0) as i32, right: c.right - self.px(28.0) as i32, bottom: c.bottom };
        self.shared.body.set(body);
        if let Some(s) = self.services.get() {
            s.moved();
        }
        if !self.child.get().is_invalid() {
            let _ = unsafe { MoveWindow(self.child.get(), body.left, body.top, body.right - body.left, body.bottom - body.top, true) };
        }
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    fn send(&self, msg: u32, wp: usize, lp: isize) -> isize {
        match self.services.get() {
            Some(s) => s.send(msg, WPARAM(wp), LPARAM(lp)).map_or(0, |r| r.0),
            None => unsafe { SendMessageW(self.child.get(), msg, Some(WPARAM(wp)), Some(LPARAM(lp))) }.0,
        }
    }

    fn select(&self, from: i32, to: i32) {
        let range = CHARRANGE { cpMin: from, cpMax: to };
        self.send(EM_EXSETSEL, 0, &range as *const _ as isize);
    }

    fn fill(&self, contents: &str, spans: &[Span], chars: &CHARFORMAT2W, para: &PARAFORMAT2) {
        self.send(EM_EXLIMITTEXT, 0, i32::MAX as isize);
        self.send(EM_SETUNDOLIMIT, 0, 0);
        let wide = Wide::new(contents);
        self.send(WM_SETTEXT, 0, wide.0.as_ptr() as isize);
        self.send(EM_SETCHARFORMAT, SCF_ALL as usize, chars as *const _ as isize);
        self.select(0, -1);
        self.send(EM_SETPARAFORMAT, 0, para as *const _ as isize);
        // Bytes to UTF-16 units, walked once: the spans are in order.
        let (mut byte, mut unit) = (0usize, 0i32);
        let mut to_unit = |to: usize| {
            unit += contents[byte..to].encode_utf16().count() as i32;
            byte = to;
            unit
        };
        for s in spans {
            let (a, b) = (to_unit(s.start), to_unit(s.end));
            self.select(a, b);
            let mut f = *chars;
            f.Base.dwMask = CFM_COLOR;
            f.Base.crTextColor = COLORREF(syntax(s.token, self.palette.dark).colorref());
            self.send(EM_SETCHARFORMAT, SCF_SELECTION as usize, &f as *const _ as isize);
        }
        self.select(0, 0);
        self.send(EM_SETUNDOLIMIT, 1000, 0);
        self.send(EM_SETEVENTMASK, 0, (ENM_CHANGE | ENM_SCROLL | ENM_UPDATE) as isize);
    }

    fn count_lines(&self) {
        let n = self.send(WM_GETTEXTLENGTH, 0, 0) as usize;
        let mut units = vec![0u16; n + 2];
        let ask = GETTEXTEX { cb: (units.len() * 2) as u32, flags: GT_DEFAULT, codepage: 1200, ..Default::default() };
        let got = self.send(EM_GETTEXTEX, &ask as *const _ as usize, units.as_mut_ptr() as isize) as usize;
        let was = self.starts.borrow().len();
        let starts: Vec<i32> = std::iter::once(0).chain(units[..got.min(units.len())].iter().enumerate().filter(|(_, u)| **u == 13).map(|(i, _)| i as i32 + 1)).collect();
        let now = starts.len();
        *self.starts.borrow_mut() = starts;
        if was.to_string().len() != now.to_string().len() {
            self.place();
        }
    }

    fn draw(&self) {
        let p = &self.palette;
        let page = self.page();
        let body = self.shared.body.get();
        // Asked before drawing starts: the answers may call back into the window.
        let rows = self.rows(body, page.line);
        let selected = if self.services.get().is_some() { self.selected(body, &page) } else { Vec::new() };
        let mut gpu = self.gpu.borrow_mut();
        gpu.begin();
        let floating = self.bar && gpu.begin_scene();
        gpu.clear(p.panel.d2d(1.0));
        let (w, h) = (gpu.width as f32, gpu.height as f32);

        if let Some(f) = self.text.mono(page.size, true) {
            gpu.clip(rect(0.0, body.top as f32, w, h));
            for (n, y) in rows {
                if let Some(l) = self.text.layout(&n.to_string(), &f, page.gutter - self.px(14.0), 1e5) {
                    unsafe {
                        let _ = l.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, page.line, (page.line * 0.78).round());
                        let _ = l.SetTextAlignment(windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT_TRAILING);
                    }
                    gpu.text(&l, page.left, y, p.dim.d2d(1.0));
                }
            }
            gpu.unclip();
        }
        gpu.fill(rect(page.left + page.gutter - self.px(9.0), body.top as f32, 1.0, h), p.edge.d2d(p.edge_alpha));

        if let Some(s) = self.services.get() {
            gpu.clip(rect(body.left as f32 - 2.0, body.top as f32, (body.right - body.left) as f32 + 4.0, (body.bottom - body.top) as f32));
            for r in selected {
                gpu.fill(r, p.accent.d2d(0.32));
            }
            if let Err(e) = s.draw(&gpu.dc) {
                note(&format!("drawing: {e:?}"));
            }
            unsafe { gpu.dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE) };
            gpu.reset_transform();
            if self.shared.caret_on.get() && self.shared.blink_on.get() {
                let ((x, y), (_, ch)) = (self.shared.caret.get(), self.shared.caret_size.get());
                gpu.fill(rect(x as f32, y as f32, (1.5 * self.scale).round().max(1.0), ch as f32), p.accent.d2d(1.0));
            }
            gpu.unclip();
        }

        if let Some(l) = self.text.format(self.px(13.0), 600, Align::Center, false).and_then(|f| self.text.layout(&self.name, &f, w, self.px(20.0))) {
            gpu.text(&l, 0.0, self.px(11.0), p.text.d2d(1.0));
        }
        if self.shared.changed.get() {
            gpu.fill_circle(self.px(20.0), self.px(20.0), self.px(3.5), p.accent.d2d(1.0));
        }
        if floating {
            gpu.end_scene();
            self.draw_bar(&mut gpu, w, h);
        }
        if let Err(e) = gpu.end() {
            note(&format!("showing: {e:?}"));
        }
    }

    /// The find bar View already has, floating over the text.
    fn draw_bar(&self, gpu: &mut Gpu, w: f32, h: f32) {
        let p = &self.palette;
        let (bw, bh) = (self.px(380.0), self.px(38.0));
        let r = rect(((w - bw) / 2.0).round(), h - bh - self.px(14.0), bw, bh);
        gpu.glass(r, bh / 2.0, 18.0 * self.scale, 1.0);
        gpu.fill_round(r, bh / 2.0, p.panel.d2d(p.glass));
        gpu.stroke_round(r, bh / 2.0, 1.0, p.edge.d2d(p.edge_alpha));
        if let Some(l) = self.text.format(self.px(13.0), 500, Align::Left, false).and_then(|f| self.text.layout("fn", &f, bw, bh)) {
            gpu.text(&l, r.left + self.px(40.0), r.top + self.px(10.0), p.text.d2d(1.0));
        }
    }

    /// Where the selection is on screen, one box for each row. View draws it, behind the text,
    /// because RichEdit turns its colours inside out on a dark page and drops the code's colours.
    fn selected(&self, body: RECT, page: &Page) -> Vec<windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F> {
        let mut sel = CHARRANGE::default();
        self.send(EM_EXGETSEL, 0, &mut sel as *mut _ as isize);
        let place = |at: i32| {
            let mut p = POINTL::default();
            self.send(EM_POSFROMCHAR, &mut p as *mut _ as usize, at as isize);
            (p.x as f32, p.y as f32)
        };
        let end = self.send(WM_GETTEXTLENGTH, 0, 0) as i32;
        let rows = self.send(EM_GETLINECOUNT, 0, 0);
        let mut out = Vec::new();
        for row in self.send(EM_GETFIRSTVISIBLELINE, 0, 0)..rows {
            let from = self.send(EM_LINEINDEX, row as usize, 0) as i32;
            let next = if row + 1 < rows { self.send(EM_LINEINDEX, row as usize + 1, 0) as i32 } else { end + 1 };
            let (_, y) = place(from);
            if from >= sel.cpMax || y > body.bottom as f32 {
                break;
            }
            if next <= sel.cpMin {
                continue;
            }
            let left = place(sel.cpMin.max(from)).0;
            // The row's end is on the next row, so it's found from the letter before.
            let right = if sel.cpMax < next { place(sel.cpMax).0 } else { place((next - 1).min(end)).0 + if next <= end { page.char_w } else { 0.0 } };
            out.push(rect(left, y, right - left, page.line));
        }
        out
    }

    /// The numbers of the lines that start on screen, and how far down each is.
    fn rows(&self, body: RECT, line: f32) -> Vec<(usize, f32)> {
        let starts = self.starts.borrow();
        let first_row = self.send(EM_GETFIRSTVISIBLELINE, 0, 0);
        let first = self.send(EM_LINEINDEX, first_row as usize, 0) as i32;
        let mut out = Vec::new();
        // A window's places count from its own corner, the drawn editor's from View's.
        let from = if self.services.get().is_some() { 0.0 } else { body.top as f32 };
        for (i, &at) in starts.iter().enumerate().skip(starts.partition_point(|&s| s < first)) {
            let mut p = POINTL::default();
            self.send(EM_POSFROMCHAR, &mut p as *mut _ as usize, at as isize);
            let y = p.y as f32 + from;
            if y > body.bottom as f32 + line {
                break;
            }
            out.push((i + 1, y));
        }
        out
    }
}

/// View's colours for code. A copy, because `doc.rs` can't be built on its own.
fn syntax(token: Token, dark: bool) -> Rgb {
    use Token::*;
    if dark {
        match token {
            Comment => Rgb(0x8B, 0x94, 0x9E),
            String => Rgb(0xA5, 0xD6, 0xFF),
            Number | Key | Heading => Rgb(0x79, 0xC0, 0xFF),
            Keyword => Rgb(0xFF, 0x7B, 0x72),
            Type => Rgb(0xFF, 0xA6, 0x57),
            Function | Attr => Rgb(0xD2, 0xA8, 0xFF),
            Tag | Added => Rgb(0x7E, 0xE7, 0x87),
            Removed => Rgb(0xFF, 0xA1, 0x98),
        }
    } else {
        match token {
            Comment => Rgb(0x6E, 0x77, 0x81),
            String => Rgb(0x0A, 0x30, 0x69),
            Number | Key | Heading => Rgb(0x05, 0x50, 0xAE),
            Keyword => Rgb(0xCF, 0x22, 0x2E),
            Type => Rgb(0x95, 0x38, 0x00),
            Function | Attr => Rgb(0x82, 0x50, 0xDF),
            Tag | Added => Rgb(0x11, 0x63, 0x29),
            Removed => Rgb(0x82, 0x07, 0x1E),
        }
    }
}

fn formats(app: &App) -> (&'static CHARFORMAT2W, &'static PARAFORMAT2) {
    let page = app.page();
    let dc = unsafe { GetDC(Some(app.hwnd)) };
    let dpi = unsafe { GetDeviceCaps(Some(dc), LOGPIXELSY) } as f32;
    unsafe { ReleaseDC(Some(app.hwnd), dc) };
    note(&format!("scale {}, device {dpi} dpi, letters {} px, lines {} px", app.scale, page.size, page.line));
    let twips = |px: f32| (px * 1440.0 / dpi).round() as i32;
    let mut c = CHARFORMAT2W::default();
    c.Base.cbSize = size_of::<CHARFORMAT2W>() as u32;
    c.Base.dwMask = CFM_FACE | CFM_SIZE | CFM_COLOR | CFM_CHARSET;
    c.Base.yHeight = twips(page.size);
    c.Base.crTextColor = COLORREF(app.palette.text.colorref());
    c.Base.bCharSet = DEFAULT_CHARSET;
    let family = app.text.mono_family().0;
    let face = unsafe { family.as_wide() };
    c.Base.szFaceName[..face.len()].copy_from_slice(face);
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
    (Box::leak(Box::new(c)), Box::leak(Box::new(p)))
}

fn spans(path: &str, text: &str) -> Vec<Span> {
    let lang = match path.rsplit('.').next().unwrap_or("") {
        "rs" => Lang::Rust,
        "py" => Lang::Python,
        "html" | "svg" | "xml" => Lang::Markup,
        "json" => return textfile::highlight_json(text),
        _ => return Vec::new(),
    };
    textfile::highlight(text, lang)
}

pub fn run() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(mode), Some(path)) = (args.first(), args.get(1)) else { return };
    let mode = match mode.as_str() {
        "window" => Mode::Window,
        "switched" => Mode::Switched,
        _ => Mode::Drawn,
    };
    let given = |k: &str| args.iter().find_map(|a| a.strip_prefix(k));
    let light = args.iter().any(|a| a == "light");
    note(&format!("--- {mode:?} {args:?}"));
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let contents = std::fs::read(path).map(|b| String::from_utf8_lossy(&b).replace("\r\n", "\n")).unwrap_or_default();
    let settings = Settings { theme: if light { Theme::Light } else { Theme::Dark }, ..Default::default() };
    let palette = theme::palette(&settings);

    let class = w!("View.EditorTrial");
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }.unwrap_or_default().into();
    let wc = WNDCLASSW { style: CS_DBLCLKS, lpfnWndProc: Some(window), hInstance: instance, hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(), lpszClassName: class, ..Default::default() };
    unsafe { RegisterClassW(&wc) };
    let title = Wide::new(&format!("Editor trial: {mode:?}"));
    let Ok(hwnd) = (unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), class, title.pcwstr(), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, 60, 40, 960, 700, None, None, Some(instance), None) }) else { return };
    let dark = BOOL::from(!light);
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const _, 4);
    }
    let mut c = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut c) };
    let Some(d3d) = gfx::create_d3d() else { return note("no Direct3D") };
    let gpu = match Gpu::new(hwnd, &d3d, c.right as u32, c.bottom as u32) {
        Ok(g) => g,
        Err(e) => return note(&format!("no Direct2D: {e:?}")),
    };
    let shared: &'static Shared = Box::leak(Box::default());
    shared.hwnd.set(hwnd);
    // The selection as View shows it: the accent at a third, over the page.
    shared.selection.set(COLORREF(Rgb::mix(palette.panel, palette.accent, 0.32).colorref()));
    shared.selected_text.set(COLORREF(palette.text.colorref()));
    let bits = given("bits=").and_then(|v| u32::from_str_radix(v, 16).ok()).unwrap_or(TXTBIT_D2DDWRITE);
    shared.bits.set(TXTBIT_RICHTEXT | TXTBIT_MULTILINE | TXTBIT_WORDWRAP | bits);
    let starts = std::iter::once(0).chain(contents.encode_utf16().enumerate().filter(|(_, u)| *u == 10).map(|(i, _)| i as i32 + 1)).collect();
    let app: &'static App = Box::leak(Box::new(App {
        hwnd,
        name: std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        mode,
        bar: args.iter().any(|a| a == "bar"),
        text: Text::new().expect("DirectWrite"),
        palette,
        scale: unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0,
        gpu: RefCell::new(gpu),
        shared,
        child: Cell::new(HWND::default()),
        services: OnceCell::new(),
        starts: RefCell::new(starts),
        ready: Cell::new(false),
    }));
    let (chars, para) = formats(app);
    app.place();
    if mode == Mode::Drawn {
        match Services::new(shared, chars, para) {
            Ok(s) => {
                let _ = app.services.set(s);
            }
            Err(e) => return note(&format!("no windowless editor: {e:?}")),
        }
    } else {
        let _ = unsafe { LoadLibraryW(w!("msftedit.dll")) };
        // The classes that draw through Direct2D by themselves, if this Windows has them.
        for name in [w!("RichEditD2D"), w!("RichEditD2DPT")] {
            let there = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), name, None, WS_CHILD, 0, 0, 10, 10, Some(hwnd), None, Some(instance), None) };
            note(&format!("{}: {}", unsafe { name.to_string() }.unwrap_or_default(), if there.is_ok() { "there" } else { "not there" }));
            if let Ok(h) = there {
                let _ = unsafe { DestroyWindow(h) };
            }
        }
        let style = WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_NOHIDESEL) as u32);
        let b = shared.body.get();
        let Ok(child) = (unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), MSFTEDIT_CLASS, None, style, b.left, b.top, b.right - b.left, b.bottom - b.top, Some(hwnd), None, Some(instance), None) }) else { return note("no RichEdit") };
        app.child.set(child);
        if mode == Mode::Switched {
            note(&format!("asked it to draw through Direct2D: {}", app.send(EM_SWITCHTOD2D, 0, 0)));
        }
        app.send(EM_SETBKGNDCOLOR, 0, app.palette.panel.colorref() as isize);
        app.send(EM_SETMARGINS, (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize, 0);
    }
    APP.set(Some(app));
    app.fill(&contents, &spans(path, &contents), chars, para);
    if let Some(s) = app.services.get() {
        s.activate();
    }
    app.shared.changed.set(false);
    app.ready.set(true);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(if mode == Mode::Drawn { hwnd } else { app.child.get() }));
    }
    if let Some((a, b)) = given("select=").and_then(|v| v.split_once(',')) {
        app.select(a.parse().unwrap_or(0), b.parse().unwrap_or(0));
    }
    // Ways to keep RichEdit from drawing the selection, which View draws.
    match given("hide=") {
        Some("view") => shared.view.set(-1),
        Some("message") => drop(app.send(EM_HIDESELECTION, 1, 0)),
        Some("style") => drop(app.send(EM_HIDESELECTION, 1, 1)),
        _ => {}
    }
    let mut m = MSG::default();
    while unsafe { GetMessageW(&mut m, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}

extern "system" fn window(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let usual = || unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    if msg == WM_DESTROY {
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }
    let Some(app) = APP.get() else { return usual() };
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
            }
            app.draw();
            return LRESULT(0);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_SIZE => {
            let (w, h) = (lp.0 as u32 & 0xFFFF, (lp.0 as u32) >> 16);
            if let Err(e) = app.gpu.borrow_mut().resize(w, h) {
                note(&format!("resizing: {e:?}"));
            }
            app.place();
            return LRESULT(0);
        }
        WM_TIMER if wp.0 == BLINK => {
            app.shared.blink_on.set(!app.shared.blink_on.get());
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            return LRESULT(0);
        }
        WM_COMMAND if lp.0 == app.child.get().0 as isize && app.ready.get() => {
            if (wp.0 >> 16) as u32 == EN_CHANGE {
                app.shared.changed.set(true);
                app.count_lines();
            }
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            return LRESULT(0);
        }
        WM_SETFOCUS if app.mode != Mode::Drawn => {
            let _ = unsafe { SetFocus(Some(app.child.get())) };
            return LRESULT(0);
        }
        _ => {}
    }
    let Some(services) = app.services.get() else { return usual() };
    match msg {
        WM_GETOBJECT if lp.0 as i32 == UiaRootObjectId => match services.provider() {
            Some(p) => unsafe { UiaReturnRawElementProvider(hwnd, wp, lp, &p) },
            None => usual(),
        },
        WM_SETCURSOR => {
            let mut p = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut p);
                let _ = ScreenToClient(hwnd, &mut p);
            }
            if (lp.0 as u32 & 0xFFFF) == HTCLIENT && unsafe { PtInRect(&app.shared.body.get(), p) }.as_bool() {
                unsafe { SetCursor(LoadCursorW(None, IDC_IBEAM).ok()) };
                return LRESULT(1);
            }
            usual()
        }
        WM_KEYFIRST..=WM_KEYLAST | WM_MOUSEFIRST..=WM_MOUSELAST | WM_SETFOCUS | WM_KILLFOCUS | WM_TIMER | WM_CAPTURECHANGED | WM_IME_SETCONTEXT..=WM_IME_KEYUP | WM_IME_STARTCOMPOSITION..=WM_IME_KEYLAST | WM_INPUTLANGCHANGE | WM_INPUTLANGCHANGEREQUEST | WM_CONTEXTMENU => {
            if msg == WM_LBUTTONDOWN && unsafe { GetFocus() } != hwnd {
                let _ = unsafe { SetFocus(Some(hwnd)) };
            }
            let answer = services.send(msg, wp, lp);
            if msg == WM_SETFOCUS {
                services.focused();
            }
            if matches!(msg, WM_KEYFIRST..=WM_KEYLAST) && app.shared.changed.get() {
                app.count_lines();
            }
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            answer.unwrap_or_else(usual)
        }
        // For the tests: the editor's own messages, sent to the window from outside.
        WM_GETTEXTLENGTH | WM_GETTEXT => usual(),
        _ => usual(),
    }
}
