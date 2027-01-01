//! Helpers shared by the encoder tests of every platform.

use std::fmt;

use openh264::decoder::{DecodedYUV, Decoder};
use openh264::formats::YUVSource;

use super::{bitrate_for_frame_bytes, frame_bytes_for_bitrate, yuv420_len, EncoderSettings, PixelFormat, RawFrame, VideoEncoder};

/// Luma PSNR in dB of a decoded picture against the frame it was encoded from.
pub fn luma_psnr(decoded: &DecodedYUV<'_>, frame: &RawFrame) -> f64 {
    let (width, height) = (frame.width as usize, frame.height as usize);
    assert_eq!(decoded.dimensions(), (width, height));
    let original = frame.to_i420().unwrap();
    let rows = decoded.y().chunks(decoded.strides().0).take(height);
    let luma: Vec<u8> = rows.flat_map(|row| &row[..width]).copied().collect();
    plane_psnr(&luma, &original, width * height)
}

/// PSNR in dB of the first `len` samples.
pub fn plane_psnr(a: &[u8], b: &[u8], len: usize) -> f64 {
    let error: u64 = a[..len].iter().zip(&b[..len]).map(|(a, b)| u64::from(a.abs_diff(*b)).pow(2)).sum();
    10.0 * (255.0 * 255.0 / (error as f64 / len as f64).max(1e-9)).log10()
}

const PAPER: u8 = 235;
const LINE_HEIGHT: usize = 40;
const GLYPH_TOP: usize = 8;
const GLYPH_WIDTH: usize = 14;
const GLYPH_HEIGHT: usize = 24;
const GLYPHS: usize = 64;
/// End points of glyph strokes, in pixels from the glyph's top left corner.
const JOINTS: [(f32, f32); 9] =
    [(2.0, 2.0), (6.5, 2.0), (11.0, 2.0), (2.0, 11.5), (6.5, 11.5), (11.0, 11.5), (2.0, 21.0), (6.5, 21.0), (11.0, 21.0)];

type Glyph = [[u8; GLYPH_WIDTH]; GLYPH_HEIGHT];

/// Evenly spread bits that depend on `seed` only.
fn mix(seed: usize) -> usize {
    let mut x = (seed as u64).wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (x ^ (x >> 31)) as usize
}

fn distance_to_stroke((x, y): (f32, f32), (ax, ay): (f32, f32), (bx, by): (f32, f32)) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let along = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy).max(1e-3)).clamp(0.0, 1.0);
    (x - ax - along * dx).hypot(y - ay - along * dy)
}

/// Letter-like shape of a few joined strokes with antialiased edges.
fn glyph(index: usize) -> Glyph {
    let joint = |n: usize| JOINTS[mix(index * 8 + n) % JOINTS.len()];
    let strokes = 3 + index % 3;
    std::array::from_fn(|y| {
        std::array::from_fn(|x| {
            let at = (x as f32, y as f32);
            let nearest = (0..strokes).map(|n| distance_to_stroke(at, joint(n), joint(n + 1))).fold(f32::MAX, f32::min);
            let ink = (1.8 - nearest).clamp(0.0, 1.0);
            PAPER - (ink * 200.0) as u8
        })
    })
}

/// Positions and glyphs of one line: words of uneven length, with empty and
/// short lines between paragraphs.
fn line_of_text(line: usize, width: usize) -> Vec<(usize, usize)> {
    let margin = width / 6;
    let end = match mix(line) % 8 {
        0 => return Vec::new(),
        1 => width / 2,
        _ => width - margin,
    };
    let (mut glyphs, mut x, mut word) = (Vec::new(), margin, 0);
    loop {
        let seed = mix(line * 1000 + word);
        for letter in 0..2 + seed % 9 {
            if x + GLYPH_WIDTH > end {
                return glyphs;
            }
            glyphs.push((x, mix(seed.wrapping_add(letter)) % GLYPHS));
            x += GLYPH_WIDTH;
        }
        x += GLYPH_WIDTH / 2;
        word += 1;
    }
}

/// Tightly packed luma of a page of dark text on light paper, scrolled down by
/// `scroll` rows. The page has no end, and equal arguments give equal pictures.
pub fn text_page_luma(width: u32, height: u32, scroll: usize) -> Vec<u8> {
    let (width, height) = (width as usize, height as usize);
    let font: Vec<Glyph> = (0..GLYPHS).map(glyph).collect();
    let mut luma = vec![PAPER; width * height];
    for line in scroll / LINE_HEIGHT..=(scroll + height) / LINE_HEIGHT {
        for (x, index) in line_of_text(line, width) {
            for (glyph_row, pixels) in font[index].iter().enumerate() {
                let y = (line * LINE_HEIGHT + GLYPH_TOP + glyph_row).checked_sub(scroll);
                if let Some(y) = y.filter(|y| *y < height) {
                    luma[y * width + x..][..GLYPH_WIDTH].copy_from_slice(pixels);
                }
            }
        }
    }
    luma
}

/// Luma of a picture of noise, which no encoder can compress well.
pub fn noise_luma(width: u32, height: u32, seed: u64) -> Vec<u8> {
    let mut state = seed + 1;
    let mut next = || {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (state >> 56) as u8
    };
    (0..width * height).map(|_| next()).collect()
}

/// A gray frame in main memory with the given luma.
pub fn gray_frame(width: u32, height: u32, mut luma: Vec<u8>) -> RawFrame {
    luma.resize(yuv420_len(width, height), 128);
    RawFrame::new(width, height, PixelFormat::I420, luma, 0).unwrap()
}

/// `text_page_luma` as a frame in main memory.
pub fn text_page(width: u32, height: u32, scroll: usize) -> RawFrame {
    gray_frame(width, height, text_page_luma(width, height, scroll))
}

/// Rows the page moves in each frame of `scroll_with_bitrate_changes`.
const SCROLL_STEP: usize = 80;

/// What an encoder produced from two seconds after a bitrate change on.
pub struct BitratePhase {
    pub target_frame_bytes: usize,
    /// Counts frames the encoder skipped as empty.
    pub average_frame_bytes: usize,
    pub skipped: usize,
    pub keyframes: usize,
    /// PSNR of the last output.
    pub psnr: f64,
}

impl BitratePhase {
    pub fn ratio_to_target(&self) -> f64 {
        self.average_frame_bytes as f64 / self.target_frame_bytes as f64
    }
}

impl fmt::Display for BitratePhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let BitratePhase { target_frame_bytes, average_frame_bytes, skipped, keyframes, psnr } = self;
        let percent = self.ratio_to_target() * 100.0;
        write!(f, "target {target_frame_bytes} bytes per frame, got {average_frame_bytes} ({percent:.0}%), ")?;
        write!(f, "{skipped} skipped, {keyframes} keyframes, PSNR {psnr:.1} dB")
    }
}

/// Scrolls through text while the bitrate drops to an eighth of
/// `settings.bitrate` and then returns to it. Every output has to decode.
/// `frame` makes the picture scrolled down by the given number of rows.
pub fn scroll_with_bitrate_changes(
    encoder: &mut dyn VideoEncoder,
    settings: EncoderSettings,
    mut frame: impl FnMut(usize) -> RawFrame,
) -> [BitratePhase; 2] {
    let mut decoder = Decoder::new().unwrap();
    let mut pictures = (0..).map(|i| frame(i * SCROLL_STEP));
    let second = settings.fps as usize;
    encode_phase(encoder, &mut decoder, &mut pictures, settings, 0, second / 2);
    [settings.bitrate / 8, settings.bitrate].map(|bitrate| {
        encoder.set_bitrate(bitrate).unwrap();
        encode_phase(encoder, &mut decoder, &mut pictures, EncoderSettings { bitrate, ..settings }, 2 * second, 4 * second)
    })
}

/// Prints the result of `scroll_with_bitrate_changes` and checks that both
/// changes took effect. The picture quality tells for the higher bitrate, since
/// scrolled text does not need all of it.
pub fn check_bitrate_phases(encoder: &str, phases: &[BitratePhase; 2]) {
    for phase in phases {
        println!("{encoder}: {phase}");
        assert!(phase.ratio_to_target() <= 1.3, "bitrate too high: {phase}");
        assert!(phase.psnr > 25.0, "wrong or unreadable picture: {phase}");
        assert_eq!(phase.keyframes, 0, "{phase}");
    }
    let [low, high] = phases;
    assert!(high.psnr > low.psnr + 4.0, "not sharper at the higher bitrate: {low}, then {high}");
}

/// Encodes `settle` frames, then measures the next `measured` ones.
fn encode_phase(
    encoder: &mut dyn VideoEncoder,
    decoder: &mut Decoder,
    pictures: &mut impl Iterator<Item = RawFrame>,
    settings: EncoderSettings,
    settle: usize,
    measured: usize,
) -> BitratePhase {
    let (mut bytes, mut skipped, mut keyframes, mut psnr) = (0, 0, 0, 0.0);
    for (i, frame) in pictures.take(settle + measured).enumerate() {
        let counts = i >= settle;
        let Some(encoded) = encoder.encode(&frame, false).unwrap() else {
            skipped += usize::from(counts);
            continue;
        };
        let decoded = decoder.decode(&encoded.data).unwrap().unwrap_or_else(|| panic!("frame {i}: no picture"));
        if counts {
            bytes += encoded.data.len();
            keyframes += usize::from(encoded.keyframe);
            psnr = luma_psnr(&decoded, &frame);
        }
    }
    let target_frame_bytes = frame_bytes_for_bitrate(settings.bitrate, settings.fps);
    BitratePhase { target_frame_bytes, average_frame_bytes: bytes / measured, skipped, keyframes, psnr }
}

/// Size and PSNR of each output for one picture encoded again and again.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct StillPicture {
    /// The new picture, at the low bitrate.
    pub first: (usize, f64),
    /// The repetitions, at the raised one. Skipped ones have 0 bytes.
    pub repeated: Vec<(usize, f64)>,
}

/// Scrolls for two seconds with `low` bytes per frame, jumps to a new part of
/// the page, then raises the target to `high` bytes and encodes that same
/// picture `repetitions` times. `frame` is as in `scroll_with_bitrate_changes`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn sharpen_still_picture(
    encoder: &mut dyn VideoEncoder,
    fps: u32,
    (low, high): (usize, usize),
    repetitions: usize,
    mut frame: impl FnMut(usize) -> RawFrame,
) -> StillPicture {
    let mut decoder = Decoder::new().unwrap();
    let mut psnr = 0.0;
    let mut show = |encoder: &mut dyn VideoEncoder, picture: &RawFrame| {
        let Some(encoded) = encoder.encode(picture, false).unwrap() else { return (0, psnr) };
        psnr = luma_psnr(&decoder.decode(&encoded.data).unwrap().expect("decoded picture"), picture);
        (encoded.data.len(), psnr)
    };
    encoder.set_bitrate(bitrate_for_frame_bytes(low, fps)).unwrap();
    // Fast enough to use up the low bitrate, so no unused bits are left for the
    // new picture.
    let step = 2 * SCROLL_STEP;
    let scrolled = 2 * fps as usize * step;
    for scroll in (0..scrolled).step_by(step) {
        show(encoder, &frame(scroll));
    }
    let still = frame(2 * scrolled);
    let first = show(encoder, &still);
    encoder.set_bitrate(bitrate_for_frame_bytes(high, fps)).unwrap();
    StillPicture { first, repeated: (0..repetitions).map(|_| show(encoder, &still)).collect() }
}
