//! Captured BGRA desktop image -> I420 at the output size: turns the image
//! upright, scales it and converts to BT.601 limited range (what the client's
//! shader and the openh264 path expect). Pure Rust, built and tested on every OS.

use anyhow::{ensure, Result};

use crate::video::{yuv420_len, PixelFormat, RawFrame};

/// How far the captured (scan-out) image must be turned clockwise to show
/// the desktop upright.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rotation {
    #[default]
    Identity,
    Rotate90,
    Rotate180,
    Rotate270,
}

impl Rotation {
    /// Size of the upright picture for a `width x height` captured image.
    pub fn upright_size(self, width: u32, height: u32) -> (u32, u32) {
        match self {
            Rotation::Identity | Rotation::Rotate180 => (width, height),
            Rotation::Rotate90 | Rotation::Rotate270 => (height, width),
        }
    }

    pub fn degrees(self) -> u32 {
        match self {
            Rotation::Identity => 0,
            Rotation::Rotate90 => 90,
            Rotation::Rotate180 => 180,
            Rotation::Rotate270 => 270,
        }
    }
}

/// A borrowed BGRA image whose rows start `stride` bytes apart.
#[derive(Debug, Clone, Copy)]
pub struct Bgra<'a> {
    data: &'a [u8],
    stride: usize,
    width: u32,
    height: u32,
}

impl<'a> Bgra<'a> {
    /// Checks that `data` holds `height` rows of `width` pixels.
    pub fn new(data: &'a [u8], stride: usize, width: u32, height: u32) -> Result<Self> {
        ensure!(width > 0 && height > 0, "empty image {width}x{height}");
        let row = width as usize * 4;
        ensure!(stride >= row, "stride {stride} smaller than a row of {width} pixels");
        let needed = stride * (height as usize - 1) + row;
        ensure!(data.len() >= needed, "image {width}x{height} needs {needed} bytes, got {}", data.len());
        Ok(Bgra { data, stride, width, height })
    }

    fn row(&self, y: usize) -> &'a [u8] {
        let start = y * self.stride;
        &self.data[start..start + self.width as usize * 4]
    }

    fn pixel(&self, x: usize, y: usize) -> &'a [u8] {
        let start = y * self.stride + x * 4;
        &self.data[start..start + 4]
    }
}

/// A tightly packed BGRA image produced by an intermediate step.
struct Owned {
    data: Vec<u8>,
    width: u32,
    height: u32,
}

impl Owned {
    fn view(&self) -> Bgra<'_> {
        Bgra { data: &self.data, stride: self.width as usize * 4, width: self.width, height: self.height }
    }
}

/// Converts `src` to an I420 frame of `dst_w x dst_h` (both even), turned by
/// `rotation`. The capture time is left at 0 for the caller to fill in.
pub fn bgra_to_i420(src: Bgra<'_>, rotation: Rotation, dst_w: u32, dst_h: u32) -> Result<RawFrame> {
    ensure!(dst_w > 0 && dst_h > 0 && dst_w.is_multiple_of(2) && dst_h.is_multiple_of(2), "output {dst_w}x{dst_h} must be even");
    let reduced = reduce(src, rotation, dst_w, dst_h);
    let src = reduced.as_ref().map_or(src, Owned::view);
    let upright = rotate(src, rotation);
    let src = upright.as_ref().map_or(src, Owned::view);
    let data = scale_to_i420(src, dst_w, dst_h);
    RawFrame::new(dst_w, dst_h, PixelFormat::I420, data, 0)
}

/// Halves the image by 2x2 averaging while it is more than twice the output
/// size in both directions, so bilinear sampling never skips source pixels.
fn reduce(src: Bgra<'_>, rotation: Rotation, dst_w: u32, dst_h: u32) -> Option<Owned> {
    let too_big = |img: &Bgra<'_>| {
        let (w, h) = rotation.upright_size(img.width, img.height);
        w > dst_w * 2 && h > dst_h * 2
    };
    let mut current: Option<Owned> = None;
    loop {
        let view = current.as_ref().map_or(src, Owned::view);
        if !too_big(&view) {
            return current;
        }
        current = Some(halve(view));
    }
}

/// 2x2 box average; an odd last row or column is averaged with itself.
fn halve(src: Bgra<'_>) -> Owned {
    let (w, h) = (src.width.div_ceil(2), src.height.div_ceil(2));
    let (last_x, last_y) = (src.width as usize - 1, src.height as usize - 1);
    let mut data = Vec::with_capacity(w as usize * h as usize * 4);
    for y in 0..h as usize {
        let (y0, y1) = (2 * y, (2 * y + 1).min(last_y));
        for x in 0..w as usize {
            let (x0, x1) = (2 * x, (2 * x + 1).min(last_x));
            let quad = [src.pixel(x0, y0), src.pixel(x1, y0), src.pixel(x0, y1), src.pixel(x1, y1)];
            for c in 0..4 {
                let sum: u32 = quad.iter().map(|p| u32::from(p[c])).sum();
                data.push(((sum + 2) >> 2) as u8);
            }
        }
    }
    Owned { data, width: w, height: h }
}

/// The upright picture, or `None` when the image already is.
fn rotate(src: Bgra<'_>, rotation: Rotation) -> Option<Owned> {
    if rotation == Rotation::Identity {
        return None;
    }
    let (w, h) = (src.width as usize, src.height as usize);
    let (out_w, out_h) = rotation.upright_size(src.width, src.height);
    let mut data = Vec::with_capacity(out_w as usize * out_h as usize * 4);
    for y in 0..out_h as usize {
        for x in 0..out_w as usize {
            let (sx, sy) = match rotation {
                Rotation::Rotate90 => (y, h - 1 - x),
                Rotation::Rotate180 => (w - 1 - x, h - 1 - y),
                Rotation::Rotate270 | Rotation::Identity => (w - 1 - y, x),
            };
            data.extend_from_slice(src.pixel(sx, sy));
        }
    }
    Some(Owned { data, width: out_w, height: out_h })
}

/// One bilinear tap: neighbours `i0`, `i1` and the weight of `i1` in 1/256.
#[derive(Debug, Clone, Copy)]
struct Tap {
    i0: usize,
    i1: usize,
    w1: u32,
}

/// Pixel centres of the output mapped onto the source, per axis.
fn taps(src_len: u32, dst_len: u32) -> Vec<Tap> {
    let ratio = f64::from(src_len) / f64::from(dst_len);
    let last = src_len as usize - 1;
    (0..dst_len)
        .map(|d| {
            let pos = ((f64::from(d) + 0.5) * ratio - 0.5).clamp(0.0, last as f64);
            let i0 = pos.floor() as usize;
            Tap { i0, i1: (i0 + 1).min(last), w1: ((pos - i0 as f64) * 256.0).round() as u32 }
        })
        .collect()
}

struct Scaler {
    cols: Vec<Tap>,
    rows: Vec<Tap>,
}

impl Scaler {
    fn new(src: &Bgra<'_>, dst_w: u32, dst_h: u32) -> Self {
        Scaler { cols: taps(src.width, dst_w), rows: taps(src.height, dst_h) }
    }

    /// Output row `y` as BGRA (alpha left unset) into `out`.
    fn sample_row(&self, src: &Bgra<'_>, y: usize, out: &mut Vec<u8>) {
        let t = self.rows[y];
        let (top, bottom) = (src.row(t.i0), src.row(t.i1));
        out.clear();
        out.resize(self.cols.len() * 4, 0);
        for (px, c) in out.as_chunks_mut::<4>().0.iter_mut().zip(&self.cols) {
            for (ch, value) in px[..3].iter_mut().enumerate() {
                let lerp = |row: &[u8]| u32::from(row[c.i0 * 4 + ch]) * (256 - c.w1) + u32::from(row[c.i1 * 4 + ch]) * c.w1;
                *value = ((lerp(top) * (256 - t.w1) + lerp(bottom) * t.w1 + (1 << 15)) >> 16) as u8;
            }
        }
    }
}

/// Packed I420 of `src` resampled to `dst_w x dst_h`.
fn scale_to_i420(src: Bgra<'_>, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let scaler = ((src.width, src.height) != (dst_w, dst_h)).then(|| Scaler::new(&src, dst_w, dst_h));
    let (w, h) = (dst_w as usize, dst_h as usize);
    let mut out = vec![0u8; yuv420_len(dst_w, dst_h)];
    let (luma, chroma) = out.split_at_mut(w * h);
    let (u_plane, v_plane) = chroma.split_at_mut(w * h / 4);
    let (mut scratch0, mut scratch1) = (Vec::new(), Vec::new());
    let rows = luma.chunks_exact_mut(2 * w).zip(u_plane.chunks_exact_mut(w / 2)).zip(v_plane.chunks_exact_mut(w / 2));
    for (pair, ((y_rows, u), v)) in rows.enumerate() {
        let r0 = output_row(&src, scaler.as_ref(), 2 * pair, &mut scratch0);
        let r1 = output_row(&src, scaler.as_ref(), 2 * pair + 1, &mut scratch1);
        let (y0, y1) = y_rows.split_at_mut(w);
        convert_row_pair([r0, r1], [y0, y1], u, v);
    }
    out
}

fn output_row<'a>(src: &Bgra<'a>, scaler: Option<&Scaler>, y: usize, scratch: &'a mut Vec<u8>) -> &'a [u8] {
    match scaler {
        None => src.row(y),
        Some(scaler) => {
            scaler.sample_row(src, y, scratch);
            scratch
        }
    }
}

/// Two BGRA rows -> two luma rows and one row of each chroma plane, chroma
/// from the average colour of each 2x2 block.
fn convert_row_pair(bgra: [&[u8]; 2], [y0, y1]: [&mut [u8]; 2], u: &mut [u8], v: &mut [u8]) {
    let blocks = bgra[0].as_chunks::<8>().0.iter().zip(bgra[1].as_chunks::<8>().0);
    let lumas = y0.as_chunks_mut::<2>().0.iter_mut().zip(y1.as_chunks_mut::<2>().0);
    for (((top, bottom), (l0, l1)), (cb, cr)) in blocks.zip(lumas).zip(u.iter_mut().zip(v.iter_mut())) {
        let pixels = [&top[..4], &top[4..], &bottom[..4], &bottom[4..]];
        let [a, b, c, d] = pixels.map(|p| [i32::from(p[2]), i32::from(p[1]), i32::from(p[0])]);
        (l0[0], l0[1], l1[0], l1[1]) = (luma(a), luma(b), luma(c), luma(d));
        let sum = [0, 1, 2].map(|i| a[i] + b[i] + c[i] + d[i]);
        (*cb, *cr) = chroma(sum);
    }
}

/// BT.601 limited-range luma of one `[r, g, b]` pixel.
fn luma([r, g, b]: [i32; 3]) -> u8 {
    clamp_u8(((66 * r + 129 * g + 25 * b + 128) >> 8) + 16)
}

/// BT.601 limited-range (Cb, Cr) of the sum of four `[r, g, b]` pixels.
fn chroma([r, g, b]: [i32; 3]) -> (u8, u8) {
    let cb = ((-38 * r - 74 * g + 112 * b + 512) >> 10) + 128;
    let cr = ((112 * r - 94 * g - 18 * b + 512) >> 10) + 128;
    (clamp_u8(cb), clamp_u8(cr))
}

fn clamp_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tightly packed BGRA image with every pixel from `color(x, y) -> [r, g, b]`.
    fn image(w: u32, h: u32, color: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let [r, g, b] = color(x, y);
                data.extend_from_slice(&[b, g, r, 255]);
            }
        }
        data
    }

    fn convert(data: &[u8], w: u32, h: u32, rotation: Rotation, dst: (u32, u32)) -> RawFrame {
        bgra_to_i420(Bgra::new(data, w as usize * 4, w, h).unwrap(), rotation, dst.0, dst.1).unwrap()
    }

    fn planes(frame: &RawFrame) -> (&[u8], &[u8], &[u8]) {
        let luma = (frame.width * frame.height) as usize;
        let (y, chroma) = frame.data.split_at(luma);
        let (u, v) = chroma.split_at(luma / 4);
        (y, u, v)
    }

    /// Reference BT.601 limited range in floating point.
    fn reference([r, g, b]: [u8; 3]) -> [f64; 3] {
        let (r, g, b) = (f64::from(r), f64::from(g), f64::from(b));
        [
            16.0 + (65.481 * r + 128.553 * g + 24.966 * b) / 255.0,
            128.0 + (-37.797 * r - 74.203 * g + 112.0 * b) / 255.0,
            128.0 + (112.0 * r - 93.786 * g - 18.214 * b) / 255.0,
        ]
    }

    #[test]
    fn solid_colors_match_bt601_limited_range() {
        for color in [[0, 0, 0], [255, 255, 255], [255, 0, 0], [0, 255, 0], [0, 0, 255], [128, 64, 200]] {
            let frame = convert(&image(4, 2, |_, _| color), 4, 2, Rotation::Identity, (4, 2));
            let (y, u, v) = planes(&frame);
            let expected = reference(color);
            for (plane, want) in [(y, expected[0]), (u, expected[1]), (v, expected[2])] {
                assert!(plane.iter().all(|&p| (f64::from(p) - want).abs() <= 1.0), "{color:?}: {plane:?} vs {want}");
            }
        }
        let frame = convert(&image(2, 2, |_, _| [255, 255, 255]), 2, 2, Rotation::Identity, (2, 2));
        assert_eq!(frame.data, vec![235, 235, 235, 235, 128, 128]);
        let frame = convert(&image(2, 2, |_, _| [0, 0, 0]), 2, 2, Rotation::Identity, (2, 2));
        assert_eq!(frame.data, vec![16, 16, 16, 16, 128, 128]);
    }

    #[test]
    fn gradient_keeps_its_order() {
        let frame = convert(&image(256, 2, |x, _| [x as u8; 3]), 256, 2, Rotation::Identity, (256, 2));
        let (y, u, _) = planes(&frame);
        assert_eq!((y[0], y[255]), (16, 235));
        assert!(y[..256].windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(&y[..256], &y[256..]);
        assert!(u.iter().all(|&c| c == 128));
    }

    #[test]
    fn chroma_averages_each_block() {
        // Left column white, right column black: chroma of grey stays neutral,
        // luma keeps both columns.
        let frame = convert(&image(2, 2, |x, _| if x == 0 { [255; 3] } else { [0; 3] }), 2, 2, Rotation::Identity, (2, 2));
        assert_eq!(frame.data, vec![235, 16, 235, 16, 128, 128]);
        // A red and a blue pixel pair averages to purple chroma.
        let frame = convert(&image(2, 2, |x, _| if x == 0 { [255, 0, 0] } else { [0, 0, 255] }), 2, 2, Rotation::Identity, (2, 2));
        let (_, u, v) = planes(&frame);
        let (red, blue) = (reference([255, 0, 0]), reference([0, 0, 255]));
        assert!((f64::from(u[0]) - (red[1] + blue[1]) / 2.0).abs() <= 1.0);
        assert!((f64::from(v[0]) - (red[2] + blue[2]) / 2.0).abs() <= 1.0);
    }

    #[test]
    fn odd_source_size_scales_to_even_output() {
        let frame = convert(&image(5, 3, |_, _| [255, 255, 255]), 5, 3, Rotation::Identity, (4, 2));
        assert_eq!((frame.width, frame.height, frame.data.len()), (4, 2, 12));
        assert_eq!(frame.data, vec![235, 235, 235, 235, 235, 235, 235, 235, 128, 128, 128, 128]);
        let frame = convert(&image(1365, 767, |_, _| [0, 0, 0]), 1365, 767, Rotation::Identity, (1000, 562));
        assert!(planes(&frame).0.iter().all(|&p| p == 16));
    }

    #[test]
    fn downscaling_keeps_edges_and_colors() {
        // Left half black, right half white, scaled by 3 (2x2 average first).
        let (w, h) = (1920, 1080);
        let frame = convert(&image(w, h, |x, _| if x < w / 2 { [0; 3] } else { [255; 3] }), w, h, Rotation::Identity, (640, 360));
        let (y, u, _) = planes(&frame);
        for row in y.as_chunks::<640>().0 {
            assert!(row[..318].iter().all(|&p| p == 16), "{:?}", &row[..8]);
            assert!(row[322..].iter().all(|&p| p == 235));
        }
        assert!(u.iter().all(|&c| c == 128));
        // Upscaling a solid colour leaves it unchanged.
        let frame = convert(&image(3, 3, |_, _| [255, 0, 0]), 3, 3, Rotation::Identity, (8, 8));
        assert!(planes(&frame).0.iter().all(|&p| p == planes(&frame).0[0]));
    }

    #[test]
    fn halving_averages_two_by_two() {
        let data = image(3, 2, |x, _| [[0, 100, 255][x as usize]; 3]);
        let half = halve(Bgra::new(&data, 12, 3, 2).unwrap());
        assert_eq!((half.width, half.height), (2, 1));
        assert_eq!(&half.data[..4], &[50, 50, 50, 255]);
        assert_eq!(&half.data[4..], &[255, 255, 255, 255]);
    }

    /// Source of `w x h` where every pixel has its own grey level.
    fn numbered(w: u32, h: u32) -> Vec<u8> {
        image(w, h, |x, y| [(y * w + x) as u8 * 20; 3])
    }

    fn grey_luma(w: u32, x: u32, y: u32) -> u8 {
        luma([i32::from((y * w + x) as u8 * 20); 3])
    }

    #[test]
    fn rotations_turn_the_picture_clockwise() {
        let (w, h) = (4, 2);
        let data = numbered(w, h);
        // Upright (x, y) -> captured pixel, for a turn of the captured image clockwise.
        type Source = fn(u32, u32) -> (u32, u32);
        let cases: [(Rotation, Source); 4] = [
            (Rotation::Identity, |x, y| (x, y)),
            (Rotation::Rotate90, |x, y| (y, 1 - x)),
            (Rotation::Rotate180, |x, y| (3 - x, 1 - y)),
            (Rotation::Rotate270, |x, y| (3 - y, x)),
        ];
        for (rotation, source) in cases {
            let (uw, uh) = rotation.upright_size(w, h);
            let frame = convert(&data, w, h, rotation, (uw, uh));
            assert_eq!((frame.width, frame.height), (uw, uh), "{rotation:?}");
            let (y_plane, _, _) = planes(&frame);
            for y in 0..uh {
                for x in 0..uw {
                    let (sx, sy) = source(x, y);
                    assert_eq!(y_plane[(y * uw + x) as usize], grey_luma(w, sx, sy), "{rotation:?} at ({x}, {y})");
                }
            }
        }
        // Clockwise by 90: the captured top-left corner ends up top-right.
        let frame = convert(&data, w, h, Rotation::Rotate90, (2, 4));
        assert_eq!(planes(&frame).0[1], grey_luma(w, 0, 0));
    }

    #[test]
    fn rotation_combines_with_scaling() {
        // 8x4 captured, left half white: turned by 90 the white half is on
        // top; scaled down to 2x4.
        let data = image(8, 4, |x, _| if x < 4 { [255; 3] } else { [0; 3] });
        let frame = convert(&data, 8, 4, Rotation::Rotate90, (2, 4));
        assert_eq!(&planes(&frame).0, &[235, 235, 235, 235, 16, 16, 16, 16]);
    }

    #[test]
    fn stride_padding_is_ignored() {
        let (w, h, stride) = (2u32, 2u32, 16usize);
        let mut data = vec![0xFF; stride * h as usize];
        for y in 0..h as usize {
            data[y * stride..y * stride + 8].copy_from_slice(&[0, 0, 0, 255, 0, 0, 0, 255]);
        }
        let frame = bgra_to_i420(Bgra::new(&data, stride, w, h).unwrap(), Rotation::Identity, 2, 2).unwrap();
        assert_eq!(frame.data, vec![16, 16, 16, 16, 128, 128]);
        // The last row needs no padding after it.
        assert!(Bgra::new(&data[..stride + 8], stride, w, h).is_ok());
        assert!(Bgra::new(&data[..stride + 7], stride, w, h).is_err());
        assert!(Bgra::new(&data, 4, w, h).is_err());
    }

    #[test]
    fn rejects_odd_output() {
        let data = image(4, 4, |_, _| [0; 3]);
        let src = Bgra::new(&data, 16, 4, 4).unwrap();
        assert!(bgra_to_i420(src, Rotation::Identity, 3, 4).is_err());
        assert!(bgra_to_i420(src, Rotation::Identity, 0, 0).is_err());
    }
}
