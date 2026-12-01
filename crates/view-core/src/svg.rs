//! SVG files as pictures: read with `usvg` and drawn with `resvg`, at whatever size is asked
//! for, so they stay sharp however far they're zoomed.
//!
//! Words are drawn with the system's fonts, found once, the first time a drawing has any.
//! Pictures held inside the file are shown; ones it only points to are not fetched, since a
//! file from the internet could point at another computer and so tell it who opened it.

use crate::picture::Bitmap;
use resvg::{tiny_skia, usvg};
use std::sync::{Arc, OnceLock};

/// The biggest file read as a drawing.
pub const MAX_BYTES: u64 = 64 << 20;

pub struct Drawing {
    tree: usvg::Tree,
}

fn fonts() -> Arc<usvg::fontdb::Database> {
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut db = usvg::fontdb::Database::new();
            db.load_system_fonts();
            Arc::new(db)
        })
        .clone()
}

impl Drawing {
    pub fn parse(data: &[u8]) -> Result<Drawing, String> {
        let mut options = usvg::Options::default();
        options.image_href_resolver = usvg::ImageHrefResolver { resolve_data: usvg::ImageHrefResolver::default_data_resolver(), resolve_string: Box::new(|_, _| None) };
        if data.windows(5).any(|w| w == b"<text" || w == b":text") {
            options.fontdb = fonts();
        }
        let tree = usvg::Tree::from_data(data, &options).map_err(|e| format!("This SVG can't be drawn: {e}"))?;
        let size = tree.size();
        if !(size.width() > 0.0 && size.height() > 0.0) {
            return Err("This SVG has no size.".into());
        }
        Ok(Drawing { tree })
    }

    /// How big it says it is, in CSS pixels.
    pub fn size(&self) -> (f32, f32) {
        (self.tree.size().width(), self.tree.size().height())
    }

    /// Drawn to fill `width` by `height` pixels, clear wherever it's clear.
    pub fn render(&self, width: u32, height: u32) -> Option<Bitmap> {
        if width == 0 || height == 0 || width as u64 * height as u64 > 1 << 26 {
            return None;
        }
        let mut pixmap = tiny_skia::Pixmap::new(width, height)?;
        let (w, h) = self.size();
        resvg::render(&self.tree, tiny_skia::Transform::from_scale(width as f32 / w, height as f32 / h), &mut pixmap.as_mut());
        // Red and blue change places: the rest of View keeps pictures as BGRA.
        let mut data = pixmap.take();
        for px in data.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        Some(Bitmap { width, height, data })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_at_any_size() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10" viewBox="0 0 20 10"><rect x="10" width="10" height="10" fill="#ff0000"/></svg>"##;
        let d = Drawing::parse(svg).unwrap();
        assert_eq!(d.size(), (20.0, 10.0));
        let b = d.render(200, 100).unwrap();
        assert_eq!((b.width, b.height, b.data.len()), (200, 100, 200 * 100 * 4));
        let at = |x: usize, y: usize| &b.data[(y * 200 + x) * 4..][..4];
        // Clear on the left; red on the right, as blue, green, red, alpha.
        assert_eq!(at(20, 50), [0, 0, 0, 0]);
        assert_eq!(at(180, 50), [0, 0, 255, 255]);
    }

    #[test]
    fn words_and_outside_pictures() {
        // Words need fonts; a picture somewhere else is left out, not fetched.
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="100" height="40"><text x="5" y="30" font-size="24" font-family="sans-serif">Hi</text><image width="10" height="10" xlink:href="\\somewhere\share\a.png"/></svg>"##;
        let d = Drawing::parse(svg).unwrap();
        let b = d.render(100, 40).unwrap();
        assert!(b.data.chunks_exact(4).any(|p| p[3] > 0), "the words drew nothing");
        assert!(Drawing::parse(b"not an svg").is_err());
        assert!(Drawing::parse(br##"<svg xmlns="http://www.w3.org/2000/svg" width="0" height="0"/>"##).is_err());
    }

    #[test]
    fn can_be_drawn_from_another_thread() {
        fn sendable<T: Send + Sync>() {}
        sendable::<Drawing>();
    }
}
