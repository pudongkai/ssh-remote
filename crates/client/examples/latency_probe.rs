//! Measures how a session behaves over time: a controller without a window
//! that logs every video frame and ping, and acts on the test page
//! `scripts/latency/scene.html` shown on the remote desktop.
//!
//!   latency_probe --scene scroll --out run1 -- ssh -T box '<host bridge command>'
//!
//! Phases: `idle` (nothing moves), `active` (the scene runs; for `drag` the
//! probe drags the test window), `tail` (the scene has been stopped). It clicks
//! every 2 seconds during `idle` and `active`; the page answers each click by
//! changing the squares that are read back from the decoded picture.
//!
//! With `--control`, `--link-at` and `--link-to` it changes the simulated link
//! during `active`, through the control file of `scripts/latency/weak-link.py`.
//!
//! Writes `<out>.csv`, one event per line with the local Unix time in µs:
//!   frame,recv_us,seq,capture_ts_us(host clock),keyframe,bytes,width,height
//!   seen,recv_us,seq,decoded_us,counter,running,window_x(0..1 or empty)
//!   rtt,sent_us,rtt_us
//!   link,time_us,kbps rtt_ms (the new condition)
//!   click|start|stop|phase|drag,time_us,value
//! and `<out>-<phase>.bmp`, the last picture of each phase in its decoded size.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use clap::{Parser, ValueEnum};
use crossbeam_channel::{unbounded, Receiver, Sender};
use openh264::decoder::{DecodedYUV, Decoder};
use openh264::formats::YUVSource;
use sshr_proto::time::{elapsed_us, now_us};
use sshr_proto::{Connection, FrameReader, Hello, Message, MouseButtonKind, Quality, VideoFrame};

const PING_EVERY: Duration = Duration::from_millis(200);
const CLICK_EVERY: Duration = Duration::from_secs(2);
const DRAG_EVERY: Duration = Duration::from_millis(16);
/// The tail ends after this many round trips in a row close to the quickest one.
const CALM_PINGS: u32 = 10;
const CALM_MARGIN: Duration = Duration::from_millis(50);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);

/// Where the page is clicked, as fractions of the screen: left half advances
/// the counter, right half starts and stops the scene.
const COUNT_AT: (f32, f32) = (0.12, 0.7);
const RUN_AT: (f32, f32) = (0.88, 0.7);

/// Squares of `scene.html`: 5% of the width each.
const MARKS: usize = 5;
const MARK_WIDTH: f32 = 0.05;

#[derive(Debug, Clone, Copy, PartialEq, ValueEnum)]
enum Scene {
    /// Connect, take a picture and leave without touching anything.
    Look,
    Static,
    Scroll,
    Video,
    Drag,
}

#[derive(Parser)]
struct Args {
    #[arg(long, value_enum)]
    scene: Scene,
    #[arg(long, default_value_t = 10)]
    idle: u64,
    #[arg(long, default_value_t = 30)]
    active: u64,
    /// Shortest tail; it lasts until the page is seen stopped and round trips
    /// are back to normal, at most `--tail-max`.
    #[arg(long, default_value_t = 12)]
    tail: u64,
    #[arg(long, default_value_t = 90)]
    tail_max: u64,
    /// Point on the title bar of the test window for `drag`, as fractions of the screen.
    #[arg(long, num_args = 2, default_values_t = [0.3, 0.15])]
    grab: Vec<f32>,
    #[arg(long, default_value_t = 30)]
    fps: u32,
    /// Control file that weak-link.py was started with.
    #[arg(long, requires_all = ["link_at", "link_to"])]
    control: Option<PathBuf>,
    /// Seconds after the start of `active` at which the link changes.
    #[arg(long, requires = "control")]
    link_at: Option<u64>,
    /// Bandwidth (0: unlimited) and added round trip after the change.
    #[arg(long, num_args = 2, value_names = ["KBPS", "RTT_MS"], requires = "control")]
    link_to: Vec<u32>,
    /// Prefix of the output files.
    #[arg(long)]
    out: PathBuf,
    /// Command whose stdio carries the protocol.
    #[arg(last = true, required = true)]
    command: Vec<String>,
}

#[derive(Clone)]
struct Log(Arc<Mutex<BufWriter<File>>>);

impl Log {
    fn line(&self, text: String) {
        let _ = writeln!(self.0.lock().unwrap(), "{text}");
    }

    fn event(&self, what: &str, value: &str) {
        self.line(format!("{what},{},{value}", now_us()));
    }
}

/// What the latest decoded picture shows.
#[derive(Default, Clone)]
struct Seen {
    frames: u64,
    counter: u8,
    running: bool,
    picture: Arc<Picture>,
}

/// A link change that is due at `at`.
struct LinkChange {
    at: Instant,
    control: PathBuf,
    condition: String,
}

struct Probe {
    args: Args,
    conn: Connection,
    log: Log,
    seen: Arc<Mutex<Seen>>,
    video: Sender<(u64, VideoFrame)>,
    next_ping: Instant,
    /// Whether the host wants every frame confirmed.
    confirm_video: bool,
    link_change: Option<LinkChange>,
    /// Pictures being written, off this thread so that it keeps confirming frames.
    saving: Vec<JoinHandle<Result<()>>>,
    /// Quickest round trip so far, and how many in a row were close to it.
    best_rtt_us: u64,
    calm_pings: u32,
}

impl Probe {
    /// Handles incoming messages and sends pings until `until`.
    fn run_until(&mut self, until: Instant) -> Result<()> {
        loop {
            let now = Instant::now();
            if now >= until {
                return Ok(());
            }
            if now >= self.next_ping {
                self.send(Message::Ping { ts_us: now_us() })?;
                self.next_ping = now + PING_EVERY;
            }
            self.change_link_if_due(now)?;
            let link_at = self.link_change.as_ref().map_or(until, |c| c.at);
            let wait = until.min(self.next_ping).min(link_at).saturating_duration_since(Instant::now());
            match self.conn.incoming.recv_timeout(wait) {
                Ok(msg) => self.handle(msg)?,
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                Err(_) => bail!("remote closed the stream"),
            }
        }
    }

    /// Starts the clock of `--link-at`; called when the scene starts moving.
    fn schedule_link_change(&mut self) {
        if let (Some(control), Some(after), [kbps, rtt_ms]) = (&self.args.control, self.args.link_at, &self.args.link_to[..]) {
            self.link_change = Some(LinkChange {
                at: Instant::now() + Duration::from_secs(after),
                control: control.clone(),
                condition: format!("{kbps} {rtt_ms}"),
            });
        }
    }

    fn change_link_if_due(&mut self, now: Instant) -> Result<()> {
        if let Some(change) = self.link_change.take_if(|c| c.at <= now) {
            write_control(&change.control, &change.condition)?;
            self.log.event("link", &change.condition);
        }
        Ok(())
    }

    fn handle(&mut self, msg: Message) -> Result<()> {
        match msg {
            Message::VideoFrame(f) => {
                let at = now_us();
                if self.confirm_video {
                    self.send(f.ack())?;
                }
                let (key, bytes) = (u8::from(f.keyframe), f.data.len());
                self.log.line(format!("frame,{at},{},{},{key},{bytes},{},{}", f.seq, f.capture_ts_us, f.width, f.height));
                let _ = self.video.send((at, f));
            }
            Message::Pong { ts_us } => {
                let rtt = elapsed_us(ts_us);
                self.log.line(format!("rtt,{ts_us},{rtt}"));
                self.best_rtt_us = self.best_rtt_us.min(rtt);
                let calm = rtt <= self.best_rtt_us + CALM_MARGIN.as_micros() as u64;
                self.calm_pings = if calm { self.calm_pings + 1 } else { 0 };
            }
            Message::Ping { ts_us } => self.send(Message::Pong { ts_us })?,
            Message::Bye { message } | Message::Error { message } => bail!("remote ended the session: {message}"),
            Message::HostNotice { kind } => self.log.event("notice", &format!("{kind:?}")),
            _ => {}
        }
        Ok(())
    }

    fn send(&self, msg: Message) -> Result<()> {
        self.conn.queue.send(msg).context("remote closed the stream")
    }

    fn move_to(&self, (x, y): (f32, f32)) -> Result<()> {
        self.send(Message::MouseMove { x, y })
    }

    fn button(&self, down: bool) -> Result<()> {
        self.send(Message::MouseButton { button: MouseButtonKind::Left, down })
    }

    fn click(&self, at: (f32, f32)) -> Result<()> {
        self.move_to(at)?;
        self.button(true)?;
        self.button(false)
    }

    /// Runs one phase, clicking the counter every `CLICK_EVERY`.
    fn click_phase(&mut self, name: &str, length: Duration, expected: &mut u8) -> Result<()> {
        self.log.event("phase", name);
        let end = Instant::now() + length;
        let mut next = Instant::now() + CLICK_EVERY / 2;
        while next < end {
            self.run_until(next)?;
            *expected = (*expected + 1) % 16;
            self.log.event("click", &expected.to_string());
            self.click(COUNT_AT)?;
            next += CLICK_EVERY;
        }
        self.run_until(end)
    }

    /// Drags the test window sideways; the sweep speed varies so that the
    /// picture can be matched to the pointer at any delay.
    fn drag_phase(&mut self, length: Duration) -> Result<()> {
        let (x0, y0) = (self.args.grab[0], self.args.grab[1]);
        self.move_to((x0, y0))?;
        self.run_until(Instant::now() + Duration::from_millis(300))?;
        self.button(true)?;
        self.log.event("start", "drag");
        self.schedule_link_change();
        let begin = Instant::now();
        while begin.elapsed() < length {
            let t = begin.elapsed().as_secs_f32();
            let x = x0 + 0.08 * (2.0 - (1.7 * t).cos() - (0.61 * t).cos());
            self.log.event("drag", &format!("{x:.5}"));
            self.move_to((x, y0))?;
            self.run_until(Instant::now() + DRAG_EVERY)?;
        }
        self.picture("active");
        // Put the window back where the next run expects it.
        self.log.event("drag", &format!("{x0:.5}"));
        self.move_to((x0, y0))?;
        self.log.event("stop", "drag");
        self.button(false)
    }

    /// Waits until the stopped page has been seen and the link is quiet again.
    fn tail(&mut self, scene: Scene) -> Result<()> {
        self.log.event("phase", "tail");
        let begin = Instant::now();
        let (min, max) = (Duration::from_secs(self.args.tail), Duration::from_secs(self.args.tail_max));
        loop {
            self.run_until(Instant::now() + Duration::from_millis(100))?;
            let stopped = scene == Scene::Drag || !self.seen.lock().unwrap().running;
            let caught_up = self.video.is_empty() && self.calm_pings >= CALM_PINGS;
            if (begin.elapsed() >= min && stopped && caught_up) || begin.elapsed() >= max {
                return Ok(());
            }
        }
    }

    fn first_picture(&mut self) -> Result<Seen> {
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        while Instant::now() < deadline {
            self.run_until(Instant::now() + Duration::from_millis(50))?;
            let seen = self.seen.lock().unwrap().clone();
            if seen.frames > 0 {
                return Ok(seen);
            }
        }
        bail!("no picture within {}s", CONNECT_TIMEOUT.as_secs())
    }

    /// Saves the latest picture as `<out>-<name>.bmp`.
    fn picture(&mut self, name: &str) {
        let mut path = self.args.out.clone().into_os_string();
        path.push(format!("-{name}.bmp"));
        let picture = self.seen.lock().unwrap().picture.clone();
        self.saving.push(thread::spawn(move || {
            std::fs::write(&path, picture.to_bmp()).with_context(|| format!("write {}", path.display()))
        }));
    }

    fn run(&mut self) -> Result<()> {
        self.log.event("phase", "connect");
        let first = self.first_picture()?;
        self.picture("first");
        let scene = self.args.scene;
        if scene == Scene::Look {
            return Ok(());
        }
        if first.running {
            bail!("the test page is still running from an earlier measurement");
        }
        let active = Duration::from_secs(self.args.active);
        if scene == Scene::Drag {
            self.log.event("phase", "idle");
            self.run_until(Instant::now() + Duration::from_secs(self.args.idle))?;
            self.log.event("phase", "active");
            self.drag_phase(active)?;
        } else {
            let mut expected = first.counter;
            self.click_phase("idle", Duration::from_secs(self.args.idle), &mut expected)?;
            if scene != Scene::Static {
                self.log.event("start", "click");
                self.click(RUN_AT)?;
            }
            self.schedule_link_change();
            self.click_phase("active", active, &mut expected)?;
            self.picture("active");
            self.log.event("stop", "click");
            if scene != Scene::Static {
                self.click(RUN_AT)?;
            }
        }
        self.tail(scene)?;
        self.picture("tail");
        Ok(())
    }
}

/// Decodes every frame and records what the page shows in it.
fn decode_loop(frames: Receiver<(u64, VideoFrame)>, log: Log, seen: Arc<Mutex<Seen>>) {
    let mut decoder = Decoder::new().expect("H.264 decoder");
    let mut last_picture: Option<Instant> = None;
    for (recv_us, frame) in frames.iter() {
        let yuv = match decoder.decode(&frame.data) {
            Ok(Some(yuv)) => yuv,
            Ok(None) => continue,
            Err(e) => {
                log.event("decode_error", &format!("{e}").replace([',', '\n'], " "));
                continue;
            }
        };
        let bits: Vec<bool> = (0..MARKS).map(|i| mark_is_white(&yuv, i)).collect();
        let counter = (0..4).fold(0u8, |n, i| n | u8::from(bits[i]) << i);
        let window = window_left(&yuv).map(|x| format!("{x:.5}")).unwrap_or_default();
        log.line(format!("seen,{recv_us},{},{},{counter},{},{window}", frame.seq, now_us(), u8::from(bits[4])));
        let mut seen = seen.lock().unwrap();
        seen.frames += 1;
        (seen.counter, seen.running) = (counter, bits[4]);
        // Pictures are only for looking at afterwards; a few per second do,
        // plus the newest one whenever nothing is waiting.
        if frames.is_empty() || last_picture.is_none_or(|t| t.elapsed() > Duration::from_millis(300)) {
            seen.picture = Arc::new(Picture::copy(&yuv));
            last_picture = Some(Instant::now());
        }
    }
}

fn mark_is_white(yuv: &DecodedYUV<'_>, index: usize) -> bool {
    let (w, _) = yuv.dimensions();
    let size = w as f32 * MARK_WIDTH;
    let (x, y) = (((index as f32 + 0.5) * size) as usize, (size / 2.0) as usize);
    yuv.y()[y * yuv.strides().0 + x] > 128
}

/// Left edge of the magenta window of the `drag` scene, as a fraction of the width.
fn window_left(yuv: &DecodedYUV<'_>) -> Option<f32> {
    let (w, h) = yuv.dimensions();
    let (_, us, vs) = yuv.strides();
    let row = h / 2 * 2 / 5;
    let magenta = |x: usize| yuv.u()[row * us + x] > 170 && yuv.v()[row * vs + x] > 170;
    // A run of matching samples, so that a lone coloured pixel does not count.
    (0..w / 2 - 16).find(|&x| (0..16).all(|i| magenta(x + i))).map(|x| x as f32 / (w / 2) as f32)
}

/// A copy of a decoded picture; converting it is left to the time it is saved,
/// so that decoding is not held up.
#[derive(Default)]
struct Picture {
    width: usize,
    height: usize,
    /// Y, U and V without row padding.
    planes: [Vec<u8>; 3],
}

impl Picture {
    fn copy(yuv: &DecodedYUV<'_>) -> Self {
        let (width, height) = yuv.dimensions();
        let (ys, us, vs) = yuv.strides();
        let plane = |data: &[u8], stride: usize, w: usize, h: usize| {
            data.chunks(stride).take(h).flat_map(|row| &row[..w]).copied().collect::<Vec<u8>>()
        };
        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        let planes = [plane(yuv.y(), ys, width, height), plane(yuv.u(), us, cw, ch), plane(yuv.v(), vs, cw, ch)];
        Picture { width, height, planes }
    }

    /// 24-bit BMP in the picture's own size.
    fn to_bmp(&self) -> Vec<u8> {
        let (w, h) = (self.width, self.height);
        let [ys, us, vs] = &self.planes;
        let row_len = (w * 3).div_ceil(4) * 4;
        let mut out = Vec::with_capacity(54 + row_len * h);
        out.extend_from_slice(b"BM");
        for v in [54 + row_len * h, 0, 54, 40, w, h, 1 | 24 << 16, 0, row_len * h, 0, 0, 0, 0] {
            out.extend_from_slice(&(v as u32).to_le_bytes());
        }
        for y in (0..h).rev() {
            let start = out.len();
            for x in 0..w {
                let chroma = y / 2 * w.div_ceil(2) + x / 2;
                let l = 1.164 * (f32::from(ys[y * w + x]) - 16.0);
                let (u, v) = (f32::from(us[chroma]) - 128.0, f32::from(vs[chroma]) - 128.0);
                out.extend([l + 2.1 * u, l - 0.21 * u - 0.53 * v, l + 1.79 * v].map(|c| c.clamp(0.0, 255.0) as u8));
            }
            out.resize(start + row_len, 0);
        }
        out
    }
}

/// Replaces the control file in one step, so that the relay never reads half of it.
fn write_control(path: &Path, condition: &str) -> Result<()> {
    let mut new = path.to_path_buf().into_os_string();
    new.push(".new");
    std::fs::write(&new, format!("{condition}\n"))
        .and_then(|()| std::fs::rename(&new, path))
        .with_context(|| format!("write {}", path.display()))
}

/// Starts the remote command and shakes hands. Also returns whether the host
/// wants frames confirmed; if so, the client has announced that it does.
fn connect(args: &Args) -> Result<(Connection, std::process::Child, bool)> {
    let mut child = Command::new(&args.command[0])
        .args(&args.command[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .with_context(|| format!("run {}", args.command[0]))?;
    let mut reader = FrameReader::new(child.stdout.take().expect("piped stdout"));
    reader.find_magic().context("no sshr stream from the remote command")?;
    let conn = Connection::spawn(reader, child.stdin.take().expect("piped stdin"));
    conn.queue.send(Message::Hello(Hello::new(0, Quality::High, args.fps)))?;
    let ack = match conn.incoming.recv_timeout(CONNECT_TIMEOUT)? {
        Message::HelloAck(ack) => ack,
        other => bail!("unexpected reply {other:?}"),
    };
    let confirm_video = ack.supports_video_ack();
    if confirm_video {
        conn.queue.send(Message::VideoAck { next_seq: 0 })?;
    }
    let state = if confirm_video { "enabled" } else { "disabled: not supported by this host version" };
    eprintln!("connected: host {} on {:?}, video confirmation {state}", ack.host_version, ack.host_os);
    Ok((conn, child, confirm_video))
}

/// Rejects a link change that would never happen.
fn check_link_change(args: &Args) -> Result<()> {
    if args.link_at.is_some_and(|at| args.scene == Scene::Look || at >= args.active) {
        bail!("--link-at must be less than --active, and needs a scene other than `look`");
    }
    Ok(())
}

fn main() -> Result<()> {
    let args = Args::parse();
    check_link_change(&args)?;
    let log = Log(Arc::new(Mutex::new(BufWriter::new(File::create(args.out.with_extension("csv"))?))));
    let (conn, mut child, confirm_video) = connect(&args)?;
    let seen = Arc::new(Mutex::new(Seen::default()));
    let (video, frames) = unbounded();
    let decoder = thread::spawn({
        let (log, seen) = (log.clone(), seen.clone());
        move || decode_loop(frames, log, seen)
    });
    let mut probe = Probe {
        args,
        conn,
        log: log.clone(),
        seen,
        video,
        next_ping: Instant::now(),
        confirm_video,
        link_change: None,
        saving: Vec::new(),
        best_rtt_us: u64::MAX,
        calm_pings: 0,
    };
    let result = probe.run();
    log.event("phase", "end");
    // Held buttons are released by the host when the session ends; saying so
    // covers a drag that was cut short.
    let _ = probe.send(Message::ReleaseAll);
    let _ = probe.send(Message::Bye { message: "measurement finished".into() });
    let Probe { conn, video, saving, .. } = probe;
    drop(video);
    conn.queue.close();
    let _ = decoder.join();
    log.0.lock().unwrap().flush()?;
    thread::sleep(Duration::from_millis(500));
    let _ = child.kill();
    let _ = child.wait();
    for picture in saving {
        picture.join().expect("save a picture")?;
    }
    result
}
