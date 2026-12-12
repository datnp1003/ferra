# datetime

Dates, times, durations, and ISO 8601 for Ferra — a pure-Ferra
package (no compiler changes, no dependencies), version 0.1.0.

Proleptic Gregorian calendar, fixed UTC offsets (no time-zone
database and no DST rules), nanosecond resolution. The supported
civil range for validation, formatting, and parsing is years
1–9999.

```toml
[dependencies]
datetime = { path = "../datetime" }
```

```ferra
fn main() {
    let now = datetime::now_utc();
    println!("{}", datetime::format_iso8601(&now));

    let mut dt = datetime::epoch_datetime();
    if datetime::parse_iso8601("2026-12-11T23:04:15.25+07:00", &mut dt) {
        println!("epoch {}", datetime::to_unix_epoch(&dt));
        println!("utc   {}", datetime::format_iso8601(&datetime::utc_of(&dt)));
    }
}
```

See `examples/demo/` for a runnable tour
(`cd examples/demo && ferra run`).

## Types

| Type | Fields |
|---|---|
| `Date` | `year`, `month` (1–12), `day` (1–31) — all `i32` |
| `Time` | `hour` (0–23), `minute`, `second` (0–59), `nanos` (0–999999999) |
| `DateTime` | the `Date` and `Time` fields plus `offset_minutes` (minutes east of UTC; civil fields are local wall time at that offset) |
| `Duration` | `seconds: i64`, `nanos: i32`, normalized: same sign, `\|nanos\| < 1_000_000_000` |

Leap seconds are not represented (`second` 60 is invalid).

Because a struct cannot be a `Result` payload in Ferra, fallible
operations fill a caller-provided value and return `bool`; on
`false` the out-parameter is left unchanged.

## API

Calendar and validation:

- `is_leap_year(year)`, `days_in_month(year, month)` (0 for a bad
  month), `days_in_year(year)`
- `is_valid_date(y, m, d)`, `is_valid_time(h, m, s, nanos)`,
  `is_valid_offset(minutes)` (−12:00…+14:00),
  `is_valid_datetime(&dt)`, `is_valid_duration(&d)`
- `make_date`, `make_time`, `make_datetime` — validating
  constructors (out-parameter + `bool`)
- `epoch_datetime()`, `date_of(&dt)`, `time_of(&dt)`
- `days_from_civil(y, m, d) -> i64` / `civil_from_days(days, &mut Date)`
  — day counts relative to 1970-01-01, negative before it
- `weekday(&dt)`, `weekday_of_date(&date)`, `weekday_from_days(days)`
  — 0 = Sunday … 6 = Saturday; `weekday_name(n)`, `month_name(n)`
- `day_of_year(&dt)`, `day_of_year_date(&date)` — 1-based

Unix epoch and offsets:

- `from_unix_epoch(seconds, nanos) -> DateTime` (UTC; `nanos` may
  be out of range and carries; negative seconds are pre-1970)
- `from_unix_epoch_offset(seconds, nanos, offset_minutes)`
- `to_unix_epoch(&dt) -> i64` — whole seconds, honouring the
  offset; sub-second part drops to the floor second
  (1969-12-31T23:59:59.5Z → −1)
- `duration_since_epoch(&dt)` / `from_duration_since_epoch(&d, offset)`
  — exact instant including nanoseconds
- `to_offset(&dt, offset_minutes, &mut out) -> bool`,
  `utc_of(&dt) -> DateTime`

Clock:

- `now_utc() -> DateTime`, `now_with_offset(offset_minutes)`,
  `try_now_utc(&mut out) -> bool`, `try_unix_now(&mut Duration) -> bool`

  The clock is `std::time::unix_now_parts` (Ferra 4.6): wall
  clock as epoch seconds + nanoseconds from one
  `clock_gettime(CLOCK_REALTIME)` read. `std::time` exists on
  Linux and macOS x86-64; on Windows, macOS ARM64, and
  freestanding it is a compile error, so this package compiles
  only where `std::time` exists. `try_*` keep their `bool`
  shape from the pre-4.6 `/proc`-based clock and now always
  succeed on supported targets.

ISO 8601 formatting:

- `format_iso8601(&dt)` — `2026-12-11T23:04:15+07:00`, `Z` for a
  zero offset, trimmed fractional seconds when `nanos ≠ 0`
  (`1970-01-01T00:00:00.5Z`)
- `format_date_iso8601(&date)`, `format_time_iso8601(&time)`,
  `format_offset(minutes)` (`+07:00`, never `Z`)
- `format_duration_iso8601(&d)` — `PT1H30M`, `P1DT1H1M1S`,
  `-PT0.5S`, `PT0S` for zero

ISO 8601 parsing (strict; whole string must be consumed):

- `parse_iso8601(s, &mut dt) -> bool` — a date, optionally
  followed by `T`/`t`/space, a time, and an offset. Date-only is
  midnight; a missing offset means UTC. Times are `HH:MM` with
  optional `:SS` and a `.`/`,` fraction (digits past nanosecond
  precision are truncated). Offsets are `Z`/`z`, `±HH`, `±HHMM`,
  or `±HH:MM`.
- `parse_date_iso8601(s, &mut date)`, `parse_time_iso8601(s, &mut time)`
  (time of day only, no offset)
- `parse_duration_iso8601(s, &mut d)` — `P1DT12H`, `PT1H30M`,
  `PT0.5S`, `P2W` (weeks cannot combine), optional leading sign;
  a fraction is allowed only on seconds

  Rejected: basic format (`20231211`), week/ordinal dates,
  month 13, Feb 30 (and Feb 29 in non-leap years, including
  1900/2100), hour 24, leap second 60, offsets beyond
  −12:00…+14:00, trailing junk. Duration years/months (`P1Y`,
  `P1M`) are unsupported because their lengths vary.

Durations and arithmetic:

- Constructors: `duration_zero()`, `duration_seconds`,
  `duration_millis`, `duration_micros`, `duration_nanos`,
  `duration_days`, `normalize_duration(seconds, nanos)`
- `add_durations`, `subtract_durations`, `negate_duration`,
  `compare_durations` (−1/0/1), `duration_is_zero/negative/positive`
- `duration_total_seconds/millis/micros` (truncated toward zero),
  `duration_subsec_nanos` (signed)
- `add_duration(&dt, &d, &mut out) -> bool`,
  `subtract_duration`, `add_days(&dt, days, &mut out)` — keep the
  offset; fail when the input is invalid or the result leaves
  years 1–9999
- `difference(&a, &b) -> Duration` (`a − b`, through offsets)
- `compare_datetime(&a, &b) -> i32`, `datetime_equal(&a, &b)` —
  instant comparison through offsets

## Tests

```console
$ ferra test
test result: ok. 38 passed; 0 failed; 0 filtered out
```

## Limits

- Fixed offsets only: no IANA time zones, no DST transitions.
- No leap seconds; no week dates, ordinal dates, or basic-format
  (`YYYYMMDD`) parsing.
- The clock (`now_utc` and friends) requires `std::time`:
  Linux and macOS x86-64 only (compile error elsewhere) — see
  above. The calendar/format/parse API itself is portable.
- `from_unix_epoch` does not clamp: extreme inputs produce years
  outside 1–9999, which then fail `is_valid_datetime`.
