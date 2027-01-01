//! Checks with openh264 on a simulated link that the picture gets sharp after
//! the screen stops changing.

use std::cell::RefCell;
use std::rc::Rc;

use openh264::decoder::Decoder;
use openh264::formats::YUVSource;

use super::link_sim::{scrolling, Net, Screen, Sim, HEIGHT, HIGH, M1, M3, WIDTH};
use super::scale::Scaler;
use super::size::scaled_size;
use super::test_support::{gray_frame, plane_psnr, text_page};
use super::{openh264_factory, RawFrame};

/// How long the picture is watched after the last change, in ms.
const WATCH: u64 = 12_000;

/// Decodes everything that arrives; holds the last picture.
fn decoding(sim: &mut Sim) -> Rc<RefCell<Option<RawFrame>>> {
    let shown = Rc::new(RefCell::new(None));
    let (mut decoder, latest) = (Decoder::new().unwrap(), shown.clone());
    sim.decode = Some(Box::new(move |_, data| {
        let picture = decoder.decode(data).unwrap().expect("a picture per frame");
        let (width, height) = picture.dimensions();
        let rows = picture.y().chunks(picture.strides().0).take(height);
        let luma = rows.flat_map(|row| &row[..width]).copied().collect();
        *latest.borrow_mut() = Some(gray_frame(width as u32, height as u32, luma));
    }));
    shown
}

/// Passes `screen` on and holds its last picture.
fn recording(mut screen: Screen) -> (Screen, Rc<RefCell<Option<RawFrame>>>) {
    let last = Rc::new(RefCell::new(None));
    let record = last.clone();
    let recorded: Screen = Box::new(move |now| {
        let frame = screen(now)?;
        *record.borrow_mut() = Some(frame.clone());
        Some(frame)
    });
    (recorded, last)
}

/// How the picture recovered after the last change; times in ms after it.
#[derive(Debug)]
struct Recovery {
    /// The last change was visible.
    arrived: u64,
    /// The picture was sharp at full size, with nothing more to come.
    complete: u64,
    /// Longest time a frame or a round trip took.
    worst_delay: u64,
    keyframes: usize,
}

/// Runs `screen`, whose last change is just before `stop`.
fn recover(net: Net, screen: Screen, stop: u64) -> Recovery {
    let mut sim = Sim::new(net, 100, HIGH, openh264_factory());
    let shown = decoding(&mut sim);
    let (mut screen, last) = recording(screen);
    sim.run(stop, &mut screen);
    let original = last.borrow().clone().unwrap();
    let sizes: Vec<RawFrame> =
        (0..3).map(|level| Scaler::new(scaled_size((WIDTH, HEIGHT), level)).scale(&original).unwrap()).collect();
    let before = sim.arrivals.len();
    let (mut arrived, mut sharp, mut psnr, mut seen) = (None, None, 0.0, before);
    for ms in (0..WATCH).step_by(20) {
        sim.run(20, &mut screen);
        if sim.arrivals.len() == seen {
            continue;
        }
        seen = sim.arrivals.len();
        let shown = shown.borrow();
        let shown = shown.as_ref().unwrap();
        let expected = sizes.iter().find(|f| f.width == shown.width).unwrap();
        psnr = plane_psnr(&shown.data, &expected.data, (shown.width * shown.height) as usize);
        // Any other page of text is below 16 dB.
        if psnr > 20.0 {
            arrived.get_or_insert(ms + 20);
        }
        sharp = if shown.width == WIDTH && psnr >= 38.0 { sharp.or(Some(ms + 20)) } else { None };
    }
    assert!(last.borrow().as_ref().unwrap().data == original.data, "changed after the stop");
    assert!(sim.link.lock().is_idle(), "still sending");
    assert!(sharp.is_some(), "{net:?}: only {psnr:.1} dB");
    let recovery = Recovery {
        arrived: arrived.expect("last change arrived"),
        complete: sim.arrivals.last().unwrap().at.as_millis() as u64 - stop,
        worst_delay: (*sim.sorted_rtts(stop, stop + WATCH).last().unwrap())
            .max(*sim.sorted_trips(stop, stop + WATCH).last().unwrap()),
        keyframes: sim.arrivals[before..].iter().filter(|a| a.keyframe).count(),
    };
    println!("{net:?}: {recovery:?}, {psnr:.1} dB");
    recovery
}

fn check(net: Net, recovery: &Recovery) {
    let (arrived, complete) = if net == M3 { (1_000, 5_000) } else { (2_000, 10_000) };
    assert!(recovery.arrived <= arrived && recovery.worst_delay <= arrived && recovery.complete <= complete);
}

/// One frame of scrolling follows `active` a moment later.
const STOP: u64 = 8_040;

fn after_scrolling(net: Net) {
    let recovery = recover(net, scrolling(1_600, |now| now < 8_000), STOP);
    check(net, &recovery);
    assert_eq!(recovery.keyframes, 1, "only the blurred one");
}

#[test]
fn small_picture_gets_sharp_at_3_mbps() {
    after_scrolling(M3);
}

#[test]
fn small_picture_gets_sharp_at_1_mbps() {
    after_scrolling(M1);
}

/// Shows `frame(n)` at `n * every` ms, for `n < count`.
fn slides(every: u64, count: u64, frame: impl Fn(u64) -> RawFrame + 'static) -> Screen {
    Box::new(move |now| (now.is_multiple_of(every) && now / every < count).then(|| frame(now / every)))
}

/// Single new pages keep the full size, but not the full quality.
fn after_turning_pages(net: Net) {
    let recovery = recover(net, slides(3_000, 4, |n| text_page(WIDTH, HEIGHT, n as usize * 1_000)), 9_001);
    check(net, &recovery);
    assert_eq!(recovery.keyframes, 0);
}

#[test]
fn full_size_picture_gets_sharp_at_3_mbps() {
    after_turning_pages(M3);
}

#[test]
fn full_size_picture_gets_sharp_at_1_mbps() {
    after_turning_pages(M1);
}

fn noise(seed: u64) -> RawFrame {
    let mut state = seed + 1;
    let mut next = || {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (state >> 56) as u8
    };
    gray_frame(WIDTH, HEIGHT, (0..WIDTH * HEIGHT).map(|_| next()).collect())
}

/// openh264 cannot get noise near its bitrate, and then skips frames for long.
/// The frames sent before the last change are too big to check delays.
#[test]
fn picture_gets_sharp_after_noise() {
    let screen = slides(100, 51, |n| if n < 50 { noise(n) } else { text_page(WIDTH, HEIGHT, 0) });
    let recovery = recover(M3, screen, 5_001);
    assert!(recovery.complete <= 10_000);
}

/// A new page interrupts the bands and must not get blurred again itself.
#[test]
fn interrupted_sharpening_is_finished_later() {
    const INTERRUPT: u64 = STOP + 3_000;
    let mut scroll = scrolling(1_600, |now| now < 8_000);
    let screen: Screen =
        Box::new(move |now| if now == INTERRUPT { Some(text_page(WIDTH, HEIGHT, 50_000)) } else { scroll(now) });
    let recovery = recover(M1, screen, INTERRUPT + 1);
    check(M1, &recovery);
    assert_eq!(recovery.keyframes, 0);
}

/// Another display size needs a new encoder while bands are due.
#[test]
fn sharpening_follows_a_new_display_size() {
    const SWITCH: u64 = STOP + 3_000;
    let mut scroll = scrolling(1_600, |now| now < 8_000);
    let mut screen: Screen =
        Box::new(move |now| if now == SWITCH { Some(text_page(1_920, 1_080, 0)) } else { scroll(now) });
    let mut sim = Sim::new(M1, 100, HIGH, openh264_factory());
    let shown = decoding(&mut sim);
    sim.run(SWITCH + 10_000, &mut screen);
    let shown = shown.borrow();
    let psnr = plane_psnr(&shown.as_ref().unwrap().data, &text_page(1_920, 1_080, 0).data, 1_920 * 1_080);
    assert!(sim.link.lock().is_idle() && psnr >= 38.0, "{psnr:.1} dB");
}

/// Each pause is long enough to start sharpening, which the next change stops.
fn with_pauses(net: Net) {
    let mut sim = Sim::new(net, 100, HIGH, openh264_factory());
    let mut screen = scrolling(1_600, |now| now % 3_500 < 2_000);
    sim.run(21_000, &mut screen);
    let limit = if net == M3 { 1_000 } else { 2_000 };
    let rtts = sim.sorted_rtts(3_500, 21_000);
    println!("{net:?}: worst {} ms", rtts.last().unwrap());
    assert!(*rtts.last().unwrap() <= limit);
    for start in (4_000..21_000).step_by(3_500) {
        let frames = sim.arrived(start, start + 2_000).count();
        println!("{start}: {frames} frames");
        assert!(frames >= 3, "the page must move, even after a blurred and a smaller keyframe");
    }
}

#[test]
fn scrolling_with_pauses_stays_responsive() {
    with_pauses(M3);
    with_pauses(M1);
}

/// What is typed while the picture gets sharp shows with the next band.
#[test]
fn small_changes_show_between_bands() {
    const TYPED: u64 = STOP + 2_800;
    let mut page = None;
    let mut scroll = scrolling(1_600, |now| now < 8_000);
    let screen: Screen = Box::new(move |now| {
        if let Some(frame) = scroll(now) {
            page = Some(frame);
            return page.clone();
        }
        (now == TYPED).then(|| {
            let mut frame = page.clone().unwrap();
            for y in 1_200..1_240 {
                frame.data[y * WIDTH as usize + 200..][..40].fill(0);
            }
            frame.minor_change = true;
            frame
        })
    });
    let mut sim = Sim::new(M1, 100, HIGH, openh264_factory());
    let shown = decoding(&mut sim);
    let (mut screen, _) = recording(screen);
    sim.run(TYPED, &mut screen);
    let before = sim.arrivals.len();
    // The one on its way does not have it yet.
    while sim.arrivals.len() < before + 2 {
        sim.run(1, &mut screen);
    }
    let typed = shown.borrow().as_ref().unwrap().data[1_220 * WIDTH as usize + 220];
    assert!(typed < 60, "luma {typed}");
    println!("visible after {} ms", sim.now.as_millis() as u64 - TYPED);
}
