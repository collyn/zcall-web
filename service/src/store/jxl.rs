//! JPEG XL -> JPEG for the history viewer. Zalo serves photos as JPEG XL (`.jxl`), which
//! browsers do not display; the store keeps the original and converts when one is shown.

use jpeg_encoder::{ColorType, Encoder};
use jxl_oxide::JxlImage;

/// Longest side of a converted picture.
pub const MAX_SIDE: usize = 1600;
const QUALITY: u8 = 85;
/// Largest picture decoded (a phone photo is 12-50 MP).
const MAX_PIXELS: usize = 64_000_000;
/// Below this the picture is not worth showing; give up instead of shrinking further.
const MIN_SIDE: usize = 64;

/// A bare JPEG XL codestream (`ff 0a`) or the ISO BMFF container (`JXL ` box).
pub fn is_jxl(b: &[u8]) -> bool {
    b.starts_with(&[0xff, 0x0a]) || b.starts_with(&[0, 0, 0, 0x0c, b'J', b'X', b'L', b' '])
}

/// The picture as JPEG of at most `budget` bytes, scaled down as needed.
pub fn to_jpeg(jxl: &[u8], budget: usize) -> Result<Vec<u8>, String> {
    let image = JxlImage::builder().read(jxl).map_err(|e| format!("jxl: {e}"))?;
    // A forged header can claim any size; refuse before anything is allocated for it.
    let (w, h) = (image.width() as usize, image.height() as usize);
    if w == 0 || h == 0 || w.checked_mul(h).is_none_or(|px| px > MAX_PIXELS) {
        return Err(format!("jxl: {w}x{h} is too large"));
    }
    let render = image.render_frame(0).map_err(|e| format!("jxl: {e}"))?;
    let mut stream = render.stream_no_alpha();
    let (w, h) = (stream.width() as usize, stream.height() as usize);
    let channels = stream.channels() as usize;
    let color = match channels {
        1 => ColorType::Luma,
        3 => ColorType::Rgb,
        n => return Err(format!("jxl: {n} colour channels")),
    };
    let len = w.checked_mul(h).and_then(|n| n.checked_mul(channels)).ok_or("jxl: size overflow")?;
    let mut pixels = vec![0u8; len];
    stream.write_to_buffer(&mut pixels);

    let mut factor = w.max(h).div_ceil(MAX_SIDE).max(1);
    loop {
        let (sw, sh, data) = shrink(&pixels, w, h, channels, factor);
        let mut out = Vec::new();
        let (ew, eh) = (u16::try_from(sw).map_err(|e| e.to_string())?, u16::try_from(sh).map_err(|e| e.to_string())?);
        Encoder::new(&mut out, QUALITY).encode(&data, ew, eh, color).map_err(|e| format!("jpeg: {e}"))?;
        if out.len() <= budget {
            return Ok(out);
        }
        if sw.max(sh) <= MIN_SIDE {
            return Err("picture does not fit the reply".into());
        }
        factor += 1;
    }
}

/// Box filter by an integer factor (1 = unchanged).
fn shrink(px: &[u8], w: usize, h: usize, ch: usize, k: usize) -> (usize, usize, Vec<u8>) {
    if k == 1 {
        return (w, h, px.to_vec());
    }
    let (sw, sh) = (w / k, h / k);
    let mut out = vec![0u8; sw * sh * ch];
    for y in 0..sh {
        for x in 0..sw {
            for c in 0..ch {
                let mut sum = 0u32;
                for dy in 0..k {
                    let row = (y * k + dy) * w;
                    for dx in 0..k {
                        sum += u32::from(px[(row + x * k + dx) * ch + c]);
                    }
                }
                out[(y * sw + x) * ch + c] = u8::try_from(sum / u32::try_from(k * k).unwrap_or(1)).unwrap_or(u8::MAX);
            }
        }
    }
    (sw, sh, out)
}
