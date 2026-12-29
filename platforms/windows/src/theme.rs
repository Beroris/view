//! Colours. The same dark-first palette as Orbit and Prism, a light one to match Windows'
//! light mode, and the user's accent colour (Windows' own unless they pick one). The greys are
//! pure: red, green and blue the same, so that nothing tints the photo beside them.

use view_core::settings::{Backdrop, Settings, Theme as Choice};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RegGetValueW};
use windows::core::w;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rgb(pub u8, pub u8, pub u8);

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    /// Behind the image.
    pub backdrop: Rgb,
    /// The window's own background, for the title bar to match.
    pub chrome: Rgb,
    /// Floating panels: the toolbar, the information panel, messages.
    pub panel: Rgb,
    /// How strongly the panel colour tints frosted glass.
    pub glass: f32,
    pub edge: Rgb,
    pub edge_alpha: f32,
    pub text: Rgb,
    pub dim: Rgb,
    pub hover: Rgb,
    pub hover_alpha: f32,
    pub accent: Rgb,
    /// The two checkerboard shades behind transparent images.
    pub checker: (Rgb, Rgb),
}

const FALLBACK_ACCENT: Rgb = Rgb(0x4C, 0x8D, 0xFF);

pub fn palette(s: &Settings) -> Palette {
    let dark = match s.theme {
        Choice::Dark => true,
        Choice::Light => false,
        Choice::System => system_is_dark(),
    };
    let mut p = if dark {
        Palette {
            dark,
            backdrop: Rgb(0x0D, 0x0D, 0x0D),
            chrome: Rgb(0x0D, 0x0D, 0x0D),
            panel: Rgb(0x1D, 0x1D, 0x1D),
            glass: 0.58,
            edge: Rgb(255, 255, 255),
            edge_alpha: 0.10,
            text: Rgb(0xEE, 0xEE, 0xEE),
            dim: Rgb(0xA2, 0xA2, 0xA2),
            hover: Rgb(255, 255, 255),
            hover_alpha: 0.09,
            accent: FALLBACK_ACCENT,
            checker: (Rgb(0x2B, 0x2B, 0x2B), Rgb(0x37, 0x37, 0x37)),
        }
    } else {
        Palette {
            dark,
            backdrop: Rgb(0xF0, 0xF0, 0xF0),
            chrome: Rgb(0xF0, 0xF0, 0xF0),
            panel: Rgb(0xFC, 0xFC, 0xFC),
            glass: 0.66,
            edge: Rgb(0, 0, 0),
            edge_alpha: 0.10,
            text: Rgb(0x19, 0x19, 0x19),
            dim: Rgb(0x62, 0x62, 0x62),
            hover: Rgb(0, 0, 0),
            hover_alpha: 0.06,
            accent: Rgb(0, 95, 184),
            checker: (Rgb(0xFF, 0xFF, 0xFF), Rgb(0xE5, 0xE5, 0xE5)),
        }
    };
    p.accent = s.accent_rgb().map(|(r, g, b)| Rgb(r, g, b)).or_else(|| system_accent(dark)).unwrap_or(p.accent);
    match s.backdrop {
        Backdrop::Theme => {}
        Backdrop::Black => p.backdrop = Rgb(0, 0, 0),
        Backdrop::Grey => p.backdrop = Rgb(0x80, 0x80, 0x80),
        Backdrop::White => p.backdrop = Rgb(255, 255, 255),
    }
    // A checkerboard that suits the backdrop rather than the theme.
    let lum = p.backdrop.0 as u32 + p.backdrop.1 as u32 + p.backdrop.2 as u32;
    p.checker = if lum > 3 * 150 { (Rgb(0xFF, 0xFF, 0xFF), Rgb(0xD9, 0xD9, 0xD9)) } else { (Rgb(0x2B, 0x2B, 0x2B), Rgb(0x3B, 0x3B, 0x3B)) };
    p
}

pub fn system_is_dark() -> bool {
    let mut value = 1u32;
    let mut size = 4u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut _ as *mut _),
            Some(&mut size),
        )
    };
    status.is_ok() && value == 0
}

/// Windows' accent in the shade it uses itself on this background: lighter on dark, deeper on light.
fn system_accent(dark: bool) -> Option<Rgb> {
    let mut bytes = [0u8; 32];
    let mut size = bytes.len() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent"),
            w!("AccentPalette"),
            RRF_RT_REG_BINARY,
            None,
            Some(bytes.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    };
    if status.is_err() || size != 32 {
        return None;
    }
    let i = if dark { 1 } else { 4 };
    Some(Rgb(bytes[i * 4], bytes[i * 4 + 1], bytes[i * 4 + 2]))
}

impl Palette {
    /// Secondary text that sits on glass over a photo: half-way from `dim` to `text`, since
    /// plain `dim` gets lost when the photo behind is dark or busy.
    pub fn soft(&self) -> Rgb {
        let mid = |a: u8, b: u8| ((a as u16 + b as u16) / 2) as u8;
        Rgb(mid(self.dim.0, self.text.0), mid(self.dim.1, self.text.1), mid(self.dim.2, self.text.2))
    }
}

impl Rgb {
    pub fn d2d(self, a: f32) -> windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
        crate::gfx::color(self.0, self.1, self.2, a)
    }

    /// Part-way from one colour to another: 0 is `a`, 1 is `b`.
    pub fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
        Rgb(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
    }

    /// As a COLORREF, for DWM and GDI.
    pub fn colorref(self) -> u32 {
        self.0 as u32 | (self.1 as u32) << 8 | (self.2 as u32) << 16
    }

    /// Text that reads on this colour: near-black on light colours, white on dark ones.
    pub fn ink(self) -> Rgb {
        let lin = |c: u8| {
            let c = c as f32 / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        let l = 0.2126 * lin(self.0) + 0.7152 * lin(self.1) + 0.0722 * lin(self.2);
        // Where black and white text have equal contrast (WCAG): about 0.18.
        if l > 0.18 { Rgb(0x12, 0x12, 0x12) } else { Rgb(255, 255, 255) }
    }
}
