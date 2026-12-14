//! Conversion between Windows device-independent bitmaps (the `CF_DIB` /
//! `CF_DIBV5` clipboard formats: a BITMAPINFOHEADER-family header followed by
//! pixels) and PNG. Pure byte handling, so it is tested on every platform.

use anyhow::{bail, ensure, Context, Result};

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
const BI_ALPHABITFIELDS: u32 = 6;
/// Size of BITMAPINFOHEADER; V4 (108) and V5 (124) headers extend it.
const INFO_HEADER_LEN: usize = 40;
/// Header sizes that carry the color masks themselves (V4 and later).
const MASKS_IN_HEADER_LEN: usize = 56;
/// Decoded image size limit when reading PNG; generous enough for 8K RGBA.
const MAX_DECODED_BYTES: usize = 512 * 1024 * 1024;
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Pixel layout of a parsed DIB.
struct DibLayout {
    width: usize,
    height: usize,
    top_down: bool,
    bit_count: u16,
    /// Red, green, blue, alpha masks for 32-bit pixels; alpha 0 means none.
    masks: [u32; 4],
    pixels_offset: usize,
}

fn u16_at(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

fn u32_at(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(data[offset..offset + 4].try_into().expect("4 bytes"))
}

/// Bytes per DIB row: rows are padded to a multiple of 4 bytes.
fn row_stride(width: usize, bit_count: u16) -> usize {
    (width * bit_count as usize).div_ceil(32) * 4
}

fn parse_layout(dib: &[u8]) -> Result<DibLayout> {
    ensure!(dib.len() >= INFO_HEADER_LEN, "DIB shorter than its header ({} bytes)", dib.len());
    let header_len = u32_at(dib, 0) as usize;
    ensure!(header_len >= INFO_HEADER_LEN && header_len <= dib.len(), "bad DIB header size {header_len}");
    let width = i32::from_le_bytes(dib[4..8].try_into().expect("4 bytes"));
    let height = i32::from_le_bytes(dib[8..12].try_into().expect("4 bytes"));
    let bit_count = u16_at(dib, 14);
    let compression = u32_at(dib, 16);
    let colors_used = u32_at(dib, 32) as usize;
    ensure!(width > 0 && height != 0, "bad DIB size {width}x{height}");

    let mut pixels_offset = header_len;
    let masks = match (bit_count, compression) {
        (24, BI_RGB) => [0; 4],
        (32, BI_RGB) => [0x00ff_0000, 0x0000_ff00, 0x0000_00ff, 0xff00_0000],
        (32, BI_BITFIELDS | BI_ALPHABITFIELDS) if header_len >= MASKS_IN_HEADER_LEN => {
            [u32_at(dib, 40), u32_at(dib, 44), u32_at(dib, 48), u32_at(dib, 52)]
        }
        (32, BI_BITFIELDS | BI_ALPHABITFIELDS) => {
            // BITMAPINFOHEADER: the masks follow the header.
            let count = if compression == BI_ALPHABITFIELDS { 4 } else { 3 };
            ensure!(dib.len() >= header_len + count * 4, "DIB too short for its color masks");
            let mut masks = [0; 4];
            for (i, mask) in masks.iter_mut().take(count).enumerate() {
                *mask = u32_at(dib, header_len + i * 4);
            }
            pixels_offset += count * 4;
            masks
        }
        _ => bail!("unsupported DIB format: {bit_count} bits per pixel, compression {compression}"),
    };
    // 24/32-bit DIBs may still carry an optional color table; it is skipped.
    pixels_offset += colors_used.checked_mul(4).context("bad DIB color count")?;
    Ok(DibLayout {
        width: width as usize,
        height: height.unsigned_abs() as usize,
        top_down: height < 0,
        bit_count,
        masks,
        pixels_offset,
    })
}

/// Scales the bits of `pixel` selected by `mask` to 0..=255.
fn channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let value = (pixel & mask) >> mask.trailing_zeros();
    let max = mask >> mask.trailing_zeros();
    ((value as u64 * 255 + max as u64 / 2) / max as u64) as u8
}

/// Decodes the DIB's pixels to RGBA rows, top row first.
fn to_rgba(dib: &[u8], layout: &DibLayout) -> Result<Vec<u8>> {
    let stride = row_stride(layout.width, layout.bit_count);
    let needed = stride.checked_mul(layout.height).and_then(|n| n.checked_add(layout.pixels_offset));
    ensure!(needed.is_some_and(|n| n <= dib.len()), "DIB pixel data truncated");
    let mut rgba = Vec::with_capacity(layout.width * layout.height * 4);
    for y in 0..layout.height {
        let source_row = if layout.top_down { y } else { layout.height - 1 - y };
        let row = &dib[layout.pixels_offset + source_row * stride..][..stride];
        if layout.bit_count == 24 {
            for bgr in row.as_chunks::<3>().0.iter().take(layout.width) {
                rgba.extend_from_slice(&[bgr[2], bgr[1], bgr[0], 255]);
            }
        } else {
            for px in row.as_chunks::<4>().0.iter().take(layout.width) {
                let p = u32::from_le_bytes(*px);
                let [r, g, b, a] = layout.masks.map(|mask| channel(p, mask));
                let a = if layout.masks[3] == 0 { 255 } else { a };
                rgba.extend_from_slice(&[r, g, b, a]);
            }
        }
    }
    // Many programs leave the alpha byte of 32-bit DIBs at 0 and mean opaque.
    if rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 0) {
        rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|px| px[3] = 255);
    }
    Ok(rgba)
}

/// Encodes RGBA pixels as PNG; drops the alpha channel when fully opaque.
fn encode_png(width: usize, height: usize, rgba: &[u8]) -> Result<Vec<u8>> {
    let opaque = rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 255);
    let (color, data) = if opaque {
        let rgb: Vec<u8> = rgba.as_chunks::<4>().0.iter().flat_map(|px| [px[0], px[1], px[2]]).collect();
        (png::ColorType::Rgb, rgb)
    } else {
        (png::ColorType::Rgba, rgba.to_vec())
    };
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, u32::try_from(width)?, u32::try_from(height)?);
    encoder.set_color(color);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&data)?;
    writer.finish()?;
    Ok(out)
}

/// Converts a `CF_DIB` / `CF_DIBV5` payload to PNG. Supports 24-bit and
/// 32-bit (BI_RGB or BI_BITFIELDS) bitmaps in either row order.
pub fn dib_to_png(dib: &[u8]) -> Result<Vec<u8>> {
    let layout = parse_layout(dib)?;
    let rgba = to_rgba(dib, &layout)?;
    encode_png(layout.width, layout.height, &rgba)
}

/// Decodes a PNG to RGBA8. Returns (width, height, pixels).
fn decode_png_rgba(png_data: &[u8]) -> Result<(usize, usize, Vec<u8>)> {
    let mut decoder = png::Decoder::new_with_limits(png_data, png::Limits { bytes: MAX_DECODED_BYTES });
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().context("reading PNG header")?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).context("decoding PNG")?;
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|&v| [v, v, v, 255]).collect(),
        png::ColorType::Indexed => bail!("PNG palette was not expanded"),
    };
    Ok((info.width as usize, info.height as usize, rgba))
}

/// Converts a PNG to a `CF_DIB` payload: BITMAPINFOHEADER, 32-bit BGRA,
/// bottom-up rows, the layout older programs such as Paint expect.
pub fn png_to_dib(png_data: &[u8]) -> Result<Vec<u8>> {
    let (width, height, rgba) = decode_png_rgba(png_data)?;
    let image_len = width * height * 4;
    let mut dib = Vec::with_capacity(INFO_HEADER_LEN + image_len);
    dib.extend_from_slice(&(INFO_HEADER_LEN as u32).to_le_bytes());
    dib.extend_from_slice(&i32::try_from(width)?.to_le_bytes());
    dib.extend_from_slice(&i32::try_from(height)?.to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes()); // planes
    dib.extend_from_slice(&32u16.to_le_bytes());
    dib.extend_from_slice(&BI_RGB.to_le_bytes());
    dib.extend_from_slice(&u32::try_from(image_len)?.to_le_bytes());
    dib.extend_from_slice(&[0; 16]); // resolution and color counts
    for row in rgba.chunks_exact(width * 4).rev() {
        for px in row.as_chunks::<4>().0.iter() {
            dib.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
    }
    Ok(dib)
}

/// Length of the PNG at the start of `data`, up to and including its IEND
/// chunk. Clipboard memory blocks can be larger than what was stored in them.
pub fn png_len(data: &[u8]) -> Option<usize> {
    if !data.starts_with(PNG_SIGNATURE) {
        return None;
    }
    let mut offset = PNG_SIGNATURE.len();
    while offset + 8 <= data.len() {
        let len = u32::from_be_bytes(data[offset..offset + 4].try_into().expect("4 bytes")) as usize;
        let end = offset.checked_add(12)?.checked_add(len)?;
        if end > data.len() {
            return None;
        }
        if &data[offset + 4..offset + 8] == b"IEND" {
            return Some(end);
        }
        offset = end;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A BITMAPINFOHEADER with the given fields; other fields are zero.
    fn header(header_len: u32, width: i32, height: i32, bit_count: u16, compression: u32) -> Vec<u8> {
        let mut h = Vec::new();
        h.extend_from_slice(&header_len.to_le_bytes());
        h.extend_from_slice(&width.to_le_bytes());
        h.extend_from_slice(&height.to_le_bytes());
        h.extend_from_slice(&1u16.to_le_bytes());
        h.extend_from_slice(&bit_count.to_le_bytes());
        h.extend_from_slice(&compression.to_le_bytes());
        h.resize(header_len as usize, 0);
        h
    }

    fn decode(png_data: &[u8]) -> (usize, usize, Vec<u8>) {
        decode_png_rgba(png_data).unwrap()
    }

    /// Pixels of a 2x2 test image, top row first, RGBA.
    const TOP: [[u8; 4]; 2] = [[255, 0, 0, 255], [0, 255, 0, 255]];
    const BOTTOM: [[u8; 4]; 2] = [[0, 0, 255, 255], [10, 20, 30, 255]];

    fn expected_rgba() -> Vec<u8> {
        TOP.iter().chain(BOTTOM.iter()).flatten().copied().collect()
    }

    /// 24-bit rows: BGR triples plus 2 bytes of padding for width 2.
    fn row24(px: &[[u8; 4]; 2]) -> Vec<u8> {
        let mut row: Vec<u8> = px.iter().flat_map(|p| [p[2], p[1], p[0]]).collect();
        row.extend_from_slice(&[0, 0]);
        row
    }

    fn row32(px: &[[u8; 4]; 2], alpha: Option<u8>) -> Vec<u8> {
        px.iter().flat_map(|p| [p[2], p[1], p[0], alpha.unwrap_or(p[3])]).collect()
    }

    #[test]
    fn bottom_up_24_bit() {
        let mut dib = header(40, 2, 2, 24, BI_RGB);
        dib.extend(row24(&BOTTOM));
        dib.extend(row24(&TOP));
        assert_eq!(decode(&dib_to_png(&dib).unwrap()), (2, 2, expected_rgba()));
    }

    #[test]
    fn top_down_32_bit_with_zero_alpha_is_opaque() {
        let mut dib = header(40, 2, -2, 32, BI_RGB);
        dib.extend(row32(&TOP, Some(0)));
        dib.extend(row32(&BOTTOM, Some(0)));
        assert_eq!(decode(&dib_to_png(&dib).unwrap()), (2, 2, expected_rgba()));
    }

    #[test]
    fn partial_alpha_is_kept() {
        let mut dib = header(40, 2, 2, 32, BI_RGB);
        dib.extend(row32(&BOTTOM, Some(128)));
        dib.extend(row32(&TOP, Some(0)));
        let (_, _, rgba) = decode(&dib_to_png(&dib).unwrap());
        let alphas: Vec<u8> = rgba.as_chunks::<4>().0.iter().map(|p| p[3]).collect();
        assert_eq!(alphas, [0, 0, 128, 128]);
    }

    #[test]
    fn bitfields_after_info_header() {
        // Masks in RGBX byte order instead of the usual BGRX.
        let mut dib = header(40, 2, 2, 32, BI_BITFIELDS);
        for mask in [0x0000_00ffu32, 0x0000_ff00, 0x00ff_0000] {
            dib.extend_from_slice(&mask.to_le_bytes());
        }
        for row in [&BOTTOM, &TOP] {
            dib.extend(row.iter().flat_map(|p| [p[0], p[1], p[2], 0]));
        }
        assert_eq!(decode(&dib_to_png(&dib).unwrap()), (2, 2, expected_rgba()));
    }

    #[test]
    fn bitfields_in_v5_header_with_alpha_mask() {
        let mut dib = header(124, 2, 2, 32, BI_BITFIELDS);
        for (i, mask) in [0x00ff_0000u32, 0x0000_ff00, 0x0000_00ff, 0xff00_0000].iter().enumerate() {
            dib[40 + i * 4..44 + i * 4].copy_from_slice(&mask.to_le_bytes());
        }
        dib.extend(row32(&BOTTOM, None));
        dib.extend(row32(&TOP, None));
        assert_eq!(decode(&dib_to_png(&dib).unwrap()), (2, 2, expected_rgba()));
    }

    #[test]
    fn color_table_is_skipped() {
        let mut dib = header(40, 2, 2, 24, BI_RGB);
        dib[32..36].copy_from_slice(&2u32.to_le_bytes());
        dib.extend_from_slice(&[0xaa; 8]);
        dib.extend(row24(&BOTTOM));
        dib.extend(row24(&TOP));
        assert_eq!(decode(&dib_to_png(&dib).unwrap()), (2, 2, expected_rgba()));
    }

    #[test]
    fn rejects_bad_input() {
        assert!(dib_to_png(&[0; 10]).is_err());
        assert!(dib_to_png(&header(40, 2, 2, 8, BI_RGB)).is_err());
        let mut truncated = header(40, 2, 2, 24, BI_RGB);
        truncated.extend(row24(&TOP));
        assert!(dib_to_png(&truncated).is_err());
    }

    #[test]
    fn png_to_dib_and_back() {
        let png_data = crate::test_support::noise_png(5_000, 3);
        let dib = png_to_dib(&png_data).unwrap();
        let (w, h, original) = decode(&png_data);
        assert_eq!(u32_at(&dib, 0), 40);
        assert_eq!(dib.len(), 40 + w * h * 4);
        assert_eq!(decode(&dib_to_png(&dib).unwrap()), (w, h, original));
    }

    #[test]
    fn png_to_dib_keeps_alpha_and_bottom_up_order() {
        let mut dib = header(40, 2, -2, 32, BI_RGB);
        dib.extend(row32(&TOP, Some(7)));
        dib.extend(row32(&BOTTOM, Some(9)));
        let back = png_to_dib(&dib_to_png(&dib).unwrap()).unwrap();
        assert_eq!(&back[40..48], &row32(&BOTTOM, Some(9))[..]);
        assert_eq!(&back[48..56], &row32(&TOP, Some(7))[..]);
    }

    #[test]
    fn png_len_ignores_trailing_bytes() {
        let png_data = crate::test_support::noise_png(100, 4);
        let mut padded = png_data.clone();
        padded.extend_from_slice(&[0; 13]);
        assert_eq!(png_len(&padded), Some(png_data.len()));
        assert_eq!(png_len(&png_data[..png_data.len() - 1]), None);
        assert_eq!(png_len(b"not a png"), None);
    }
}
