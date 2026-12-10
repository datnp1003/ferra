# FerOS — official design

> Status: **official design, 2026-12-09, restructured 2026-12-10.
> Design only — nothing is implemented.** This document is the
> contract the implementer must follow. §0–§2 are the map: the
> design goals (§0), the module groups (§1), and the dependency /
> impact analysis (§2). §3–§12 are the design contract itself,
> organised by module group. §13 is the phased roadmap with the
> module-to-phase map. §14 lists what is explicitly NOT in scope;
> §15 lists the open questions. Do not redesign these silently.
>
> Goal (Dat, 2026-12-09): write an operating system in Ferra.
> Estimated at **v3.1.0**, after v2.0 (package manager + LSP/formatter)
> and then freestanding mode, real raw pointers, inline asm,
> volatile, and manual memory management. That version estimate is
> Luna's, not a verified capability. Grants/funding for Ferra are
> deferred until the language itself is standard/complete
> (Dat, 2026-12-09).
>
> This document builds on the design draft written 2026-12-09 from
> Dat's Q&A in the Ferra chat. All decisions from that draft are
> kept here unless a section says otherwise.
>
> Added 2026-12-10 (Dat's decisions): user management, directory
> tree, UI layer, GPU driver — now §10, §8.2, §11, §12. Like the
> rest of this document, these are **design only — nothing is
> implemented** — and all of them belong after the server phases
> F0–F8 pass (§13), unless a section says otherwise.
>
> Restructured 2026-12-10 (Dat: "the design must be tidy, modules
> grouped, each part's effect on modules made explicit"): the old
> §1–§20 were regrouped into the module groups of §1 with no
> content removed; old section numbers are noted where a section
> moved, so earlier references still resolve.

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

## 1. Module map

FerOS is built from ten module groups. Each group owns a small set
of components, has one purpose, and talks to the other groups only
through the interfaces named in §2. The groups are listed
bottom-up, from the hardware to the user.

| Group | Purpose (one paragraph) | Owns |
|---|---|---|
| **M1 Boot & kernel core** | Get the machine from power-on to a running kernel: load the kernel image, enter 64-bit long mode, set up the first stack and page table, initialise the subsystems in the right order, and hand over to the first user process. If this group is wrong, nothing else runs at all. | Boot code, entry stub, mode switch, IDT loading, boot sequence, kernel image layout (ELF64) |
| **M2 Memory** | Own every byte of RAM: hand out physical pages, build and maintain page tables, run the kernel heap, and guarantee that a bad user pointer can never crash the kernel. Every other group allocates from M2. | Physical page allocator, page tables, TLB handling, slab/arena heap, `brk`/`mmap` backing |
| **M3 Process & scheduler** | Own threads and time: preemptively schedule threads, deliver interrupts, drive the timer, and switch contexts. This is the mechanism underneath Ferra's `std::thread::spawn` on FerOS. | Scheduler, context switch, IDT, timer, interrupt handlers |
| **M4 Syscall ABI** | The single, frozen boundary between user space and the kernel. A user program reaches the kernel only through the `syscall` instruction; every argument is validated here before anything acts. | Syscall table, argument validation, errno convention |
| **M5 Drivers** | Talk to hardware through one common interface (`init` / `read` / `write` / `interrupt`), so the kernel never needs to know whether a device is virtio or real hardware. | Driver interface, serial, timer, PS/2 keyboard, virtio-blk, virtio-net (virtio-gpu lives in M10) |
| **M6 Filesystem & VFS** | Turn disk blocks into named files: the VFS layer dispatches paths to the filesystem that owns them, the filesystem persists data across reboots, and the directory tree (§8.2) gives every path a fixed place. | VFS, first filesystem, ramdisk (`/tmp`), directory tree, mounts / partitions |
| **M7 Networking** | Move packets: a minimal TCP/IP stack on virtio-net, exposing the socket syscalls, with the HTTP layer on top. The heaviest part of FerOS, deliberately last. | IPv4/ARP/ICMP/TCP/UDP stack, socket syscalls, HTTP layer |
| **M8 Security & users** | Decide who may do what: user identities (uid/gid), account files, per-file owner/group/mode, and the permission checks in the syscalls. Single-user first; this group only becomes live after F8. | uid/gid, `/etc/passwd`, `/etc/shadow`, `login`/`useradd`, permission checks |
| **M9 User space & services** | Everything that runs as an ordinary program: the shell (`init`), the web/API server, background services, and the package/cron machinery that starts them on schedule. No package manager in the first server. | Shell, web/API server, services (daemons), packages, cron |
| **M10 UI & GPU** | Everything with a screen: the window server/compositor and UI apps in user space (ring 3), and the GPU driver underneath them. Entirely after F8; a UI crash must never kill the kernel. | Window server/compositor, UI apps, framebuffer driver, GPU driver, display pipeline |

Reading order for a newcomer: §0 (goals), §1 (this map), §2
(dependencies), §13 (roadmap), then the group detail in §3–§12.

## 2. Module dependency & impact

Rule: **a change to a group's interface ripples to every group
that depends on it; a change inside a group does not.** The table
below is the contract for judging whether a proposed change is
small or large. "Breaks if changed" means: what must be reworked
or retested if this item changes.

| Item | Depends on | Depended on by | Breaks if changed |
|---|---|---|---|
| **Syscall ABI (M4)** | M2 (pointer validation), M3 (thread spawn), M6 (file ops), M7 (sockets) | Every user-space program (M9, M10), the Ferra runtime, `std::fs` / `std::thread` / `std::net` on FerOS | **Everything.** Adding a syscall is cheap; changing a number, an argument order, or an errno meaning breaks every program and the Ferra runtime. The ABI is frozen after F5. |
| **Driver interface (M5)** | M2 (DMA buffers, heap), M3 (interrupts) | M6 (virtio-blk), M7 (virtio-net), M10 (GPU, input), M1 (serial at boot) | Every driver: serial, timer, PS/2, virtio-blk, virtio-net, GPU. Changing `init`/`read`/`write`/`interrupt` means rewriting all drivers. Adding a driver is cheap — it only implements the four functions. |
| **VFS (M6)** | M5 (block device), M2 (buffers), M4 (open/read/write) | M9 (shell, services, packages), M8 (permission checks sit in the VFS path), M10 (config files) | The filesystem, `/dev`, mounts/partitions, and every program that opens a file. Changing the VFS dispatch changes how every path resolves. |
| **Page allocator (M2)** | M1 (memory map from the bootloader) | **Everything** — M3 (thread stacks), M5 (driver buffers), M6 (filesystem cache), M7 (packet pool), M9 (process heaps) | Everything. The allocator is initialised first after the serial console for exactly this reason; its interface must be stable from F1 on. |
| **Scheduler (M3)** | M2 (thread stacks, page tables), M1 (IDT, timer) | M9 (threads, services), M7 (network threads), M4 (`thread_spawn`/`thread_join`) | Threading in every program, time slices, `sleep`, blocking I/O. Changing the scheduling policy is a tuning step; changing the context-switch contract breaks every thread. |
| **User management (M8)** | M6 (per-file owner/group/mode), M4 (checks in `open`/`read`/`write`), M2 (per-process page tables for isolation) | M9 (login, services running as users), M6 (filesystem permissions), directory tree (`/etc`, `/home`) | Filesystem permissions, `/etc/passwd` and `/etc/shadow`, `/home`, `login`/`useradd`, cron/services running as a user. Adding M8 after F8 touches M6's permission model — that is why M6 ships with only simple owner/read-write permissions first. |
| **Directory tree (M6)** | M6 (VFS, ramdisk for `/tmp`), M8 (`/etc`, `/home` only live with users) | M9 (programs live in `/bin`, config in `/etc`), M8, packages | Every program's paths, `std::fs` on FerOS, package installation targets. The layout is decided now (§8.2) so F4 does not have to move files later. |
| **Packages / services / cron (M9)** | M6 (install into `/bin`, config in `/etc`, logs in `/var`), M8 (services run as a user), M3 (daemon threads), M4 (`spawn`) | Nothing yet — no other group depends on packages | Only the service layer itself. Packages are deliberately a leaf: the kernel never depends on them, so a broken package cannot break the OS. |
| **Partitions / mounts (M6)** | M5 (virtio-blk), M6 (VFS dispatch, filesystem) | M9 (programs on `/`, homes on `/home`), M8 (`/home` per user) | The VFS mount table and every path that crosses a mount point. GPT parsing is the only new piece; the VFS itself does not change. |
| **UI / GPU (M10)** | M5 (driver interface), M2 (VRAM allocation), M3 (input interrupts), M4 (syscalls) | Nothing in the kernel — M10 is a leaf in user space | Only the UI layer itself. A UI crash kills the UI app, never the kernel — that is the point of keeping M10 out of the kernel. Changing the GPU driver does not touch the scheduler, filesystem, or network. |
| **Networking (M7)** | M5 (virtio-net), M2 (packet pool), M3 (receive interrupts), M4 (socket syscalls) | M9 (web/API server), M10 (nothing — UI does not need the network) | The web server and every socket program. The stack is last (F6) precisely so a networking change never ripples back into the kernel core. |

### 2.1 The three load-bearing interfaces

Three interfaces carry almost all of the cross-module risk.
They are the ones that must be frozen early and changed only with
a design note:

1. **Syscall ABI (M4)** — frozen after F5. Every program, every
   Ferra library, and the whole user space depend on it.
2. **Driver interface (M5)** — frozen after F2/F4. Every driver
   implements it; the GPU driver (M10) reuses it unchanged.
3. **VFS dispatch (M6)** — frozen after F4. Files, `/dev`,
   mounts, and the permission checks of M8 all hang off it.

### 2.2 What is deliberately a leaf

Packages, services, cron, and the whole UI/GPU group are leaves:
nothing else depends on them. That is a design choice, not an
accident — a broken package, a crashed window server, or a bad
cron job must never take the server down with it.

## 3. M1 — Boot & kernel core (was §1, §2, §9, §13)

### 3.1 Shape: server first (was §1)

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

### 3.2 Kernel architecture (was §2)

#### 3.2.1 Monolithic kernel first

- **Monolithic kernel**: one block, running in **ring 0**; user
  programs run in **ring 3**. Splitting into a microkernel later is
  possible, but monolithic is much easier at the start: drivers,
  filesystem, and TCP/IP all live in the kernel and call each other
  directly, with no message-passing layer to debug first.
- The kernel is a single Ferra program compiled freestanding (see
  §3.5). It is loaded as one ELF64 image (§3.4).
- Later, drivers may move to user space so a driver bug kills only
  that driver, not the whole OS. That move is a separate step, not
  part of the first server.

#### 3.2.2 Privilege and address space

- Kernel code and data live in the higher half of the virtual
  address space; user programs live in the lower half. A user
  program cannot read or write kernel memory — the page tables
  forbid it, and the hardware enforces it.
- A user program reaches the kernel only through the syscall
  instruction (§6). There is no other entry point.
- Each user process has its own page table (its own address
  space). Threads inside one process share that address space.

#### 3.2.3 Boot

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
     print from the first line), physical page allocator (§4.1),
     heap (§4.3), IDT (§5.2), timer (§5.3), then drivers (§7),
     then filesystem (§8), then the first user process (§11).
  4. The first user process is the shell (`init`). If it exits,
     the kernel panics — there is nothing left to run.
- Boot code is written in Ferra freestanding plus a small amount
  of assembly (entry stub, mode switch, IDT loading, context
  switch). No Linux underneath, no libc.

### 3.3 Executable formats (was §9)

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

### 3.4 What Ferra already has for FerOS (verified 2026-12-09; was §13)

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

### 3.5 What Ferra still needs first (v3.1.0, done 2026-12-10; was §13.1)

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

## 4. M2 — Memory (was §3, §12)

### 4.1 Physical page allocator (was §3.1)

- Physical memory is managed in 4 KiB pages. A bitmap (or a free
  list) tracks which pages are free. Allocation is by page count;
  freeing returns pages to the list.
- The allocator is the first thing the kernel initialises after
  the serial console, because everything else allocates from it.
- The memory map from the bootloader tells the allocator which
  regions are usable RAM and which are reserved (firmware, MMIO,
  the kernel image itself). Reserved regions are never handed out.

### 4.2 Page tables (was §3.2)

- x86-64 4-level paging. The kernel maps itself in the higher
  half; each user process gets its own top-level table.
- A process's page table is built lazily: pages are mapped when
  first touched where possible, so starting a process is cheap.
- Page-table changes are always followed by the correct TLB
  invalidation; a stale TLB entry is a correctness bug, not a
  performance detail.

### 4.3 Heap: slab/arena (was §3.3)

- The kernel heap uses a **slab/arena allocator**, reusing the
  design and the lessons from the Ferra RAM optimisation
  (`docs/design/RAM-OPT.md`): fixed-size blocks packed several per page, less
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
  the measurement in §4.5.

### 4.4 What the kernel never does (was §3.4)

- The kernel never maps user memory into kernel space without
  checking the pointer first. A bad user pointer must produce an
  error to that process, never a kernel crash.
- The kernel never trusts a length or a count that came from user
  space without validating it against the mapped region.

### 4.5 Memory and performance — measured, not assumed (was §12)

#### 4.5.1 Targets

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

#### 4.5.2 How the targets are met

- **Fast boot**: only minimal drivers at boot (serial, timer,
  disk) — other drivers load after boot. No scanning hardware
  that is not needed; boot straight to the shell.
- **Slab/arena heap** (§4.3): fixed-size blocks, less
  fragmentation than plain `malloc`, explicit reclamation.
- **Ferra's ownership and borrow checker** block use-after-free
  and data races at compile time. There is no GC; ownership
  frees most values automatically, with no manual `free`. But
  **no-leak is not automatic**: it must be measured and tested.
- **Lazy loading**: drivers and filesystems not needed at boot
  load on first use, not at boot time.

#### 4.5.3 Continuous measurement, by cost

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

#### 4.5.4 Context (measured 2026-12-09)

- Compiling a large file peaked at **213 MB RSS** (was 2,055 MB);
  stage-1 building stage-2 went from 116.92 s to 13.22 s.
  213 MB beats the under-1 GB target and is well under `rustc`'s
  typical 500 MB–1 GB on large crates, but is still high for a
  512 MB machine or a small VPS — further optimisation later
  (intern tokens, tighter slabs). A proper benchmark suite is
  deferred until the language is more complete (noted in
  `.agents/plan.md`).

## 5. M3 — Process & scheduler (was §4)

### 5.1 Scheduler (was §4.1)

- **Preemptive, priority-free round-robin** to start: every
  runnable thread gets a fixed time slice from the timer
  interrupt; when the slice ends, the scheduler picks the next
  runnable thread. No priorities in the first server — priorities
  are a later tuning step, not a correctness requirement.
- Threads are the unit of scheduling. A process is an address
  space plus one or more threads. `spawn` in Ferra maps to a
  kernel thread (§3.5); the kernel scheduler is the mechanism
  underneath `std::thread::spawn` on FerOS.
- Context switch saves and restores the full register state,
  including the stack pointer and the page-table pointer
  (CR3) when switching processes. The switch code is the one
  place where inline assembly is unavoidable (§3.5).
- A thread that blocks (waiting on disk, network, or a channel)
  gives up the CPU immediately instead of burning its slice.
  Blocking is how a server stays responsive with many more
  threads than CPUs.

### 5.2 IDT and interrupts (was §4.2)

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

### 5.3 Timer (was §4.3)

- The timer drives scheduling (time slices) and `sleep`. One
  timer device is enough to start (PIT or HPET/LAPIC timer —
  decided at implementation time, §15).
- Timer frequency is a boot-time constant, not a tunable that
  changes behaviour: 100 Hz is enough for the first server.

## 6. M4 — Syscall ABI (was §5)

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
  | `thread_spawn` / `thread_join` | kernel threads (§5.1) |
  | `sleep` | sleep for a number of milliseconds |
  | `brk` / `mmap` | grow the heap / map memory |
  | `socket` / `bind` / `listen` / `accept` / `connect` | networking (§9) |

- Every syscall validates its arguments before acting (§4.4). A
  syscall that fails returns an error; it never panics the kernel.
- The Ferra standard library on FerOS calls these syscalls
  instead of Linux syscalls. User code does not change: `println!`,
  `std::fs`, `std::thread::spawn` keep the same surface; only the
  runtime underneath changes. That is the same trick the Windows
  port already uses (`docs/design/WINDOWS-MACOS.md` §4): one Ferra surface,
  a different OS interface underneath.
- **Impact note:** this ABI is the most depended-on interface in
  FerOS (§2). It is frozen after F5: adding a syscall is cheap,
  changing one breaks every program and the Ferra runtime.

## 7. M5 — Drivers (was §6)

### 7.1 Driver model (was §6.1)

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
- **Impact note:** this interface is the second load-bearing
  interface (§2.1). Changing it rewrites every driver, including
  the GPU driver in M10, which reuses it unchanged.

### 7.2 First drivers, on QEMU (was §6.2)

- **Serial console** — first, because the kernel needs to print
  before anything else works. Output only to start; input later
  for the shell.
- **Timer** — drives the scheduler (§5.3).
- **PS/2 keyboard** — input for the shell.
- **virtio-blk** — disk. Block reads and writes, with a completion
  interrupt; the filesystem (§8) sits on top of it.
- **virtio-net** — network. Packet send/receive, with a receive
  interrupt; the TCP/IP stack (§9) sits on top of it.
- Virtio first because QEMU emulates the standard and the
  documentation is complete. Real-hardware drivers (AHCI/NVMe,
  Intel e1000, USB) come after the QEMU server works, and only
  for hardware Dat actually has.
- **virtio-gpu is NOT a first-server driver.** Graphics comes
  after F8 (§12): step 1 is a simple framebuffer driver, step 2
  a full GPU driver, both reusing the §7.1 common interface.

### 7.3 Driver rules (was §6.3)

- A driver never allocates without a matching free path. Every
  driver gets **long-run tests with RAM measurement** (§4.5): a
  server runs 24/7, so a small leak every day kills it.
- A driver never busy-waits for the device when an interrupt
  exists. Polling is allowed only during early boot, before
  interrupts are set up.
- A driver never panics on bad device data. A device that
  misbehaves is disabled; the kernel keeps running.

## 8. M6 — Filesystem & VFS (was §7, §18)

### 8.1 Filesystem (was §7)

- A **virtual filesystem (VFS) layer** sits between syscalls and
  drivers: `open`/`read`/`write`/`close` go through VFS, which
  dispatches to the filesystem that owns the path. The first
  server has one real filesystem plus a ramdisk for `/tmp`.
- **Simple first**: FAT-style or an own simple filesystem —
  undecided (§15). The requirements for the first filesystem
  are: files and directories, read/write, survive a reboot
  (persist to virtio-blk), and a test that writes, reboots, and
  reads back. Journaling, links, and per-user permissions come
  later — see §10 (user management) and §8.2 (directory tree).
  The first filesystem has only simple owner/read-write
  permissions, with no user/group support.
- The filesystem must not lose data on a clean shutdown, and
  must not corrupt the disk on a crash more than the last
  unwritten buffer. Full crash consistency is a later step.
- **Impact note:** VFS is the third load-bearing interface
  (§2.1). Changing its dispatch changes how every path resolves,
  and the permission checks of M8 (§10) hang off the VFS path.

### 8.2 Directory tree — Linux/FHS-like (was §18; design only, Dat 2026-12-10)

> Status: **design only — nothing is implemented.** The layout
> itself is decided now because the filesystem (§8.1) is built in
> phase F4; the user-related entries only become live with §10,
> after F8.

- The tree follows Linux/FHS, so Ferra programs written for
  Linux keep working without path changes — they already use
  `/tmp` and `/etc` paths, and the same source-level surface
  (`std::fs`) is kept on FerOS (§6).

  | Path | Contents |
  |---|---|
  | `/` | root of the tree |
  | `/bin` | programs (shell, web server, utilities) |
  | `/etc` | configuration; later `/etc/passwd` and `/etc/shadow` (§10) |
  | `/tmp` | temporary files, on a ramdisk (§8.1); cleared on reboot |
  | `/home` | user home directories (`/home/<name>`), once user management exists (§10) |
  | `/dev` | devices (serial console, disk) |

- **Explicitly NOT yet:** `/proc` (process information),
  `/sys` (kernel/device information), `/var` (logs, spool,
  caches), and a separate `/usr` (system programs and libraries).
  These are added only if a concrete need appears after the
  server works; the first server does not need them.
- `/tmp` lives on a ramdisk, not on the disk filesystem (§8.1):
  temporary files must never wear the disk or survive a reboot.
- Programs are copied onto the disk image at build time (§11);
  they land in `/bin`. There is no package manager on FerOS in
  the first server (§14).

### 8.3 Partitions & mounts (direction proposed, Dat 2026-12-10 — not yet a design section)

- **Partitions:** read the **GPT** partition table (the modern
  standard, replacing MBR). Each partition holds one filesystem.
- **Mounts:** a partition is mounted at a point in the tree —
  `/` on the main partition, `/home` on a separate partition if
  one exists. Mounting only attaches a filesystem to the VFS
  (§8.1); the VFS dispatch itself does not change.
- **Impact note:** GPT parsing is the only new piece; a change
  here touches the VFS mount table and every path that crosses
  a mount point, and nothing else (§2).

## 9. M7 — Networking (was §8, §11)

### 9.1 TCP/IP stack (was §8)

- Scope for the first server: a **minimal TCP/IP stack written
  in Ferra** — IPv4, ARP, ICMP (ping), TCP (connect, listen,
  send, receive, close), UDP. No IPv6 in the first server.
- The stack sits on virtio-net (§7.2) and exposes the socket
  syscalls (§6). The HTTP layer (§9.2) sits on top of the stack.
- The stack is the heaviest part of FerOS and comes **last**,
  after the kernel, drivers, filesystem, and shell all work.
  A server without networking is still a useful milestone; a
  network stack without a working kernel is not.
- Performance rule: zero-copy where it is cheap (packet buffers
  passed by ownership, not copied between layers), and no
  per-packet allocation on the receive fast path — buffers come
  from a pre-allocated pool.
- **Impact note:** the stack is a leaf for the kernel core — a
  networking change ripples only to the web server and socket
  programs (§2). That is why it is last (F6).

### 9.2 Web server / API in Ferra — three layers, bottom-up (was §11)

1. **OS network layer**: Linux sockets vs Windows Winsock are
   completely different APIs, so the compiler needs a common
   runtime abstraction. Ferra code above it calls one API (e.g.
   `std::net::TcpListener`) and does not care which OS it runs
   on.
2. **HTTP layer**: a library written in Ferra — parse requests,
   route, respond, JSON — running on the threads/channels from
   v1.2/v1.3.
3. **FerOS**: needs its own network-card driver plus a TCP/IP
   stack written in Ferra (§9.1), because there is no
   Linux/Windows underneath. This is the heaviest part and comes
   last.

## 10. M8 — Security & users (was §17; after F8, design only, Dat 2026-12-10)

> Status: **design only — nothing is implemented.** This section
> applies only after the server phases F0–F8 pass and the server
> is stable. Until then FerOS is a single-user OS.

### 10.1 Single-user first

- The first server has **no user management at all**. The kernel
  boots straight into the shell (`init`, §3.2.3, §11) with no login
  screen and no accounts.
- The first filesystem (§8.1) has only simple owner/read-write
  permissions, with **no user/group support**. Every file is
  effectively owned by the one user running the server.

### 10.2 Accounts, later

- **Identity:** each user has a numeric user id (`uid`) and a
  primary group id (`gid`). Uid 0 is the administrator (root);
  ordinary users get uids from 1000 up.
- **Account files:** `/etc/passwd` (one line per user: name, uid,
  gid, home directory, shell) and `/etc/shadow` (password hashes,
  readable only by the kernel/root). **Passwords are never stored
  in plaintext** — only a salted hash. The hashing algorithm is
  undecided (§15); it must be a slow, salted password hash
  (argon2/bcrypt class), not a fast general hash.
- **Commands:** `login` (authenticate a user at the console and
  start their shell) and `useradd` (create an account: allocate
  uid/gid, create the home directory under `/home`, set the
  password hash). Both are ordinary user-space programs (§11);
  the kernel only provides the syscalls they need.
- **Sessions:** a login creates a session — a shell process
  running as that user, with the user's uid/gid and home
  directory. Logging out ends the session; no background session
  survives its shell.

### 10.3 Enforcement in the kernel

- **Per-process uid:** every process descriptor carries the
  owner's uid/gid. This attaches to the isolation the kernel
  already has — each process already has its own page table
  (§3.2.2), so a user cannot read or write another user's memory;
  the uid adds the same separation at the file and syscall level.
- **Per-file owner/group/mode:** every file and directory stores
  an owner uid, a group gid, and a mode (read/write/execute bits
  for owner, group, and others — `rwx`). This replaces the
  first filesystem's simple owner/read-write permissions (§8.1).
- **Checks in syscalls:** `open`/`read`/`write` (§6) check the
  calling process's uid/gid against the file's owner/group/mode
  before acting. A denied access returns an error to that
  process; it never panics the kernel. The kernel itself (uid 0)
  bypasses the checks, as does no one else.
- **What is NOT added here:** no per-user resource quotas, no
  capability system, no SELinux-style mandatory access control,
  no remote authentication (LDAP/SSO). Those are later work, if
  ever.
- **Impact note:** adding this group after F8 touches M6's
  permission model, `/etc`, `/home`, `login`/`useradd`, and any
  service running as a user (§2). That is why M6 ships with only
  simple permissions first.

### 10.4 Acceptance gate

- Two users exist; user A cannot read, write, or delete a file
  owned by user B with mode `0600`; user B's shell cannot read
  user A's memory; `login` with a wrong password fails and does
  not start a shell; `/etc/shadow` is not readable by an
  ordinary user.

## 11. M9 — User space & services (was §10)

### 11.1 User programs and the shell

- User programs are Ferra programs compiled **freestanding**:
  no Linux, no libc. They call FerOS syscalls (§6) through the
  Ferra runtime, with the same source-level surface as on Linux
  (`println!`, `std::fs`, threads, channels).
- The first user process is the **shell** (`init`): it reads
  commands from the serial console / keyboard, starts programs
  with the `spawn` syscall, and waits for them. If the shell
  exits, the kernel panics — there is nothing left to run.
- After the shell works, the next user programs are the web
  server and the API server (§9.2). There is no package manager
  on FerOS in the first server; programs are copied onto the
  disk image at build time.

### 11.2 Packages, background services, and cron (direction proposed, Dat 2026-12-10 — not yet a design section)

- **Packages:** a package is one archive file (`.ferpkg` —
  binary + manifest + configuration files), installed with
  `ferra-pkg install`, unpacked into `/bin` and `/etc`. A
  package registry with dependencies (reusing Ferra's
  `ferra.toml` package manager) comes later; the first server
  has no package manager (§14).
- **Background services (daemons):** `init` (the shell, §11.1)
  starts services at boot from description files in
  `/etc/services/`, spawns each as a process running in the
  background, and restarts a service that dies. This is a
  simple supervisor model, not a systemd-scale system.
- **Cron:** one `cron` daemon runs in the background, reads
  `/etc/crontab` (time/minute/command), and spawns the command
  when its time comes. Its logs go to `/var/log` — which does
  not exist yet (§8.2), so cron also waits on the directory
  tree being complete.
- **Impact note:** this whole subsection is a leaf (§2.2). The
  kernel never depends on packages, services, or cron, so a
  broken package or a bad cron job cannot break the OS.

## 12. M10 — UI & GPU (was §19, §20; after F8, design only, Dat 2026-12-10)

### 12.1 UI layer (was §19)

> Status: **design only — nothing is implemented.** UI work
> starts only after the server phases F0–F8 pass (§13).

- **UI lives in user space (ring 3), never in the kernel.**
  The layers, bottom-up:

  ```
  UI apps (windows, buttons, text)
          ↓
  Window server / compositor (manages screen, mouse, keyboard)
          ↓ syscall (§6)
  Kernel (scheduler, memory, filesystem, drivers)
          ↓
  Drivers (GPU §12.2, input)
          ↓
  Hardware / QEMU
  ```

- The window server/compositor is an ordinary user-space
  program: it asks the GPU driver (§12.2) for a framebuffer, draws
  window contents into it, and takes mouse/keyboard input through
  syscalls. UI apps are ordinary user-space programs that talk
  to the window server; they never touch the GPU or the input
  devices directly.
- **A UI crash kills only the UI app, never the kernel.** If the
  window server itself crashes, the kernel and the server
  (web server, shell) keep running; the window server is
  restarted like any other user program. This is the reason UI
  is kept out of the kernel: the UI changes fast (themes,
  layout, widgets) while the kernel must stay stable.
- This mirrors Linux: kernel below, X11/Wayland plus a desktop
  environment (GNOME/KDE) above, completely separate. FerOS does
  not copy any of those implementations — only the layering.
- **Acceptance gate:** after F8, a window server draws a window
  on QEMU (via the §12.2 framebuffer driver), the mouse moves a
  cursor, the keyboard types into the window, and killing the
  window server leaves the shell and the web server running.

### 12.2 GPU driver (was §20)

> Status: **design only — nothing is implemented.** This section
> extends §7; the GPU driver reuses the common driver interface
> (`init`/`read`/`write`/`interrupt`, §7.1). It is not part of
> the server phases F0–F8.

#### 12.2.1 Two steps

1. **Step 1 — simple framebuffer driver.** Pixels only: set a
   video mode, expose a framebuffer, write pixels. That is
   enough for the serial console's successor, a text console,
   and basic UI (§12.1). No acceleration.
2. **Step 2 — full GPU driver.** 2D/3D acceleration: command
   submission, shaders, textures, hardware cursor. Only after
   step 1 works.
- **QEMU virtio-gpu first.** QEMU emulates the documented
  virtio-gpu standard (§7.2 rationale); real-hardware GPU
  drivers come later, and only for hardware Dat actually has.

#### 12.2.2 Display pipeline — how a monitor shows a picture

1. The GPU draws into a **framebuffer** — a region of VRAM
   where each pixel is one colour value.
2. The **display controller** scans the framebuffer out, one
   line of pixels at a time, at the configured resolution and
   refresh rate (for example 1920x1080 @ 60 Hz).
3. The pixels are encoded as an **HDMI/DisplayPort** signal and
   sent over the cable.
4. The **monitor** receives the signal and displays the pixels —
   repeated every frame, so 60 frames per second is a moving
   picture.
- **VSync:** the monitor only takes the next frame after
  finishing the current one; otherwise the picture tears (half
  old frame, half new frame).
- **Double buffering:** the GPU draws the next frame into a
  second framebuffer while the monitor shows the current one,
  then swaps — so the half-drawn frame is never visible.

#### 12.2.3 CPU, VRAM, and command submission

- The CPU is the **storekeeper of both memories**: it allocates
  and frees RAM and VRAM alike, and knows which regions are
  free and which are in use. It reads and writes RAM byte by
  byte and computes on it directly.
- For VRAM the CPU only **copies data in, sends commands, and
  reads results out** — it does not touch the GPU's computation
  inside. The GPU reads the data from VRAM itself and writes
  the results back there.
- **Command buffers:** the CPU prepares a batch of commands
  (draw this, use that shader, read data from here), sends it
  to the GPU through the driver, and goes on with other work —
  it does not wait. The GPU executes the commands
  asynchronously and signals completion with an **interrupt**
  or a **fence** (a flag that says "done"). The CPU must still
  do three things before sending: prepare the data in VRAM,
  synchronise (a later command that needs an earlier command's
  result must wait for its fence, or it reads stale data), and
  handle errors (a hung GPU or a bad command must reset the
  GPU, not hang the whole system).
- **FPS:** 60 FPS means the GPU draws 60 frames per second,
  matching a 60 Hz monitor (60 scans per second). If the GPU
  draws faster than the monitor scans, frames are dropped and
  work is wasted — VSync locks the GPU to the monitor rate. If
  it draws slower (for example 30 FPS), the monitor repeats
  frames and the picture stutters.

#### 12.2.4 CUDA is explicitly OUT of scope

- **CUDA is not added to FerOS.** CUDA is NVIDIA-proprietary:
  it runs only on NVIDIA GPUs and needs NVIDIA's closed driver
  and closed runtime. Writing it would mean reimplementing the
  NVIDIA driver without full documentation, or a licence —
  neither is feasible.
- **Drawing and UI alone need only the graphics pipeline, not
  CUDA.** Sending draw commands (§12.2.3) is enough for the UI
  (§12.1) and games; CUDA is a separate compute API.
- **GPU compute, if ever needed,** uses an **open API** such as
  OpenCL or Vulkan Compute: the app sends a compute kernel to
  the GPU through the common driver interface, independent of
  any one vendor. That is later work, after the step-2 driver
  works — not part of this design's scope.
- Acceptance gate: the framebuffer driver draws a test pattern
  on QEMU (virtio-gpu) at 1920x1080 @ 60 Hz with no tearing;
  the step-2 driver draws a 3D scene (or a 2D accelerated
  window) through command buffers with fence completion.

## 13. Phased roadmap (server first, no GUI)

Each phase ends with an acceptance gate. A phase is not done
until its gate passes on QEMU.

| Phase | Work | Acceptance gate |
|---|---|---|
| F0 | Ferra v3.1.0 prerequisites (§3.5): freestanding mode, raw pointers, inline asm, `volatile` | A freestanding "hello" kernel prints to serial on QEMU and halts |
| F1 | Boot + serial + page allocator + heap | Kernel boots to a shell prompt; `alloc`/`free` test passes; no heap growth after 1,000 alloc/free cycles |
| F2 | IDT + timer + scheduler | Two threads print interleaved output; timer interrupt fires at the configured rate |
| F3 | PS/2 keyboard + shell | Shell reads a line, runs a builtin, echoes output |
| F4 | virtio-blk + filesystem | Write a file, reboot, read it back byte-identical |
| F5 | Syscalls + user processes | A freestanding Ferra program runs in ring 3, prints via syscall, exits cleanly |
| F6 | virtio-net + TCP/IP | Ping works; a TCP echo server answers on QEMU's network |
| F7 | Web server / API | `curl` from the host gets a correct HTTP response from FerOS |
| F8 | Long-run + hardening | 24-hour run: shell + web server, kernel heap growth within the §4.5.1 bound; driver fault injection does not kill the kernel |
| Later | Desktop/GUI (§12.1), GPU driver (§12.2), user management (§10), real hardware, microkernel move | Only after F8 passes |

Desktop/GUI (§12.1) and the GPU driver (§12.2) come only after F8.
User management (§10) also comes only after F8, once the server
is stable. Real hardware comes after the QEMU server works. The
microkernel move (drivers to user space) is a separate decision
after F8, not part of any phase above.

### 13.1 Module-to-phase map

| Module group | Lands in | Notes |
|---|---|---|
| M1 Boot & kernel core | F0–F1 | F0 is the language prerequisites (§3.5); F1 is the first boot |
| M2 Memory | F1 | Page allocator + heap; the measurement rules (§4.5) run from F1 on |
| M3 Process & scheduler | F2 | IDT, timer, scheduler; SMP is later work (§14) |
| M4 Syscall ABI | F5 (frozen after F5) | Draft table exists now (§6); the ABI must not change after F5 |
| M5 Drivers | F1–F6 | Serial + timer in F1, keyboard in F3, virtio-blk in F4, virtio-net in F6 |
| M6 Filesystem & VFS | F4 | Directory tree (§8.2) decided now so F4 does not move files later; partitions/mounts (§8.3) with F4 |
| M7 Networking | F6–F7 | TCP/IP in F6, HTTP layer in F7 |
| M8 Security & users | After F8 | Single-user until then; touches M6 permissions, so it waits for a stable server |
| M9 User space & services | F3, F5, F7, after F8 | Shell in F3, user processes in F5, web server in F7; packages/services/cron (§11.2) after F8 |
| M10 UI & GPU | After F8 | Framebuffer driver first, then the full GPU driver, then the window server |

## 14. Explicitly NOT in scope

- **PE (`.exe`) / Mach-O execution** — out of scope, possibly
  never (§3.3). FerOS runs ELF64.
- **GUI, mouse, audio, desktop environment** — not in the server
  phases (F0–F8). Desktop is "later" (§13); the design for the UI
  layer and the GPU driver is §12.
- **IPv6** — not in the first TCP/IP stack (§9.1).
- **Journaling filesystems, links, and per-user file
  permissions** — not in the first filesystem (§8.1). User
  management (uid/gid, `/etc/passwd` and `/etc/shadow`,
  owner/group/mode checks) is deferred until after the server is
  stable (after phase F8); see §10.
- **CUDA / GPU compute** — out of scope (§12.2.4). FerOS draws with
  the graphics pipeline only; CUDA is NVIDIA-proprietary and is
  not added.
- **SMP (multiple CPUs)** — the first server is uniprocessor.
  Threads run on one CPU; multi-CPU scheduling is later work.
- **A FerOS package manager / app store** — programs are copied
  onto the disk image at build time in the first server (§11.1);
  the package direction is §11.2.
- **Running Linux binaries** — FerOS is not Linux-compatible;
  only Ferra freestanding programs run on it.
- **Secure boot / measured boot / disk encryption** — security
  hardening is later work, after the server works.

## 15. Open questions

- Bootloader: UEFI vs Multiboot/GRUB — undecided.
- First filesystem: FAT vs an own simple filesystem — undecided.
- TCP/IP scope: minimal stack first, or a fuller stack — undecided.
- Timer device: PIT vs HPET/LAPIC timer — undecided.
- Microkernel later: undecided.
- SMP: when, and whether the scheduler design in §5.1 survives it —
  undecided.
- Boot time and RAM targets in §4.5.1 are goals, not measured
  results; confirm them once F1 boots.
- User management details (§10): password hashing algorithm,
  session model — undecided.
- GPU (§12.2): virtio-gpu first on QEMU is decided; real-hardware
  GPU drivers come later and only for hardware Dat actually has.
- Packages / services / cron (§11.2) and partitions / mounts
  (§8.3): direction proposed 2026-12-10, not yet full design
  sections — to be written before they are implemented.
