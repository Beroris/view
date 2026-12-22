//! How work is going, on the window's button in the taskbar.

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::{ITaskbarList3, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL, TaskbarList};

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Going {
    #[default]
    Nothing,
    /// There's no telling how far along it is.
    Some,
    /// This many hundredths.
    Along(u8),
}

#[derive(Default)]
pub struct Button {
    list: Option<ITaskbarList3>,
    told: Going,
}

impl Button {
    /// Only says so to Windows when it's changed.
    pub fn show(&mut self, hwnd: HWND, going: Going) {
        if going == self.told {
            return;
        }
        if self.list.is_none() {
            self.list = unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER) }.ok().filter(|l: &ITaskbarList3| unsafe { l.HrInit() }.is_ok());
        }
        let Some(list) = &self.list else { return };
        self.told = going;
        unsafe {
            let told = match going {
                Going::Nothing => list.SetProgressState(hwnd, TBPF_NOPROGRESS),
                Going::Some => list.SetProgressState(hwnd, TBPF_INDETERMINATE),
                Going::Along(n) => list.SetProgressState(hwnd, TBPF_NORMAL).and_then(|_| list.SetProgressValue(hwnd, n as u64, 100)),
            };
            crate::util::trace(&format!("files: taskbar {going:?}{}", if told.is_ok() { "" } else { ", refused" }));
        }
    }
}
