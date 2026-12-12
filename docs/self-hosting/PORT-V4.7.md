# Port v4.7.0 to the Ferra-written compiler

All v4.7 features are implemented in both compilers:
DOGFOOD 15 Vec-field push, struct Result/Option payloads,
std::path, float math, HashMap values, Vec sort, std::io
fd + buffered reader/writer, std::process
spawn/wait/spawn_pipe/id/exit, iterator adapters
map/filter/fold.

Measured 2026-12-11: stage-1 (built by Rust compiler)
builds and runs tests/std_io_process_adapters.fer
(fd-ok/ok) and tests/std_path_math_sort.fer (ok);
stage2 == stage3 byte-identical, 5,769,712 bytes,
SHA-256
974ed27a7a05e24457bfd389414fe8115d46bda9f6f6b11605f09408557c8a88
(before the 4.7.0 version-string bump; re-measured after).
Gates under stage-3: fib 55, wc 4 13 75, threads spawn
5050, mutex 4000, channels mpsc 1000, pipeline 110,
threads_alloc 22000 22000.
