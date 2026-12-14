//! Standing in for a File Explorer window, so that "Show in folder" in a browser or any other
//! program picks the file out here.
//!
//! Those programs call `SHOpenFolderAndSelectItems`. Windows looks through its list of open
//! folder windows for one showing the folder, opens the folder if there's none, and then asks
//! the window to select the file. A window gets on that list by registering an object with
//! `IShellWindows`, and is asked through the object's `IShellView::SelectItem`. Nothing else of
//! the object is real: it answers what Windows asks on the way, and declines the rest.
//!
//! It all happens on the browser's own thread, between its messages, so what's asked for is
//! posted to the window rather than done on the spot.

use crate::util::Wide;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::IOleWindow_Impl;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::Variant::{InitVariantFromBuffer, VARIANT, VariantClear};
use windows::Win32::UI::Controls::LPFNSVADDPROPSHEETPAGE;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::{MSG, PostMessageW};
use windows::core::{BOOL, BSTR, GUID, HRESULT, IUnknownImpl, Interface, PCWSTR, Ref, Result, implement};

/// `SelectItem`'s flags: pick it out, drop what was picked before, bring it into view, put the
/// keyboard on it. Renaming (`SVSI_EDIT`) includes picking it out.
pub const SELECT: u32 = 0x1;
pub const DESELECT_OTHERS: u32 = 0x4;
const ENSURE_VISIBLE: u32 = 0x8;
const FOCUSED: u32 = 0x10;

/// The names Windows has for a folder, each an item ID list kept as its bytes. A folder
/// under the user's own has two: the plain one, from the drive down, which `ILCreateFromPath`
/// gives, and one that starts at the user's files, which `SHParseDisplayName` gives. A
/// window is found only under a name it was listed with, and programs ask with either, so
/// it's listed under both. The plain one is first.
fn names(dir: &Path) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    unsafe {
        let take = |pidl: *mut ITEMIDLIST, out: &mut Vec<Vec<u8>>| {
            if !pidl.is_null() {
                let bytes = std::slice::from_raw_parts(pidl as *const u8, ILGetSize(Some(pidl)) as usize).to_vec();
                CoTaskMemFree(Some(pidl as *const _));
                if !out.contains(&bytes) {
                    out.push(bytes);
                }
            }
        };
        let path = Wide::path(dir);
        take(ILCreateFromPathW(path.pcwstr()), &mut out);
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        if SHParseDisplayName(path.pcwstr(), None, &mut pidl, 0, None).is_ok() {
            take(pidl, &mut out);
        }
    }
    out
}

/// The window on Windows' list that is showing `dir`, if one is: a File Explorer window, or
/// one of View's. COM must be up on this thread.
pub fn showing(dir: &Path) -> Option<HWND> {
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).ok()?;
        let nowhere = VARIANT::default();
        for name in names(dir) {
            let Ok(mut place) = InitVariantFromBuffer(name.as_ptr() as *const _, name.len() as u32) else { continue };
            let mut hwnd = 0;
            let _ = windows.FindWindowSW(&place, &nowhere, SWC_BROWSER, &mut hwnd, SWFO_NEEDDISPATCH);
            let _ = VariantClear(&mut place);
            if hwnd != 0 {
                return Some(HWND(hwnd as isize as *mut _));
            }
        }
        None
    }
}

/// What Windows is handed as the window.
#[implement(IWebBrowserApp, IServiceProvider, IShellView)]
struct Stand {
    hwnd: HWND,
    /// The message a file to pick out is posted as: its flags, and a boxed `PathBuf`.
    message: u32,
    /// The folder showing, as an item ID list. Shared with the registration, which changes it.
    folder: Rc<RefCell<Vec<u8>>>,
}

impl Stand_Impl {
    fn me(&self) -> Result<IDispatch> {
        self.to_interface::<IWebBrowserApp>().cast()
    }
}

fn no<T>() -> Result<T> {
    Err(E_NOTIMPL.into())
}

impl IDispatch_Impl for Stand_Impl {
    fn GetTypeInfoCount(&self) -> Result<u32> {
        Ok(0)
    }
    fn GetTypeInfo(&self, _: u32, _: u32) -> Result<ITypeInfo> {
        no()
    }
    fn GetIDsOfNames(&self, _: *const GUID, _: *const PCWSTR, _: u32, _: u32, _: *mut i32) -> Result<()> {
        Err(DISP_E_UNKNOWNNAME.into())
    }
    fn Invoke(&self, _: i32, _: *const GUID, _: u32, _: DISPATCH_FLAGS, _: *const DISPPARAMS, _: *mut VARIANT, _: *mut EXCEPINFO, _: *mut u32) -> Result<()> {
        Err(DISP_E_MEMBERNOTFOUND.into())
    }
}

impl IWebBrowser_Impl for Stand_Impl {
    fn GoBack(&self) -> Result<()> {
        no()
    }
    fn GoForward(&self) -> Result<()> {
        no()
    }
    fn GoHome(&self) -> Result<()> {
        no()
    }
    fn GoSearch(&self) -> Result<()> {
        no()
    }
    fn Navigate(&self, _: &BSTR, _: *const VARIANT, _: *const VARIANT, _: *const VARIANT, _: *const VARIANT) -> Result<()> {
        no()
    }
    fn Refresh(&self) -> Result<()> {
        Ok(())
    }
    fn Refresh2(&self, _: *const VARIANT) -> Result<()> {
        Ok(())
    }
    fn Stop(&self) -> Result<()> {
        Ok(())
    }
    fn Application(&self) -> Result<IDispatch> {
        self.me()
    }
    fn Parent(&self) -> Result<IDispatch> {
        self.me()
    }
    fn Container(&self) -> Result<IDispatch> {
        self.me()
    }
    fn Document(&self) -> Result<IDispatch> {
        self.me()
    }
    fn TopLevelContainer(&self) -> Result<VARIANT_BOOL> {
        Ok(VARIANT_TRUE)
    }
    fn Type(&self) -> Result<BSTR> {
        Ok(BSTR::from("View"))
    }
    fn Left(&self) -> Result<i32> {
        Ok(0)
    }
    fn SetLeft(&self, _: i32) -> Result<()> {
        no()
    }
    fn Top(&self) -> Result<i32> {
        Ok(0)
    }
    fn SetTop(&self, _: i32) -> Result<()> {
        no()
    }
    fn Width(&self) -> Result<i32> {
        Ok(0)
    }
    fn SetWidth(&self, _: i32) -> Result<()> {
        no()
    }
    fn Height(&self) -> Result<i32> {
        Ok(0)
    }
    fn SetHeight(&self, _: i32) -> Result<()> {
        no()
    }
    fn LocationName(&self) -> Result<BSTR> {
        Ok(BSTR::new())
    }
    fn LocationURL(&self) -> Result<BSTR> {
        Ok(BSTR::new())
    }
    fn Busy(&self) -> Result<VARIANT_BOOL> {
        Ok(VARIANT_FALSE)
    }
}

impl IWebBrowserApp_Impl for Stand_Impl {
    fn Quit(&self) -> Result<()> {
        // Closing the window is the user's to do, not another program's.
        no()
    }
    fn ClientToWindow(&self, _: *mut i32, _: *mut i32) -> Result<()> {
        Ok(())
    }
    fn PutProperty(&self, _: &BSTR, _: &VARIANT) -> Result<()> {
        no()
    }
    fn GetProperty(&self, _: &BSTR) -> Result<VARIANT> {
        no()
    }
    fn Name(&self) -> Result<BSTR> {
        Ok(BSTR::from("View"))
    }
    fn HWND(&self) -> Result<SHANDLE_PTR> {
        Ok(SHANDLE_PTR(self.hwnd.0 as isize))
    }
    fn FullName(&self) -> Result<BSTR> {
        Ok(BSTR::from(std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()))
    }
    fn Path(&self) -> Result<BSTR> {
        self.FullName()
    }
    fn Visible(&self) -> Result<VARIANT_BOOL> {
        Ok(VARIANT_TRUE)
    }
    fn SetVisible(&self, _: VARIANT_BOOL) -> Result<()> {
        no()
    }
    fn StatusBar(&self) -> Result<VARIANT_BOOL> {
        Ok(VARIANT_FALSE)
    }
    fn SetStatusBar(&self, _: VARIANT_BOOL) -> Result<()> {
        no()
    }
    fn StatusText(&self) -> Result<BSTR> {
        Ok(BSTR::new())
    }
    fn SetStatusText(&self, _: &BSTR) -> Result<()> {
        no()
    }
    fn ToolBar(&self) -> Result<i32> {
        Ok(0)
    }
    fn SetToolBar(&self, _: i32) -> Result<()> {
        no()
    }
    fn MenuBar(&self) -> Result<VARIANT_BOOL> {
        Ok(VARIANT_FALSE)
    }
    fn SetMenuBar(&self, _: VARIANT_BOOL) -> Result<()> {
        no()
    }
    fn FullScreen(&self) -> Result<VARIANT_BOOL> {
        Ok(VARIANT_FALSE)
    }
    fn SetFullScreen(&self, _: VARIANT_BOOL) -> Result<()> {
        no()
    }
}

impl IServiceProvider_Impl for Stand_Impl {
    /// Whatever the service, the answer is this object if it's the kind asked for. Windows
    /// asks for the folder's view this way; being told there's no browser around it is what
    /// sends it straight to the view.
    fn QueryService(&self, _: *const GUID, riid: *const GUID, ppv: *mut *mut core::ffi::c_void) -> Result<()> {
        if riid.is_null() || ppv.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *ppv = std::ptr::null_mut();
            self.to_interface::<IWebBrowserApp>().query(riid, ppv).ok()
        }
    }
}

impl IOleWindow_Impl for Stand_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        Ok(self.hwnd)
    }
    fn ContextSensitiveHelp(&self, _: BOOL) -> Result<()> {
        no()
    }
}

impl IShellView_Impl for Stand_Impl {
    fn TranslateAccelerator(&self, _: *const MSG) -> HRESULT {
        S_FALSE
    }
    fn EnableModeless(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
    fn UIActivate(&self, _: u32) -> Result<()> {
        Ok(())
    }
    fn Refresh(&self) -> Result<()> {
        Ok(())
    }
    fn CreateViewWindow(&self, _: Ref<IShellView>, _: *const FOLDERSETTINGS, _: Ref<IShellBrowser>, _: *const RECT) -> Result<HWND> {
        no()
    }
    fn DestroyViewWindow(&self) -> Result<()> {
        Ok(())
    }
    fn GetCurrentInfo(&self) -> Result<FOLDERSETTINGS> {
        Ok(FOLDERSETTINGS::default())
    }
    fn AddPropertySheetPages(&self, _: u32, _: LPFNSVADDPROPSHEETPAGE, _: LPARAM) -> Result<()> {
        no()
    }
    fn SaveViewState(&self) -> Result<()> {
        Ok(())
    }
    /// The one that matters: a file in the folder showing, to pick out.
    fn SelectItem(&self, item: *const ITEMIDLIST, flags: u32) -> Result<()> {
        if item.is_null() || flags & (SELECT | ENSURE_VISIBLE | FOCUSED) == 0 {
            return Ok(());
        }
        let folder = self.folder.borrow();
        if folder.is_empty() {
            return Ok(());
        }
        unsafe {
            let whole = ILCombine(Some(folder.as_ptr() as *const ITEMIDLIST), Some(item));
            if whole.is_null() {
                return Err(E_OUTOFMEMORY.into());
            }
            let mut buf = vec![0u16; 32768];
            let named = SHGetPathFromIDListEx(whole, &mut buf, GPFIDL_DEFAULT).as_bool();
            CoTaskMemFree(Some(whole as *const _));
            if named {
                let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                let path = Box::into_raw(Box::new(PathBuf::from(String::from_utf16_lossy(&buf[..end]))));
                if PostMessageW(Some(self.hwnd), self.message, WPARAM(flags as usize), LPARAM(path as isize)).is_err() {
                    drop(Box::from_raw(path));
                }
            }
        }
        Ok(())
    }
    fn GetItemObject(&self, _: &_SVGIO, _: *const GUID, ppv: *mut *mut core::ffi::c_void) -> Result<()> {
        if !ppv.is_null() {
            unsafe { *ppv = std::ptr::null_mut() };
        }
        Err(E_NOINTERFACE.into())
    }
}

/// A window's place on Windows' list of folder windows. Dropping it takes the window off.
pub struct Registration {
    windows: IShellWindows,
    hwnd: HWND,
    /// The window's entries on the list: one for each name its folder has.
    cookies: Vec<i32>,
    /// The folder's plain name, which the stand-in reads.
    folder: Rc<RefCell<Vec<u8>>>,
    dir: PathBuf,
    stand: IDispatch,
}

/// Put a window on the list, as showing `dir`. A file to pick out arrives as `message`, with
/// `SelectItem`'s flags and a boxed `PathBuf` the window must take. COM must be up on this
/// thread, which has to be the window's.
pub fn register(hwnd: HWND, message: u32, dir: &Path) -> Option<Registration> {
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).ok()?;
        let folder = Rc::new(RefCell::new(Vec::new()));
        let stand: IWebBrowserApp = Stand { hwnd, message, folder: folder.clone() }.into();
        let mut out = Registration { windows, hwnd, cookies: Vec::new(), folder, dir: PathBuf::new(), stand: stand.cast().ok()? };
        out.navigate(dir);
        (!out.cookies.is_empty()).then_some(out)
    }
}

impl Registration {
    /// The window shows another folder now.
    pub fn navigate(&mut self, dir: &Path) {
        if dir == self.dir {
            return;
        }
        let names = names(dir);
        unsafe {
            let nowhere = VARIANT::default();
            for (i, name) in names.iter().enumerate() {
                let Ok(mut place) = InitVariantFromBuffer(name.as_ptr() as *const _, name.len() as u32) else { break };
                if i == self.cookies.len() {
                    // A program waiting for the folder to open looks when a window joins the
                    // list, not after, so the entry has to say where it is as it joins:
                    // "a window for this folder is on its way on this thread", which joining
                    // then completes. File Explorer's own windows are this class, and it's
                    // the one asked for.
                    let coming = self.windows.RegisterPending(GetCurrentThreadId() as i32, &place, &nowhere, SWC_BROWSER).unwrap_or(0);
                    let joined = self.windows.Register(&self.stand, self.hwnd.0 as isize as i32, SWC_BROWSER);
                    if coming != 0 && joined.as_ref().ok() != Some(&coming) {
                        let _ = self.windows.Revoke(coming);
                    }
                    match joined {
                        Ok(cookie) => self.cookies.push(cookie),
                        Err(_) => {
                            let _ = VariantClear(&mut place);
                            break;
                        }
                    }
                }
                let _ = self.windows.OnNavigate(self.cookies[i], &place);
                let _ = VariantClear(&mut place);
            }
            while self.cookies.len() > names.len() {
                let _ = self.windows.Revoke(self.cookies.pop().unwrap_or(0));
            }
        }
        *self.folder.borrow_mut() = names.into_iter().next().unwrap_or_default();
        self.dir = dir.to_path_buf();
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        for &cookie in &self.cookies {
            unsafe {
                let _ = self.windows.Revoke(cookie);
            }
        }
    }
}
