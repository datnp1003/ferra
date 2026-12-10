# FerOS — official design

> Status: **official design, 2026-12-09. Design only — nothing is
> implemented.** This document is the contract the implementer must
> follow; §1–§13 are the contract (goals, architecture, interfaces,
> roadmap, acceptance gates). §14 lists what is explicitly NOT in
> scope; §15 lists the open questions. Do not redesign these silently.
>
> Goal (Dat, 2026-12-09): write an operating system in Ferra.
> Estimated at **v3.0**, after v2.0 (package manager + LSP/formatter)
> and then freestanding mode, real raw pointers, inline asm,
> volatile, and manual memory management. That version estimate is
> Luna's, not a verified capability. Grants/funding for Ferra are
> deferred until the language itself is standard/complete
> (Dat, 2026-12-09).
>
> This document builds on the design draft written 2026-12-09 from
> Dat's Q&A in the Ferra chat. All decisions from that draft are
> kept here unless a section says otherwise.

## 0. Design goals (Dat, 2026-12-09)

1. **Fast startup.** Boot to a usable shell quickly; measure every
   boot stage and cut what is slow.
2. **Strong performance.** The OS must not get in the way of the
   programs running on it.
3. **No RAM leaks.** A server runs 24/7; a small leak every day
   kills it.

RAM and performance optimisation are essential, not optional, and
must be done from the start, not after the OS is finished — RAM is
expensive (VPS, CI, weak machines all charge for it), so this is a
cost issue, not polish.

Non-goals for the design: the OS is not a desktop, not a game
console, not a Windows replacement. See §14.

## 1. Shape: server first

Build FerOS as a **server OS first**: no GUI, mouse, screen, or
audio. A server only needs networking, disk, and long stable uptime.
Desktop comes after the server works.

```
Ferra apps (web server, API, shell)
        ↓ syscall
┌─────────────────────────────┐
│  Kernel FerOS               │
│  - Scheduler (threads)      │
│  - Memory (page, heap)      │
│  - Filesystem               │
│  - TCP/IP stack             │
│  - Syscall                  │
├─────────────────────────────┤
│  Drivers                    │
│  - virtio-net (network)     │
│  - virtio-blk (disk)        │
│  - serial (console)         │
│  - timer                    │
├─────────────────────────────┤
│  Hardware / QEMU            │
└─────────────────────────────┘
```

Target machine for all early work: **QEMU** (x86-64, `qemu-system-x86_64`).
Real hardware comes after the QEMU server works. QEMU is chosen
because virtio is a documented standard, the machine is reproducible,
and a broken kernel can be restarted in a second.

## 2. Kernel architecture

### 2.1 Monolithic kernel first

- **Monolithic kernel**: one block, running in **ring 0**; user
  programs run in **ring 3**. Splitting into a microkernel later is
  possible, but monolithic is much easier at the start: drivers,
  filesystem, and TCP/IP all live in the kernel and call each other
  directly, with no message-passing layer to debug first.
- The kernel is a single Ferra program compiled freestanding (see
  §13). It is loaded as one ELF64 image (§9).
- Later, drivers may move to user space so a driver bug kills only
  that driver, not the whole OS. That move is a separate step, not
  part of the first server.

### 2.2 Privilege and address space

- Kernel code and data live in the higher half of the virtual
  address space; user programs live in the lower half. A user
  program cannot read or write kernel memory — the page tables
  forbid it, and the hardware enforces it.
- A user program reaches the kernel only through the syscall
  instruction (§5). There is no other entry point.
- Each user process has its own page table (its own address
  space). Threads inside one process share that address space.

### 2.3 Boot

- Bootloader: **UEFI or Multiboot (GRUB)** — undecided (§15).
  Either way the bootloader loads the kernel image, switches the
  CPU to 64-bit long mode, and hands over with a stack and a memory
  map. The kernel must not assume which one it was; the boot code
  normalises the handover into one shape before the Ferra kernel
  code runs.
- Boot sequence, in order:
  1. Bootloader loads the kernel ELF64 image into memory.
  2. CPU enters long mode; the kernel sets up its own stack and
     an initial page table (identity map for the kernel image,
     higher-half mapping for kernel code).
  3. Kernel initialises, in order: serial console (so it can
     print from the first line), physical page allocator (§3.1),
     heap (§3.3), IDT (§4.2), timer (§4.3), then drivers (§6),
     then filesystem (§7), then the first user process (§10).
  4. The first user process is the shell (`init`). If it exits,
     the kernel panics — there is nothing left to run.
- Boot code is written in Ferra freestanding plus a small amount
  of assembly (entry stub, mode switch, IDT loading, context
  switch). No Linux underneath, no libc.

## 3. Memory management

### 3.1 Physical page allocator

- Physical memory is managed in 4 KiB pages. A bitmap (or a free
  list) tracks which pages are free. Allocation is by page count;
  freeing returns pages to the list.
- The allocator is the first thing the kernel initialises after
  the serial console, because everything else allocates from it.
- The memory map from the bootloader tells the allocator which
  regions are usable RAM and which are reserved (firmware, MMIO,
  the kernel image itself). Reserved regions are never handed out.

### 3.2 Page tables

- x86-64 4-level paging. The kernel maps itself in the higher
  half; each user process gets its own top-level table.
- A process's page table is built lazily: pages are mapped when
  first touched where possible, so starting a process is cheap.
- Page-table changes are always followed by the correct TLB
  invalidation; a stale TLB entry is a correctness bug, not a
  performance detail.

### 3.3 Heap: slab/arena

- The kernel heap uses a **slab/arena allocator**, reusing the
  design and the lessons from the Ferra RAM optimisation
  (`RAM-OPT.md`): fixed-size blocks packed several per page, less
  fragmentation than plain `malloc`, with an explicit reclamation
  mechanism for drivers. The Ferra compiler's own allocator went
  from 2,055 MB to 213 MB peak RSS on a large compile with this
  approach; the kernel heap follows the same shape.
- Kernel heap allocations are for kernel data structures (process
  descriptors, file handles, network buffers). User programs get
  their own heap from the kernel via a syscall (`brk`/`mmap`
  equivalent), backed by the page allocator.
- **No garbage collector anywhere in the kernel.** Ferra's
  ownership frees values when they go out of scope; the kernel
  must be written so every allocation has a clear owner and a
  clear free path. A leaked kernel allocation is a bug, caught by
  the measurement in §12.

### 3.4 What the kernel never does

- The kernel never maps user memory into kernel space without
  checking the pointer first. A bad user pointer must produce an
  error to that process, never a kernel crash.
- The kernel never trusts a length or a count that came from user
  space without validating it against the mapped region.

## 4. Scheduler and interrupts

### 4.1 Scheduler

- **Preemptive, priority-free round-robin** to start: every
  runnable thread gets a fixed time slice from the timer
  interrupt; when the slice ends, the scheduler picks the next
  runnable thread. No priorities in the first server — priorities
  are a later tuning step, not a correctness requirement.
- Threads are the unit of scheduling. A process is an address
  space plus one or more threads. `spawn` in Ferra maps to a
  kernel thread (§13); the kernel scheduler is the mechanism
  underneath `std::thread::spawn` on FerOS.
- Context switch saves and restores the full register state,
  including the stack pointer and the page-table pointer
  (CR3) when switching processes. The switch code is the one
  place where inline assembly is unavoidable (§13).
- A thread that blocks (waiting on disk, network, or a channel)
  gives up the CPU immediately instead of burning its slice.
  Blocking is how a server stays responsive with many more
  threads than CPUs.

### 4.2 IDT and interrupts

- The Interrupt Descriptor Table (IDT) is set up early in boot,
  before any device is enabled. Every entry points at a kernel
  handler; there is no unhandled-interrupt path that returns to
  user code.
- Interrupt sources in the first server: timer (scheduling),
  keyboard (PS/2), disk (virtio-blk completion), network
  (virtio-net receive). Each handler does the minimum work in
  interrupt context (acknowledge the device, wake the waiting
  thread) and defers the rest to a normal kernel thread.
- Interrupts are disabled during the short critical sections
  that cannot tolerate re-entry (page-table updates, scheduler
  queue changes). Long work never runs with interrupts disabled.

### 4.3 Timer

- The timer drives scheduling (time slices) and `sleep`. One
  timer device is enough to start (PIT or HPET/LAPIC timer —
  decided at implementation time, §15).
- Timer frequency is a boot-time constant, not a tunable that
  changes behaviour: 100 Hz is enough for the first server.

## 5. Syscalls

- A user program reaches the kernel only through the `syscall`
  instruction. Arguments go in registers (System V convention
  at the syscall boundary); the return value is an `i64`
  (`0` or positive on success, negative errno on failure).
- Syscall table for the first server (draft — the implementer
  may add, but must not silently change the semantics of these):

  | Syscall | Purpose |
  |---|---|
  | `exit` | terminate the process |
  | `read` / `write` | file descriptors: files, serial, sockets |
  | `open` / `close` | open and close files |
  | `spawn` | start a new process from an ELF64 file |
  | `thread_spawn` / `thread_join` | kernel threads (§4.1) |
  | `sleep` | sleep for a number of milliseconds |
  | `brk` / `mmap` | grow the heap / map memory |
  | `socket` / `bind` / `listen` / `accept` / `connect` | networking (§8) |

- Every syscall validates its arguments before acting (§3.4). A
  syscall that fails returns an error; it never panics the kernel.
- The Ferra standard library on FerOS calls these syscalls
  instead of Linux syscalls. User code does not change: `println!`,
  `std::fs`, `std::thread::spawn` keep the same surface; only the
  runtime underneath changes. That is the same trick the Windows
  port already uses (`WINDOWS-MACOS.md` §4): one Ferra surface,
  a different OS interface underneath.

## 6. Drivers

### 6.1 Driver model

- A driver is a separate module talking to the kernel through
  **one common interface**: `init`, `read`, `write`, `interrupt`.
  The kernel does not need to know whether a driver is virtio or
  real hardware. A new driver implements the four functions and
  registers itself; the kernel calls it through the interface.
- Driver lifecycle: `init` (probe the device, allocate its state,
  register its interrupt handler) → running (`read`/`write`/
  `interrupt`) → `shutdown` (free its state, unregister). A
  driver that cannot initialise must fail cleanly and leave the
  system running without it.
- Drivers run **in the kernel at first** for simplicity. Later
  they may move to user space, so a driver bug kills only that
  driver, not the whole OS. That move is a separate step.

### 6.2 First drivers, on QEMU

- **Serial console** — first, because the kernel needs to print
  before anything else works. Output only to start; input later
  for the shell.
- **Timer** — drives the scheduler (§4.3).
- **PS/2 keyboard** — input for the shell.
- **virtio-blk** — disk. Block reads and writes, with a completion
  interrupt; the filesystem (§7) sits on top of it.
- **virtio-net** — network. Packet send/receive, with a receive
  interrupt; the TCP/IP stack (§8) sits on top of it.
- Virtio first because QEMU emulates the standard and the
  documentation is complete. Real-hardware drivers (AHCI/NVMe,
  Intel e1000, USB) come after the QEMU server works, and only
  for hardware Dat actually has.

### 6.3 Driver rules

- A driver never allocates without a matching free path. Every
  driver gets **long-run tests with RAM measurement** (§12): a
  server runs 24/7, so a small leak every day kills it.
- A driver never busy-waits for the device when an interrupt
  exists. Polling is allowed only during early boot, before
  interrupts are set up.
- A driver never panics on bad device data. A device that
  misbehaves is disabled; the kernel keeps running.

## 7. Filesystem

- A **virtual filesystem (VFS) layer** sits between syscalls and
  drivers: `open`/`read`/`write`/`close` go through VFS, which
  dispatches to the filesystem that owns the path. The first
  server has one real filesystem plus a ramdisk for `/tmp`.
- **Simple first**: FAT-style or an own simple filesystem —
  undecided (§15). The requirements for the first filesystem
  are: files and directories, read/write, survive a reboot
  (persist to virtio-blk), and a test that writes, reboots, and
  reads back. Journaling, permissions beyond owner/read-write,
  and links come later.
- The filesystem must not lose data on a clean shutdown, and
  must not corrupt the disk on a crash more than the last
  unwritten buffer. Full crash consistency is a later step.

## 8. TCP/IP stack

- Scope for the first server: a **minimal TCP/IP stack written
  in Ferra** — IPv4, ARP, ICMP (ping), TCP (connect, listen,
  send, receive, close), UDP. No IPv6 in the first server.
- The stack sits on virtio-net (§6.2) and exposes the socket
  syscalls (§5). The HTTP layer (§11) sits on top of the stack.
- The stack is the heaviest part of FerOS and comes **last**,
  after the kernel, drivers, filesystem, and shell all work.
  A server without networking is still a useful milestone; a
  network stack without a working kernel is not.
- Performance rule: zero-copy where it is cheap (packet buffers
  passed by ownership, not copied between layers), and no
  per-packet allocation on the receive fast path — buffers come
  from a pre-allocated pool.

## 9. Executable formats

- **ELF64 only at first.** Ferra compiles to ELF, so the FerOS
  loader reads ELF, loads it into memory, and jumps to the entry
  point. Which formats run is decided by the **loader**, not by
  the hardware.
- An own FerOS format is possible later but not needed at the
  start.
- **PE (Windows `.exe`) / Mach-O need separate loaders.**
  Running a `.exe` needs no CPU emulation (same x86-64) — it
  needs **Win32 API emulation**: a PE loader plus equivalents
  of `CreateFile`, `ReadFile`, `CreateThread`, `MessageBox`, …,
  fake DLLs (`kernel32.dll`, `user32.dll`, `gdi32.dll`),
  registry, `C:\…` paths, fonts, and GUI windows. That is
  Wine-scale work (decades, millions of lines).
  **Decision: PE/Mach-O execution is out of scope (§14),
  possibly never.**

## 10. User space

- User programs are Ferra programs compiled **freestanding**:
  no Linux, no libc. They call FerOS syscalls (§5) through the
  Ferra runtime, with the same source-level surface as on Linux
  (`println!`, `std::fs`, threads, channels).
- The first user process is the **shell** (`init`): it reads
  commands from the serial console / keyboard, starts programs
  with the `spawn` syscall, and waits for them. If the shell
  exits, the kernel panics — there is nothing left to run.
- After the shell works, the next user programs are the web
  server and the API server (§11). There is no package manager
  on FerOS in the first server; programs are copied onto the
  disk image at build time.

## 11. Web server / API in Ferra — three layers, bottom-up

1. **OS network layer**: Linux sockets vs Windows Winsock are
   completely different APIs, so the compiler needs a common
   runtime abstraction. Ferra code above it calls one API (e.g.
   `std::net::TcpListener`) and does not care which OS it runs
   on.
2. **HTTP layer**: a library written in Ferra — parse requests,
   route, respond, JSON — running on the threads/channels from
   v1.2/v1.3.
3. **FerOS**: needs its own network-card driver plus a TCP/IP
   stack written in Ferra (§8), because there is no
   Linux/Windows underneath. This is the heaviest part and comes
   last.

## 12. Memory and performance — measured, not assumed

### 12.1 Targets

- **Boot**: kernel to shell prompt in well under 1 second on
  QEMU (target to be confirmed by measurement once the first
  boot works; the number is a goal, not a verified result).
- **RAM**: the running kernel plus shell must fit comfortably in
  64 MB of RAM. The kernel image itself must stay small — no
  debug data, no unused drivers linked in.
- **No leaks**: a server running the shell plus a web server for
  24 hours must show no growth in kernel heap usage beyond a
  small, bounded amount. The exact bound is set when the first
  long-run test exists.

### 12.2 How the targets are met

- **Fast boot**: only minimal drivers at boot (serial, timer,
  disk) — other drivers load after boot. No scanning hardware
  that is not needed; boot straight to the shell.
- **Slab/arena heap** (§3.3): fixed-size blocks, less
  fragmentation than plain `malloc`, explicit reclamation.
- **Ferra's ownership and borrow checker** block use-after-free
  and data races at compile time. There is no GC; ownership
  frees most values automatically, with no manual `free`. But
  **no-leak is not automatic**: it must be measured and tested.
- **Lazy loading**: drivers and filesystems not needed at boot
  load on first use, not at boot time.

### 12.3 Continuous measurement, by cost

- *Light* (always on, including release): allocation/free
  counters and RSS sampled about once a second. Cost is
  negligible — adding a number and reading a value.
- *Heavy* (test/debug only): log every allocation, trace every
  function. Clearly slow; never on in release.
- *Sampling* (in between): log 1 in 1,000 allocations — sees
  leaks without slowing things down.
- Rule: release runs light measurement always; heavy measurement
  only when testing or when a leak is suspected.
- The macOS lesson applies here: macOS stays responsive on
  small RAM not by having more RAM, but by using it cleverly —
  compressing idle pages before swapping, napping idle apps,
  killing the least important background app first. FerOS
  copies the cheap parts of that: compress-or-free idle pages
  before swapping, and prefer keeping the running server in
  RAM over background work.

### 12.4 Context (measured 2026-12-09)

- Compiling a large file peaked at **213 MB RSS** (was 2,055 MB);
  stage-1 building stage-2 went from 116.92 s to 13.22 s.
  213 MB beats the under-1 GB target and is well under `rustc`'s
  typical 500 MB–1 GB on large crates, but is still high for a
  512 MB machine or a small VPS — further optimisation later
  (intern tokens, tighter slabs). A proper benchmark suite is
  deferred until the language is more complete (noted in
  `.agents/plan.md`).

## 13. What Ferra already has for FerOS (verified 2026-12-09)

- **Self-hosting**: the Ferra-written compiler (~33,500 lines in
  `ferra-src-clean/`) builds itself stage 1 → 2 → 3,
  byte-identical; `fib` 55, `wc` 4 13 75.
- **Threads** (`spawn`/`join`, `Send`/`Sync`, `Mutex`),
  **channels** (mpsc, close/drain), **tuple destructuring** —
  ported to the Ferra-written compiler, v1.3.0.
- **RAM optimisation experience** (slab/arena), **direct ELF
  codegen** since v0.2, **Windows PE32+ codegen** (cross-compile,
  Wine-tested only — not a PE loader).
- **Package manager v2.0** in the Rust compiler (274/274 tests);
  LSP + formatter (326/326 tests total). The Ferra-written
  compiler is at 1.3.0 — the v2.0 port is separate later work.

### 13.1 What Ferra still needs first (v3.0, not started)

FerOS cannot be written until the language grows these features.
None of them exist yet; each needs a design doc of its own
before implementation, in this order:

1. **Freestanding mode** — compile without Linux or libc:
   no `_start` that assumes Linux, no Linux syscalls in the
   runtime, a kernel entry point instead of `main`.
2. **Real raw pointers** — `unsafe` blocks exist in v1.0, but
   raw pointers are still forbidden in safe code and the
   `unsafe` surface is small. The kernel must read and write
   hardware addresses directly, so raw pointers must exist
   and be confined to `unsafe` code the borrow checker can
   still reason about at the boundary.
3. **Inline asm** — entry stub, mode switch, IDT loading,
   context switch, and the `syscall` instruction itself cannot
   be expressed in Ferra. A minimal `asm!` with named operands
   is enough to start; a full asm DSL is not needed.
4. **`volatile`** — reads and writes to memory-mapped device
   registers must not be optimised away or reordered. Without
   `volatile`, a correct-looking driver silently does nothing.
5. **Manual memory management** — page tables, the physical
   allocator, and the kernel heap are built on raw pointers
   (items 2–4). The kernel heap allocator itself is the first
   piece of FerOS to write, and it is written in Ferra with
   `unsafe` confined to the allocator module.

Until item 1 exists, no FerOS code can be written at all. Until
items 2–4 exist, only the pure-Ferra parts (scheduler data
structures, filesystem logic, TCP/IP state machines) can be
written and tested on Linux.

## 14. Phased roadmap (server first, no GUI)

Each phase ends with an acceptance gate. A phase is not done
until its gate passes on QEMU.

| Phase | Work | Acceptance gate |
|---|---|---|
| F0 | Ferra v3.0 prerequisites (§13.1): freestanding mode, raw pointers, inline asm, `volatile` | A freestanding "hello" kernel prints to serial on QEMU and halts |
| F1 | Boot + serial + page allocator + heap | Kernel boots to a shell prompt; `alloc`/`free` test passes; no heap growth after 1,000 alloc/free cycles |
| F2 | IDT + timer + scheduler | Two threads print interleaved output; timer interrupt fires at the configured rate |
| F3 | PS/2 keyboard + shell | Shell reads a line, runs a builtin, echoes output |
| F4 | virtio-blk + filesystem | Write a file, reboot, read it back byte-identical |
| F5 | Syscalls + user processes | A freestanding Ferra program runs in ring 3, prints via syscall, exits cleanly |
| F6 | virtio-net + TCP/IP | Ping works; a TCP echo server answers on QEMU's network |
| F7 | Web server / API | `curl` from the host gets a correct HTTP response from FerOS |
| F8 | Long-run + hardening | 24-hour run: shell + web server, kernel heap growth within the §12.1 bound; driver fault injection does not kill the kernel |
| Later | Desktop/GUI, real hardware, microkernel move | Only after F8 passes |

Desktop/GUI comes only after F8. Real hardware comes after the
QEMU server works. The microkernel move (drivers to user space)
is a separate decision after F8, not part of any phase above.

## 15. Explicitly NOT in scope

- **PE (`.exe`) / Mach-O execution** — out of scope, possibly
  never (§9). FerOS runs ELF64.
- **GUI, mouse, audio, desktop environment** — not in the server
  phases (F0–F8). Desktop is "later" (§14).
- **IPv6** — not in the first TCP/IP stack (§8).
- **Journaling filesystems, permissions beyond owner/read-write,
  links** — not in the first filesystem (§7).
- **SMP (multiple CPUs)** — the first server is uniprocessor.
  Threads run on one CPU; multi-CPU scheduling is later work.
- **A FerOS package manager / app store** — programs are copied
  onto the disk image at build time in the first server.
- **Running Linux binaries** — FerOS is not Linux-compatible;
  only Ferra freestanding programs run on it.
- **Secure boot / measured boot / disk encryption** — security
  hardening is later work, after the server works.

## 16. Open questions

- Bootloader: UEFI vs Multiboot/GRUB — undecided.
- First filesystem: FAT vs an own simple filesystem — undecided.
- TCP/IP scope: minimal stack first, or a fuller stack — undecided.
- Timer device: PIT vs HPET/LAPIC timer — undecided.
- Microkernel later: undecided.
- SMP: when, and whether the scheduler design in §4.1 survives it —
  undecided.
- Boot time and RAM targets in §12.1 are goals, not measured
  results; confirm them once F1 boots.
