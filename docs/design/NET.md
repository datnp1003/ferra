# Ferra — networking and HTTP library (`std::net` + `http`)

> Status: **design only, written 2026-12-10, before any implementation.**
> Nothing in this file is implemented yet: there is no `std::net`, no
> HTTP library, and no socket code anywhere in the compiler (verified
> 2026-12-10 at HEAD `5355d70`: `cargo test` 338/338, `ferra 2.1.0`,
> fib 55, wc `4 13 75`). The implementer must not redesign the
> contract in §1–§3 silently; §5 is the acceptance test plan (every
> item listed there must pass exactly as written); §7 lists the open
> questions the implementer must resolve, in priority order.
>
> How to read this file: §1 is the contract for the compiler-builtin
> socket layer (`std::net`); §2 is the contract for the HTTP library
> written in Ferra on top of it; §3 is the example server contract
> with byte-exact expected responses; §4 is what is explicitly NOT
> in scope; §5 is the acceptance gates; §6 is the implementation
> order.
>
> Target: the release after 2.1.0. No version number is assigned
> here — per `.agents/AGENTS.md` §6 the version (`Cargo.toml`,
> SPEC header) is bumped only after the implementation is verified,
> not before. docs/SPEC.md §10 will gain a `std::net` / HTTP entry when
> this lands.

## 0. Principles

1. **Layered, bottom-up** (docs/design/FEROS.md §11): the OS socket layer is a
   compiler builtin (`std::net`, runtime helpers, no libc); the HTTP
   layer is ordinary Ferra code on top of it; nothing in the HTTP
   layer needs compiler changes. A bug in the HTTP layer is a
   Ferra bug, debuggable with `ferra check` and `println!`, not a
   compiler bug.
2. **Blocking sockets first.** Every socket call blocks until it can
   complete. There is no `select`/`poll`/`epoll`, no non-blocking
   mode, and no timeout in v1 — a blocked thread is woken only by
   the peer, by closing, or by process exit. Concurrency comes from
   threads (one per connection, §2.7), not from an event loop.
3. **Errors are `Result<T, String>`, never panics.** This follows
   the `std::fs` precedent (`read_to_string` returns
   `Err("cannot open file")`). A bad address, a refused connection,
   a peer that disconnects mid-request, and a malformed HTTP request
   are all routine outcomes a server must survive (§5.4: the server
   stays alive after malformed input). Panics are reserved for
   programmer errors (the same policy as channels: `send` on a
   closed channel panics; a network `Result` is not that case).
4. **Linux first, Windows/macOS explicitly later.** v1 targets Linux
   x86-64 only (§1.9). The Ferra-level API is OS-independent by
   design, so the Windows step (§1.9) changes runtime helpers only,
   not user code — but it is a separate step, not a silent gap.
   (That step landed 2026-12-17: §1.9 is now the Windows
   implementation record; macOS remains later, §1.10.)
5. **Only verified language features are used.** Every Ferra
   construct the HTTP library relies on is named with its evidence
   in §2. Anything not verified is listed as an open question in
   §7, not silently assumed.

## 1. `std::net` — the socket layer

### 1.1 API surface

Bare type names, like `Mutex<T>` / `JoinHandle<T>` / `Sender<T>`:
only the constructors carry the `std::net::` path.

```rust
// Listening (server side)
let listener = std::net::TcpListener::bind("127.0.0.1:18080")?; // Result<TcpListener, String>
let stream = listener.accept()?;        // Result<TcpStream, String>, blocks

// Connecting (client side)
let mut stream = std::net::TcpStream::connect("127.0.0.1:18080")?; // Result<TcpStream, String>

// Byte IO (both sides)
let chunk = stream.read_up_to(4096)?;   // Result<Vec<u8>, String>
stream.write_all(&bytes)?;              // Result<(), String>, data: &[u8]
stream.write_all_str("hello")?;         // Result<(), String>, data: &str

// Datagrams (no connection)
let sock = std::net::UdpSocket::bind("127.0.0.1:18081")?; // Result<UdpSocket, String>
sock.send_to(&bytes, "127.0.0.1:18081")?;                 // Result<i32, String> (bytes sent)
let pair = sock.recv_from(1024)?;       // Result<(Vec<u8>, String), String>
let data = pair.0;                      // the datagram bytes
let from = pair.1;                      // sender as "127.0.0.1:18081"
```

Notes on the signatures:

- `TcpListener::bind`, `TcpStream::connect`, `UdpSocket::bind` are
  associated functions on the type (the `Mutex::new` /
  `HashMap::new` precedent). There is no separate `listen()` call:
  `bind` binds **and** listens with a fixed backlog of 128. A
  backlog parameter is future work (§7 Q6); 128 is the conventional
  default and is documented, not tuned.
- `accept()` blocks until a client connects, then returns the new
  stream. There is no `accept` timeout in v1.
- `read_up_to(max: i32) -> Result<Vec<u8>, String>` performs **one**
  `read` syscall and returns the bytes it got: between 1 and `max`
  bytes, or an **empty `Vec` on orderly EOF** (the peer closed its
  write side / sent FIN). It is the only read primitive in
  `std::net`. A caller that needs exactly N bytes loops on it — the
  HTTP library does exactly that (§2.3, `read_exact` as a Ferra
  function). `max <= 0` is `Err("invalid read size")`, not a panic.
- `write_all(data: &[u8]) -> Result<(), String>` loops internally
  until every byte is written or an error occurs (short writes are
  retried inside the helper; the caller never sees a partial
  write). `data` is a `&[u8]` slice: callers pass `&buf` or
  `&buf[a..b]`, the same forms `std::fs::write_bytes` already
  accepts (docs/SPEC.md §8). `write_all_str(s: &str)` is the same loop
  over a string's bytes; it exists because Ferra has no
  `String::as_bytes()` (§7 Q3), so a `String` cannot otherwise be
  passed to `write_all`.
- `UdpSocket::send_to` returns the number of bytes sent (`i32`).
  `recv_from` returns one datagram: `(bytes, sender-address)`.
  A datagram longer than `max` is **truncated** to `max` bytes
  (the rest is discarded by the kernel) — that is standard UDP
  behaviour, documented here rather than hidden.
- There is **no** `shutdown()`, `try_clone()`, `set_read_timeout()`,
  `set_nonblocking()`, `peek()`, or read/write split halves in v1.
  One owner, one stream, blocking calls only (§4).

### 1.2 Addresses — literal IPv4 only

An address is one string, `"a.b.c.d:port"`:

- Four decimal octets (`0`–`255`), a colon, a decimal port
  (`0`–`65535`). Port `0` on `bind` means "let the OS pick a port"
  (useful for tests that must not collide); there is no
  `local_addr()` accessor in v1, so a port-0 listener cannot learn
  its port — port 0 is therefore only useful for UDP tests, and the
  v1 tests use fixed ports (§5).
- `"localhost"` is accepted as an alias for `127.0.0.1`, by string
  comparison before parsing. That is the **only** name resolution
  in v1: no DNS, no `/etc/hosts` lookup, no `getaddrinfo`.
- IPv6 (`::1`, `[::1]:8080`) is a parse error
  (`Err("invalid address")`). Hostnames other than `localhost`
  are a parse error. A missing port, a port above 65535, an octet
  above 255, or a non-digit character is a parse error.
- Parsing happens in the runtime helper (the `ferra_net_*`
  helpers, §1.8), not in Ferra code: the address string is
  converted to a `sockaddr_in` on the helper's stack. The
  implementer must not shell out to any resolver.

### 1.3 Ownership, `Send`, and what crosses a thread boundary

| Type | `Copy` | `Send` | `Sync` | Slot |
|---|---|---|---|---|
| `TcpListener` | no | yes | no | 1 (box pointer) |
| `TcpStream` | no | yes | no | 1 (box pointer) |
| `UdpSocket` | no | yes | no | 1 (box pointer) |

- All three are **`Move`, single-slot handle values**, exactly like
  `Sender<T>` / `Receiver<T>` (docs/design/V1.3.md §4.1): one 64-bit slot
  holding a pointer to a heap box `[fd:8]`. A moved-from slot is
  zeroed by the existing move machinery, so a repeated drop is a
  no-op.
- **Dropping closes.** Dropping a `TcpStream` closes its fd;
  dropping a `TcpListener` closes the listen fd; dropping a
  `UdpSocket` closes its fd. The drop helper is null-safe and
  closes only when the box is non-null and the fd is `>= 0`
  (the `ferra_mutex_unlock` / channel-drop null-check precedent,
  docs/design/V1.3.md §4.3). There is no explicit `close()` method: like
  channels, closing is by dropping (§2.7 relies on this — a
  handler thread dropping its stream at the end of one request
  is what closes the connection).
- **`Send` is what makes thread-per-connection work.** A
  `TcpStream` is `Send` (owned, single-slot, contains no
  reference — the same three checks as docs/design/V1.2.md §2, in the same
  order: reference → `Send` → single-slot), so the accept loop
  can `spawn(handle_connection, stream)` and the stream's
  ownership transfers to the handler thread. `TcpListener` is
  `Send` for the same reason (the accept loop itself could be
  moved to a thread). Neither is `Sync`: a `&TcpStream` shared
  between threads is impossible anyway, because references never
  cross a thread boundary (docs/design/V1.2.md §2.3).
- **No cloning.** There is no `.clone()` on any socket type.
  Two threads cannot share one stream in v1; if a program needs
  the stream in two places it must restructure (one owner thread,
  plus a channel if another thread must send — §7 Q7). This is
  stricter than Rust (`TcpStream::try_clone`), and is deliberate:
  shared-ownership socket halves need a reference count, and
  Ferra has no reference-counted handle yet (the same reason the
  v1.2 `Mutex` box leaks instead of being refcounted).
- **No borrowed values cross with a stream.** A spawn argument
  of `(TcpStream, &Config)` is impossible twice over: tuples are
  multi-slot spawn arguments (docs/design/V1.2.md §1.3) and references never
  cross (docs/design/V1.2.md §2.3). Consequence, stated plainly: **v1
  connection handlers are stateless** — a handler function
  receives exactly the `TcpStream` and nothing else, so routes
  are compile-time `if`/`else` arms (§2.4) and there is no shared
  request counter, session table, or config object visible to
  handlers. Shared mutable state across connections is NOT
  possible in v1; it needs multi-argument `spawn` or struct
  spawn arguments, which is future work (§7 Q1).

### 1.4 Error model — `Result<T, String>`, fixed messages

Every fallible call returns `Result<T, String>` with one of these
fixed messages (the `std::fs` precedent: fixed strings, no errno
numbers, no address interpolation):

| Call | `Err` message | Meaning |
|---|---|---|
| any `bind` / `connect` with a bad address string | `"invalid address"` | §1.2 parse failure |
| `TcpListener::bind` | `"cannot bind address"` | `socket`/`bind`/`listen` failed (port in use, permission, …) |
| `TcpStream::connect` | `"cannot connect"` | `socket`/`connect` failed (refused, unreachable, …) |
| `listener.accept()` | `"accept failed"` | `accept` returned an error |
| `read_up_to` | `"read failed"` | `read` returned an error (not EOF — EOF is `Ok(empty)`) |
| `read_up_to` with `max <= 0` | `"invalid read size"` | caller error, checked before the syscall |
| `write_all` / `write_all_str` | `"write failed"` | `write` returned an error, incl. EPIPE after SIGPIPE is ignored (§1.8) |
| `UdpSocket::bind` | `"cannot bind address"` | same as TCP bind |
| `send_to` | `"send failed"` | `sendto` returned an error |
| `recv_from` | `"recv failed"` | `recvfrom` returned an error |
| `String::from_utf8` (§1.7) | `"invalid utf-8"` | byte buffer is not valid UTF-8 |

- The `?` operator works on these exactly as on `std::fs`
  results (the enclosing function must return a compatible
  `Result`). The example server's `main` returns `()` and
  handles `bind` failure by printing to stderr and returning
  (exit 0 is wrong for a server that failed to bind — §3.1:
  `main` panics with a message on bind failure, exit 101, like
  any other fatal startup error; a failed `accept` inside the
  loop is **not** fatal — the loop logs it with `eprintln!`
  and accepts again).
- No error carries the OS errno. If real programs need to
  distinguish "connection refused" from "connection timed out",
  that is a v1.1 `std::net` discussion (an `IoError` enum), not
  a v1 change.

### 1.5 Blocking semantics and partial IO

- **Everything blocks.** `bind`/`connect`/`accept`/`read_up_to`/
  `write_all`/`send_to`/`recv_from` block until they complete or
  fail. There is no timeout, no deadline, and no way to interrupt
  a blocked call from another thread in v1. A thread blocked in
  `accept()` or `read_up_to()` dies only with the process
  (`exit_group`, docs/design/V1.2.md §4) or when the peer acts.
- **Short reads are normal.** One `read_up_to(4096)` may return
  fewer bytes than were sent, even when more are on the way (TCP
  is a byte stream, not a message stream). Callers must loop
  until they have what they need — the HTTP parser does (§2.3).
  A return of 0 bytes means orderly EOF, never an error.
- **Short writes are hidden.** `write_all` loops until all bytes
  are written; the caller never sees a partial write. A write to
  a socket the peer has closed returns `Err("write failed")`
  (EPIPE) — it must **not** kill the process (§1.8, SIGPIPE).
- **A blocked `read_up_to` on a half-closed connection:**
  after the peer sends FIN, `read` returns 0 (EOF) at once; the
  local side may still `write_all` until it drops the stream.
  The v1 HTTP layer never uses this: it reads one request, writes
  one response, drops (§2.7).

### 1.6 `UdpSocket` — the minimal second socket type

UDP is in v1 for one reason: the OS layer must not be TCP-only,
or the first UDP program will have to redesign it. It is a
separate type, not a mode of `TcpStream`:

- `UdpSocket::bind(addr) -> Result<UdpSocket, String>` binds a
  datagram socket. `send_to(data: &[u8], addr: &str) ->
  Result<i32, String>` sends one datagram (the whole slice, or
  an error — datagrams are atomic). `recv_from(max: i32) ->
  Result<(Vec<u8>, String), String>` receives one datagram plus
  the sender's address as a `"a.b.c.d:port"` string (built by the
  runtime helper from the `sockaddr_in` — the reverse of §1.2
  parsing, same octet/decimal code).
- There is no UDP `connect()` in v1 (a bound socket can
  `send_to` any address). There is no UDP in the HTTP layer.
- UDP shares the ownership, `Send`, drop-closes, and error-model
  rules of §1.3–§1.4. One e2e test (§5.2) covers it; it is not
  load-bearing for HTTP.

### 1.7 New stdlib helper — `String::from_utf8`

The socket layer returns bytes (`Vec<u8>`); the HTTP layer needs
text (`String`). The bridge is one new builtin:

```rust
String::from_utf8(bytes: Vec<u8>) -> Result<String, String>
```

- Moves `bytes` in; on success returns the `String` reusing the
  same buffer (no copy — a `Vec<u8>` header and a `String`
  header are the same `[ptr][len]` pair at runtime, as
  `ferra_read_to_string` already builds a `String` from read
  bytes). On invalid UTF-8 returns `Err("invalid utf-8")` and
  the bytes are dropped.
- Validation is full UTF-8 validation (overlong forms, surrogates,
  and code points above U+10FFFF are invalid), not ASCII-only:
  HTTP headers are ASCII in practice, but bodies are JSON text
  and may contain non-ASCII. The validator is a small runtime
  helper (`ferra_utf8_validate`), shared by both emitters.
- This is the **only** new `String` API in v1. The alternative
  (a push loop, `for b in bytes { s.push(b as char); }`) is
  expressible — `i32 as char` casts are verified
  (`examples/sortuniq.fer:66`) — but it copies byte-by-byte and
  silently maps invalid bytes to Latin-1 characters instead of
  rejecting them. `from_utf8` is both faster and stricter, so it
  is the design. (§7 Q3 records the `u8 as char` cast as an open
  question, not a dependency.)

### 1.8 OS layer — Linux raw syscalls, no libc

The runtime has no libc link (direct ELF, `v0.2` mode) and the
socket helpers follow the same rule as threads and channels
(docs/design/V1.2.md §4, docs/design/V1.3.md §5): **raw Linux syscalls, in both
emitters** (the direct-ELF emitter in `elf.rs` and the
`--emit-asm` emitter in `codegen.rs` emit the same `syscall`
instruction; the asm path must not call libc `socket()` —
identical behaviour in both emitters is a §5 gate).

Linux x86-64 syscall numbers (the numbers are part of the
contract — the implementer uses exactly these):

| Operation | Syscall | Number | Arguments |
|---|---|---|---|
| `socket` | `socket` | 41 | `domain=AF_INET (2)`, `type=SOCK_STREAM (1)` / `SOCK_DGRAM (2)`, `protocol=0` |
| `connect` | `connect` | 42 | `fd`, `sockaddr_in*`, `16` |
| `accept` | `accept` | 43 | `fd`, `NULL`, `NULL` (v1 does not need the peer address) |
| `sendto` | `sendto` | 44 | `fd`, `buf`, `len`, `flags=0`, `sockaddr_in*`, `16` |
| `recvfrom` | `recvfrom` | 45 | `fd`, `buf`, `len`, `flags=0`, `sockaddr_in*`, `&len` |
| `bind` | `bind` | 49 | `fd`, `sockaddr_in*`, `16` |
| `listen` | `listen` | 50 | `fd`, `backlog=128` |
| `read` | `read` | 0 | `fd`, `buf`, `len` |
| `write` | `write` | 1 | `fd`, `buf`, `len` |
| `close` | `close` | 3 | `fd` |

Runtime helpers (named `ferra_net_*`, in both emitters):

- `ferra_net_parse_addr(str_ptr, str_len) -> (ip_u32, port_u16, ok)`:
  parses `"a.b.c.d:port"` plus the `"localhost"` special case
  (§1.2). Pure integer arithmetic on the string bytes; no
  allocation. Returns `ok = 0` on any parse failure.
- `ferra_net_sockaddr(ip, port)`: builds a 16-byte `sockaddr_in`
  on the caller's stack (`sin_family = 2`, `sin_port` in network
  byte order, `sin_addr` as the four octets, 8 zero padding
  bytes). The byte-order swap is a `bswap`/`rol` on the port;
  the IP octets are stored in parse order (already network
  order — the first octet is the most significant byte).
- `ferra_net_tcp_bind(addr) -> Result box`, `ferra_net_tcp_accept`,
  `ferra_net_tcp_connect`, `ferra_net_tcp_read`,
  `ferra_net_tcp_write_all`, `ferra_net_udp_*` — one helper per
  Ferra-level call, each returning the `Result<T, String>` box
  directly (the `ferra_read_to_string` / `ferra_channel_recv`
  precedent: the helper builds the `Option`/`Result` box itself,
  so the IR needs no out-pointer or branching).
- **Error detection is a sign check**, like the existing
  `open`/`read` helpers (`elf.rs`: a negative `rax` is an
  errno): any syscall returning a negative value is a failure
  and maps to the fixed message of §1.4. `read` returning 0 is
  EOF (`Ok` with an empty `Vec`), not an error.
- **SIGPIPE must be ignored at startup.** On Linux, `write` to
  a socket whose peer has closed raises `SIGPIPE`, whose default
  disposition kills the process — that would turn an ordinary
  "client went away" into a dead server, defeating the `Result`
  error model. `_start` must ignore `SIGPIPE` (one
  `rt_sigaction` syscall, signal 13, `SIG_IGN`, at startup,
  before `main` runs). After that, a write to a closed socket
  returns EPIPE and the helper returns `Err("write failed")`.
  This changes behaviour for all Ferra programs, not just
  networked ones: `println!` to a closed pipe now fails
  silently instead of dying — that is the correct behaviour
  for a language whose IO errors are `Result`s, and the
  `ferra_write_fd` helpers already tolerate a negative write
  return (`elf.rs` comment at the `write` helper). The SIGPIPE
  gate is §5.4.
- **No new allocator is needed.** Read buffers are allocated
  with the normal heap allocator (`ferra_alloc`, i.e. `mmap`),
  like every other heap value; the `sockaddr_in` lives on the
  helper's stack. A read buffer that outlives its `Vec` is
  freed by the existing `Vec` drop.

### 1.9 Windows — implemented 2026-12-17 (Winsock)

**`std::net` builds for `--target windows-x86_64`** (Dat's
order, 2026-12-17, so FerBrowser can ship as a `.exe`): the
full current API — `TcpListener` / `TcpStream` / `UdpSocket`
with IPv4 + IPv6, `shutdown`, `try_clone`, read/write
timeouts, non-blocking mode and `local_addr` (the v4.2
extensions, docs/design/V4.2.md §1) — over Winsock 2
(`ws2_32.dll`), with the same Ferra-level semantics and the
same fixed error strings as Linux (§1.4). No Ferra code
changes: address parsing/formatting, the `[handle:8]
[flags:8]` box layout and the `Result` boxes are shared;
only the OS-touching runtime helpers differ
(`emit_net_*_win` in `src/elf.rs`, beside the Linux
`emit_net_*` syscall helpers). The `--target windows-x86_64`
compile error is removed; macOS (§1.10) and FerOS still
reject `std::net`. The Ferra-written compiler has no PE
emitter and still rejects the Windows target, so — as with
`std::time`/`std::io` in v4.11 — parity is the unchanged
Linux runtime plus a byte-identical bootstrap.

What differs on Windows, as built:

| Linux | Windows (as built) |
|---|---|
| Raw syscalls (`socket` = 41, …) | `ws2_32.dll` imports (always emitted, like the kernel32 set): `WSAStartup`, `socket`, `bind`, `listen`, `accept`, `connect`, `send`, `recv`, `sendto`, `recvfrom`, `closesocket`, `shutdown`, `setsockopt`, `ioctlsocket`, `getsockname`, `WSAGetLastError`, `WSAIoctl`, `WSADuplicateSocketW`, `WSASocketW`, plus kernel32 `GetCurrentProcessId` |
| No initialisation | `WSAStartup(2.2)` lazily, once, on the first `bind`/`connect`, serialised by an SRWLOCK + ready flag (`ferra_win_wsa_init`); a program that never opens a socket never initialises Winsock. No `WSACleanup` — process exit tears Winsock down |
| `fd` is a small `i32` | `SOCKET` is a 64-bit handle in the same box slot; failure is `== INVALID_SOCKET` (-1, full-width compare) or `SOCKET_ERROR` (-1 in `%eax` for int-returning calls), never a sign check |
| `close(fd)` on drop | `closesocket(s)` on drop |
| `read` / `write` syscalls | `recv` / `send` with `flags = 0`; each `send` is capped at 1 GiB (Winsock takes an `int` length, Linux `write` a `size_t`) and the write loop retries short sends as on Linux |
| Negative errno in `rax`; `EAGAIN` + flags word decides `"would block"` vs `"timed out"` | `WSAGetLastError()` immediately after the failing call: `WSAEWOULDBLOCK` (10035) and `WSAETIMEDOUT` (10060) route through the same flags-word classification (non-blocking bit first, then the read/write timeout bit), everything else is the generic §1.4 message |
| `AF_INET6` = 10, `SOL_SOCKET` = 1, `SO_REUSEADDR` = 2, `IPV6_V6ONLY` = 26 | `AF_INET6` = 23, `SOL_SOCKET` = 0xFFFF, `SO_REUSEADDR` = 4, `IPV6_V6ONLY` = 27; the 16-byte `sockaddr_in` and 28-byte `sockaddr_in6` layouts are otherwise field-identical, so the parse/build/format code is shared |
| TCP bind sets `SO_REUSEADDR` (rebind past `TIME_WAIT`, never two simultaneous listeners) | TCP bind sets `SO_EXCLUSIVEADDRUSE` instead: Windows `SO_REUSEADDR` *allows* a duplicate bind, which would break the Ferra-level "second bind fails with `cannot bind address`" semantics. UDP bind keeps `SO_REUSEADDR` (duplicate UDP binds are allowed on Linux too) |
| Timeouts: `setsockopt(SO_RCVTIMEO/SO_SNDTIMEO, &timeval)` | Timeouts: `setsockopt(0x1006/0x1005, &DWORD ms)`; `ms == 0` disables on both |
| Non-blocking: `fcntl(O_NONBLOCK)` | Non-blocking: `ioctlsocket(FIONBIO, &mode)`; the flags bit 0 tracks the mode on both |
| `try_clone` is `dup` | `try_clone` is `WSADuplicateSocketW` + `WSASocketW(FROM_PROTOCOL_INFO, …, WSA_FLAG_OVERLAPPED)` (the route Rust std uses; there is no `dup` for sockets), flags word copied |
| `accept` does not inherit `O_NONBLOCK` | Winsock accepted sockets inherit the listener's properties, so `accept` forces the new socket back to blocking with `ioctlsocket(FIONBIO, 0)` to match Linux (the new box's flags start at 0) |
| UDP `recvfrom` after an ICMP port-unreachable succeeds (or blocks) | Winsock would fail it with `WSAECONNRESET`; UDP bind disables that with `WSAIoctl(SIO_UDP_CONNRESET, FALSE)`, matching Linux (a DNS-style client sees no spurious `recv failed`) |
| Oversized UDP datagram is truncated to `max` | Winsock fails an oversized datagram with `WSAEMSGSIZE` and discards it, surfacing as `Err("recv failed")` — a documented platform difference; size `recv_from` buffers for the largest expected datagram. The sender string is formatted from a full 28-byte sockaddr, so an IPv6 sender prints as `"[ipv6]:port"` (the Linux helper requests 16 bytes and formats IPv4 only) |
| SIGPIPE ignored in `_start` (§1.8) | No SIGPIPE on Windows — nothing to ignore |
| Thread stack 8 MiB (Linux) | Thread stack is the Windows default 1 MiB (docs/design/WINDOWS-MACOS.md known limits) — handler threads get 1 MiB; deep recursion in a handler is a Windows-only limit |

**Verification is structural/disassembly only so far:**
every net fixture builds as a PE32+ `.exe` importing
`ws2_32.dll` (test `net_windows_builds` in `src/main.rs`),
and the emitted call sequences/constants were checked by
disassembly (`objdump`, IAT-annotated). Wine is not
installed on the build host and no real Windows machine
was available, so **no Windows net binary has been
executed yet** — `win_net_under_wine` (TCP echo fixture,
expects `ping`) runs the execution gate wherever Wine
exists and skips here. That run, on Wine or real Windows,
is the remaining verification step.

### 1.10 macOS — also out of scope for v1

macOS is out of scope for v1 for a different reason than
Windows: it is a **smaller** step (BSD sockets through libSystem
`socket`/`bind`/`listen`/`accept`/`connect`/`read`/`write`/
`close`, reached via dyld lazy-bind stubs like the existing
`_read`/`_write`/`_open`/`_close` — same function names as
Linux, no WSAStartup, no `SOCKET` type), but no macOS binary
has ever been executed (docs/design/WINDOWS-MACOS.md §2.5: structural
verification only), so a macOS network step cannot be verified
until Dat runs a binary on a real Mac. The macOS step is:
add the socket calls to the Mach-O import list
(docs/design/WINDOWS-MACOS.md §4.5.1), reuse the §1.8 helpers with
`mac_call` instead of raw syscalls, and verify on a real Mac.
No Ferra-level API change is expected.

## 2. HTTP library — Ferra code on top of `std::net`

### 2.1 Where it lives — a library package, not a compiler builtin

The HTTP library is **ordinary Ferra source** in a library
package `packages/http/` (package name `http`, `[lib]`
`src/lib.fer`), used from other packages by path dependency
(`ferra add http --path ../http`) and addressed as `http::…`
qualified paths (docs/design/V2.0.md §8.1 rules: only `pub` items visible
across packages, bare names resolve only inside the current
package). It depends on nothing but `std::net` (compiler
builtins) and the existing `String`/`Vec`/`HashMap` methods.
It is **not** a compiler builtin and **not** part of `std::`
in v1: that keeps the compiler surface small, makes the library
testable as Ferra code, and dogfoods the v2.0 package manager
(the library + example server are the first packages that exist
to be used, not just to prove the manager works).

Rejected alternative: a single `examples/http.fer` file with
everything inline. Rejected because the parser, the response
builder, and the JSON helpers are reusable across servers, and
a package gives them a stable import path and their own tests.
Rejected alternative: `std::http` builtins in the Rust compiler.
Rejected because nothing in HTTP parsing needs runtime support
beyond `std::net` + `from_utf8` — building it into the compiler
would move Ferra code into Rust for no benefit.

### 2.2 Types — `Request` and `Response` are structs

```rust
pub struct Request {
    pub method: String,                 // "GET", "POST", ... (as sent, not normalised)
    pub path: String,                   // "/api/hello" — without the query string
    pub query: String,                  // "a=1&b=2", or "" when there is no '?'
    pub version: String,                // "HTTP/1.1" or "HTTP/1.0"
    pub headers: HashMap<String, String>, // keys lower-cased ("content-length")
    pub body: String,                   // "" when there is no body
}

pub struct Response {
    pub status: i32,                    // 200, 404, ...
    pub headers: HashMap<String, String>,
    pub body: String,
}
```

- Struct literals and field access in codegen are verified
  (`tests/struct_values.fer` passes in `cargo test`: struct
  literals, nested structs, `&struct` parameters, field
  mutation). `HashMap<String, String>` values are verified
  (docs/SPEC.md §8: `HashMap<String, V>` with `V = String`).
  A struct holding a `HashMap` is fine — structs holding
  references are the banned case (docs/SPEC.md §5), and nothing
  here holds a reference.
- Header keys are stored **lower-cased** (ASCII `to_lowercase`,
  verified docs/SPEC.md §8), so lookup is `headers.get("content-length")`
  regardless of how the client capitalised the name. Header
  values are stored as sent, with leading/trailing ASCII
  whitespace trimmed (`.trim()`, verified). A repeated header
  name keeps the **last** value (documented; first-wins would
  be equally defensible, last-wins is the choice).
- `Response` constructors (associated functions, the
  `Response::ok` shape — `impl` on structs is verified, v1.1):

```rust
Response::text(body: String) -> Response    // 200, Content-Type: text/plain; charset=utf-8
Response::html(body: String) -> Response    // 200, Content-Type: text/html; charset=utf-8
Response::json(body: String) -> Response    // 200, Content-Type: application/json
Response::status(status: i32, body: String) -> Response // any status, text/plain
```

- `resp.set_header(name: &str, value: &str)` sets one header
  (`&mut self` method; the name is lower-cased on store).
  Two header names are **reserved**: `write_response` always
  writes its own `Content-Length` (computed from `body.len()`)
  and `Connection: close`, ignoring any user-set values for
  those two names. A server that wants a different
  `Content-Length` is lying about its body; a server that wants
  keep-alive is asking for a feature that does not exist (§4).

### 2.3 Request parsing — algorithm (Ferra, verified methods only)

`http::read_request(stream: &mut TcpStream) -> Result<Request, String>`

The stream is borrowed (`&mut`), not moved: the handler keeps
ownership and passes `&mut stream` (functions taking `&mut`
parameters are ordinary Ferra). Steps, in order:

1. **Read the header block.** Loop `read_up_to(4096)`, appending
   each chunk's bytes to a `Vec<u8>` buffer (`for b in chunk {
   buf.push(b); }` — `for x in vec` is verified,
   `examples/grep.fer:93`; `Vec<u8>` push is the generic `push`),
   until the 4-byte sequence `\r\n\r\n` is found by scanning
   the buffer (byte comparison loop on `buf[i]` — `Vec` indexing
   is verified, `tests/heap_vec.fer`), or the buffer exceeds
   **8192 bytes** (header limit, fixed constant). Exceeding it
   returns `Err("headers too large")` (→ 413, §2.3 step 5).
   EOF before the terminator returns `Err("incomplete request")`.
   `read_up_to` returning `Err` propagates as-is.
2. **Bytes to text.** `String::from_utf8(header_bytes)` (§1.7);
   invalid UTF-8 returns `Err("invalid utf-8")` (→ 400).
3. **Request line.** `.lines()` (verified: splits on `\n`,
   strips a trailing `\r` per line) gives the lines; the first
   line split on `" "` (`.split(" ")`, verified) must yield
   exactly 3 parts — method, target, version — else
   `Err("bad request line")`. The version must be `"HTTP/1.1"`
   or `"HTTP/1.0"`, else `Err("unsupported http version")`.
   The target split on `"?"` (`.split("?")`) gives the path
   (part 0) and the query (part 1 if present, else `""`).
   A target not starting with `"/"` is `Err("bad request line")`
   (v1 serves origin-form targets only — no absolute URIs,
   no `OPTIONS *`).
4. **Headers.** For each remaining line: `find(":")` (verified
   `.find`, returns the byte index or `-1`) gives the first
   colon; a line with no colon is `Err("bad header")`. The name
   is `&line[0..i]` (string slicing `&s[a..b]` is verified,
   `tests/heap_slice.fer:8`), trimmed and lower-cased; the value
   is `&line[i + 1..line.len()]`, trimmed. (The `+ 1` skips the
   colon; a space after it is removed by `trim()`.) An empty
   name is `Err("bad header")`.
5. **Body.** If a `transfer-encoding` header is present, return
   `Err("chunked transfer encoding is not supported")` (→ 400;
   chunked is out of scope, §4 — the error names the reason
   instead of misreading the body). Else read `content-length`:
   absent means an empty body. Present means a hand-rolled
   digit parse (no integer-parse builtin exists in Ferra —
   verified by inspection of `src/`: there is no `String` →
   integer parse): loop over the value's bytes, `c - '0'`
   (char arithmetic is verified, docs/SPEC.md §4.1), accumulating
   `n = n * 10 + digit`; a non-digit byte is
   `Err("bad content-length")`; overflow past `i32::MAX` is
   `Err("bad content-length")`. If the length exceeds
   **1,048,576 bytes** (1 MiB, fixed constant) return
   `Err("body too large")` (→ 413). Otherwise `read_exact`
   that many bytes (§2.3, below) and `from_utf8` them
   (→ 400 on invalid UTF-8). A body is read for **any** method
   with a `Content-Length`, not just POST.
6. **`read_exact(n) -> Result<Vec<u8>, String>`** is a Ferra
   helper in the `http` package (not a `std::net` primitive —
   §1.1: the runtime surface stays minimal): loop
   `read_up_to(4096)` until `n` bytes are accumulated or EOF;
   EOF early returns `Err("incomplete body")`. Bytes already
   read past the header terminator (the first `read_up_to` may
   return body bytes along with the headers) are kept in the
   buffer and consumed first — the parser must not discard
   them. (This is the classic HTTP parsing bug; the §5 tests
   send headers + body in a single segment to catch it.)

Error-to-status mapping (done by the handler, §2.4, not by the
parser — the parser returns `Result<Request, String>` and knows
nothing about status codes):

| `read_request` error | Status | Reason |
|---|---|---|
| `"headers too large"`, `"body too large"` | 413 | Content Too Large |
| anything else (`"bad request line"`, `"bad header"`, `"bad content-length"`, `"invalid utf-8"`, `"incomplete request"`, `"incomplete body"`, `"chunked transfer encoding is not supported"`, `"read failed"`, …) | 400 | Bad Request |

### 2.4 Routing — exact path + method, hand-written `if`/`else`

There is **no router table and no route registration API** in
v1. Ferra has no function pointers and no closures
(docs/self-hosting/BOOTSTRAP.md G-05/G-06, restated in docs/design/V1.2.md §1.1), so a table
of `(method, path, handler-fn)` cannot exist: there is no value
that denotes a function. Dispatch is a hand-written `if`/`else`
chain (or a `match` on the path inside a method check) in the
handler function, comparing `String ==` (verified, byte-wise):

```rust
fn handle_connection(mut stream: TcpStream) -> i32 {
    match http::read_request(&mut stream) {
        Ok(req) => {
            let resp = route(&req);
            let status = resp.status;
            let _ = http::write_response(&mut stream, &resp);
            eprintln!("{} {} -> {}", req.method, req.path, status);
            return 0;
        }
        Err(e) => {
            let status = if e == "headers too large" || e == "body too large" { 413 } else { 400 };
            let resp = Response::status(status, String::from("bad request\n"));
            let _ = http::write_response(&mut stream, &resp);
            return 0;
        }
    }
}
```

(`format!` with `{}` placeholders is verified, docs/SPEC.md §8;
`eprintln!` with three `{}` arguments follows the same rule.
`let _ = …` discards the `write_response` `Result` — a failed
write to a gone client is not worth a second error path.
Whether `let _ =` discards a `Move` value without a drop error
is §7 Q4 — if it does not compile, the handler binds the
result to a named variable and drops it at scope end.)

Routing rules:

- Match is **exact path + exact method**: `GET /` matches only
  `GET` on exactly `/`; `GET /api/hello?x=1` matches the `/api/hello`
  route (the query string is stripped before matching, §2.3);
  `GET /api/hello/` (trailing slash) does **not** match
  `/api/hello`. There is no prefix matching, no wildcards, no
  path parameters (`/users/{id}`), no case folding of paths.
- A known path with a wrong method returns **405 Method Not
  Allowed** (body `"method not allowed\n"`, §3.3); an unknown
  path returns **404 Not Found** (body `"not found\n"`).
  The 405 rule means the router must know the path set
  independently of the method: the chain checks the path first,
  then the method (or enumerates both orders — the implementer's
  choice, as long as the §3 contract holds).
- `HEAD` is not special-cased: `HEAD /` returns 405 in v1
  (a HEAD route would need a body-less response, which
  `write_response` does not support — §4).

### 2.5 Response building — `write_response`

`http::write_response(stream: &mut TcpStream, resp: &Response) -> Result<(), String>`

Serialises exactly this, in this order, with nothing else:

```
HTTP/1.1 {status} {reason}\r\n
Content-Type: {content-type}\r\n
{each user header, in HashMap insertion order: "Name: value\r\n"}
Content-Length: {body.len()}\r\n
Connection: close\r\n
\r\n
{body}
```

- `reason` comes from a fixed table: 200 `OK`, 400 `Bad
  Request`, 404 `Not Found`, 405 `Method Not Allowed`, 413
  `Content Too Large`, 500 `Internal Server Error`; any other
  status code gets `Unknown`. (An `if`/`else` chain — a `match`
  on `i32` needs a `_` arm, docs/SPEC.md §3, and the `_` arm is the
  `Unknown` case.)
- `Content-Type` defaults to `text/plain; charset=utf-8` when
  the response carries no `content-type` header (the
  constructors of §2.2 always set one; `Response::status`
  sets `text/plain`).
- User headers are emitted in `HashMap` insertion order
  (docs/SPEC.md §8: iteration order is insertion order of live
  entries) — so response bytes are deterministic for a given
  construction order, which is what makes the §3 byte-exact
  contract testable.
- The whole response is built as **one `String`** (concatenation
  with `+` / `push_str`, verified docs/SPEC.md §8) and sent with one
  `write_all_str` call. One call, not one per header: a client
  that disconnects mid-response then fails the whole write
  cleanly instead of half-sending headers. (Response sizes in
  v1 are small — the 8 KiB / 1 MiB request limits do not apply
  to responses; a handler that builds a 100 MB body will pay
  for it in one allocation, documented here.)
- `Connection: close` is always sent, and the handler drops the
  stream after `write_response` returns — **one request per
  connection, always** (§2.7).

### 2.6 JSON helpers — minimal, flat objects only

JSON lives in the `http` package (not a separate crate — there
is no registry yet, and a one-file JSON helper does not justify
a package of its own). Two directions, deliberately asymmetric:
**encoding** is general (any flat value the server builds);
**parsing** is narrow (flat objects, `i32` numbers, string
values only).

Encoding (all take/return `String`; values passed to
`json_field` / `json_object` / `json_array` are already-encoded
JSON fragments — the caller composes them):

```rust
http::json_escape(s: &str) -> String          // "\"hello\"" — quotes + escapes, see below
http::json_int(n: i32) -> String              // n.to_string()
http::json_bool(b: bool) -> String            // "true" / "false"
http::json_field(key: &str, value: &str) -> String // "\"key\":value"
http::json_object(fields: Vec<String>) -> String  // "{" + fields joined with "," + "}"
http::json_array(items: Vec<String>) -> String    // "[" + items joined with "," + "]"
```

- `json_escape` escapes `"` → `\"`, `\` → `\\`, newline →
  `\n`, carriage return → `\r`, tab → `\t`, and any other
  control byte below `0x20` as `\u00XX` (lowercase hex, four
  digits — built with char arithmetic and `to_string`, no
  format-string extensions). Non-ASCII bytes pass through
  unchanged (UTF-8 preserved, like `.to_lowercase()` passing
  non-ASCII bytes through, docs/SPEC.md §8). The result includes
  the surrounding quotes.
- Example: `json_object(vec![json_field("message",
  json_escape("hello, ferra"))])` produces
  `{"message":"hello, ferra"}` — the exact §3.3 body. (A
  `vec![…]` literal: `Vec` literals are written with
  `Vec::new()` + `push` in Ferra — there is no `vec!` macro;
  the example above is schematic. The §3 server builds the
  field list with `push`, or calls `json_escape` and formats
  the object with `format!` directly. The implementer picks
  the spelling; the bytes must match §3.3.)

Parsing (flat objects only — the server side of a form/JSON API
that reads a few fields out of a small object):

```rust
http::json_get_string(body: &str, key: &str) -> Option<String>
http::json_get_int(body: &str, key: &str) -> Option<i32>
```

- Both scan for `"key"` (via `.find`, verified), then skip
  whitespace and expect `:`, skip whitespace again, then read
  the value: a string (closing quote, with `\"` `\\` `\n`
  `\r` `\t` `\b` `\f` `\/` and `\uXXXX` escapes decoded —
  `\uXXXX` is decoded only when the code point is below 128,
  via `code as char` (verified, `examples/sortuniq.fer:66`);
  anything else is `None`) or an integer (optional `-`,
  digits, hand-rolled like §2.3 step 5, overflow → `None`).
- Limits, all deliberate: **flat objects only** (a value that
  is `{` or `[` is not parsed — `None`); **numbers are `i32`**
  (no floats, no exponents); **duplicate keys return the first
  match**; missing key, malformed JSON, or a type mismatch
  (asking for an int where a string sits) all return `None`
  — never a panic, never a partial value. Full JSON parsing
  (nested objects, arrays, floats) is future work (§4).

### 2.7 Threading model — one thread per connection (chosen)

**Decision: one thread per connection.** The accept loop spawns
one thread per accepted stream and never joins it:

```rust
fn main() {
    let listener = match std::net::TcpListener::bind("127.0.0.1:18080") {
        Ok(l) => l,
        Err(e) => {
            eprintln!("cannot bind: {}", e);
            panic!("cannot bind address");
        }
    };
    loop {
        match listener.accept() {
            Ok(stream) => {
                let _h = std::thread::spawn(handle_connection, stream);
            }
            Err(e) => {
                eprintln!("accept failed: {}", e);
            }
        }
    }
}
```

(The `let _h =` binding: the `JoinHandle` is dropped without
joining, which **detaches** the thread by design — docs/design/V1.2.md
§1.2. Whether `let _h` compiles for a `Move` value is §7 Q4;
if it does not, the handle is bound to a named variable in the
loop body and drops at the end of the iteration.)

Justification, in order:

1. **It is the only model the primitives support directly.**
   Blocking sockets + no `select` mean a thread that waits for
   work must block in `accept()` or `read_up_to()`; one thread
   per connection is the direct expression of that. The spawn
   argument is exactly the `TcpStream` (one argument, one
   owned single-slot `Send` value — docs/design/V1.2.md §1.1–§1.3), so no
   plumbing is needed.
2. **No shared state, so no locking.** Each handler owns its
   stream and nothing else (§1.3: handlers are stateless).
   There is no mutex, no shared counter, no connection table —
   and therefore no lock contention and no data race to audit
   (docs/design/V1.2.md §6, by construction).
3. **Failure isolation is the process-wide panic policy.**
   A handler that panics ends the whole process (docs/design/V1.2.md
   §1.4). That is why the handler's fallible paths are all
   `Result`s (§2.3–§2.5): a malformed request returns 400, it
   never panics. The §5.4 gate proves the server survives
   malformed input.
4. **Thread creation is cheap enough for v1.** One `clone`
   syscall + an 8 MiB virtual (not committed) stack per
   connection (docs/design/V1.2.md §4). No v1 measurement justifies a pool;
   if connection churn ever dominates, the pool design is
   already feasible — `TcpStream` is `Send` and single-slot,
   so a `std::sync::mpsc::channel` of `TcpStream` could feed
   fixed workers (§7 Q7) — but it is not v1.

Rejected alternative: a fixed worker pool with a dispatch
channel. Rejected for v1 because it needs a dispatcher thread,
a channel of streams, a shutdown protocol (there is no way to
tell workers to exit — no `close` beyond dropping the sender,
and the listener never stops), and a queue bound to choose —
all for a benefit no measurement supports yet. It stays the
documented next step if benchmarks show thread-per-connection
is a bottleneck.

Known holes of this model (documented, not hidden):

- **Unbounded threads.** Every connection costs a thread until
  its handler returns. A client that connects and sends nothing
  holds a thread forever (no read timeout, §4). A flood of
  connections can exhaust memory via thread stacks. v1 accepts
  this: the example server binds `127.0.0.1` only (§3.1), and
  production hardening (timeouts, connection caps) is future
  work.
- **Detached handlers, no join.** `main` returning ends the
  process and kills in-flight handlers mid-response
  (`exit_group`, docs/design/V1.2.md §1.4). A clean shutdown (drain, then
  exit) is future work.
- **One request per connection.** The handler reads one request,
  writes one response, and drops the stream. A client must
  reconnect per request. Keep-alive is out of scope (§4).

### 2.8 Limits (fixed constants, not configuration)

| Limit | Value | Exceeding it gives |
|---|---|---|
| Header block (request line + headers) | 8192 bytes | 413 (`"headers too large"`) |
| Request body (`Content-Length`) | 1,048,576 bytes (1 MiB) | 413 (`"body too large"`) |
| Listen backlog | 128 | (kernel drops excess SYNs) |
| Requests per connection | 1 | (connection closes after the response) |
| Concurrent connections | unbounded (one thread each) | (see §2.7 holes) |
| Read/write timeout | none (blocking) | (a stalled peer holds a thread forever) |

None of these is configurable in v1 — no config file, no
environment variables, no builder. Configuration is future
work; magic numbers in the library source, named as constants,
are the v1 mechanism.

## 3. Example server contract

### 3.1 Layout and startup

- Binary package `packages/hello-server/` (`ferra.toml`, `src/main.fer`),
  depending on the `http` library package by path
  (`ferra add http --path ../http`). Building it is project mode:
  `ferra build -p hello-server` (or `ferra build` inside the package
  directory), producing `target/hello-server`.
- It binds **`127.0.0.1:18080`** — loopback only, never `0.0.0.0`
  (a v1 server has no timeouts and no connection cap, §2.7, so it
  must not listen on a public interface by default). The port is a
  fixed constant in `main.fer`, not a CLI argument: `std::env::args`
  parsing for a `--port` flag is future work, and a fixed port is
  what makes the §3.4 test deterministic. Port 18080 is chosen
  because it is unprivileged and unlikely to collide with anything
  on a dev machine.
- Bind failure is fatal: `main` prints the error with `eprintln!`
  and panics (exit 101). A server that cannot bind must not
  pretend to run.
- One `eprintln!` line per request (`GET / -> 200`, method, path,
  status — §2.4). No other logging, no access log file.

### 3.2 Routes

| Method | Path | Response |
|---|---|---|
| `GET` | `/` | 200, `text/html; charset=utf-8`, the hello page (§3.3) |
| `GET` | `/api/hello` | 200, `application/json`, `{"message":"hello, ferra"}` (§3.3) |
| `GET` | anything else | 404, `text/plain; charset=utf-8`, `not found\n` |
| non-`GET` | `/` or `/api/hello` | 405, `text/plain; charset=utf-8`, `method not allowed\n` |
| non-`GET` | anything else | 404 (unknown path wins over wrong method) |

- The query string is stripped before matching (§2.3), so
  `GET /api/hello?x=1` returns the JSON body.
- No other routes, no static file serving (the hello page is a
  string literal in the source, not a file read from disk —
  `std::fs` could serve files, but the example does not), no
  POST route (the parser reads POST bodies, §2.3, but no route
  uses one in v1).

### 3.3 Exact expected responses (byte-exact)

The response bytes are fully determined by §2.5 (header order:
status line, `Content-Type`, user headers in insertion order,
`Content-Length`, `Connection: close`, blank line, body). These
are the golden bytes the §3.4 test diffs against. Lengths were
computed from the literal bodies, not estimated.

**`GET /` — 166 bytes total** (98-byte header + 68-byte body):

```
HTTP/1.1 200 OK\r\n
Content-Type: text/html; charset=utf-8\r\n
Content-Length: 68\r\n
Connection: close\r\n
\r\n
<!DOCTYPE html>\n<html>\n<body>\n<h1>hello, ferra</h1>\n</body>\n</html>\n
```

Body, exactly (68 bytes, trailing newline included):
`<!DOCTYPE html>\n<html>\n<body>\n<h1>hello, ferra</h1>\n</body>\n</html>\n`

**`GET /api/hello` — 116 bytes total** (90-byte header + 26-byte body):

```
HTTP/1.1 200 OK\r\n
Content-Type: application/json\r\n
Content-Length: 26\r\n
Connection: close\r\n
\r\n
{"message":"hello, ferra"}
```

Body, exactly (26 bytes, no trailing newline):
`{"message":"hello, ferra"}`

**`GET /nope` — 116 bytes total** (106-byte header + 10-byte body):

```
HTTP/1.1 404 Not Found\r\n
Content-Type: text/plain; charset=utf-8\r\n
Content-Length: 10\r\n
Connection: close\r\n
\r\n
not found\n
```

**`POST /` — 134 bytes total** (115-byte header + 19-byte body):

```
HTTP/1.1 405 Method Not Allowed\r\n
Content-Type: text/plain; charset=utf-8\r\n
Content-Length: 19\r\n
Connection: close\r\n
\r\n
method not allowed\n
```

Notes: `Connection: close` is present in every response (§2.5);
there is no `Date`, no `Server`, and no `Content-Type` beyond the
one listed — a header the server does not emit must not appear
in the golden bytes. Line endings in the header block are
`\r\n`; line endings in the HTML body are `\n` (the body is an
HTML string literal, not HTTP framing).

### 3.4 How it is tested — `curl` from localhost, exact responses

Manual / CI procedure (localhost only — no external network):

```sh
ferra build -p hello-server            # produces target/hello-server
./target/hello-server &                # run in the background
SERVER_PID=$!
sleep 1                                # let the listener bind (see note below)
curl -s -i http://127.0.0.1:18080/ > /tmp/got_root.txt
curl -s -i http://127.0.0.1:18080/api/hello > /tmp/got_json.txt
curl -s -i http://127.0.0.1:18080/nope > /tmp/got_404.txt
curl -s -i -X POST http://127.0.0.1:18080/ > /tmp/got_405.txt
diff /tmp/got_root.txt golden_root.txt     # byte-exact, must be empty
diff /tmp/got_json.txt golden_json.txt
diff /tmp/got_404.txt golden_404.txt
diff /tmp/got_405.txt golden_405.txt
kill $SERVER_PID
```

- The golden files are the §3.3 byte sequences, checked into the
  repo next to the test (the implementer writes them from §3.3;
  the byte counts 166 / 116 / 116 / 134 are the check that the
  files were written correctly).
- `curl -s -i` prints headers + body exactly as received;
  `diff` must be empty — a differing header order, a missing
  `Connection: close`, or a wrong `Content-Length` all fail.
- The `sleep 1` is a manual-test convenience, not part of the
  automated gate: the automated gate (§5.2) is a Ferra program
  that synchronises on a channel, because Ferra has no
  `sleep` and a fixed sleep is a race. `curl` is the
  human-verifiable check that a real HTTP client (not just
  Ferra talking to itself) accepts the server.
- A second `curl` run against the same server process must give
  identical bytes (the server is long-lived; the test proves it
  serves more than one connection in sequence).

## 4. What is NOT in scope

Explicitly out of v1. Anything here is a plain "unknown
function/type" or "not supported" error in v1, not a silent gap:

- **TLS** (https). No `TlsStream`, no certificates, no handshake.
  A TLS terminator in front of a Ferra server is the deployment
  story, not a v1 feature. TLS needs a crypto library first, and
  Ferra has none.
- **WebSocket.** No upgrade handshake (`Upgrade: websocket`),
  no frames, no masking. An `Upgrade` request is routed like any
  other request (404/405 by the §3.2 table).
- **HTTP/2 (and HTTP/3).** Binary framing, multiplexing, header
  compression, and server push are all out. HTTP/1.1 only, and
  only the subset in §2.3.
- **Chunked transfer encoding.** A request with
  `Transfer-Encoding: chunked` is rejected with 400 (§2.3 step
  5). A response is never chunked — `Content-Length` is always
  sent (§2.5).
- **Persistent connections (keep-alive).** One request per
  connection, `Connection: close` always (§2.5, §2.7). There is
  no `Connection: keep-alive`, no request pipelining, no
  second request on one stream (a second request's bytes are
  never read — the stream is dropped after the first response).
- **DNS resolution beyond literal IP / `localhost`.** §1.2: no
  hostnames, no `getaddrinfo`, no `/etc/hosts`.
- **IPv6.** §1.2: `::1` and `[::1]:8080` are parse errors.
- **Read/write timeouts, connection limits, rate limiting.**
  §2.7 holes: a stalled peer holds a thread forever; a flood
  of connections exhausts memory. No mitigation in v1.
- **Static file serving, directory listings, MIME sniffing.**
  The example serves string literals (§3.2). `Content-Type`
  is set by the handler, never guessed from a file extension.
- **Compression** (`Content-Encoding: gzip`), **caching**
  (`ETag`, `If-None-Match`, `Cache-Control` handling — a handler
  may *send* such headers as plain strings, the library does
  not interpret them), **cookies** (no parsing, no `Set-Cookie`
  helper), **authentication** (no Basic/Bearer helpers),
  **CORS** (no preflight handling — `OPTIONS` is routed like
  any other method).
- **HTTP methods beyond routing.** `HEAD`, `PUT`, `DELETE`,
  `PATCH`, `OPTIONS` parse as methods (§2.3 accepts any token)
  and are routed by the §2.4 rules; none has special semantics.
- **Request smuggling defences beyond strict parsing.** The
  parser rejects what §2.3 lists; there is no defence-in-depth
  beyond that (e.g. no limit on the number of headers, no
  duplicate-`Content-Length` rejection beyond last-wins —
  note: two different `Content-Length` values are a smuggling
  vector in real servers; v1 takes the last one and documents
  the hole. Rejecting duplicates is a one-line follow-up,
  §7 Q8).
- **UDP in the HTTP layer.** `UdpSocket` exists (§1.6) but
  nothing in HTTP uses it.
- **Windows and macOS targets for `std::net`.** §1.9–§1.10:
  Linux only in v1.
- **Porting `std::net` to the Ferra-written compiler.**
  Like v1.2 threads and v1.3 channels before it, the port is a
  separate step after the Rust compiler lands it (the Ferra
  compiler does not need sockets to compile itself).
- **Full JSON parsing.** §2.6: flat objects, `i32` numbers,
  string values only. No nested objects/arrays, no floats, no
  JSON `null` handling in parse (a JSON `null` value is `None`
  from the getters, same as a missing key).
- **A router, middleware, or a `serve()` abstraction.** §2.4:
  no function pointers means no handler registration; the
  accept loop is written by hand in `main`.

## 5. Acceptance gates

The design is called implemented only when **all** of §5.1–§5.6
pass. Numbers below are the measured baseline at HEAD
`5355d70` (2026-12-10, verified by the design author in this
run: `cargo test` 338/338 = 329 + 9, `ferra 2.1.0`, fib 55,
wc `4 13 75`); the implementer re-measures them after the
change and records the new counts in docs/design/NET.md §8.

### 5.1 Regression gates (must all still pass)

- `cargo test`: **338/338 + N new tests, 0 failed**, where N is
  the number of new tests the implementer adds (counted from
  the `cargo test` output, not estimated). Every test in §5.2
  is a `cargo test` test.
- fib = 55, wc = `4 13 75` (the standard gates, `.agents/AGENTS.md` §1).
- Threads: spawn = 5050, mutex = 4000; channels: mpsc 1000,
  pipeline 110 (docs/design/V1.2.md §7 / docs/design/V1.3.md §7 programs, re-run, not
  assumed).
- `ferra fmt --check` clean on all new `.fer` files; the
  formatter is idempotent on them.

### 5.2 New tests (Ferra fixtures, exact expected output)

All run through the existing `build_and_run_fixture` pattern
in `src/main.rs`, output compared exactly:

- `tests/net_tcp_echo.fer` — a server thread binds
  `127.0.0.1:18081`, accepts one stream, echoes one chunk
  back; `main` connects with `TcpStream::connect`, sends
  `"ping"`, reads the echo, prints it. Expected stdout:
  `ping\n`. (Covers: bind, accept, connect, `read_up_to`,
  `write_all_str`, drop-closes.)
- `tests/net_tcp_bind_fail.fer` — binding the same address
  twice: the second `bind` returns `Err("cannot bind address")`.
  Expected stdout: `cannot bind address\n`. (Covers the error
  model without needing a second process.)
- `tests/net_tcp_connect_refused.fer` — `connect` to a port
  with no listener returns `Err("cannot connect")`. Expected
  stdout: `cannot connect\n`.
- `tests/net_udp_echo.fer` — the receiver binds `127.0.0.1:18082`
  and the sender binds `127.0.0.1:18083`; the sender sends
  `"hello"` to the receiver with `send_to`, the receiver
  `recv_from`s it and prints the bytes plus the sender address.
  Expected stdout: `hello\n127.0.0.1:18083\n`. (Both ports are
  fixed in the test, so the sender string is deterministic;
  the point is that the sender address round-trips exactly.)
- `tests/http_parse.fer` — pure parser tests, no sockets:
  build `Request` strings by hand (a `GET` with query + two
  headers, a `POST` with `Content-Length: 5` and a body, a
  header with mixed-case name) and assert the parsed fields
  with `println!`. Expected stdout is the field dump the
  implementer writes from the fixtures (method, path, query,
  one header value, body). Malformed inputs (no colon in a
  header line, bad request line, bad `Content-Length`) are
  asserted as `Err` strings — the test prints the error
  message, not a panic.
- `tests/http_json.fer` — `json_object` / `json_field` /
  `json_escape` produce `{"message":"hello, ferra"}` exactly;
  `json_get_string` and `json_get_int` read fields back out of
  a flat object (including an escaped quote inside a string);
  a missing key and a type mismatch both print `none`.
  Expected stdout is written by the implementer from the
  fixtures (the object line must be byte-identical to the
  §3.3 JSON body).
- `tests/net_http_smoke.fer` — **the automated gate for §3:**
  one program, no `curl`, no `sleep`. `main` creates a channel,
  spawns a server thread (bind `127.0.0.1:18080`, send `()` on
  the channel once bound, then the §2.7 accept loop with the
  §3.2 routes), blocks on `recv()` for the ready signal, then
  acts as a client: `TcpStream::connect`, `write_all_str` a
  `GET / HTTP/1.1\r\nHost: x\r\n\r\n` request, `read_exact` the
  full 166-byte response (looping `read_up_to` until the
  `Content-Length` bytes arrive, then comparing the body to the
  literal), and repeats for `/api/hello` (116 bytes) and
  `/nope` (116 bytes). Expected stdout: `ok\nok\nok\n`
  (one line per route, printed only after the byte-exact
  comparison succeeds). The server thread is never joined —
  `main` returning ends the process and kills it (docs/design/V1.2.md
  §1.4). The ready-channel is what makes this deterministic
  without `sleep` (Ferra has no `sleep`, docs/design/V1.2.md §5).
- `--emit-asm` parity: `tests/net_tcp_echo.fer` and
  `tests/net_http_smoke.fer` run through `--emit-asm` with the
  same expected outputs (the V1.2/V1.3 asm-parity pattern,
  `e2e_*_asm` in `src/main.rs`).

Negative tests (compile-time rejections, asserted with
`check_fails_with` in `src/main.rs`, exact messages from §1.4
and §1.3):

- `TcpStream` used after move (moved into `spawn`, then used
  in `main`) → the existing use-after-move error.
- A struct as a spawn argument carrying a stream (multi-slot)
  → `type 'Conn' cannot be sent to another thread: only
  single-slot values can cross a thread boundary` (the docs/design/V1.2.md
  §2.4 message shape, with the struct's name).
- `std::net` on Windows: `ferra build --target windows-x86_64`
  on a file using `TcpListener` → a compile error naming
  `std::net` and Windows (exact message fixed by the
  implementer and recorded here in §8).

### 5.3 Live `curl` test (the §3.4 procedure)

The §3.4 procedure runs against the built `hello-server`,
with all four `diff`s empty (166 / 116 / 116 / 134 bytes).
This is the only gate that uses a non-Ferra client, and it is
required: the Ferra-only smoke test (§5.2) cannot catch a
server that only Ferra understands. `curl` must be present on
the build host; if it is not, the implementer installs it or
records the gate as not run (never as passed).

### 5.4 No-panic / survival gates

- **Malformed input does not kill the server.** With the
  server running, send in sequence: an empty connection
  (connect + close at once), garbage bytes (`"garbage\r\n\r\n"`),
  a header block over 8192 bytes, a `Content-Length: abc`
  request, and a request that disconnects mid-body. After each
  one, `curl http://127.0.0.1:18080/api/hello` must still
  return the 116-byte JSON response. (Any handler panic kills
  the whole process under docs/design/V1.2.md §1.4, so a surviving server
  proves no handler panicked.)
- **SIGPIPE gate.** A client connects, sends `GET /`, and
  closes the socket before reading the response; the server
  must stay alive and answer the next `curl` with 200. (Without
  the §1.8 SIGPIPE ignore, the `write_all_str` in the first
  handler would kill the process.)

### 5.5 Docs and version gates

- docs/SPEC.md gains a `std::net` + HTTP entry (same shape as the
  v1.2/v1.3 entries in §8 and §10), and the version is bumped
  only after verification (`.agents/AGENTS.md` §6).
- `docs/INDEX.md` gains the `docs/design/NET.md` entry (already done by
  the design — the implementer keeps it).
- docs/design/NET.md §8 ("Implementation notes") is filled in by the
  implementer with the measured numbers: new `cargo test`
  count, the §5.2 outputs, the `curl` diff results, the
  Windows compile-error message, and any deviation from this
  design (with reasons).
- No performance numbers are promised by this design. If the
  implementer measures any (e.g. sequential-`curl` throughput),
  they go in §8 with the machine, commit, and method
  (docs/BENCHMARK.md rules: re-run `./bench/run.sh` before making
  fresh performance statements) — not in this section.

### 5.6 What is deliberately NOT gated

- No load test, no concurrent-client count, no latency target.
  Thread-per-connection (§2.7) is chosen for simplicity, not
  measured performance; a benchmark is future work.
- No test on a real network (all tests are loopback). No IPv6,
  DNS, or TLS test — all out of scope (§4).

## 6. Implementation order

1. Design (this file) — before any code.
2. Runtime: SIGPIPE ignore in `_start`, `ferra_net_parse_addr`
   + `sockaddr_in` builder, `ferra_net_tcp_*` helpers in `elf.rs`
   (direct-ELF emitter) and the matching helpers in `codegen.rs`
   (`--emit-asm` emitter, same `syscall` instructions, no libc
   `socket()` calls). `String::from_utf8` + `ferra_utf8_validate`
   in both emitters.
3. Type checker / borrow checker: `TcpListener` / `TcpStream` /
   `UdpSocket` as `Move`, single-slot, `Send`, not `Sync`, not
   `Copy`; the §1.1 methods; the §1.4 error messages; the
   Windows-target compile error (§1.9). IR lowering following
   the `Mutex::new` / `channel()` precedent (helpers return the
   `Result` box directly).
4. `UdpSocket` (§1.6) — after TCP works, not before.
5. HTTP library package `packages/http/` (parser §2.3, response
   §2.5, JSON §2.6) + the example server `packages/hello-server/`
   (§3), written as Ferra code and debugged with `ferra check`
   before any socket test exists.
6. Tests (§5.2) + `--emit-asm` parity + the `curl` procedure
   (§5.3) + survival gates (§5.4).
7. docs/SPEC.md update + version bump (only after steps 1–6 are
   green) + docs/design/NET.md §8 implementation notes + local commit.
   Porting to the Ferra-written compiler is a separate step
   afterwards, not part of this one.

## 7. Open questions (for the implementer, in priority order)

- **Q1 — Shared state across connections.** §1.3 states handlers
  are stateless because `spawn` takes one single-slot argument.
  If real servers need a shared counter or registry, the fix is
  a language change (multi-argument `spawn`, or struct spawn
  arguments, or a `static`), not a library change. The
  implementer must not smuggle shared state in through a
  global, a file, or an environment variable to work around
  this — if the example server needs it, that is a design
  change to this file first.
- **Q2 — `let _h = spawn(...)` / `let _ = expr` for `Move`
  values.** §2.4 and §2.7 use `let _h` (detached handle) and
  `let _ =` (discarded `Result`). Whether the borrow checker
  accepts discarding a `Move` value this way is unverified.
  If it does not compile, the fallback is a named binding
  dropped at scope end (`let h = spawn(...);` with `h` unused
  in the loop body; `let r = write_response(...);` with `r`
  unused). Record the outcome in §8.
- **Q3 — `u8 as char` casts.** `i32 as char` is verified
  (`examples/sortuniq.fer:66`); whether a `u8` value casts to
  `char` the same way is unverified. Nothing in this design
  depends on it (§1.7 chooses `from_utf8` over a push loop),
  but if the implementer uses a push loop anywhere, they must
  verify the cast first.
- **Q4 — `&Vec<u8>` → `&[u8]` coercion at a method call site.**
  `write_all(&buf)` relies on the same coercion
  `std::fs::write_bytes` accepts for its parameter (docs/SPEC.md §8:
  `&v`, `&v[a..b]`). Verify it works when the receiver is a
  method argument, not just a free-function argument; if it
  does not, change `write_all` to take `Vec<u8>` by value…
  no — that would move the buffer on every write. The real
  fallback is `write_all` taking `&Vec<u8>`; record the choice
  in §8.
- **Q5 — `match` on a `(String, String)` tuple for routing.**
  `match (7, 8)` on integer tuples is verified
  (`tests/tuples.fer:19`); matching a tuple of `String`s
  against string-literal patterns is unverified. The design
  uses `if`/`else` (§2.4) and does not depend on it; if the
  implementer finds tuple-of-String matching works, they may
  use it for the router, but the §3 byte contract is unchanged.
- **Q6 — Listen backlog (128) and port 0.** Both are fixed in
  §1.1/§1.2 without measurement. If the backlog proves too
  small under the §5.4 flood (it will not be hit by the v1
  tests), raising it is a one-line change; adding a backlog
  parameter or a `local_addr()` accessor is a design change.
- **Q7 — A channel of `TcpStream` (future worker pool).**
  §2.7 claims this is feasible because `TcpStream` is `Send`
  and single-slot (docs/design/V1.3.md §1.3 rules). Verify it when the pool
  is designed — in particular that the channel's
  `ty_is_single_slot` / `ty_is_send` arms accept the new
  handle types — but do not build the pool in v1.
- **Q8 — Duplicate `Content-Length` headers.** §2.3 takes the
  last value; two differing values are a request-smuggling
  vector. Rejecting duplicates (400 on any repeat) is a
  one-line follow-up the implementer may take, but it changes
  the §2.3 contract, so it must be recorded in §8 if done.
- **Q9 — String range slicing `&s[a..b]` does not compile.**
  §2.3 step 4 claims it is verified (`tests/heap_slice.fer:8`),
  but that line is only a comment; the type checker rejects a
  `Range` index on `String` ("string index must be an integer,
  found `Range<i32>`"). The phase-2 implementation works around
  it with a private `substr(s: &str, start: i32, end: i32) ->
  String` byte loop (`s[i]` + `String::push`, byte-exact for
  UTF-8). Observable behaviour is unchanged, but the design's
  step 4 must be corrected, or string slicing must be
  implemented.
- **Q10 — Associated functions (no-`self` methods) do not
  exist.** §2.2's `Response::text` / `::html` / `::json` /
  `::status` cannot be written: the compiler rejects a method
  with no `self` parameter ("method `make` in `impl ...` has no
  `self` parameter; v1.0 methods must take `self`, `&self` or
  `&mut self`"). The phase-2 implementation uses free functions
  instead (`http::response_text` / `response_html` /
  `response_json` / `response_status`, plus a private
  `new_response`). Observable behaviour is identical; the
  design's §2.2 spelling must be corrected, or associated
  functions must be implemented.
- **Q11 — `mut` parameters do not parse.** §2.4/§2.7 spell the
  handler `fn handle_connection(mut stream: TcpStream)`; the
  parser rejects it ("expected identifier, found 'mut'"). The
  phase-2 implementation takes `stream: TcpStream` and rebinds
  (`let mut stream = stream;`) inside. The design's spelling
  must be corrected, or `mut` parameters must be implemented.
- **Q12 — User structs cannot be `Result` payloads in codegen
  v0.1.** `Result<Request, String>` fails at codegen ("type
  `__ferra__http__Request` cannot be a `Result` payload in
  codegen v0.1; payloads must be i32/bool/f64/String/Box/Vec/
  slice/&T, a user enum, or a nested Option/Result"); a tuple
  payload fails too ("tuple payload elements must fit in one
  64-bit slot"). The Ferra-written compiler hit the same wall
  (it uses a struct-with-`ok`/`err`-fields result pattern).
  The phase-2 implementation uses an out-parameter API instead:
  `read_request(stream: &mut TcpStream, req: &mut Request) ->
  Result<(), String>`, `parse_request(raw: &str, req: &mut
  Request) -> Result<(), String>`, plus `empty_request() ->
  Request`; `parse_head` returns the content length as
  `Result<i32, String>` (i32 is a legal payload). Fields are
  assigned only after all fallible steps, so on error `req` is
  untouched. Same error strings, same parsing, same caps. The
  design's §2.2/§2.3 return types must be corrected, or struct
  `Result` payloads must be implemented.
- **Q13 — Taking `&` of a struct field miscompiles.** In the
  phase-2 implementation `out.push_str(&resp.body)` produced
  garbage bytes (direct emitter) and `s2.push_str(&r.body)`
  segfaulted (probe). This is the P1 "never take `&` of a
  struct field" rule, and it applies to the Rust-written
  compiler too, not just the Ferra-written one. The
  implementation clones the field to a local first (`let body
  = resp.body.clone();` then `push_str(&body)`); method calls
  on fields (`.len()`, `.get()`, `.keys()`) and field values as
  `println!`/`format!` arguments are fine. The rule must be
  written into the spec / dogfood notes, or the miscompile
  must be fixed.
- **Q14 — Default binary name normalises hyphens.** The
  default binary for package `hello-server` is
  `target/hello_server`, not `target/hello-server` as §3.1/§3.4
  say. The phase-2 implementation fixes it with an explicit
  `[[bin]] name = "hello-server" path = "src/main.fer"` in
  `packages/hello-server/ferra.toml` (T5 multibin precedent).
  The design's §3.1/§3.4 must name the `[[bin]]` explicitly.
- **Q15 — `--emit-asm` heap corruption in multi-threaded
  socket programs (BLOCKED gate).** docs/design/NET.md §5.2 requires
  `--emit-asm` parity for `net_tcp_echo` and `net_http_smoke`.
  `net_http_smoke` under `--emit-asm` aborts flakily with
  glibc heap errors (`malloc(): unaligned tcache chunk
  detected`, `corrupted double-linked list`, `sysmalloc:
  assertion failed`) or SIGSEGV, exit 134/139, after 1–2 `ok`
  lines; the direct emitter prints `ok ok ok`, exit 0. The
  bug is in the compiler's asm emitter, not in the HTTP
  library: a minimal repro with no HTTP code at all — a
  threaded echo server (accept loop + `spawn` per connection,
  `read_up_to` + `write_all`, 5 sequential pings) — aborts
  1/10 runs under `--emit-asm` and 0/10 under the direct
  emitter; the same logic with no threads (two processes)
  passes 6/6 under `--emit-asm`. Bisection ruled out the
  `for`-over-`Vec` loop, the index push loop, `write_all` of a
  push-grown `Vec`, helper-vs-inline handler shape, and the
  read size (64 vs 4096); the generated handler assembly and
  the `ferra_vec_push` / `ferra_net_tcp_read` /
  `ferra_net_tcp_write_all` / `ferra_drop_string` helpers were
  inspected and look correct. One real (minor) asm-emitter
  issue was found on the way: the slice box created by a
  `&Vec<u8>` → `&[u8]` coercion is never freed (a 16-byte leak
  per `write_all` call). Q16 below shows the bug is not
  socket-specific at all: any concurrent heap allocation in
  spawned threads corrupts memory under `--emit-asm` too. The
  §5.2 asm-parity gate for `net_http_smoke` is therefore
  recorded as BLOCKED, with no asm test added to the suite (a
  flaky test would be worse than no test); `tests/http_e2e.rs`
  documents this at the top. Fixing it is a compiler task
  (`src/`, out of scope for phase 2), not a library task.
  **Fixed 2026-12-10** (allocator-lock phase 1, Rust
  compiler only): the cause was **not** a drop/ownership
  interaction — it was the asm emitter's use of libc
  `malloc`/`free` in threads created with a raw `clone`
  syscall and no `CLONE_SETTLS`. A `clone` child inherits
  the parent's glibc TLS block, including the per-thread
  `tcache`, so two threads freed into the same tcache and
  glibc aborted with `double free detected in tcache 2`.
  The fix removes libc from the asm emitter entirely:
  `src/codegen.rs` now emits the same `mmap`-based
  `ferra_alloc` / `ferra_free` / `ferra_realloc` (bump arena
  + freelist, under the allocator lock) as the direct
  emitter, and all 75 libc call sites became
  `ferra_alloc`/`ferra_free`/`ferra_realloc` calls (the
  generated `.s` contains no `call malloc`/`free`/`realloc`;
  the `-lc` link is kept but unused, and the binary has no
  undefined `malloc`/`free`/`realloc` symbols). One layout
  consequence was fixed on the way: the thread-stack top is
  now computed from the mapped size in the block header
  (`base + mapped size`), as the direct emitter does —
  `ferra_alloc` returns 8 bytes past the base, so `ptr +
  8388608` would have left the child's stack misaligned by
  8. The smoke fixture now passes 10/10 under `--emit-asm`
  (`ok` ×3), and `net_http_smoke_fixture_asm` covers the
  §5.2 parity gate. The 16-byte slice-box leak noted above
  (one per `write_all` call) is unchanged — it is a leak,
  not a crash, and still open.
  **Fixed 2026-12-10** (Rust compiler only, `src/ir.rs` —
  one fix covers both emitters, which share the IR
  lowering): `lower_net_data_arg` now lowers the byte source
  of `write_all` / `send_to` / `std::fs::write_bytes`. A
  whole-`&Vec<u8>` borrow (`&v`) reads (data, len) straight
  from the Vec, so no slice box is allocated at all; any
  other source that creates a fresh box (`&v[a..b]`, `&a`, a
  slice-returning call) has the box dropped (`DropKind::Slice`)
  right after the helper call, on both the `Ok` and the `Err`
  path (the helper returns a `Result` box and never aborts).
  A slice the caller already owns (a variable, a parameter,
  a reborrow) is dropped exactly once, by its owner. One
  measurement caveat: `ferra_free` is a no-op for arena
  blocks (docs/design/RAM-OPT.md), so the drop alone would not move RSS
  — the measurable win comes from never allocating the box
  for whole-Vec borrows. Repro (loopback TCP, 500,000
  `write_all(&buf)` calls, peak RSS): direct emitter 33.4 MB
  → 21.5 MB, `--emit-asm` 34.3 MB → 23.5 MB (the ~12 MB drop
  is 24 bytes × 500,000: the 16-byte box plus its 8-byte
  header). The Ferra-written compiler still has the leak —
  its lowering is separate Ferra code, and porting this fix
  there needs its own change plus a re-bootstrap.
- **Q16 — Concurrent heap allocation in spawned threads
  corrupts memory in BOTH emitters (BLOCKED gate).** The
  §5.2 `net_http_smoke` gate is flaky under the direct emitter
  too (~10–20% of runs: exit 101 `out of memory`, hang, or
  SIGSEGV), although the same program passes most runs. The
  cause is in the compiler runtime, not the HTTP library. A
  library-free repro — two threads each running
  `format!("hello {}", i)` in a loop (expected `18890 18890`)
  — fails under the direct emitter with `out of memory`
  (exit 101), SIGSEGV, bus error, or garbage numbers
  (`3716383`, `71325865022642`), and under `--emit-asm` with
  SIGSEGV or `free(): double free detected in tcache 2`; the
  same logic single-threaded prints `18890 18890`. An even
  smaller repro — two threads doing only `String::from("hello
  ")` + `push_str("world")` in a loop (expected `22000 22000`)
  — segfaults 5/5 under the direct emitter and aborts 5/5
  under `--emit-asm` (`double free`, `unaligned tcache chunk`).
  No sockets, no HTTP, no `format!` are involved. The direct
  emitter's mechanism is documented in the code itself:
  `ferra_alloc`'s bump arena is single-threaded (`src/elf.rs`,
  "The arena is single-threaded, like the freelist below") —
  it bumps the shared `ferra_arena_cur` with no lock, so two
  threads allocating at once get overlapping blocks. The asm
  emitter uses thread-safe libc `malloc`, so its failure must
  have a second, shared-with-the-IR cause (still
  unidentified); the double-free symptom points at a
  drop/ownership interaction in concurrent string building.
  Consequence: no existing thread test trips it because
  `threads_spawn` / `threads_mutex` / `channels_*` only move
  integers across threads — the smoke fixture is the first
  test that allocates heap values in spawned threads. The
  `net_http_smoke_fixture` test in `tests/http_e2e.rs` is
  therefore `#[ignore]`d (runnable explicitly with
  `cargo test --test http_e2e -- --ignored`); the
  hello-server `curl` tests are unaffected because `curl` is
  an external client, requests are sequential, and the
  server's main thread blocks in `accept()` (no allocation)
  while a single handler runs. Fixing this is a compiler
  task: lock the arena (or give each thread its own arena)
  for the direct emitter, and find the shared IR-level cause
  for the asm emitter. Until then, any threaded Ferra server
  that allocates in its handlers is unreliable by
  construction — this bounds what the HTTP library can
  promise in v1.
  **Fixed 2026-12-10** (allocator-lock phase 1, Rust
  compiler only; the Ferra-written compiler is phase 2).
  Direct emitter: `ferra_alloc` / `ferra_free` now run under
  a new `ferra_alloc_lock` word (`src/elf.rs`,
  `emit_alloc_lock_acquire` / `emit_alloc_lock_release`) —
  Linux: a 3-state futex lock (0 = free, 1 = locked, 2 =
  locked with a waiter; `FUTEX_WAIT` when contended,
  `FUTEX_WAKE` on release); Windows: the word is an SRWLOCK;
  macOS: a spinlock. `ferra_free` skips the lock entirely
  for arena blocks (stored size < 4096): the size is written
  once at allocation and never changes, so freeing such a
  block touches no shared state. The lock is taken once per
  call — the arena-refill retry jumps to an internal label,
  not back to the symbol entry. Asm emitter: the failure
  had no shared IR-level cause at all (see Q15) — it now
  uses the same locked `ferra_alloc` instead of libc
  `malloc`. Repro `tests/threads_alloc.fer` (the smaller
  repro above, as a checked-in fixture, with
  `e2e_threads_alloc` / `e2e_threads_alloc_asm` tests in
  `src/main.rs`): before the fix it crashed 10/10 under
  both emitters (direct: 8× SIGSEGV, 2× exit 101 `out of
  memory`, 1× SIGBUS; asm: 7× `double free detected in
  tcache 2`, 3× SIGSEGV); after the fix it prints `22000
  22000`, exit 0, 12/12 under both emitters, and
  `net_http_smoke` passes 10/10 under both emitters
  (`ok` ×3). Single-threaded cost (bench pack, same VM):
  `runtime_fib30` p50 11.92 ms (before 11.64 ms),
  `runtime_wc_1mb` p50 10.74 ms (before 10.56 ms),
  test-driver `check` 0.45 s / 83.6 MB RSS (before 0.43 s /
  83.6 MB) — all inside the shared VM's run-to-run noise;
  a pathological alloc-only loop (200k iterations of
  `String::from` + `push_str`, 400k allocs + 400k frees)
  went from p50 23.15 ms to 26.11 ms (+13%, ~7.5 ns per
  alloc) — the lock's real cost, visible only when a
  program does nothing but allocate. `cargo test` is 427
  passed, 0 failed, 0 ignored.
  **Ported to the Ferra-written compiler 2026-12-10**
  (allocator-lock phase 2): `ferra-src-clean/` only
  (`ferra-src/` is read-only) — `codegen_runtime.fer`
  (`runtime_alloc_lock_acquire` /
  `runtime_alloc_lock_release`, wired into `runtime_alloc`
  / `runtime_free` exactly as in `src/elf.rs`, including
  the lock-free arena fast path in `free`), a new
  `x86_xchg_rip` helper in `codegen_x86.fer`, and the
  `ferra_alloc_lock` quad in `codegen_codegen.fer`
  (`.rodata` tail 48 → 56 bytes). Same 3-state futex lock,
  Linux only — the Ferra compiler has no Windows/macOS
  target, so no SRWLOCK/spinlock branch exists there;
  `ferra_realloc` needs no change (it calls the now-locked
  `ferra_alloc` / `ferra_free`). Re-bootstrap: port-stage1
  (3,520,673 bytes, 0.8 s) → port-stage2 (15.7 s) →
  port-stage3 (15.6 s), port-stage2 vs port-stage3
  byte-identical (3,518,839 bytes), both `ferra 2.1.0`.
  Repro `tests/threads_alloc.fer` under port-stage3 prints
  `22000 22000`, exit 0, 10/10 — under the pre-fix
  port-stage2 it crashed 10/10 (2× bus error, 5× SIGSEGV,
  3× exit 101 `out of memory`). The lock is confirmed in
  the emitted bytes: a port-stage3-built repro binary
  contains 6 RIP-relative `xchg` instructions (2 acquire
  claims + 2 contended marks + 2 releases) where the
  pre-fix binary contains none. Full gates under
  port-stage2/3: fib 55 (stage-2 and stage-3 binaries
  byte-identical), wc 4 13 75, package wc 4 13 75, spawn
  5050, mutex 4000, mpsc 1000, pipeline 110, driver suite
  94/94, e2e harness 59/59. Single-threaded cost on the
  Ferra side (same alloc loop and fib30, 7 runs each,
  median): alloc loop 22.31 ms → 25.64 ms (+15%, ~8 ns
  per alloc — the same lock cost as the Rust side), fib30
  11.59 ms → 11.64 ms (noise); test-driver `check`
  5.8–6.0 s / 405 MB RSS, unchanged. `net_http_smoke`
  itself cannot run under the Ferra compiler (`std::net`
  is Rust-compiler-only — the fixture fails to compile
  with `unknown type http::Request`), so the repro is the
  Ferra-side gate for the fix; the 16-byte slice-box leak
  from Q15 is fixed in the Rust compiler (see Q15) but still
  open in the Ferra-written compiler. The unlocked-arena code
  in the macOS ARM64 emitter (`src/arm64_emit.rs`) was fixed
  2026-12-10 (LDAXR/STXR spinlock around `ferra_alloc`/`ferra_free`,
  structural verification only — no ARM64 runner on this host).

## 8. Implementation notes

Implemented 2026-12-10 (phase 2, docs/design/NET.md §2 + §3), local HEAD
`0e854c4` + this commit (see `git log`; the phase-2 files are
`packages/http/`, `packages/hello-server/`,
`tests/http_parse.fer`, `tests/http_json.fer`,
`tests/net_http_smoke.fer`, `tests/http_e2e.rs`).

Measured in this run:

- `cargo test`: **409 passed, 0 failed** in the main binary +
  **6/6** in `tests/http_e2e.rs` + **9/9** in
  `tests/lsp_sessions.rs` (424 total). The main-binary count
  includes tests added by parallel coordinators since the 383
  baseline (LSP/formatter port, macOS ARM64); the phase-2
  additions are the 6 `http_e2e` tests. One failure found and
  fixed during the run: `fmt::tests::idempotent_and_self_formatted_tests`
  failed because `tests/http_parse.fer` was not in canonical
  form — fixed by running `ferra fmt` on it (the formatter
  keeps the long `parse_request("...", &mut req)` calls on one
  line).
- Regression gates, all still passing: fib 55, wc `4 13 75`
  (single-file and package `packages/wc`), traits, floats
  (direct + asm), threads_spawn 5050 (direct + asm),
  threads_mutex 4000 (direct + asm), channels_mpsc 1000
  (direct + asm), channels_pipeline 110 (direct + asm),
  project tests 16/16.
- §5.2 fixture outputs (direct emitter, via
  `tests/http_e2e.rs` probe packages):
  - `tests/http_parse.fer`: `GET`, `/api/hello`, `x=1&y=2`,
    `HTTP/1.1`, `Value`, `example.com`, `body=[]`, `POST`,
    `/submit`, `body=[hello]`, `/a`, `b?c`, then `bad header`,
    `bad request line`, `bad content-length`, `chunked transfer
    encoding is not supported`, `incomplete request`, `headers
    too large`, `body too large`, `incomplete body`,
    `unsupported http version`, `bad request line`.
  - `tests/http_json.fer`: `{"message":"hello, ferra"}`,
    `"a\"b\\c\nd\te\rf"`, `"a\u0001b"`, `-42`, `0`, `true`,
    `false`, `[1,"x",true]`, `s:ferra`, `i:42`, `s:a"b`, `i:-7`,
    `s:[]`, `none` ×5, `s:A`, `none`.
  - `tests/net_http_smoke.fer`: `ok`, `ok`, `ok` — when it
    runs to completion. **Fixed 2026-12-10** (allocator-lock
    phases 1–2 — see Q15/Q16 below): the
    fixture now passes 10/10 runs under the direct emitter
    and 10/10 under `--emit-asm`, and the test in
    `tests/http_e2e.rs` runs un-ignored in both emitters
    (`net_http_smoke_fixture` +
    `net_http_smoke_fixture_asm`). Before the fix it failed
    ~10–20% of runs under the direct emitter (exit 101 `out
    of memory`, hang, or SIGSEGV) and ~10–40% under
    `--emit-asm`, because of the pre-existing compiler bugs
    in Q15/Q16 (concurrent heap allocation in spawned
    threads), not because of the HTTP library. The
    Ferra-written compiler port of the lock (phase 2) makes
    the library-free repro `tests/threads_alloc.fer` pass
    10/10 under port-stage3; the smoke fixture itself still
    cannot run under the Ferra compiler, which has no
    `std::net` (it fails to compile there with `unknown
    type http::Request`).
    `tests/http_parse.fer` and `tests/http_json.fer` also pass
    under `--emit-asm` with byte-identical output.
- §5.3 live `curl` test (real server, `curl -i`, diffed
  byte-for-byte against `packages/hello-server/golden/*.txt`):
  root 166 bytes, json 116, 404 116, 405 134 — **all four
  diffs empty**, two full rounds. Server log: `GET / -> 200`,
  `GET /api/hello -> 200`, `GET /nope -> 404`,
  `POST / -> 405`.
- §5.4 survival gates (in `tests/http_e2e.rs`,
  `hello_server_survival`): after each of empty connection,
  garbage `garbage\r\n\r\n`, >8192-byte header block,
  `Content-Length: abc`, disconnect mid-body, and the SIGPIPE
  case (valid GET, close before reading), `curl /api/hello`
  still returns the exact 116-byte JSON; the server process
  stays alive through all six cases.
- `ferra fmt --check` clean on all five new `.fer` files, and
  `ferra fmt` is idempotent on copies of them (both checked in
  `tests/http_e2e.rs`).
- Windows compile error: covered by the phase-1 test
  `net_windows_rejected` in `src/main.rs` — a Windows build of
  a program using `std::net` fails with an error naming
  `std::net` and Windows. No new Windows work in phase 2.

Q1–Q8 outcomes:

- Q1 (shared state): unchanged — handlers are stateless in v1;
  the example server needs no shared state.
- Q2 (`let _h` / `let _ =` for `Move` values): **yes, both
  compile** — `let _h = std::thread::spawn(...)` and
  `let _ = stream.write_all_str(...)` are used throughout the
  library and the server.
- Q3 (`u8 as char`): not needed — no push loop over bytes into
  a `String` is used; `from_utf8` is used instead. The
  `substr` helper uses `String::push(c)` with `s[i]` (a `char`
  holding a byte value), which appends the low byte.
- Q4 (`&Vec<u8>` → `&[u8]` coercion): **works** — `write_all(&buf)`
  and `write_all(&chunk)` compile and behave correctly in the
  echo test and the server. No signature change needed.
- Q5 (tuple-of-`String` match for routing): not used — routing
  stays a hand-written `if`/`else` chain (§2.4), as designed.
- Q6 (backlog 128 / port 0): unchanged; the §5.4 flood was not
  run (no flood test in v1), the backlog was not hit.
- Q7 (channel of `TcpStream`): not built in v1; unverified.
- Q8 (duplicate `Content-Length`): not taken — last value wins,
  as §2.3 specifies.

Deviations from this design (all also recorded as new open
questions in §7, Q9–Q15):

- §2.2: no associated functions — response constructors are
  free functions (`http::response_text` / `response_html` /
  `response_json` / `response_status`). (Q10)
- §2.2/§2.3: no `Result<Request, String>` — `read_request` and
  `parse_request` take `req: &mut Request` as an out-parameter
  and return `Result<(), String>`; `empty_request()` builds a
  blank request; `parse_head` returns `Result<i32, String>`
  (the content length). (Q12)
- §2.3 step 4: no string range slicing — a private `substr`
  byte loop is used instead. (Q9)
- §2.4/§2.7: no `mut` parameters — the handler rebinds
  `let mut stream = stream;` inside. (Q11)
- §2.5: `write_response` clones `resp.body` to a local before
  `push_str(&body)` — never take `&` of a struct field. (Q13)
- §3.1/§3.4: explicit `[[bin]] name = "hello-server"` so the
  binary is `target/hello-server`, not `target/hello_server`.
  (Q14)
- §5.2: the channel in the smoke test is `Sender<i32>` /
  `send(1)`, not `()` as the section sketches — a unit payload
  was not verified as a channel payload type.
- §5.2: `--emit-asm` parity for `net_http_smoke` was BLOCKED by
  a pre-existing asm-emitter bug (Q15), and the direct-emitter
  smoke gate was BLOCKED by the concurrent-allocation bug
  (Q16); both are fixed (allocator-lock phases 1–2, 2026-12-10
  — see Q15/Q16; phase 2 ported the lock to the Ferra-written
  compiler), the smoke test in
  `tests/http_e2e.rs` runs un-ignored in both emitters, and an
  asm-parity test (`net_http_smoke_fixture_asm`) was added.

Not in this phase (unchanged from §4): TLS, WebSocket, HTTP/2,
chunked transfer encoding, keep-alive, DNS, IPv6, timeouts,
static files, full JSON, router/middleware, Windows/macOS,
Ferra-compiler port of the library.

Baseline measured by the design author, 2026-12-10, HEAD
`5355d70`: `cargo test` 338/338 (329 + 9), `ferra 2.1.0`,
fib 55, wc `4 13 75`.
