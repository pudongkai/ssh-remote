#!/usr/bin/env python3
"""Carries a TCP connection (normally SSH) over WebSocket, for networks where
only an HTTP tunnel (e.g. a natapp free tunnel) reaches the host.

  server: ws-tunnel.py server <listen-port> [target-host:port]
          Accepts WebSocket connections on 127.0.0.1:<listen-port> and connects
          each one to the target (default 127.0.0.1:22).
  client: ws-tunnel.py client <ws-url>
          Connects to the URL and relays stdin/stdout, for use as an ssh
          ProxyCommand:  ProxyCommand python3 ws-tunnel.py client ws://example/
"""
import base64
import hashlib
import os
import socket
import struct
import sys
import threading
from urllib.parse import urlsplit

GUID = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
OP_CONT, OP_BIN, OP_CLOSE, OP_PING, OP_PONG = 0x0, 0x2, 0x8, 0x9, 0xA
MAX_PAYLOAD = 1 << 20


def log(msg):
    print(f"ws-tunnel: {msg}", file=sys.stderr, flush=True)


def recv_exact(sock, n):
    buf = b""
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise EOFError
        buf += chunk
    return buf


def read_http_head(sock):
    data = b""
    while b"\r\n\r\n" not in data:
        chunk = sock.recv(4096)
        if not chunk or len(data) > 65536:
            raise EOFError
        data += chunk
    head, rest = data.split(b"\r\n\r\n", 1)
    return head.decode("latin-1"), rest


def header(head, name):
    for line in head.split("\r\n")[1:]:
        key, _, value = line.partition(":")
        if key.strip().lower() == name:
            return value.strip()
    return ""


def send_frame(sock, opcode, payload, mask):
    first = 0x80 | opcode
    n = len(payload)
    mask_bit = 0x80 if mask else 0
    if n < 126:
        head = struct.pack("!BB", first, mask_bit | n)
    elif n < 1 << 16:
        head = struct.pack("!BBH", first, mask_bit | 126, n)
    else:
        head = struct.pack("!BBQ", first, mask_bit | 127, n)
    if mask:
        key = os.urandom(4)
        payload = bytes(b ^ key[i % 4] for i, b in enumerate(payload)) if n < 64 else xor(payload, key)
        head += key
    sock.sendall(head + payload)


def xor(data, key):
    # Integer XOR over the whole buffer; far faster than a per-byte loop.
    n = len(data)
    k = (key * (n // 4 + 1))[:n]
    return (int.from_bytes(data, "big") ^ int.from_bytes(k, "big")).to_bytes(n, "big")


def read_frame(sock):
    b1, b2 = recv_exact(sock, 2)
    opcode, n = b1 & 0x0F, b2 & 0x7F
    if n == 126:
        n = struct.unpack("!H", recv_exact(sock, 2))[0]
    elif n == 127:
        n = struct.unpack("!Q", recv_exact(sock, 8))[0]
    if n > MAX_PAYLOAD:
        raise ValueError(f"frame too large: {n}")
    key = recv_exact(sock, 4) if b2 & 0x80 else None
    payload = recv_exact(sock, n) if n else b""
    if key:
        payload = xor(payload, key)
    return opcode, payload


def pump_ws_to(ws, write, close_out, mask):
    """Copies WebSocket data frames to write() until close or EOF."""
    try:
        while True:
            opcode, payload = read_frame(ws)
            if opcode in (OP_BIN, OP_CONT, 0x1):
                write(payload)
            elif opcode == OP_PING:
                send_frame(ws, OP_PONG, payload, mask)
            elif opcode == OP_CLOSE:
                break
    except (EOFError, OSError, ValueError):
        pass
    finally:
        close_out()


def pump_to_ws(read, ws, mask):
    """Copies bytes from read() to WebSocket binary frames until EOF."""
    try:
        while True:
            data = read(65536)
            if not data:
                break
            send_frame(ws, OP_BIN, data, mask)
        send_frame(ws, OP_CLOSE, b"", mask)
    except OSError:
        pass


def serve_connection(conn, target):
    try:
        head, _ = read_http_head(conn)
        key = header(head, "sec-websocket-key")
        if "websocket" not in header(head, "upgrade").lower() or not key:
            conn.sendall(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
            return
        accept = base64.b64encode(hashlib.sha1(key.encode() + GUID).digest()).decode()
        upstream = socket.create_connection(target)
        conn.sendall(
            ("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
             f"Sec-WebSocket-Accept: {accept}\r\n\r\n").encode())
        log(f"connection relayed to {target[0]}:{target[1]}")
    except (EOFError, OSError) as e:
        log(f"handshake failed: {e}")
        conn.close()
        return

    def close_upstream():
        try:
            upstream.shutdown(socket.SHUT_WR)
        except OSError:
            pass

    t = threading.Thread(target=pump_ws_to, args=(conn, upstream.sendall, close_upstream, False), daemon=True)
    t.start()
    pump_to_ws(upstream.recv, conn, False)
    t.join(timeout=5)
    upstream.close()
    conn.close()


def run_server(port, target):
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", port))
    srv.listen(16)
    log(f"listening on 127.0.0.1:{port}, target {target[0]}:{target[1]}")
    while True:
        conn, _ = srv.accept()
        conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        threading.Thread(target=serve_connection, args=(conn, target), daemon=True).start()


def run_client(url):
    parts = urlsplit(url)
    if parts.scheme != "ws":
        sys.exit("only ws:// URLs are supported")
    port = parts.port or 80
    ws = socket.create_connection((parts.hostname, port), timeout=15)
    ws.settimeout(None)
    ws.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    key = base64.b64encode(os.urandom(16)).decode()
    ws.sendall(
        (f"GET {parts.path or '/'} HTTP/1.1\r\nHost: {parts.netloc}\r\nUpgrade: websocket\r\n"
         f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n").encode())
    head, rest = read_http_head(ws)
    if " 101 " not in head.split("\r\n")[0]:
        sys.exit(f"WebSocket handshake failed: {head.splitlines()[0]}")
    if rest:
        sys.exit("unexpected data after handshake")
    out = sys.stdout.buffer

    def write(data):
        out.write(data)
        out.flush()

    t = threading.Thread(target=pump_ws_to, args=(ws, write, lambda: os._exit(0), True), daemon=True)
    t.start()
    pump_to_ws(lambda n: os.read(0, n), ws, True)
    t.join()


def main():
    if len(sys.argv) >= 3 and sys.argv[1] == "server":
        host, _, port = (sys.argv[3] if len(sys.argv) > 3 else "127.0.0.1:22").rpartition(":")
        run_server(int(sys.argv[2]), (host, int(port)))
    elif len(sys.argv) == 3 and sys.argv[1] == "client":
        run_client(sys.argv[2])
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
