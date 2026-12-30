//! Windows' own text editor, RichEdit, without a window: what it needs from the window it's in is
//! somewhere to draw, a caret, timers, the mouse, language input, and a way for screen readers to
//! find it.

use crate::util::trace;
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::Rc;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::ID2D1DeviceContext;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Controls::RichEdit::*;
use windows::Win32::UI::Input::Ime::{HIMC, ImmGetContext, ImmReleaseContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, ComObject, Error, GUID, HRESULT, IUnknown, IUnknownImpl, Interface, PCSTR, Result, implement, s, w};

/// The caret's blinking.
pub const BLINK: usize = 0x7001;
/// RichEdit numbers its timers from nothing, as View does its own: in the window they're from here.
const TIMERS: usize = 0x8000;

/// What the control has told its host. Only read and set, never held across a call.
#[derive(Default)]
pub struct Shared {
    pub hwnd: Cell<HWND>,
    /// Where the text goes, in the window.
    pub body: Cell<RECT>,
    pub caret: Cell<(i32, i32)>,
    pub caret_size: Cell<(i32, i32)>,
    pub caret_on: Cell<bool>,
    pub blink_on: Cell<bool>,
    /// The text has changed since this was last taken.
    pub changed: Cell<bool>,
    /// View is drawing, or colouring the text: what the control says meanwhile is no news.
    pub busy: Cell<bool>,
    pub bits: Cell<u32>,
    /// How the text looks where nothing else is said. The control keeps pointers to these.
    pub chars: Cell<CHARFORMAT2W>,
    pub para: Cell<PARAFORMAT2>,
}

impl Shared {
    fn redraw(&self) {
        // Asked for while drawing, it would have the window draw for ever.
        if self.busy.get() {
            return;
        }
        let _ = unsafe { InvalidateRect(Some(self.hwnd.get()), None, false) };
    }

    /// Show the caret at once after it moves, and start its blinking again.
    fn wake_caret(&self) {
        self.blink_on.set(true);
        unsafe { SetTimer(Some(self.hwnd.get()), BLINK, GetCaretBlinkTime().clamp(200, 2000), None) };
        self.redraw();
    }
}

#[implement(ITextHost2)]
struct Host {
    shared: Rc<Shared>,
}

impl ITextHost_Impl for Host_Impl {
    fn TxGetDC(&self) -> HDC {
        unsafe { GetDC(Some(self.shared.hwnd.get())) }
    }
    fn TxReleaseDC(&self, hdc: HDC) -> i32 {
        unsafe { ReleaseDC(Some(self.shared.hwnd.get()), hdc) }
    }
    fn TxShowScrollBar(&self, _: i32, _: BOOL) -> BOOL {
        true.into()
    }
    fn TxEnableScrollBar(&self, _: SCROLLBAR_CONSTANTS, _: i32) -> BOOL {
        true.into()
    }
    fn TxSetScrollRange(&self, _: i32, _: i32, _: i32, _: BOOL) -> BOOL {
        self.shared.redraw();
        true.into()
    }
    fn TxSetScrollPos(&self, _: i32, _: i32, _: BOOL) -> BOOL {
        self.shared.redraw();
        true.into()
    }
    fn TxInvalidateRect(&self, _: *mut RECT, _: BOOL) {
        self.shared.redraw();
    }
    fn TxViewChange(&self, _: BOOL) {
        self.shared.redraw();
    }
    fn TxCreateCaret(&self, _: HBITMAP, width: i32, height: i32) -> BOOL {
        self.shared.caret_size.set((width, height));
        // Windows' own caret is made but never shown: magnifiers and language input look for it.
        unsafe { CreateCaret(self.shared.hwnd.get(), None, width.max(1), height) }.is_ok().into()
    }
    fn TxShowCaret(&self, show: BOOL) -> BOOL {
        self.shared.caret_on.set(show.as_bool());
        self.shared.wake_caret();
        true.into()
    }
    fn TxSetCaretPos(&self, x: i32, y: i32) -> BOOL {
        self.shared.caret.set((x, y));
        self.shared.wake_caret();
        let _ = unsafe { SetCaretPos(x, y) };
        true.into()
    }
    fn TxSetTimer(&self, id: u32, ms: u32) -> BOOL {
        (unsafe { SetTimer(Some(self.shared.hwnd.get()), TIMERS + id as usize, ms, None) } != 0).into()
    }
    fn TxKillTimer(&self, id: u32) {
        let _ = unsafe { KillTimer(Some(self.shared.hwnd.get()), TIMERS + id as usize) };
    }
    fn TxScrollWindowEx(&self, _: i32, _: i32, _: *mut RECT, _: *mut RECT, _: HRGN, _: *mut RECT, _: SCROLL_WINDOW_FLAGS) {
        self.shared.redraw();
    }
    fn TxSetCapture(&self, on: BOOL) {
        unsafe {
            if on.as_bool() {
                SetCapture(self.shared.hwnd.get());
            } else {
                let _ = ReleaseCapture();
            }
        }
    }
    fn TxSetFocus(&self) {
        let _ = unsafe { SetFocus(Some(self.shared.hwnd.get())) };
    }
    fn TxSetCursor(&self, cursor: HCURSOR, _: BOOL) {
        unsafe { SetCursor(Some(cursor)) };
    }
    fn TxScreenToClient(&self, p: *mut POINT) -> BOOL {
        unsafe { ScreenToClient(self.shared.hwnd.get(), p) }
    }
    fn TxClientToScreen(&self, p: *mut POINT) -> BOOL {
        unsafe { ClientToScreen(self.shared.hwnd.get(), p) }
    }
    fn TxActivate(&self, old: *mut i32) -> Result<()> {
        unsafe { *old = 0 };
        Ok(())
    }
    fn TxDeactivate(&self, _: i32) -> Result<()> {
        Ok(())
    }
    fn TxGetClientRect(&self, r: *mut RECT) -> Result<()> {
        unsafe { *r = self.shared.body.get() };
        Ok(())
    }
    fn TxGetViewInset(&self, r: *mut RECT) -> Result<()> {
        unsafe { *r = RECT::default() };
        Ok(())
    }
    fn TxGetCharFormat(&self, f: *const *const CHARFORMATW) -> Result<()> {
        unsafe { *(f as *mut *const CHARFORMATW) = self.shared.chars.as_ptr() as *const CHARFORMATW };
        Ok(())
    }
    fn TxGetParaFormat(&self, f: *const *const PARAFORMAT) -> Result<()> {
        unsafe { *(f as *mut *const PARAFORMAT) = self.shared.para.as_ptr() as *const PARAFORMAT };
        Ok(())
    }
    fn TxGetSysColor(&self, index: SYS_COLOR_INDEX) -> COLORREF {
        match index {
            COLOR_WINDOWTEXT => self.shared.chars.get().Base.crTextColor,
            _ => COLORREF(unsafe { GetSysColor(index) }),
        }
    }
    fn TxGetBackStyle(&self, style: *mut TXTBACKSTYLE) -> Result<()> {
        unsafe { *style = TXTBACK_TRANSPARENT };
        Ok(())
    }
    fn TxGetMaxLength(&self, n: *mut u32) -> Result<()> {
        unsafe { *n = i32::MAX as u32 };
        Ok(())
    }
    fn TxGetScrollBars(&self, bars: *mut u32) -> Result<()> {
        unsafe { *bars = WS_VSCROLL.0 | WS_HSCROLL.0 | (ES_AUTOVSCROLL | ES_AUTOHSCROLL | ES_MULTILINE) as u32 };
        Ok(())
    }
    fn TxGetPasswordChar(&self) -> Result<i8> {
        Err(E_NOTIMPL.into())
    }
    fn TxGetAcceleratorPos(&self, at: *mut i32) -> Result<()> {
        unsafe { *at = -1 };
        Ok(())
    }
    fn TxGetExtent(&self, _: *mut SIZE) -> Result<()> {
        // Only for drawing at another scale than the window's.
        Err(E_NOTIMPL.into())
    }
    fn OnTxCharFormatChange(&self, _: *const CHARFORMATW) -> Result<()> {
        Ok(())
    }
    fn OnTxParaFormatChange(&self, _: *const PARAFORMAT) -> Result<()> {
        Ok(())
    }
    fn TxGetPropertyBits(&self, mask: u32, bits: *mut u32) -> Result<()> {
        unsafe { *bits = self.shared.bits.get() & mask };
        Ok(())
    }
    fn TxNotify(&self, code: u32, _: *mut c_void) -> Result<()> {
        if code == EN_CHANGE && !self.shared.busy.get() {
            self.shared.changed.set(true);
        }
        self.shared.redraw();
        Ok(())
    }
    fn TxImmGetContext(&self) -> HIMC {
        unsafe { ImmGetContext(self.shared.hwnd.get()) }
    }
    fn TxImmReleaseContext(&self, c: HIMC) {
        let _ = unsafe { ImmReleaseContext(self.shared.hwnd.get(), c) };
    }
    fn TxGetSelectionBarWidth(&self, width: *mut i32) -> Result<()> {
        unsafe { *width = 0 };
        Ok(())
    }
}

impl ITextHost2_Impl for Host_Impl {
    fn TxIsDoubleClickPending(&self) -> BOOL {
        let mut m = MSG::default();
        unsafe { PeekMessageW(&mut m, Some(self.shared.hwnd.get()), WM_LBUTTONDBLCLK, WM_LBUTTONDBLCLK, PM_NOREMOVE | PM_NOYIELD) }
    }
    fn TxGetWindow(&self, h: *mut HWND) -> Result<()> {
        unsafe { *h = self.shared.hwnd.get() };
        Ok(())
    }
    fn TxSetForegroundWindow(&self) -> Result<()> {
        unsafe { SetForegroundWindow(self.shared.hwnd.get()) }.ok()
    }
    fn TxGetPalette(&self) -> HPALETTE {
        HPALETTE::default()
    }
    fn TxGetEastAsianFlags(&self, flags: *mut i32) -> Result<()> {
        unsafe { *flags = 0 };
        Ok(())
    }
    fn TxSetCursor2(&self, cursor: HCURSOR, _: BOOL) -> HCURSOR {
        unsafe { SetCursor(Some(cursor)) }
    }
    fn TxFreeTextServicesNotification(&self) {}
    fn TxGetEditStyle(&self, _: u32, data: *mut u32) -> Result<()> {
        unsafe { *data = 0 };
        Ok(())
    }
    fn TxGetWindowStyles(&self, style: *mut u32, ex: *mut u32) -> Result<()> {
        unsafe {
            *style = WS_VISIBLE.0 | WS_VSCROLL.0 | WS_HSCROLL.0;
            *ex = 0;
        }
        Ok(())
    }
    fn TxShowDropCaret(&self, _: BOOL, _: HDC, _: *mut RECT) -> Result<()> {
        self.shared.redraw();
        Ok(())
    }
    fn TxDestroyCaret(&self) -> Result<()> {
        self.shared.caret_on.set(false);
        unsafe { DestroyCaret() }
    }
    fn TxGetHorzExtent(&self, n: *mut i32) -> Result<()> {
        unsafe { *n = 0 };
        Ok(())
    }
}

/// An interface's id as the library exports it, or as the Windows headers give it. The `windows`
/// crate knows these interfaces' methods but not their ids.
unsafe fn id(dll: HMODULE, name: PCSTR, header: u128) -> GUID {
    unsafe { GetProcAddress(dll, name) }.map_or(GUID::from_u128(header), |p| unsafe { *(p as *const GUID) })
}

thread_local! {
    static HOST_IDS: Cell<[GUID; 2]> = const { Cell::new([GUID::zeroed(); 2]) };
}

/// Answers for the two interfaces by their real ids.
unsafe extern "system" fn host_query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    unsafe {
        if out.is_null() || iid.is_null() {
            return E_POINTER;
        }
        if *iid == IUnknown::IID || HOST_IDS.get().contains(&*iid) {
            let table = *(this as *const *const ITextHost2_Vtbl);
            ((*table).base__.base__.AddRef)(this);
            *out = this;
            return S_OK;
        }
        *out = std::ptr::null_mut();
        E_NOINTERFACE
    }
}

/// The editor itself.
pub struct Services {
    services: ITextServices2,
    access: Option<IRicheditWindowlessAccessibility>,
    /// The text, for changes to it that aren't typed.
    pub tom: ITextDocument,
    _host: ITextHost2,
    shared: Rc<Shared>,
    root: RefCell<Option<ComObject<Root>>>,
}

impl Services {
    pub fn new(shared: Rc<Shared>) -> Result<Services> {
        type Create = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT;
        unsafe {
            let dll = LoadLibraryW(w!("msftedit.dll"))?;
            let host_id = id(dll, s!("IID_ITextHost"), 0x13E670F4_1A5A_11CF_ABEB_00AA00B65EA1);
            let host2_id = id(dll, s!("IID_ITextHost2"), 0x13E670F5_1A5A_11CF_ABEB_00AA00B65EA1);
            let services2_id = id(dll, s!("IID_ITextServices2"), 0x8D33F741_CF58_11CE_A89D_00AA006CADC5);
            HOST_IDS.set([host_id, host2_id]);

            let host: ITextHost2 = Host { shared: shared.clone() }.into();
            // The same methods, with an answer to "which interfaces are you?" that uses real ids.
            let slot = host.as_raw() as *mut *const ITextHost2_Vtbl;
            let mut table = std::ptr::read(*slot);
            table.base__.base__.QueryInterface = host_query;
            *slot = Box::leak(Box::new(table));

            let create: Create = std::mem::transmute(GetProcAddress(dll, s!("CreateTextServices")).ok_or_else(Error::from_thread)?);
            let mut raw = std::ptr::null_mut();
            create(std::ptr::null_mut(), host.as_raw(), &mut raw).ok()?;
            let unknown = IUnknown::from_raw(raw);
            let mut raw = std::ptr::null_mut();
            unknown.query(&services2_id, &mut raw).ok()?;
            let services = ITextServices2::from_raw(raw);

            let access_id = GUID::from_u128(0x983E572D_20CD_460B_9104_83111592DD10);
            let mut raw = std::ptr::null_mut();
            let answer = unknown.query(&access_id, &mut raw);
            if answer.is_err() {
                trace("the text editor has nothing for screen readers");
            }
            let access = answer.is_ok().then(|| IRicheditWindowlessAccessibility::from_raw(raw));
            let tom = unknown.cast()?;
            Ok(Services { services, access, tom, _host: host, shared, root: RefCell::new(None) })
        }
    }

    pub fn activate(&self) {
        let mut body = self.shared.body.get();
        unsafe {
            let _ = self.services.OnTxInPlaceActivate(&mut body);
            let _ = self.services.OnTxUIActivate();
        }
    }

    pub fn moved(&self) {
        let _ = unsafe { self.services.OnTxPropertyBitsChange(TXTBIT_CLIENTRECTCHANGE, TXTBIT_CLIENTRECTCHANGE) };
    }

    pub fn set_bit(&self, bit: u32, on: bool) {
        let bits = self.shared.bits.get();
        self.shared.bits.set(if on { bits | bit } else { bits & !bit });
        let _ = unsafe { self.services.OnTxPropertyBitsChange(bit, if on { bit } else { 0 }) };
    }

    /// A timer of the window's, if it's the control's. True if it was.
    pub fn timer(&self, id: usize) -> bool {
        if id == BLINK {
            self.shared.blink_on.set(!self.shared.blink_on.get());
            self.shared.redraw();
            return true;
        }
        if !(TIMERS..TIMERS * 2).contains(&id) {
            return false;
        }
        self.send(WM_TIMER, WPARAM(id - TIMERS), LPARAM(0));
        true
    }

    /// The answer, or `None` when the control leaves the message to the window.
    pub fn send(&self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let mut result = LRESULT(0);
        // Called by hand: S_FALSE, "not mine", is a success code that the wrapper would drop.
        let answer = unsafe { (Interface::vtable(&self.services).base__.TxSendMessage)(self.services.as_raw(), msg, wp, lp, &mut result) };
        (answer == S_OK).then_some(result)
    }

    pub fn draw(&self, dc: &ID2D1DeviceContext) -> Result<()> {
        let b = self.shared.body.get();
        let mut bounds = RECTL { left: b.left, top: b.top, right: b.right, bottom: b.bottom };
        unsafe { self.services.TxDrawD2D(dc, &mut bounds, std::ptr::null_mut(), TXTVIEW_ACTIVE.0) }
    }

    /// What screen readers get when they ask the window what's in it.
    /// The same one every time: a focus question asked of a new one gets a blank answer.
    pub fn provider(&self) -> Option<IRawElementProviderSimple> {
        let mut root = self.root.borrow_mut();
        if root.is_none() {
            let access = self.access.clone()?;
            *root = Some(ComObject::new(Root { hwnd: self.shared.hwnd.get(), access, editor: RefCell::new(None), away: Cell::new(false) }));
        }
        root.as_ref().map(|r| r.to_interface())
    }

    /// Whether screen readers that hold on to the editor from before still find it in the window.
    pub fn set_away(&self, away: bool) {
        if let Some(root) = self.root.borrow().as_ref() {
            root.away.set(away);
        }
    }

    /// Tell screen readers the keyboard is in the text now.
    pub fn focused(&self) {
        if !unsafe { UiaClientsAreListening() }.as_bool() {
            return;
        }
        let root = self.provider().and_then(|p| p.cast::<IRawElementProviderFragmentRoot>().ok());
        if let Some(editor) = root.and_then(|r| unsafe { r.GetFocus() }.ok()).and_then(|e| e.cast::<IRawElementProviderSimple>().ok()) {
            let _ = unsafe { UiaRaiseAutomationEvent(&editor, UIA_AutomationFocusChangedEventId) };
        }
    }
}

impl Drop for Services {
    fn drop(&mut self) {
        unsafe {
            let _ = self.services.OnTxUIDeactivate();
            let _ = self.services.OnTxInPlaceDeactivate();
            let _ = KillTimer(Some(self.shared.hwnd.get()), BLINK);
        }
        // The window's part and the editor's hold on to each other, and a screen reader may be
        // holding either.
        if let Some(root) = self.root.take() {
            let editor = root.editor.take().and_then(|e| e.cast::<IRawElementProviderSimple>().ok());
            unsafe {
                if let Some(editor) = editor {
                    let _ = UiaDisconnectProvider(&editor);
                }
                let _ = UiaDisconnectProvider(&root.to_interface::<IRawElementProviderSimple>());
            }
        }
    }
}

/// The window, for screen readers: one thing in it, the editor. Not agile, so a question from another
/// thread is answered on the window's own, where the editor is.
#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IRawElementProviderFragmentRoot, IRawElementProviderWindowlessSite, Agile = false)]
struct Root {
    hwnd: HWND,
    access: IRicheditWindowlessAccessibility,
    editor: RefCell<Option<IRawElementProviderFragment>>,
    /// The editor is put aside, so there's nothing in the window. It isn't disconnected: Windows'
    /// editor only ever has the one provider, which wouldn't work again.
    away: Cell<bool>,
}

impl Root_Impl {
    fn editor(&self) -> Result<IRawElementProviderFragment> {
        if self.away.get() {
            return Err(Error::empty());
        }
        if let Some(editor) = self.editor.borrow().as_ref() {
            return Ok(editor.clone());
        }
        let site: IRawElementProviderWindowlessSite = self.to_object().to_interface();
        let made: IRawElementProviderFragment = unsafe { self.access.CreateProvider(&site) }.and_then(|p| p.cast())?;
        *self.editor.borrow_mut() = Some(made.clone());
        Ok(made)
    }
}

impl IRawElementProviderSimple_Impl for Root_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
    }
    fn GetPatternProvider(&self, _: UIA_PATTERN_ID) -> Result<IUnknown> {
        Err(Error::empty())
    }
    fn GetPropertyValue(&self, _: UIA_PROPERTY_ID) -> Result<VARIANT> {
        Ok(VARIANT::default())
    }
    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        unsafe { UiaHostProviderFromHwnd(self.hwnd) }
    }
}

impl IRawElementProviderFragment_Impl for Root_Impl {
    fn Navigate(&self, to: NavigateDirection) -> Result<IRawElementProviderFragment> {
        if to == NavigateDirection_FirstChild || to == NavigateDirection_LastChild { self.editor() } else { Err(Error::empty()) }
    }
    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn BoundingRectangle(&self) -> Result<UiaRect> {
        let mut r = RECT::default();
        unsafe { GetWindowRect(self.hwnd, &mut r) }?;
        Ok(UiaRect { left: r.left as f64, top: r.top as f64, width: (r.right - r.left) as f64, height: (r.bottom - r.top) as f64 })
    }
    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn SetFocus(&self) -> Result<()> {
        Ok(())
    }
    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(self.to_object().to_interface())
    }
}

impl IRawElementProviderFragmentRoot_Impl for Root_Impl {
    fn ElementProviderFromPoint(&self, _: f64, _: f64) -> Result<IRawElementProviderFragment> {
        self.editor()
    }
    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        self.editor()
    }
}

impl IRawElementProviderWindowlessSite_Impl for Root_Impl {
    fn GetAdjacentFragment(&self, to: NavigateDirection) -> Result<IRawElementProviderFragment> {
        if to == NavigateDirection_Parent { Ok(self.to_object().to_interface()) } else { Err(Error::empty()) }
    }
    fn GetRuntimeIdPrefix(&self) -> Result<*mut SAFEARRAY> {
        unsafe {
            let ids = SafeArrayCreateVector(VT_I4, 0, 2);
            for (i, id) in [UiaAppendRuntimeId as i32, 1].iter().enumerate() {
                SafeArrayPutElement(ids, &(i as i32), id as *const i32 as *const c_void)?;
            }
            Ok(ids)
        }
    }
}
