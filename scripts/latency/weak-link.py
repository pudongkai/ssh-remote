#!/usr/bin/env python3
"""Rate- and delay-limited TCP relay for use as an ssh ProxyCommand. Only the
ssh connection started with it is affected; no system network setting changes.

  ssh -o ProxyCommand='weak-link.py --kbps 3000 --rtt-ms 50 %h %p' host

--kbps    bandwidth per direction, in 1000 bit/s of the ssh byte stream
          (TCP/IP headers are not counted); 0 means unlimited
--rtt-ms  round-trip delay added to the real one, half in each direction
--control file to change both while running: whenever it is written after the
          start, its "KBPS RTT_MS" applies within 100 ms. What it holds at the
          start is ignored. Replace it in one step (write another file, rename).

What the relay holds, and how that affects a measurement:

* Bytes inside the added delay are "on the wire" (kbps * rtt/2 per direction).
  They stand for the longer link, not for a queue.
* It reads no faster than the simulated link, so a sender that is too fast
  backs up into its own TCP send buffer, as it does before a real slow link.
* Between the sender and the limiter there is only this end's TCP receive
  buffer, --rcvbuf bytes (default: 100 ms of the bandwidth, at least 8 KiB).
  A full one adds up to that much queueing delay, about what a small router
  buffer would. A smaller one caps the throughput on links whose real round
  trip is long: at most rcvbuf bytes per real round trip. It is fixed when
  connecting, so give --rcvbuf to match the slowest link used with --control.

Packet loss is not simulated: in user space TCP has already repaired it.
"""
import argparse
import collections
import math
import os
import socket
import sys
import threading
import time

# Longest stretch of link time forwarded in one piece, which bounds how
# coarsely the bandwidth is enforced.
SLICE_SECONDS = 0.01
MIN_SLICE = 256
# The machine may wake the relay late; link time missed by up to this much is
# made up for, so that a busy machine does not lower the bandwidth.
CATCH_UP_SECONDS = 0.1
MAX_CHUNK = 64 * 1024
MIN_RCVBUF = 8 * 1024
RCVBUF_SECONDS = 0.1
CONTROL_POLL_SECONDS = 0.1


class Link:
    """The simulated condition, shared by both directions."""

    def __init__(self, kbps, rtt_ms):
        self.set(kbps, rtt_ms)

    def set(self, kbps, rtt_ms):
        if not (0 <= kbps < math.inf and 0 <= rtt_ms < math.inf):
            raise ValueError("bandwidth and delay must not be negative")
        # Bytes per second (0: unlimited) and seconds; replaced together.
        self.state = (kbps * 1000 / 8, rtt_ms / 2000)


def file_version(path):
    try:
        info = os.stat(path)
    except OSError:
        return None
    return info.st_mtime_ns, info.st_ino, info.st_size


def follow_control(path, link, seen):
    """Applies `path` to `link` whenever it differs from the version `seen`."""
    while True:
        time.sleep(CONTROL_POLL_SECONDS)
        version = file_version(path)
        if version in (None, seen):
            continue
        seen = version
        try:
            with open(path) as f:
                kbps, rtt_ms = map(float, f.read().split())
            link.set(kbps, rtt_ms)
        except (OSError, ValueError) as e:
            print(f"weak-link: control file ignored: {e}", file=sys.stderr, flush=True)
        else:
            print(f"weak-link: now {kbps:g} kbit/s, {rtt_ms:g} ms", file=sys.stderr, flush=True)


class DelayLine:
    """Hands chunks to `write`, in order, the link's delay after they were put in."""

    def __init__(self, link, write, close):
        self.link, self.write, self.close = link, write, close
        self.items = collections.deque()
        self.ready = threading.Condition()

    def put(self, data, at):
        """Queues `data`, which left the limiter at `at`; b"" ends the stream."""
        with self.ready:
            self.items.append((at + self.link.state[1], data))
            self.ready.notify()

    def run(self):
        while True:
            with self.ready:
                while not self.items:
                    self.ready.wait()
                due, data = self.items.popleft()
            wait = due - time.monotonic()
            if wait > 0:
                time.sleep(wait)
            if not data:
                break
            try:
                self.write(data)
            except OSError:
                break
        self.close()


def slice_size(rate):
    return max(MIN_SLICE, min(MAX_CHUNK, int(rate * SLICE_SECONDS))) if rate else MAX_CHUNK


def pump(read, line, link):
    """Moves bytes from `read` to `line` at the link's bandwidth."""
    free_at = time.monotonic()
    while True:
        try:
            data = read(slice_size(link.state[0]))
        except OSError:
            data = b""
        now = time.monotonic()
        if not data:
            line.put(b"", max(now, free_at))
            return
        # The link may have become slower during the read, hence the slices.
        while data:
            rate = link.state[0]
            piece, data = data[:slice_size(rate)], data[slice_size(rate):]
            free_at = forward(piece, line, rate, free_at)


def forward(piece, line, rate, free_at):
    """Sends one slice over the link, which is busy until `free_at`, and
    returns when the link is free again."""
    now = time.monotonic()
    if not rate:
        line.put(piece, now)
        return now
    # The link starts on this slice once it is done with the previous one.
    free_at = max(now - CATCH_UP_SECONDS, free_at) + len(piece) / rate
    line.put(piece, max(now, free_at))
    if free_at > now:
        time.sleep(free_at - now)
    return free_at


def write_all(fd, data):
    view = memoryview(data)
    while view:
        view = view[os.write(fd, view):]


def connect(host, port, rcvbuf):
    """The receive buffer is set before connecting, so that the window
    announced to the peer never exceeds it."""
    error = None
    for family, kind, proto, _, address in socket.getaddrinfo(host, port, type=socket.SOCK_STREAM):
        sock = socket.socket(family, kind, proto)
        if rcvbuf:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, rcvbuf)
        try:
            sock.connect(address)
        except OSError as e:
            sock.close()
            error = e
            continue
        sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        return sock
    raise error or OSError("no address")


def half_close(sock):
    try:
        sock.shutdown(socket.SHUT_WR)
    except OSError:
        pass


def main():
    parser = argparse.ArgumentParser(description="rate- and delay-limited relay for ssh ProxyCommand")
    parser.add_argument("--kbps", type=float, default=0)
    parser.add_argument("--rtt-ms", type=float, default=0)
    parser.add_argument("--rcvbuf", type=int, help="bytes [default: 100 ms of the bandwidth]")
    parser.add_argument("--control", metavar="FILE", help="file that changes --kbps and --rtt-ms while running")
    parser.add_argument("host")
    parser.add_argument("port", type=int)
    args = parser.parse_args()
    try:
        link = Link(args.kbps, args.rtt_ms)
    except ValueError as e:
        parser.error(str(e))
    if args.control:
        # Read before connecting: a change can follow as soon as data flows.
        version = file_version(args.control)
        threading.Thread(target=follow_control, args=(args.control, link, version), daemon=True).start()

    rate = link.state[0]
    rcvbuf = args.rcvbuf
    if rcvbuf is None:
        rcvbuf = max(MIN_RCVBUF, int(rate * RCVBUF_SECONDS)) if rate else 0
    try:
        sock = connect(args.host, args.port, rcvbuf)
    except OSError as e:
        sys.exit(f"weak-link: connect: {e}")

    up = DelayLine(link, sock.sendall, lambda: half_close(sock))
    down = DelayLine(link, lambda data: write_all(1, data), lambda: os.close(1))
    threading.Thread(target=pump, args=(lambda n: os.read(0, n), up, link), daemon=True).start()
    threading.Thread(target=up.run, daemon=True).start()
    threading.Thread(target=pump, args=(sock.recv, down, link), daemon=True).start()
    # The connection is over when the server side has been delivered in full.
    down.run()


if __name__ == "__main__":
    main()
