# log

Leveled logging for Ferra, in pure Ferra. Version 0.1.0.

A `Logger` has a minimum level, an optional target name, and one
sink: the console (stderr) or a file (appended to). Every emitted
line looks like:

```text
2026-01-02T03:04:05Z INFO [server] listening on port 8080
2026-01-02T03:04:06Z WARN cache is cold
```

The `[target]` part is omitted when no target is set. Timestamps
come from the sibling [`datetime`](../datetime) package:
`datetime::now_utc()` rendered with `datetime::format_iso8601`, so
the exact timestamp spelling is `datetime`'s ISO-8601 format.

## Levels and filtering

Most to least severe: `Error`, `Warn`, `Info`, `Debug`, `Trace`.
A record is emitted when its level is at least as severe as the
logger's minimum level — an `Info` logger emits error/warn/info
and drops debug/trace. There is no `Off` level; an `Error` logger
is the quietest setting. Filtering happens before any formatting
or IO, and every logging call returns `Result<bool, String>`:
`Ok(true)` when the record was emitted, `Ok(false)` when it was
filtered out, `Err(..)` when the sink failed.

## Usage

Add the package as a path dependency (it depends on `datetime`
the same way, so both packages must sit side by side):

```toml
[dependencies]
log = { path = "../log" }
```

```ferra
fn main() {
    // Console sink (stderr, so stdout stays clean).
    let mut logger = log::console_logger(log::Level::Info);
    log::set_target(&mut logger, "server");
    let _ = log::info(&logger, "listening on port 8080");
    let _ = log::debug(&logger, "filtered out at Info");

    // Raise the level at runtime, e.g. from a config value.
    let mut level = log::Level::Info;
    if log::parse_level("debug", &mut level) {
        log::set_level(&mut logger, level);
    }
    let _ = log::debug(&logger, "now visible");

    // File sink (append; created if missing).
    let file = log::file_logger(log::Level::Debug, "app.log");
    let _ = log::error(&file, "something broke");
}
```

## API

| Function | Purpose |
|---|---|
| `console_logger(min_level) -> Logger` | Logger writing to stderr |
| `file_logger(min_level, path) -> Logger` | Logger appending to a file |
| `set_level(&mut Logger, Level)` | Change the minimum level |
| `min_level(&Logger, &mut Level)` | Read the minimum level (out-parameter) |
| `set_target(&mut Logger, &str)` | Set/clear (`""`) the `[target]` name |
| `target(&Logger) -> String` | Current target name |
| `is_enabled(&Logger, Level) -> bool` | Would this level be emitted? |
| `is_file_sink(&Logger) -> bool`, `file_path(&Logger) -> String` | Sink inspection |
| `log(&Logger, Level, &str) -> Result<bool, String>` | Log with a wall-clock UTC timestamp |
| `log_at(&Logger, Level, &datetime::DateTime, &str)` | Log with an explicit timestamp |
| `error` / `warn` / `info` / `debug` / `trace` | Per-level `log` |
| `error_at` / `warn_at` / `info_at` / `debug_at` / `trace_at` | Per-level `log_at` |
| `level_value(Level) -> i32` | Severity rank (0 = error … 4 = trace) |
| `level_name(Level) -> String` | `"ERROR"` … `"TRACE"` |
| `parse_level(&str, &mut Level) -> bool` | Parse a name (case-insensitive; `warning` accepted); `false` leaves the out-parameter unchanged |
| `format_line(Level, timestamp, target, message) -> String` | One line, no trailing newline |
| `format_line_at(Level, &datetime::DateTime, target, message) -> String` | Same, timestamp via `datetime` |
| `append_line(path, line) -> Result<(), String>` | Append one line to a file (see limits) |

The out-parameters follow the usual Ferra package shape: structs
and enums cannot be `Result` payloads, so `min_level` and
`parse_level` write through `&mut Level` instead of returning one.
Messages are inserted as-is — embedded newlines stay embedded, so
a multi-line message is a multi-line record.

`log_at` exists for callers with their own clock and for tests:
inject a fixed `datetime::DateTime` (for example
`datetime::from_unix_epoch(0, 0)`) and the output is fully
deterministic, with no dependence on the wall clock.

## File append: how it works, and its limits

The file sink appends with `std::fs::append` (Ferra 4.6,
O_APPEND semantics): the file is created if missing, never
truncated, and each record is written at the then-current end
of file, so a record costs O(line) writing and a crash cannot
truncate prior records. `append_line` is that operation,
exposed for direct use. Remaining limits of 0.1.0:

- To insert a separator newline when the existing file does
  not end with one, `append_line` still reads the existing
  file first (there is no seek/tell API in `std::fs` yet), so
  the read is O(file size) and the file must be valid UTF-8
  text for that check.
- Appends are not locked: two writers racing can interleave
  at record granularity.
- No rotation, no buffering, no fsync.

A missing file is created, and existing content is preserved; if
it does not end with a newline, one is inserted before the new
record. A file that exists but cannot be read is an `Err`, never
silently appended to blind.

Timestamps require `std::time` (via `datetime`), so this
package compiles on Linux and macOS x86-64 only.

## Not in 0.1.0

A global/default logger, logging macros, structured fields,
per-target level filters, multiple sinks per logger, colours,
rotation, and any thread-safety guarantee beyond what the sinks
provide (none, for files).

## Example and tests

`examples/demo` is a separate small package depending on `log` by
path (`../..`). It demonstrates filtering, `parse_level` +
`set_level`, and the file sink (writing `./demo.log` in the
current directory):

```sh
cd examples/demo
ferra run
```

Unit tests (`#[test]`, Ferra 4.5.0) live in `src/lib.fer`. They
inject fixed timestamps and use per-test temp files under `/tmp`
that they clean up:

```sh
ferra test
ferra fmt --check src/lib.fer examples/demo/src/main.fer
```
