//! What's on the clipboard, as a file: a screenshot or a copied picture as a PNG, copied words
//! as a text file.

use crate::wic::Wic;
use std::io::Write;
use std::path::{Path, PathBuf};

/// What was on the clipboard, as it was found there.
pub enum Clip {
    /// A PNG, whole.
    Png(Vec<u8>),
    /// Windows' own kind of picture: a bitmap without the header a file of one starts with.
    Dib(Vec<u8>),
    Text(String),
}

/// A bitmap from the clipboard as a .bmp file would have it: the header a file starts with says
/// how far in the pixels are, past the colours or masks some have before them.
fn as_bmp(dib: &[u8]) -> Option<Vec<u8>> {
    let u32_at = |at: usize| Some(u32::from_le_bytes(dib.get(at..at + 4)?.try_into().ok()?));
    let header = u32_at(0)? as usize;
    if header < 40 || header > dib.len() {
        return None;
    }
    let bits = u16::from_le_bytes(dib.get(14..16)?.try_into().ok()?);
    let (packing, colours) = (u32_at(16)?, u32_at(32)? as usize);
    // Masks come after the shortest header; the longer ones have them inside.
    let masks = match (header, packing) {
        (40, 3) => 12,
        (40, 6) => 16,
        _ => 0,
    };
    let palette = if colours > 0 { colours } else if bits <= 8 { 1 << bits } else { 0 };
    let pixels = header.checked_add(masks)?.checked_add(palette.checked_mul(4)?)?;
    if pixels >= dib.len() {
        return None;
    }
    let mut out = b"BM".to_vec();
    out.extend(((14 + dib.len()) as u32).to_le_bytes());
    out.extend([0; 4]);
    out.extend(((14 + pixels) as u32).to_le_bytes());
    out.extend(dib);
    Some(out)
}

/// Make a file of it in `dir`, under a name nothing there has. COM must be up on this thread.
pub fn save(dir: &Path, clip: Clip) -> Result<PathBuf, String> {
    let (stem, ext, bytes) = match clip {
        Clip::Png(png) if png.starts_with(b"\x89PNG\r\n\x1a\n") => ("Pasted image", "png", png),
        Clip::Png(_) => return Err("That picture can't be read".into()),
        Clip::Dib(dib) => {
            let png = as_bmp(&dib).and_then(|bmp| {
                let wic = Wic::new()?;
                let b = wic.decode_bytes(&bmp, u32::MAX)?;
                wic.encode_png(b.width, b.height, &b.data)
            });
            ("Pasted image", "png", png.ok_or("That picture can't be read")?)
        }
        Clip::Text(text) => ("Pasted text", "txt", text.into_bytes()),
    };
    for _ in 0..20 {
        let path = crate::fileops::unique(dir, stem, ext);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                if let Err(e) = file.write_all(&bytes) {
                    drop(file);
                    let _ = std::fs::remove_file(&path);
                    return Err(format!("Windows wouldn't save it here: {e}"));
                }
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Windows wouldn't make it here: {e}")),
        }
    }
    Err("There's no free name for it here".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_and_words_become_files_and_never_replace_one() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let dir = std::env::temp_dir().join(format!("view pasted {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Two pixels by one, as a screenshot is copied: 32 bits with nothing in the fourth
        // byte, which isn't to be taken for see-through.
        let mut dib = Vec::new();
        dib.extend(40u32.to_le_bytes());
        dib.extend(2i32.to_le_bytes());
        dib.extend(1i32.to_le_bytes());
        dib.extend([1, 0, 32, 0]);
        dib.extend([0; 24]);
        dib.extend([10, 20, 30, 0, 40, 50, 60, 0]);
        let one = save(&dir, Clip::Dib(dib.clone())).unwrap();
        let two = save(&dir, Clip::Dib(dib.clone())).unwrap();
        assert_eq!(one.file_name().unwrap(), "Pasted image.png");
        assert_eq!(two.file_name().unwrap(), "Pasted image (2).png");
        let back = Wic::new().unwrap().decode_bytes(&std::fs::read(&one).unwrap(), 100).unwrap();
        assert_eq!((back.width, back.height, &back.data[..]), (2, 1, &[10, 20, 30, 255, 40, 50, 60, 255][..]));
        // The same with its masks after the header, as some programs copy it.
        let mut masked = dib.clone();
        masked[16] = 3;
        masked.splice(40..40, [0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0, 0]);
        let three = save(&dir, Clip::Dib(masked)).unwrap();
        assert_eq!(Wic::new().unwrap().decode_bytes(&std::fs::read(three).unwrap(), 100).unwrap().data, back.data);
        let text = save(&dir, Clip::Text("été\r\n".into())).unwrap();
        assert_eq!(std::fs::read(text).unwrap(), "été\r\n".as_bytes());
        assert!(save(&dir, Clip::Dib(vec![1, 2, 3])).is_err());
        assert!(save(&dir, Clip::Png(b"no".to_vec())).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
