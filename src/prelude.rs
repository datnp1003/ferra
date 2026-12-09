// Ferra prelude — v1.1 (floats).
//
// Ferra functions written in Ferra itself, injected into every
// program by `expand::expand_program` (idempotently: if a function
// with the same name already exists, the prelude is skipped, so a
// user-defined function of that name overrides it). They are
// lowered and compiled like user code, so they may only use
// constructs the compiler already supports — no raw pointers, no
// unsafe, no features the prelude itself would need to bootstrap.
//
// `__ferra_f64_to_string` is the `f64` printer: `println!` /
// `eprintln!` / `format!` / `panic!` float arguments and
// `.to_string()` on floats all call it (see `ir::FnLower::
// float_to_string`). It produces a `String` the caller owns.
//
// The algorithm is a shortest-repr decimal printer: extract 18
// significant decimal digits by repeated scaling (17 significant
// + 1 guard digit), then find the smallest prefix length `k`
// (1..=17) whose correctly-rounded `k`-digit decimal parses back
// to the same f64 — that prefix is what prints, so `3.14159`
// prints as `3.14159`, not `3.1415899999999998`. The candidate is
// rebuilt from the digits by repeated `* 10 + d` and scaling by
// `10^(e-k+1)`; for small `k` that construction is exact, and for
// large `k` a missed match degrades gracefully to the full
// 17-digit (correctly rounded) output. The digits are truncated,
// not rounded, during extraction, so the guard digit is what
// makes the 17-digit fallback correctly rounded — a truncated
// 17-digit decimal does NOT always round-trip (e.g. the f32
// value `0.1f32 as f64` truncates to `0.10000000149011611`,
// which parses to a different f64; rounded it is
// `0.10000000149011612`). Rendering is fixed notation for
// -4 <= exponent <= 16 and scientific notation otherwise, with
// trailing zeros trimmed from the fraction.
//
// Known limitation: the digit extraction multiplies the residual
// by 10 at each step, so rounding error grows ~10x per digit —
// the last 1-2 of the 17 digits can be off by a few units for
// values that genuinely need all 17 digits (e.g.
// `123456789.0 * 987654321.0` prints `1.2193263111263524e+17`
// instead of `...3527e+17`; a few ulps off, and it may not
// parse back to the same f64). Values with a shorter decimal
// representation (literals, money, measurements, coordinates)
// are found by the shortest-prefix search and print exactly.
// A correctly-rounded 17-digit printer needs the f64's exact
// bits (Grisu/Ryu), which Ferra has no bit-cast for yet. Special
// values: NaN
// prints as `NaN`, infinities as `inf` / `-inf` (detected as
// `x / 2 == x` with `x != 0`, since there is no `is_nan` /
// `is_infinite` yet). Negative zero prints as `-0` (the sign is
// taken before the zero check, and `-0.0 == 0.0`).
//
// v1.1 representation note: `f32` and `f64` share the f64
// representation (see `ir::IrTy::Float`), so this one function
// serves both — an `f32` prints as its f64 value.

/// The float-printing prelude, as Ferra source. Parsed by
/// `expand::expand_program` on every compile.
pub const FLOAT_PRELUDE: &str = r#"fn __ferra_f64_to_string(x: f64) -> String {
    if x != x {
        return String::from("NaN");
    }
    if x != 0.0 && x / 2.0 == x {
        if x > 0.0 {
            return String::from("inf");
        }
        return String::from("-inf");
    }
    let mut sign = String::from("");
    let mut v = x;
    if v < 0.0 {
        sign = String::from("-");
        v = 0.0 - v;
    }
    if v == 0.0 {
        // -0.0 compares equal to 0.0 but keeps its sign bit:
        // `1.0 / -0.0` is -inf, `1.0 / 0.0` is +inf.
        if 1.0 / v < 0.0 {
            return String::from("-0");
        }
        return sign + "0";
    }
    let orig = v;
    let mut e = 0;
    while v >= 10.0 {
        v = v / 10.0;
        e = e + 1;
    }
    while v < 1.0 {
        v = v * 10.0;
        e = e - 1;
    }
    // 18 digits: 17 significant + 1 guard digit (digits[17]).
    let mut digits: Vec<i32> = Vec::new();
    let mut i = 0;
    while i < 18 {
        let d = v as i32;
        digits.push(d);
        v = (v - d as f64) * 10.0;
        i = i + 1;
    }
    // Shortest prefix that round-trips: for k = 1..=17, round
    // the k-digit prefix (guard digit digits[k], or digits[17]
    // for k = 17) and check whether it rebuilds to `orig`.
    let mut used = 17;
    let mut round_up = false;
    let mut k = 1;
    while k <= 17 {
        let guard = if k < 17 { digits[k] >= 5 } else { digits[17] >= 5 };
        let mut cand = 0.0;
        let mut i = 0;
        while i < k {
            cand = cand * 10.0 + digits[i] as f64;
            i = i + 1;
        }
        if guard {
            cand = cand + 1.0;
        }
        let mut exp = e - k + 1;
        while exp > 0 {
            cand = cand * 10.0;
            exp = exp - 1;
        }
        while exp < 0 {
            cand = cand / 10.0;
            exp = exp + 1;
        }
        if cand == orig {
            used = k;
            round_up = guard;
            break;
        }
        k = k + 1;
    }
    if used == 17 && !round_up {
        // No shorter prefix round-trips: print all 17 digits,
        // correctly rounded with the guard digit.
        round_up = digits[17] >= 5;
    }
    if round_up {
        // Increment digits[used - 1] with carry; if it carries
        // past digits[0] the value becomes 1.0 x 10^(e+1).
        let mut j = used - 1;
        let mut done = false;
        while !done {
            if digits[j] < 9 {
                digits[j] = digits[j] + 1;
                done = true;
            } else {
                digits[j] = 0;
                if j == 0 {
                    digits[0] = 1;
                    e = e + 1;
                    done = true;
                } else {
                    j = j - 1;
                }
            }
        }
    }
    let mut last = used - 1;
    while last > 0 && digits[last] == 0 {
        last = last - 1;
    }
    let mut out = String::from("");
    if e >= -4 && e <= 16 {
        if e >= 0 {
            let mut j = 0;
            while j <= e {
                out.push((48 + digits[j]) as char);
                j = j + 1;
            }
            if last > e {
                out.push('.');
                let mut j = e + 1;
                while j <= last {
                    out.push((48 + digits[j]) as char);
                    j = j + 1;
                }
            }
        } else {
            out.push('0');
            out.push('.');
            let mut j = e + 1;
            while j < 0 {
                out.push('0');
                j = j + 1;
            }
            let mut k = 0;
            while k <= last {
                out.push((48 + digits[k]) as char);
                k = k + 1;
            }
        }
    } else {
        out.push((48 + digits[0]) as char);
        if last > 0 {
            out.push('.');
            let mut j = 1;
            while j <= last {
                out.push((48 + digits[j]) as char);
                j = j + 1;
            }
        }
        out.push('e');
        if e >= 0 {
            out.push('+');
        }
        let es = e.to_string();
        out.push_str(&es);
    }
    return sign + out;
}
"#;
