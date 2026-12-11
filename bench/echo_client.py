#!/usr/bin/env python3
"""Echo-server workload client (Ferra v4.0 §9.5 gate).

Opens K connections to a Ferra echo server, sends M messages of
64 bytes on each (one thread per connection, so all K are active
at once), reads each echo back, verifies the bytes, and prints the
wall time. Usage: echo_client.py <port> <K> <M>
Prints: `ok <seconds>` on success, `FAIL ...` on any mismatch.
"""
import socket
import sys
import threading
import time

MSG = b"0123456789abcdef" * 4  # exactly 64 bytes


def recv_exact(sock, n):
    buf = b""
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise RuntimeError("connection closed early")
        buf += chunk
    return buf


def one_connection(port, m, errors):
    try:
        s = socket.create_connection(("127.0.0.1", port), timeout=30)
        for _ in range(m):
            s.sendall(MSG)
            echo = recv_exact(s, len(MSG))
            if echo != MSG:
                errors.append("echo mismatch")
                return
        s.close()
    except Exception as e:  # noqa: BLE001 - report any failure
        errors.append(str(e))


def main():
    port = int(sys.argv[1])
    k = int(sys.argv[2])
    m = int(sys.argv[3])
    assert len(MSG) == 64, len(MSG)
    errors = []
    start = time.monotonic()
    threads = []
    for _ in range(k):
        t = threading.Thread(target=one_connection, args=(port, m, errors))
        t.start()
        threads.append(t)
    for t in threads:
        t.join()
    elapsed = time.monotonic() - start
    if errors:
        print("FAIL", errors[0])
        sys.exit(1)
    print(f"ok {elapsed:.3f}")


if __name__ == "__main__":
    main()
