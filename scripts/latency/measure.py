#!/usr/bin/env python3
"""Measures remote desktop latency to a Windows host over simulated slow links.

  measure.py run HOST --video FILE.mp4 --out DIR [--scenes a,b] [--links a,b] [--repeat N]
                 [--active SECONDS] [--rcvbuf BYTES] [--probe PATH] [--change-at SECONDS --change-to LINK]
  measure.py report DIR            table from the logs in DIR
  measure.py series DIR/RUN.csv    one line per second of a run
  measure.py clean HOST            closes the test page and removes its files

HOST is an ssh destination that logs in without a prompt and runs the sshr
host. `run` copies scene.html and the video to `sshr-latency` in the remote
home directory and shows them on the desktop in Edge under a separate profile,
started by a temporary scheduled task (a process started by sshd cannot reach
the desktop). It stops if somebody else is connected to the host, and cleans up
at the end. With --change-at, every run switches from its link to LINK that
many seconds after the scene starts. Build the probe first:

  cargo build --release -p sshr-client --example latency_probe
"""
import argparse
import csv
import json
import os
import shlex
import statistics
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
PROBE = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")) / "release/examples/latency_probe"
BRIDGE = r".\AppData\Local\Programs\SSHRemote\sshr.exe host bridge"
REMOTE_DIR = "sshr-latency"
TASK = "sshr-latency"

# name: (kbit/s, added round trip in ms); None connects without the relay.
LINKS = {"normal": None, "relay": (0, 0), "3m50": (3000, 50), "1m150": (1000, 150), "lat150": (0, 150)}
SCENES = ["static", "scroll", "video", "drag"]

# The service and the host it starts; a connected session adds a bridge.
IDLE_SSHR_PROCESSES = 2
# A round trip this much above the idle median counts as recovered.
RECOVERED_US = 50_000
# Longest time a run takes besides the changing phase.
RUN_OVERHEAD_SECONDS = 370


def ssh(host, command, stdin=None, check=True):
    done = subprocess.run(["ssh", "-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=20", host, command],
                          input=stdin, capture_output=True, timeout=120)
    if check and done.returncode:
        sys.exit(f"remote command failed ({done.returncode}): {command}\n{done.stderr.decode(errors='replace')}")
    return done.stdout.decode("utf-8", errors="replace")


def powershell(host, script, check=True):
    return ssh(host, "powershell -NoProfile -ExecutionPolicy Bypass -Command -", script.encode() + b"\n", check)


def close_page(host):
    # `$PID` is this shell, whose own command line does not name the profile.
    powershell(host, "Get-CimInstance Win32_Process -Filter \"Name='msedge.exe'\" | "
                     f"? {{ $_.CommandLine -like '*{REMOTE_DIR}*' }} | "
                     "% { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }", check=False)


def clean(host):
    close_page(host)
    time.sleep(2)
    ssh(host, f"schtasks /delete /tn {TASK} /f & rmdir /s /q {REMOTE_DIR}", check=False)
    left = ssh(host, f"if exist {REMOTE_DIR} (echo left) else (echo gone)")
    print("remote files:", left.strip())


def upload(host, video):
    ssh(host, f"if not exist {REMOTE_DIR} mkdir {REMOTE_DIR}")
    for source, name in ((HERE / "scene.html", "scene.html"), (video, "motion.mp4")):
        subprocess.run(["scp", "-O", "-q", "-o", "BatchMode=yes", str(source), f"{host}:{REMOTE_DIR}/{name}"], check=True)


def edge_command(scene, window):
    """Each scene has its own profile: a second window of a running Edge would
    ignore the window options."""
    options = [
        f'--user-data-dir="%D%\\{scene}"',
        "--no-first-run --no-default-browser-check --disable-sync --disable-features=Translate",
        "--autoplay-policy=no-user-gesture-required",
        window,
        f'--app="file:///%D:\\=/%/scene.html?scene={scene}"',
    ]
    return r'start "" "%ProgramFiles(x86)%\Microsoft\Edge\Application\msedge.exe" ' + " ".join(options)


def open_page(host, scene):
    """Shows the scene. The drag window gets a full-screen page behind it, so
    that no click can reach a window that was there before."""
    lines = ["@echo off", f"set D=%USERPROFILE%\\{REMOTE_DIR}"]
    if scene == "drag":
        # Windows leaves the window opened first in front.
        lines += [edge_command("drag", "--window-size=900,600 --window-position=300,150"), "ping -n 6 127.0.0.1 >nul",
                  edge_command("static", "--start-fullscreen")]
    else:
        lines.append(edge_command(scene, "--start-fullscreen"))
    close_page(host)
    ssh(host, f"more > {REMOTE_DIR}\\open.cmd", "\r\n".join(lines).encode() + b"\r\n")
    ssh(host, f'schtasks /create /tn {TASK} /tr "%USERPROFILE%\\{REMOTE_DIR}\\open.cmd" /sc once /st 00:00 /it /f'
              f" && schtasks /run /tn {TASK}")
    time.sleep(15)


def wait_unused(host):
    """Exits unless the host has no session; a new one would replace it."""
    for _ in range(10):
        count = ssh(host, 'tasklist /fi "imagename eq sshr.exe" /fo csv /nh').count("sshr.exe")
        if count <= IDLE_SSHR_PROCESSES:
            return
        time.sleep(2)
    sys.exit("somebody is connected to the host, stopping")


def clock_offset_us(host):
    """Remote clock minus local clock. The remote end prints its time over and
    over; the line that travelled fastest gives the offset, too small by the
    one-way delay of the real network."""
    script = ("1..40 | % { [Console]::Out.WriteLine([long](([DateTime]::UtcNow.Ticks - 621355968000000000) / 10)); "
              "Start-Sleep -Milliseconds 30 }")
    proc = subprocess.Popen(["ssh", "-T", "-n", "-o", "BatchMode=yes", host, f'powershell -NoProfile -Command "{script}"'],
                            stdout=subprocess.PIPE)
    ahead = max((int(line) - time.time_ns() // 1000 for line in iter(proc.stdout.readline, b"")),
                default=None)
    proc.wait(timeout=20)
    if proc.returncode or ahead is None:
        sys.exit("cannot read the remote clock")
    return ahead


def proxy_option(link, rcvbuf, control):
    """ssh option that connects through the relay."""
    kbps, rtt = LINKS[link]
    relay = [sys.executable, str(HERE / "weak-link.py"), "--kbps", str(kbps), "--rtt-ms", str(rtt)]
    if rcvbuf is not None:
        relay += ["--rcvbuf", str(rcvbuf)]
    if control:
        relay += ["--control", str(control)]
    # ssh expands `%` in the command.
    return "ProxyCommand=" + " ".join(shlex.quote(a).replace("%", "%%") for a in relay) + " %h %p"


def probe_command(args, scene, link, out):
    probe = [str(args.probe.resolve()), "--scene", scene, "--out", str(out), "--active", str(args.active)]
    if scene == "drag":
        probe += ["--grab", *map(str, args.grab)]
    control = None
    if args.change_to:
        control = out.with_suffix(".link").resolve()
        probe += ["--control", str(control), "--link-at", str(args.change_at), "--link-to", *map(str, LINKS[args.change_to])]
    ssh_args = ["ssh", "-T", "-o", "Compression=no", "-o", "BatchMode=yes"]
    if LINKS[link]:
        ssh_args += ["-o", proxy_option(link, args.rcvbuf, control)]
    return [*probe, "--", *ssh_args, args.host, BRIDGE]


def run_one(args, scene, link, index):
    out = args.out / f"{scene}-{link}-{index}"
    wait_unused(args.host)
    meta = {"scene": scene, "link": link, "started": time.strftime("%H:%M:%S"),
            "clock_offset_us": clock_offset_us(args.host), "load_before": os.getloadavg()[0]}
    code = subprocess.run(probe_command(args, scene, link, out), timeout=RUN_OVERHEAD_SECONDS + args.active).returncode
    meta |= {"load_after": os.getloadavg()[0], "exit": code}
    out.with_suffix(".json").write_text(json.dumps(meta))
    print(row(out.with_suffix(".csv")), flush=True)


def check_run(args):
    """Rejects options that would only fail, or be ignored, during the runs."""
    if not args.probe.is_file():
        sys.exit(f"no measuring program at {args.probe}")
    links = args.links.split(",")
    if unknown := [link for link in links if link not in LINKS]:
        sys.exit(f"unknown link: {', '.join(unknown)}")
    if (args.change_at is None) != (args.change_to is None):
        sys.exit("--change-at and --change-to go together")
    if args.change_to:
        if not 0 <= args.change_at < args.active:
            sys.exit("--change-at must be less than --active")
        if direct := [link for link in links if not LINKS[link]]:
            sys.exit(f"{', '.join(direct)} does not use the relay, so it cannot change; `relay` is the unlimited link")


def run(args):
    check_run(args)
    args.out.mkdir(parents=True, exist_ok=True)
    try:
        wait_unused(args.host)
        upload(args.host, args.video)
        print(HEADER, flush=True)
        for scene in args.scenes.split(","):
            open_page(args.host, scene)
            for link in args.links.split(","):
                for index in range(args.first, args.first + args.repeat):
                    run_one(args, scene, link, index)
    finally:
        if not args.keep:
            clean(args.host)


class Run:
    """One log, with frames as dicts and all times in local microseconds."""

    def __init__(self, path):
        self.meta = json.loads(path.with_suffix(".json").read_text())
        offset = self.meta["clock_offset_us"]
        self.frames, self.seen, self.rtt, self.events = [], [], [], []
        for r in csv.reader(path.open()):
            if r[0] == "frame":
                # Older logs have no picture size.
                size = (int(r[6]), int(r[7])) if len(r) >= 8 else None
                self.frames.append({"at": int(r[1]), "seq": int(r[2]), "made": int(r[3]) - offset,
                                    "key": r[4] == "1", "bytes": int(r[5]), "size": size})
            elif r[0] == "seen":
                self.seen.append({"at": int(r[1]), "decoded": int(r[3]), "counter": int(r[4]),
                                  "running": r[5] == "1", "x": float(r[6]) if r[6] else None})
            elif r[0] == "rtt":
                self.rtt.append((int(r[1]), int(r[2])))
            else:
                self.events.append((r[0], int(r[1]), r[2]))
        self.phase = {v: t for k, t, v in self.events if k == "phase"}
        self.stop = next((t for k, t, _ in self.events if k == "stop"), None)

    def span(self, name):
        order = ["idle", "active", "tail", "end"]
        return self.phase[name], self.phase[order[order.index(name) + 1]]

    def rtts(self, name):
        start, end = self.span(name)
        return [r for t, r in self.rtt if start <= t < end]

    def fps(self, name):
        start, end = self.span(name)
        return sum(start <= f["at"] < end for f in self.frames) / ((end - start) / 1e6)

    def kbps_sent(self, name):
        """Encoder output by capture time, in kbit/s."""
        start, end = self.span(name)
        return sum(f["bytes"] for f in self.frames if start <= f["made"] < end) * 8000 / (end - start)

    def ages(self, name):
        """Capture to complete arrival, for frames captured during the phase."""
        start, end = self.span(name)
        return [f["at"] - f["made"] for f in self.frames if start <= f["made"] < end]

    def in_flight(self, name):
        """Bytes of video captured but not yet received, sampled every 100 ms."""
        start, end = self.span(name)
        return [sum(f["bytes"] for f in self.frames if f["made"] <= t < f["at"]) for t in range(start, end, 100_000)]

    def responses(self, name):
        """Click to arrival of the first frame that shows it; None if never seen."""
        start, end = self.span(name)
        clicks = [(t, i + 1) for i, (t, _) in enumerate((t, v) for k, t, v in self.events if k == "click")]
        total, last, reached = 0, self.seen[0]["counter"], []
        for s in self.seen:
            total += (s["counter"] - last) % 16
            last = s["counter"]
            reached.append((total, s["at"]))
        first = lambda n: next((at for total, at in reached if total >= n), None)
        return [at - t if (at := first(n)) else None for t, n in clicks if start <= t < end]

    def drag_lag(self):
        """Delay at which the window's position best matches the pointer's."""
        path = [(t, float(v)) for k, t, v in self.events if k == "drag"]
        seen = [(s["at"], s["x"]) for s in self.seen if s["x"] is not None and s["at"] > path[0][0]]
        if len(seen) < 10:
            return None

        def pointer(t):
            low, high = 0, len(path) - 1
            while low < high:
                mid = (low + high + 1) // 2
                low, high = (mid, high) if path[mid][0] <= t else (low, mid - 1)
            return path[low][1]

        def error(lag):
            # The grab point keeps a constant distance to the window's edge.
            gaps = [x - pointer(t - lag) for t, x in seen]
            return statistics.pvariance(gaps)

        coarse = min(range(0, 40_000_000, 100_000), key=error)
        return min(range(max(0, coarse - 100_000), coarse + 100_000, 10_000), key=error)

    def recovery(self):
        """After the stop: (stopped picture arrived, round trips back to normal)."""
        if self.stop is None:
            return None, None
        if self.meta["scene"] == "drag":
            sent = [f["at"] for f in self.frames if self.stop <= f["at"] and f["made"] <= self.stop]
            shown = (max(sent) if sent else self.stop) - self.stop
        else:
            was_running = [s for s in self.seen if s["at"] >= self.stop]
            shown = next((s["at"] - self.stop for s in was_running if not s["running"]), None)
        limit = statistics.median(self.rtts("idle")) + RECOVERED_US
        after = [(t + r, r) for t, r in self.rtt if t + r >= self.stop]
        calm = next((at - self.stop for i, (at, _) in enumerate(after)
                     if len(after) >= i + 5 and all(r <= limit for _, r in after[i:i + 5])), None)
        return shown, calm


def quantile(values, q):
    values = sorted(values)
    return values[min(len(values) - 1, int(len(values) * q))] if values else None


def ms(value):
    return "-" if value is None else f"{value / 1000:.0f}"


HEADER = ("| 画面 | 网络 | 次 | 静止 RTT 中位 | 变化时 RTT 中位 / p95 / 最大 | fps | 发出 kbps | 画面年龄 中位 / p95 "
          "| 在途 KB 中位 / 最大 | 操作响应 静止 / 变化中位 / 最大 | 停后画面到位 | 停后 RTT 恢复 | 解码滞后 p95 | 负载 |\n"
          "|" + " --- |" * 14)


def row(path):
    scene, link, index = path.stem.split("-")
    try:
        r = Run(path)
        r.span("tail")
    except (KeyError, FileNotFoundError):
        return f"| {scene} | {link} | {index} | 未完成 |"
    rtt, ages, flight = r.rtts("active"), r.ages("active"), r.in_flight("active")
    if scene == "drag":
        response = f"- / {ms(r.drag_lag())} / -"
    else:
        idle = [v for v in r.responses("idle") if v is not None]
        busy = [v for v in r.responses("active") if v is not None]
        response = f"{ms(quantile(idle, .5))} / {ms(quantile(busy, .5))} / {ms(max(busy, default=None))}"
    shown, calm = r.recovery() if scene != "static" else (None, None)
    decode = quantile([s["decoded"] - s["at"] for s in r.seen], .95)
    cells = [scene, link, index, ms(statistics.median(r.rtts("idle"))),
             f"{ms(quantile(rtt, .5))} / {ms(quantile(rtt, .95))} / {ms(max(rtt))}", f"{r.fps('active'):.1f}",
             f"{r.kbps_sent('active'):.0f}", f"{ms(quantile(ages, .5))} / {ms(quantile(ages, .95))}",
             f"{quantile(flight, .5) / 1000:.0f} / {max(flight) / 1000:.0f}", response, ms(shown), ms(calm), ms(decode),
             f"{r.meta['load_before']:.0f}→{r.meta['load_after']:.0f}"]
    return "| " + " | ".join(cells) + " |"


def report(args):
    print(HEADER)
    for path in sorted(args.dir.glob("*-*-*.csv")):
        print(row(path))


def series(args):
    r = Run(args.csv)
    start, end = r.phase["idle"], r.phase["end"]
    print("second phase rtt_ms fps recv_kbps in_flight_kb size link_change")
    for t in range(start, end, 1_000_000):
        name = next(n for n in ("tail", "active", "idle") if t >= r.phase[n])
        rtt = [v for at, v in r.rtt if t <= at < t + 1_000_000]
        arrived = [f for f in r.frames if t <= f["at"] < t + 1_000_000]
        got = [f["bytes"] for f in arrived]
        size = "x".join(map(str, arrived[-1]["size"])) if arrived and arrived[-1]["size"] else "-"
        change = next((v.replace(" ", "/") for k, at, v in r.events if k == "link" and t <= at < t + 1_000_000), "-")
        flight = sum(f["bytes"] for f in r.frames if f["made"] <= t < f["at"])
        print((t - start) // 1_000_000, name, ms(quantile(rtt, .5)), len(got), sum(got) * 8 // 1000, flight // 1000, size, change)


def main():
    parser = argparse.ArgumentParser(description="remote desktop latency over simulated slow links")
    sub = parser.add_subparsers(required=True)
    p = sub.add_parser("run")
    p.add_argument("host")
    p.add_argument("--video", type=Path, required=True, help="H.264 file for the `video` scene, e.g. 1080p30")
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--scenes", default=",".join(SCENES))
    p.add_argument("--links", default="normal,3m50,1m150")
    p.add_argument("--repeat", type=int, default=2)
    p.add_argument("--first", type=int, default=1, help="number of the first repetition")
    p.add_argument("--grab", type=float, nargs=2, default=[0.3, 0.15], help="title bar of the drag window, 0..1")
    p.add_argument("--active", type=int, default=30, help="seconds the scene runs")
    p.add_argument("--rcvbuf", type=int, help="receive buffer of the relay in bytes")
    p.add_argument("--probe", type=Path, default=PROBE, help="measuring program [default: %(default)s]")
    p.add_argument("--change-at", type=int, help="seconds after the scene starts at which the link changes")
    p.add_argument("--change-to", choices=[name for name, link in LINKS.items() if link], help="link after the change")
    p.add_argument("--keep", action="store_true", help="leave the page open and the files in place")
    p.set_defaults(func=run)
    p = sub.add_parser("report")
    p.add_argument("dir", type=Path)
    p.set_defaults(func=report)
    p = sub.add_parser("series")
    p.add_argument("csv", type=Path)
    p.set_defaults(func=series)
    p = sub.add_parser("clean")
    p.add_argument("host")
    p.set_defaults(func=lambda a: clean(a.host))
    args = parser.parse_args()
    args.func(args)


if __name__ == "__main__":
    main()
