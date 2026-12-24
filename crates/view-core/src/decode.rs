//! The decoders built into View, all pure Rust: GIF, WebP, PNG (with APNG), HEIC and AVIF.
//! Everything else goes through the platform's codecs, which are faster at JPEG and know the
//! system's extras.
//!
//! These cover what platform codecs do badly or not at all: animation (GIF, animated WebP,
//! APNG), WebP on a system without a WebP codec, and HEIC and AVIF, which Windows only opens
//! with codecs from the Microsoft Store.

use crate::formats::Format;
use crate::orient::Orient;
use crate::picture::{Bitmap, Details, Frame, Picture, downscale, fit_within, rgba_to_pbgra};
use image::codecs::gif::GifDecoder;
use image::codecs::png::PngDecoder;
use image::codecs::webp::WebPDecoder;
use image::{AnimationDecoder, ColorType, ExtendedColorType, ImageDecoder};
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};

/// Limits for one decode.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Fit a still inside this many pixels across and down, 0 for no limit.
    pub max_width: u32,
    pub max_height: u32,
    /// The most pixels a still may keep, whatever its size.
    pub max_pixels: u64,
    /// The most bytes all of an animation's frames may take before it plays by streaming.
    pub animation_bytes: usize,
    /// How many times the wanted pixels a HEIC or AVIF may have and still be kept whole: one
    /// only a little over is quicker left alone, and then needs no second decode to zoom in.
    /// 1 always shrinks to fit.
    pub slack: f64,
    /// For a decode nobody is likely to wait for soon, such as a photo a few away: a HEIC then uses only a
    /// couple of cores, and leaves the rest to the one on screen.
    pub background: bool,
    /// For a thumbnail: the small copy a phone puts in its HEICs will do, when it's big enough.
    pub thumbnail: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_width: 0, max_height: 0, max_pixels: 256_000_000, animation_bytes: 256 << 20, slack: 1.0, background: false, thumbnail: false }
    }
}

/// The most pixels a HEIC or AVIF may have: 16384 × 16384, a gigabyte once decoded.
const HEIF_MAX_PIXELS: u64 = 1 << 28;

/// Whether View decodes this file itself, rather than the platform's codecs. `head` is at least
/// the first few kilobytes; the whole file is better for APNG, whose marker can come late.
pub fn handles(format: Format, data: &[u8], platform_has_webp: bool) -> bool {
    match format {
        Format::Gif => true,
        Format::WebP => !platform_has_webp || crate::formats::is_animated_webp(data),
        Format::Png => crate::formats::is_apng(data),
        // An iPhone photo is a grid of small tiles, decoded here on every core at once: several
        // times quicker than Windows' codec, and there whether or not that is installed.
        Format::Heif => true,
        // AVIF is one big picture, which the platform's codec is quicker at when it has one.
        // [`decode`] opens it when it hasn't.
        _ => false,
    }
}

pub type Result<T> = std::result::Result<T, String>;

/// Decode a whole file. Animations come back with every frame unless they'd take more than
/// `limits.animation_bytes`; then only the first frame is kept and `Picture::streams` is set, and
/// the caller plays it with [`stream`].
pub fn decode(data: &[u8], format: Format, limits: Limits, cancel: &AtomicBool) -> Result<Picture> {
    match format {
        Format::Gif => {
            let d = GifDecoder::new(Cursor::new(data)).map_err(err)?;
            let (w, h) = d.dimensions();
            let mut p = frames(d.into_frames(), w, h, gif_frames(data), limits, cancel)?;
            p.loops = gif_loops(data);
            p.details.format = Some(Format::Gif);
            p.details.bits_per_channel = Some(8);
            p.details.channels = Some("Indexed".into());
            Ok(p)
        }
        Format::WebP => {
            let mut d = WebPDecoder::new(Cursor::new(data)).map_err(err)?;
            let icc = d.icc_profile().ok().flatten();
            let orient = orient_of(&mut d);
            let (w, h) = d.dimensions();
            let alpha = d.color_type().has_alpha();
            let mut p = if d.has_animation() {
                let mut p = frames(d.into_frames(), w, h, webp_frames(data), limits, cancel)?;
                p.loops = webp_loops(data);
                p
            } else {
                still(d, limits, cancel)?
            };
            p.orient = orient;
            p.details.format = Some(Format::WebP);
            p.details.bits_per_channel = Some(8);
            p.details.channels = Some(if alpha { "RGBA" } else { "RGB" }.into());
            describe_icc(&mut p, icc);
            Ok(p)
        }
        Format::Png => {
            let mut d = PngDecoder::new(Cursor::new(data)).map_err(err)?;
            let icc = d.icc_profile().ok().flatten();
            let orient = orient_of(&mut d);
            let (w, h) = d.dimensions();
            let (bits, channels) = describe_colour(d.original_color_type());
            let mut p = if d.is_apng().unwrap_or(false) {
                let mut p = frames(d.apng().map_err(err)?.into_frames(), w, h, apng_frames(data), limits, cancel)?;
                p.loops = apng_loops(data);
                p
            } else {
                still(d, limits, cancel)?
            };
            p.orient = orient;
            p.details.format = Some(Format::Png);
            p.details.bits_per_channel = bits;
            p.details.channels = channels;
            describe_icc(&mut p, icc);
            Ok(p)
        }
        Format::Heif | Format::Avif => heif(data, format, limits, cancel),
        other => Err(format!("{} isn't decoded by View itself", other.name())),
    }
}

/// A HEIC or AVIF still: the file's main picture, already turned and cropped as the file asks,
/// so it needs no orientation of its own. Its colours are as stored; the profile goes along for
/// the platform to apply.
fn heif(data: &[u8], format: Format, limits: Limits, cancel: &AtomicBool) -> Result<Picture> {
    let info = heifer::read_info(data).map_err(heif_err)?;
    let (w, h) = (info.width, info.height);
    if w == 0 || h == 0 {
        return Err("The image has no pixels.".into());
    }
    if (w as u64) * (h as u64) > HEIF_MAX_PIXELS {
        return Err(format!("The image is too large to open ({w} × {h})."));
    }
    let icc = heifer::read_metadata(data).ok().and_then(|m| m.icc_profile);
    let options = heifer::Options::new().with_max_threads(if limits.background { 2 } else { 0 });
    let (tw, th) = fit_within(w, h, limits.max_width, limits.max_height, limits.max_pixels);
    let allowed = tw as f64 * th as f64 * limits.slack.max(1.0);
    let shrink = (tw, th) != (w, h) && w as f64 * h as f64 > allowed;
    // Shrunk, a phone's grid of tiles is decoded tile by tile straight into the smaller
    // picture, never the whole photo, which at 48 megapixels takes 192 MB. Its colours stay as
    // stored either way, for the platform to manage with the profile. Anything else heifer
    // would decode whole anyway and then shrink without premultiplying, so that is left to
    // View's own shrinking, below.
    // Its buffers take about 24 bytes for each pixel it makes, against 4 for each of the photo's
    // own when decoded whole, so it only saves memory when shrinking more than about six times.
    // Only HEVC grids (HEIC) go tile by tile; heifer decodes an AVIF grid whole regardless.
    let avif = ftyp_brands(data).any(|b| b == b"avif" || b == b"avis");
    let tiled = shrink && &info.item_type.0 == b"grid" && !info.has_alpha && !avif && (w as u64 * h as u64) > 6 * (tw as u64 * th as u64);
    let small = if limits.thumbnail && shrink && !info.has_alpha { heif_small(data, (w, h), (tw, th)) } else { None };
    let image = if let Some(small) = small {
        small
    } else if tiled {
        heifer::decode_preview_rgba8(data, &heifer::PreviewOptions::new(tw, th).with_decode_options(options).with_to_srgb(false))
            .map_err(heif_err)?
    } else {
        heifer::decode_rgba8(data, &options).map_err(heif_err)?
    };
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    let (iw, ih) = (image.width, image.height);
    let (w, h) = if shrink { (w, h) } else { (iw, ih) };
    let mut pixels = image.data;
    rgba_to_pbgra(&mut pixels);
    let mut bitmap = Bitmap { width: iw, height: ih, data: pixels };
    let has_alpha = image.has_alpha && bitmap.has_alpha();
    if shrink && (iw > tw || ih > th) {
        // Whole, or (rarely) a tiled preview that came out a pixel or so over.
        bitmap = downscale(&bitmap, tw, th).ok_or("Not enough memory to open this image.")?;
    }
    // The picture inside says what it is more surely than the file's brand does.
    let format = match &info.item_type.0 {
        b"av01" => Format::Avif,
        b"hvc1" | b"hev1" => Format::Heif,
        _ => format,
    };
    let mut p = Picture {
        width: w,
        height: h,
        frames: vec![Frame { bitmap, delay_ms: 0 }],
        loops: 0,
        orient: Orient::IDENTITY,
        has_alpha,
        details: Details {
            format: Some(format),
            bits_per_channel: Some(info.bit_depth as u32),
            channels: Some(if image.has_alpha { "RGBA" } else { "RGB" }.into()),
            frame_count: 1,
            ..Details::default()
        },
        icc: None,
        streams: false,
    };
    describe_icc(&mut p, icc);
    Ok(p)
}

/// The small copy of a photo that's in the file beside it, for a thumbnail of about `want`: a
/// phone's is 320 pixels across, one small picture to decode instead of dozens of tiles. Only
/// one that shows the whole photo (`full` is its size), the same way up, and isn't much
/// smaller than what's wanted.
fn heif_small(data: &[u8], full: (u32, u32), want: (u32, u32)) -> Option<heifer::Image<u8>> {
    use heifer::heifer_isobmff::{HeifFile, ItemId, boxes::Property};
    let file = HeifFile::parse(data).ok()?;
    // How a picture is turned is said for each picture in the file separately. A copy whose
    // turns aren't those of the photo itself can't be trusted to be the right way up.
    // One that's cropped by the file isn't tried: the copy may show what was cropped away.
    let turns = |id: ItemId| -> Option<Vec<(bool, u8)>> {
        let mut turns = Vec::new();
        for p in file.item_properties(id).ok()? {
            match p {
                Property::Rotation(quarter) => turns.push((false, *quarter)),
                Property::Mirror(across) => turns.push((true, *across as u8)),
                Property::CleanAperture { .. } => return None,
                _ => {}
            }
        }
        Some(turns)
    };
    let copies = file.referencing_items(file.primary_id, b"thmb");
    // The one `decode_thumbnail` would pick is the smallest, so only a file with one is sure.
    let &[copy] = copies.as_slice() else { return None };
    if turns(copy)? != turns(file.primary_id)? {
        return None;
    }
    let (cw, ch) = file.image_size(copy).ok()??;
    if cw.max(ch) > 1024 || cw.max(ch) * 4 < want.0.max(want.1) * 3 {
        return None;
    }
    let image = heifer::decode_thumbnail(data).ok()??;
    // The same shape, to within a pixel or two of rounding.
    let (iw, ih) = (image.width as f64, image.height as f64);
    let off = (iw * full.1 as f64 / full.0 as f64 - ih).abs();
    (off <= 2.0).then(|| heifer::Image {
        width: image.width,
        height: image.height,
        bit_depth: 8,
        has_alpha: image.has_alpha,
        data: image.to_rgba8(),
    })
}

fn heif_err(e: heifer::Error) -> String {
    match e {
        heifer::Error::Unsupported(what) => format!("This kind of image isn't supported: {what}"),
        other => format!("The file is damaged or incomplete: {other}"),
    }
}

/// Play an animation that's too big to keep in memory: decode its frames one by one, again and
/// again, handing each to `sink` until it returns `false`. Each frame is the full canvas.
pub fn stream(data: &[u8], format: Format, mut sink: impl FnMut(Frame) -> bool) -> Result<()> {
    loop {
        let it = match format {
            Format::Gif => GifDecoder::new(Cursor::new(data)).map_err(err)?.into_frames(),
            Format::WebP => WebPDecoder::new(Cursor::new(data)).map_err(err)?.into_frames(),
            Format::Png => PngDecoder::new(Cursor::new(data)).map_err(err)?.apng().map_err(err)?.into_frames(),
            _ => return Err("not an animation".into()),
        };
        let mut any = false;
        for frame in it {
            let frame = frame.map_err(err)?;
            any = true;
            if !sink(to_frame(frame)) {
                return Ok(());
            }
        }
        if !any {
            return Err("the animation has no frames".into());
        }
    }
}

/// A PNG's pixels, premultiplied BGRA: for pages a platform renders to PNG, such as PDFs.
pub fn png_bitmap(data: &[u8]) -> Result<Bitmap> {
    let d = PngDecoder::new(Cursor::new(data)).map_err(err)?;
    let (w, h) = d.dimensions();
    let color = d.color_type();
    let mut buf = vec![0u8; d.total_bytes() as usize];
    d.read_image(&mut buf).map_err(err)?;
    Ok(Bitmap { width: w, height: h, data: to_pbgra(buf, color, w, h)? })
}

fn err(e: image::ImageError) -> String {
    match e {
        image::ImageError::Limits(_) => "The image is too large to open.".into(),
        image::ImageError::Unsupported(u) => format!("This kind of image isn't supported: {u}"),
        other => format!("The file is damaged or incomplete: {other}"),
    }
}

fn orient_of(d: &mut impl ImageDecoder) -> Orient {
    d.orientation().map(|o| Orient::from_exif(o.to_exif() as u32)).unwrap_or_default()
}

fn describe_colour(c: ExtendedColorType) -> (Option<u32>, Option<String>) {
    use ExtendedColorType as E;
    let (bits, ch) = match c {
        E::L1 | E::La1 => (1, "Greyscale"),
        E::L2 | E::La2 => (2, "Greyscale"),
        E::L4 | E::La4 => (4, "Greyscale"),
        E::L8 => (8, "Greyscale"),
        E::La8 => (8, "Greyscale with alpha"),
        E::L16 => (16, "Greyscale"),
        E::La16 => (16, "Greyscale with alpha"),
        E::Rgb1 | E::Rgb2 | E::Rgb4 => (4, "Indexed"),
        E::Rgba1 | E::Rgba2 | E::Rgba4 => (4, "Indexed"),
        E::Rgb8 => (8, "RGB"),
        E::Rgba8 => (8, "RGBA"),
        E::Rgb16 => (16, "RGB"),
        E::Rgba16 => (16, "RGBA"),
        _ => return (None, None),
    };
    (Some(bits), Some(ch.to_string()))
}

fn describe_icc(p: &mut Picture, icc: Option<Vec<u8>>) {
    if let Some(icc) = icc {
        p.details.colour_space = crate::icc::description(&icc).or_else(|| Some("Embedded profile".into()));
        p.icc = Some(icc);
    }
}

/// Decode a still to RGBA, then premultiply and shrink it as the limits ask.
fn still(d: impl ImageDecoder, limits: Limits, cancel: &AtomicBool) -> Result<Picture> {
    let (w, h) = d.dimensions();
    let total = d.total_bytes();
    // These decoders can't decode smaller, so the whole image has to fit first.
    if (w as u64) * (h as u64) > limits.max_pixels.saturating_mul(4).max(1) {
        return Err(format!("The image is too large to open ({w} × {h})."));
    }
    let color = d.color_type();
    let mut buf = Vec::new();
    buf.try_reserve_exact(total as usize).map_err(|_| "Not enough memory to open this image.".to_string())?;
    buf.resize(total as usize, 0);
    d.read_image(&mut buf).map_err(err)?;
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    let mut bitmap = Bitmap { width: w, height: h, data: to_pbgra(buf, color, w, h)? };
    let has_alpha = color.has_alpha() && bitmap.has_alpha();
    let (tw, th) = fit_within(w, h, limits.max_width, limits.max_height, limits.max_pixels);
    if (tw, th) != (w, h) {
        bitmap = downscale(&bitmap, tw, th).ok_or("Not enough memory to open this image.")?;
    }
    Ok(Picture {
        width: w,
        height: h,
        frames: vec![Frame { bitmap, delay_ms: 0 }],
        loops: 0,
        orient: Orient::IDENTITY,
        has_alpha,
        details: Details { frame_count: 1, ..Details::default() },
        icc: None,
        streams: false,
    })
}

/// Decoded pixels in whatever layout the file had, as premultiplied BGRA. The common layouts,
/// RGB and RGBA at 8 bits, each take one pass over the pixels.
fn to_pbgra(buf: Vec<u8>, color: ColorType, w: u32, h: u32) -> Result<Vec<u8>> {
    if color == ColorType::Rgb8 {
        return Ok(crate::picture::rgb_to_bgra(&buf));
    }
    let mut rgba = to_rgba8(buf, color, w, h)?;
    rgba_to_pbgra(&mut rgba);
    Ok(rgba)
}

fn to_rgba8(buf: Vec<u8>, color: ColorType, w: u32, h: u32) -> Result<Vec<u8>> {
    let n = w as usize * h as usize;
    let out = match color {
        ColorType::Rgba8 => buf,
        ColorType::Rgb8 => {
            let mut out = Vec::with_capacity(n * 4);
            for p in buf.chunks_exact(3) {
                out.extend_from_slice(&[p[0], p[1], p[2], 255]);
            }
            out
        }
        ColorType::L8 => buf.iter().flat_map(|&l| [l, l, l, 255]).collect(),
        ColorType::La8 => buf.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        ColorType::Rgba16 | ColorType::Rgb16 | ColorType::L16 | ColorType::La16 => {
            // 16 bits a channel, native endian. Keep the top byte, rounded.
            let ch = color.channel_count() as usize;
            let v: Vec<u8> = buf
                .chunks_exact(2)
                .map(|b| {
                    let x = u16::from_ne_bytes([b[0], b[1]]) as u32;
                    ((x * 255 + 32767) / 65535) as u8
                })
                .collect();
            match ch {
                4 => v,
                3 => v.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
                2 => v.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
                _ => v.iter().flat_map(|&l| [l, l, l, 255]).collect(),
            }
        }
        other => return Err(format!("Unusual pixel layout {other:?} isn't supported.")),
    };
    Ok(out)
}

fn to_frame(f: image::Frame) -> Frame {
    let (num, den) = f.delay().numer_denom_ms();
    let delay = if den == 0 { 0 } else { num / den };
    let buf = f.into_buffer();
    let (w, h) = buf.dimensions();
    let mut data = buf.into_raw();
    rgba_to_pbgra(&mut data);
    Frame { bitmap: Bitmap { width: w, height: h, data }, delay_ms: animation_delay(delay) }
}

/// Browsers show frames that ask for under 20 ms at 100 ms, because such files were made for
/// old viewers that ignored small delays. Doing the same plays them at the intended speed.
pub fn animation_delay(ms: u32) -> u32 {
    if ms < 20 { 100 } else { ms }
}

/// An animation's frames, all of them, or only the first if they'd take more than
/// `limits.animation_bytes` together. `expected` is the frame count the file's own structure
/// gives: when that already says it won't fit, only the first frame is decoded, so a big
/// animation shows at once instead of after every frame has been decoded just to be counted.
fn frames(it: image::Frames<'_>, w: u32, h: u32, expected: Option<u32>, limits: Limits, cancel: &AtomicBool) -> Result<Picture> {
    let mut frames: Vec<Frame> = Vec::new();
    let mut bytes = 0usize;
    let mut streams = false;
    let mut count = 0u32;
    let canvas = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    let too_big = expected.filter(|&n| n > 1 && (n as usize).saturating_mul(canvas) > limits.animation_bytes);
    if let Some(n) = too_big {
        let mut it = it;
        let first = match it.next() {
            Some(Ok(f)) => to_frame(f),
            Some(Err(e)) => return Err(err(e)),
            None => return Err("The image has no frames.".into()),
        };
        let has_alpha = first.bitmap.has_alpha();
        return Ok(Picture {
            width: w,
            height: h,
            frames: vec![first],
            loops: 0,
            orient: Orient::IDENTITY,
            has_alpha,
            details: Details { frame_count: n, ..Details::default() },
            icc: None,
            streams: true,
        });
    }
    for frame in it {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let frame = match frame {
            Ok(f) => f,
            // A broken frame late in a file: show what came before it, like browsers do.
            Err(e) if !frames.is_empty() => {
                let _ = e;
                break;
            }
            Err(e) => return Err(err(e)),
        };
        count += 1;
        if streams {
            continue; // only counting
        }
        let frame = to_frame(frame);
        bytes += frame.bitmap.bytes();
        if bytes > limits.animation_bytes && !frames.is_empty() {
            frames.truncate(1);
            streams = true;
            continue;
        }
        frames.push(frame);
    }
    if frames.is_empty() {
        return Err("The image has no frames.".into());
    }
    let has_alpha = frames.iter().any(|f| f.bitmap.has_alpha());
    Ok(Picture {
        width: w,
        height: h,
        frames,
        loops: 0,
        orient: Orient::IDENTITY,
        has_alpha,
        details: Details { frame_count: count, ..Details::default() },
        icc: None,
        streams,
    })
}

/// A GIF's loop count, from its NETSCAPE2.0 block: 0 is for ever, and no block means once.
pub fn gif_loops(data: &[u8]) -> u32 {
    let sig = b"NETSCAPE2.0";
    match data.windows(sig.len()).position(|w| w == sig) {
        Some(at) if data.len() >= at + 15 && data[at + 11] == 3 && data[at + 12] == 1 => {
            u16::from_le_bytes([data[at + 13], data[at + 14]]) as u32
        }
        Some(_) => 0,
        None => 1,
    }
}

/// How many frames a GIF has, from walking its blocks without decoding any. `None` if the file
/// ends early or doesn't parse; the frames are then counted by decoding them.
pub fn gif_frames(data: &[u8]) -> Option<u32> {
    // Colour table after the header and screen descriptor, if the flags say there is one.
    let table = |flags: u8| if flags & 0x80 != 0 { 3usize << ((flags & 7) + 1) } else { 0 };
    // A run of sub-blocks, each a length byte and that many bytes, ended by a zero length.
    let skip_blocks = |mut at: usize| -> Option<usize> {
        loop {
            let n = *data.get(at)? as usize;
            at += 1 + n;
            if n == 0 {
                return Some(at);
            }
        }
    };
    let mut at = 13 + table(*data.get(10)?);
    let mut count = 0u32;
    loop {
        match *data.get(at)? {
            0x21 => at = skip_blocks(at + 2)?,
            0x2C => {
                count += 1;
                // Image descriptor, its colour table, the LZW code size, then the data.
                at = skip_blocks(at + 10 + table(*data.get(at + 9)?) + 1)?;
            }
            0x3B => return Some(count),
            _ => return None,
        }
    }
}

/// How many frames an animated WebP has: its ANMF chunks.
pub fn webp_frames(data: &[u8]) -> Option<u32> {
    // Only whole chunks inside the RIFF container count, not whatever follows it.
    let riff = u32::from_le_bytes(data.get(4..8)?.try_into().ok()?) as usize;
    let end = data.len().min(riff.saturating_add(8));
    let mut at = 12;
    let mut count = 0;
    while at + 8 <= end {
        let len = u32::from_le_bytes([data[at + 4], data[at + 5], data[at + 6], data[at + 7]]) as usize;
        if at + 8 + len > end {
            break;
        }
        if &data[at..at + 4] == b"ANMF" {
            count += 1;
        }
        at = at.saturating_add(8).saturating_add(len + (len & 1));
    }
    (count > 0).then_some(count)
}

/// A HEIF file's brands, from its ftyp box: the main one and those it's compatible with.
fn ftyp_brands(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let size = data.get(0..4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let ftyp = if data.get(4..8) == Some(b"ftyp") { &data[..size.min(data.len())] } else { &[] };
    ftyp.get(8..12).into_iter().chain(ftyp.get(16..).unwrap_or(&[]).chunks_exact(4))
}

/// How many frames an APNG plays: the total its acTL claims, but no more than it has frame
/// control chunks, since a damaged file can get the total wrong either way and the decoder
/// stops at whichever comes first. `None` if the file ends early.
pub fn apng_frames(data: &[u8]) -> Option<u32> {
    let mut at = 8;
    let mut count = 0;
    let mut claimed = None;
    while at + 8 <= data.len() {
        let len = u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]) as usize;
        match &data[at + 4..at + 8] {
            // A second one is damage the decoder may read differently: let it count instead.
            b"acTL" if claimed.is_some() => return None,
            b"acTL" if at + 12 <= data.len() => claimed = Some(u32::from_be_bytes([data[at + 8], data[at + 9], data[at + 10], data[at + 11]])),
            b"fcTL" => count += 1,
            b"IEND" if len == 0 && at + 12 <= data.len() => return Some(count.min(claimed?)).filter(|&n| n > 0),
            b"IEND" => return None,
            _ => {}
        }
        at = at.saturating_add(12).saturating_add(len);
    }
    None
}

/// An animated WebP's loop count, from its ANIM chunk: 0 is for ever.
pub fn webp_loops(data: &[u8]) -> u32 {
    let mut at = 12;
    while at + 8 <= data.len() {
        let kind = &data[at..at + 4];
        let len = u32::from_le_bytes([data[at + 4], data[at + 5], data[at + 6], data[at + 7]]) as usize;
        if kind == b"ANIM" && at + 14 <= data.len() {
            return u16::from_le_bytes([data[at + 12], data[at + 13]]) as u32;
        }
        at = at.saturating_add(8).saturating_add(len + (len & 1));
    }
    0
}

/// An APNG's play count, from its acTL chunk: 0 is for ever.
pub fn apng_loops(data: &[u8]) -> u32 {
    let mut at = 8;
    while at + 8 <= data.len() {
        let len = u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]) as usize;
        if &data[at + 4..at + 8] == b"acTL" && at + 16 <= data.len() {
            return u32::from_be_bytes([data[at + 12], data[at + 13], data[at + 14], data[at + 15]]);
        }
        at = at.saturating_add(12).saturating_add(len);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::gif::{GifEncoder, Repeat};
    use image::{Delay, Rgba, RgbaImage};

    fn gif(frames: usize, repeat: Option<Repeat>) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut out);
            if let Some(r) = repeat {
                enc.set_repeat(r).unwrap();
            }
            for i in 0..frames {
                let img = RgbaImage::from_pixel(4, 3, Rgba([i as u8 * 40, 0, 0, 255]));
                enc.encode_frame(image::Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(50, 1))).unwrap();
            }
        }
        out
    }

    #[test]
    fn decodes_animated_gif_with_delays_and_loops() {
        let data = gif(3, Some(Repeat::Infinite));
        assert!(crate::formats::gif_has_many_frames(&data));
        let p = decode(&data, Format::Gif, Limits::default(), &AtomicBool::new(false)).unwrap();
        assert_eq!((p.width, p.height), (4, 3));
        assert_eq!(p.frames.len(), 3);
        assert_eq!(p.frames[1].delay_ms, 50);
        assert_eq!(p.loops, 0);
        assert!(!p.has_alpha);
        // BGRA: red ends up in the third byte.
        assert_eq!(&p.frames[1].bitmap.data[0..4], &[0, 0, 40, 255]);
    }

    #[test]
    fn frames_counted_without_decoding() {
        for n in [1, 2, 7] {
            assert_eq!(gif_frames(&gif(n, Some(Repeat::Infinite))), Some(n as u32));
        }
        assert_eq!(gif_frames(b"GIF89a"), None);
        // Too big to keep: only the first frame is decoded, and the count comes from the file.
        let data = gif(5, None);
        let limits = Limits { animation_bytes: 4 * 3 * 4 + 1, ..Limits::default() };
        let p = decode(&data, Format::Gif, limits, &AtomicBool::new(false)).unwrap();
        assert!(p.streams);
        assert_eq!((p.frames.len(), p.details.frame_count), (1, 5));

        // An APNG's frames are counted from its chunks, not from the total it claims.
        let mut apng = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut apng, 4, 3);
            enc.set_color(png::ColorType::Rgba);
            enc.set_animated(3, 0).unwrap();
            let mut w = enc.write_header().unwrap();
            for _ in 0..3 {
                w.write_image_data(&[200; 4 * 3 * 4]).unwrap();
            }
        }
        assert_eq!(apng_frames(&apng), Some(3));
        let at = apng.windows(4).position(|w| w == b"acTL").unwrap();
        apng[at + 4..at + 8].copy_from_slice(&1_000_000u32.to_be_bytes());
        assert_eq!(apng_frames(&apng), Some(3));
        assert_eq!(apng_frames(&apng[..apng.len() - 12]), None);
    }

    #[test]
    fn single_frame_gif_is_a_still() {
        let data = gif(1, None);
        assert!(!crate::formats::gif_has_many_frames(&data));
        let p = decode(&data, Format::Gif, Limits::default(), &AtomicBool::new(false)).unwrap();
        assert_eq!(p.frames.len(), 1);
        assert_eq!(gif_loops(&data), 1);
    }

    #[test]
    fn big_animation_streams() {
        let data = gif(4, Some(Repeat::Infinite));
        let limits = Limits { animation_bytes: 4 * 3 * 4 + 1, ..Limits::default() };
        let p = decode(&data, Format::Gif, limits, &AtomicBool::new(false)).unwrap();
        assert!(p.streams);
        assert_eq!(p.frames.len(), 1);
        assert_eq!(p.details.frame_count, 4);
        let mut seen = 0;
        stream(&data, Format::Gif, |_| {
            seen += 1;
            seen < 10
        })
        .unwrap();
        assert_eq!(seen, 10, "streaming loops round");
    }

    #[test]
    fn png_still_shrinks_to_limits() {
        let img = RgbaImage::from_pixel(64, 32, Rgba([10, 20, 30, 128]));
        let mut png = Vec::new();
        img.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let limits = Limits { max_width: 16, max_height: 16, ..Limits::default() };
        let p = decode(&png, Format::Png, limits, &AtomicBool::new(false)).unwrap();
        assert_eq!((p.width, p.height), (64, 32));
        assert_eq!((p.frames[0].bitmap.width, p.frames[0].bitmap.height), (16, 8));
        assert!(p.has_alpha);
        assert!(!p.is_full());
        assert_eq!(p.bitmap_scale(), 4.0);
    }

    /// A HEIC of one flat colour, as straight RGBA.
    fn heic(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let pixels: Vec<u8> = std::iter::repeat_n(rgba, (w * h) as usize).flatten().collect();
        heifer::encode_rgba8(w, h, &pixels, &heifer::EncodeOptions::new().with_quality(95)).unwrap()
    }

    #[test]
    fn decodes_heic_itself() {
        let data = heic(64, 48, [200, 100, 20, 255]);
        assert_eq!(crate::formats::sniff(&data), Some(Format::Heif));
        assert!(handles(Format::Heif, &data, true));
        let p = decode(&data, Format::Heif, Limits::default(), &AtomicBool::new(false)).unwrap();
        assert_eq!((p.width, p.height), (64, 48));
        assert_eq!(p.details.format, Some(Format::Heif));
        assert_eq!(p.details.bits_per_channel, Some(8));
        assert!(p.is_full() && !p.has_alpha);
        // BGRA, and near enough the colour that went in.
        let px = &p.frames[0].bitmap.data[0..4];
        let near = |a: u8, b: u8| a.abs_diff(b) <= 6;
        assert!(near(px[0], 20) && near(px[1], 100) && near(px[2], 200) && px[3] == 255, "{px:?}");
    }

    #[test]
    fn heic_shrinks_to_limits_unless_nearly_there() {
        let data = heic(64, 32, [10, 20, 30, 255]);
        // Far bigger than asked for, even a thumbnail's worth: decoded whole, then shrunk.
        let small = Limits { max_width: 16, max_height: 16, max_pixels: 16 * 16, ..Limits::default() };
        let p = decode(&data, Format::Heif, small, &AtomicBool::new(false)).unwrap();
        assert_eq!((p.width, p.height), (64, 32));
        assert_eq!((p.frames[0].bitmap.width, p.frames[0].bitmap.height), (16, 8));
        // Only a little bigger than asked for: left whole.
        let close = Limits { max_width: 48, max_height: 48, slack: 2.25, ..Limits::default() };
        let p = decode(&data, Format::Heif, close, &AtomicBool::new(false)).unwrap();
        assert!(p.is_full());
    }

    /// A HEIC with a small copy of itself inside, as a phone's has: that's what a thumbnail is
    /// made from, and nothing else is.
    #[test]
    fn heic_thumbnails_come_from_the_copy_inside() {
        let data = heic(1280, 960, [200, 100, 20, 255]);
        assert!(heif_small(&data, (1280, 960), (320, 240)).is_some());
        // Another shape (the photo was cropped, say), or too small for what's wanted.
        assert!(heif_small(&data, (1280, 1280), (320, 320)).is_none());
        assert!(heif_small(&data, (1280, 960), (900, 675)).is_none());
        let limits = Limits { max_width: 320, max_height: 320, thumbnail: true, ..Limits::default() };
        let p = decode(&data, Format::Heif, limits, &AtomicBool::new(false)).unwrap();
        assert_eq!((p.width, p.height), (1280, 960));
        assert_eq!((p.frames[0].bitmap.width, p.frames[0].bitmap.height), (320, 240));

        // With detail in it, the copy isn't the same to the last bit as the photo shrunk, which
        // tells which of them a decode used.
        let pixels: Vec<u8> = (0..1280u32 * 960).flat_map(|i| [(i * 31 % 251) as u8, (i / 1280 % 256) as u8, (i * 7 % 239) as u8, 255]).collect();
        let data = heifer::encode_rgba8(1280, 960, &pixels, &heifer::EncodeOptions::new().with_quality(95)).unwrap();
        let mut copy = heif_small(&data, (1280, 960), (320, 240)).unwrap().data;
        rgba_to_pbgra(&mut copy);
        let made = |thumbnail| decode(&data, Format::Heif, Limits { thumbnail, ..limits }, &AtomicBool::new(false)).unwrap().frames.remove(0).bitmap.data;
        assert!(made(true) == copy);
        assert!(made(false) != copy);
    }

    #[test]
    fn garbage_fails_politely() {
        let r = decode(b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00mif1heic garbage", Format::Heif, Limits::default(), &AtomicBool::new(false));
        assert!(r.is_err());
        let r = decode(b"GIF89a garbage", Format::Gif, Limits::default(), &AtomicBool::new(false));
        assert!(r.is_err());
        let r = decode(b"\x89PNG\r\n\x1a\nxx", Format::Png, Limits::default(), &AtomicBool::new(false));
        assert!(r.is_err());
    }

    #[test]
    fn tiny_delays_play_at_browser_speed() {
        assert_eq!(animation_delay(0), 100);
        assert_eq!(animation_delay(10), 100);
        assert_eq!(animation_delay(20), 20);
    }
}
