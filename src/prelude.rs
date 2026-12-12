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

/// v4.7 std prelude (`std::path`, float math, `Vec` sort),
/// as Ferra source. Parsed by `expand::expand_program` only
/// when a program uses it (see `docs/design/V4.7.md`).
pub const STD_PRELUDE: &str = r#"// v4.7 std prelude: std::path, float math (std::math and
// f64/f32 methods), and Vec sort. Pure Ferra, no libc, so it
// works on every target including freestanding. Injected by
// expand only when a program uses it. See docs/design/V4.7.md.
fn __ferra_path_substr(s: &str, start: i32, end: i32) -> String {
    let mut out = String::from("");
    let mut i = start;
    while i < end {
        out.push(s[i]);
        i += 1;
    }
    return out;
}
fn __ferra_path_trim_len(path: &str) -> i32 {
    let mut n = path.len();
    while n > 1 && path[n - 1] == '/' {
        n -= 1;
    }
    return n;
}
fn __ferra_path_is_absolute(path: &str) -> bool {
    return path.len() > 0 && path[0] == '/';
}
fn __ferra_path_join(a: &str, b: &str) -> String {
    if __ferra_path_is_absolute(b) {
        return String::from(b);
    }
    if a.len() == 0 {
        return String::from(b);
    }
    if b.len() == 0 {
        return String::from(a);
    }
    let mut n = a.len();
    while n > 0 && a[n - 1] == '/' {
        n -= 1;
    }
    if n == 0 {
        return String::from("/") + b;
    }
    return __ferra_path_substr(a, 0, n) + "/" + b;
}
fn __ferra_path_parent(path: &str) -> String {
    let n = __ferra_path_trim_len(path);
    let mut i = n - 1;
    while i >= 0 {
        if path[i] == '/' {
            if i == 0 {
                if n == 1 {
                    return String::from("");
                }
                return String::from("/");
            }
            let mut m = i;
            while m > 1 && path[m - 1] == '/' {
                m -= 1;
            }
            return __ferra_path_substr(path, 0, m);
        }
        i -= 1;
    }
    return String::from("");
}
fn __ferra_path_file_name(path: &str) -> String {
    let n = __ferra_path_trim_len(path);
    if n == 0 || (n == 1 && path[0] == '/') {
        return String::from("");
    }
    let mut i = n - 1;
    while i >= 0 {
        if path[i] == '/' {
            return __ferra_path_substr(path, i + 1, n);
        }
        i -= 1;
    }
    return __ferra_path_substr(path, 0, n);
}
fn __ferra_path_dot(name: &str) -> i32 {
    let mut i = name.len() - 1;
    while i > 0 {
        if name[i] == '.' {
            return i;
        }
        i -= 1;
    }
    return -1;
}
fn __ferra_path_stem(path: &str) -> String {
    let name = __ferra_path_file_name(path);
    let d = __ferra_path_dot(&name);
    if d < 0 {
        return __ferra_path_substr(&name, 0, name.len());
    }
    return __ferra_path_substr(&name, 0, d);
}
fn __ferra_path_extension(path: &str) -> String {
    let name = __ferra_path_file_name(path);
    let d = __ferra_path_dot(&name);
    if d < 0 || d == name.len() - 1 {
        return String::from("");
    }
    return __ferra_path_substr(&name, d + 1, name.len());
}
fn __ferra_path_split(path: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i <= path.len() {
        if i == path.len() || path[i] == '/' {
            if i > start {
                out.push(__ferra_path_substr(path, start, i));
            }
            start = i + 1;
        }
        i += 1;
    }
    return out;
}
fn __ferra_math_nan() -> f64 {
    return 0.0 / 0.0;
}
fn __ferra_math_inf() -> f64 {
    return 1.0 / 0.0;
}
fn __ferra_math_is_nan(x: f64) -> bool {
    return x != x;
}
fn __ferra_math_is_inf(x: f64) -> bool {
    return x != 0.0 && x / 2.0 == x;
}
fn __ferra_math_pi() -> f64 {
    return 3.141592653589793;
}
fn __ferra_math_e() -> f64 {
    return 2.718281828459045;
}
fn __ferra_math_abs(x: f64) -> f64 {
    if x < 0.0 {
        return 0.0 - x;
    }
    return x;
}
fn __ferra_math_floor(x: f64) -> f64 {
    if __ferra_math_is_nan(x) || __ferra_math_is_inf(x) {
        return x;
    }
    if __ferra_math_abs(x) >= 9007199254740992.0 {
        return x;
    }
    let t = (x as i64) as f64;
    if x >= 0.0 || t == x {
        return t;
    }
    return t - 1.0;
}
fn __ferra_math_ceil(x: f64) -> f64 {
    if __ferra_math_is_nan(x) || __ferra_math_is_inf(x) {
        return x;
    }
    if __ferra_math_abs(x) >= 9007199254740992.0 {
        return x;
    }
    let t = (x as i64) as f64;
    if x <= 0.0 || t == x {
        return t;
    }
    return t + 1.0;
}
fn __ferra_math_round(x: f64) -> f64 {
    if __ferra_math_is_nan(x) || __ferra_math_is_inf(x) {
        return x;
    }
    if __ferra_math_abs(x) >= 4503599627370496.0 {
        return x;
    }
    let f = __ferra_math_floor(x);
    let frac = x - f;
    if frac < 0.5 {
        return f;
    }
    if frac > 0.5 {
        return f + 1.0;
    }
    if x >= 0.0 {
        return f + 1.0;
    }
    return f;
}
fn __ferra_math_sqrt(x: f64) -> f64 {
    if __ferra_math_is_nan(x) || x < 0.0 {
        return __ferra_math_nan();
    }
    if x == 0.0 || __ferra_math_is_inf(x) {
        return x;
    }
    let mut m = x;
    let mut k = 0;
    while m >= 4.0 {
        m = m / 4.0;
        k += 1;
    }
    while m < 1.0 {
        m = m * 4.0;
        k -= 1;
    }
    let mut y = (1.0 + m) / 2.0;
    let mut i = 0;
    while i < 10 {
        y = (y + m / y) / 2.0;
        i += 1;
    }
    while k > 0 {
        y = y * 2.0;
        k -= 1;
    }
    while k < 0 {
        y = y / 2.0;
        k += 1;
    }
    return y;
}
fn __ferra_math_exp(x: f64) -> f64 {
    if __ferra_math_is_nan(x) {
        return x;
    }
    if x > 709.782712893384 {
        return __ferra_math_inf();
    }
    if x < -745.1332191019411 {
        return 0.0;
    }
    let kf = __ferra_math_round(x / 0.6931471805599453);
    let r = x - kf * 0.6931471803691238 - kf * 0.00000000019082149292705877;
    let mut sum = 1.0;
    let mut term = 1.0;
    let mut i = 1;
    while i <= 18 {
        term = term * r / (i as f64);
        sum = sum + term;
        i += 1;
    }
    let mut k = kf as i64;
    while k > 0 {
        sum = sum * 2.0;
        k -= 1;
    }
    while k < 0 {
        sum = sum / 2.0;
        k += 1;
    }
    return sum;
}
fn __ferra_math_log(x: f64) -> f64 {
    if __ferra_math_is_nan(x) || x < 0.0 {
        return __ferra_math_nan();
    }
    if x == 0.0 {
        return 0.0 - __ferra_math_inf();
    }
    if __ferra_math_is_inf(x) {
        return x;
    }
    let mut m = x;
    let mut k = 0;
    while m >= 1.4142135623730951 {
        m = m / 2.0;
        k += 1;
    }
    while m < 0.7071067811865476 {
        m = m * 2.0;
        k -= 1;
    }
    let z = (m - 1.0) / (m + 1.0);
    let z2 = z * z;
    let mut sum = 0.0;
    let mut term = z;
    let mut i = 0;
    while i < 25 {
        sum = sum + term / ((2 * i + 1) as f64);
        term = term * z2;
        i += 1;
    }
    return (k as f64) * 0.6931471805599453 + 2.0 * sum;
}
fn __ferra_math_reduce(x: f64) -> f64 {
    let n = __ferra_math_round(x / 6.283185307179586);
    return x - n * 6.283185307179586 - n * 0.00000000000000024492935982947064;
}
fn __ferra_math_sin(x: f64) -> f64 {
    if __ferra_math_is_nan(x) || __ferra_math_is_inf(x) {
        return __ferra_math_nan();
    }
    let r = __ferra_math_reduce(x);
    let mut sum = r;
    let mut term = r;
    let mut i = 1;
    while i <= 12 {
        term = 0.0 - term * r * r / (((2 * i) * (2 * i + 1)) as f64);
        sum = sum + term;
        i += 1;
    }
    return sum;
}
fn __ferra_math_cos(x: f64) -> f64 {
    if __ferra_math_is_nan(x) || __ferra_math_is_inf(x) {
        return __ferra_math_nan();
    }
    let r = __ferra_math_reduce(x);
    let mut sum = 1.0;
    let mut term = 1.0;
    let mut i = 1;
    while i <= 12 {
        term = 0.0 - term * r * r / (((2 * i - 1) * (2 * i)) as f64);
        sum = sum + term;
        i += 1;
    }
    return sum;
}
fn __ferra_math_tan(x: f64) -> f64 {
    if __ferra_math_is_nan(x) || __ferra_math_is_inf(x) {
        return __ferra_math_nan();
    }
    return __ferra_math_sin(x) / __ferra_math_cos(x);
}
fn __ferra_math_pow(x: f64, y: f64) -> f64 {
    if y == 0.0 {
        return 1.0;
    }
    if x == 1.0 {
        return 1.0;
    }
    if __ferra_math_is_nan(x) || __ferra_math_is_nan(y) {
        return __ferra_math_nan();
    }
    if y == __ferra_math_floor(y) && __ferra_math_abs(y) <= 10000.0 {
        let mut n = y as i64;
        let mut base = x;
        if n < 0 {
            base = 1.0 / x;
            n = 0i64 - n;
        }
        let mut result = 1.0;
        while n > 0i64 {
            if n % 2i64 == 1i64 {
                result = result * base;
            }
            n = n / 2i64;
            if n > 0i64 {
                base = base * base;
            }
        }
        return result;
    }
    if x < 0.0 {
        return __ferra_math_nan();
    }
    if x == 0.0 {
        if y > 0.0 {
            return 0.0;
        }
        return __ferra_math_inf();
    }
    if __ferra_math_is_inf(x) {
        if y > 0.0 {
            return __ferra_math_inf();
        }
        return 0.0;
    }
    if __ferra_math_is_inf(y) {
        if x > 1.0 {
            if y > 0.0 {
                return __ferra_math_inf();
            }
            return 0.0;
        }
        if y > 0.0 {
            return 0.0;
        }
        return __ferra_math_inf();
    }
    return __ferra_math_exp(y * __ferra_math_log(x));
}
fn __ferra_math_less(a: f64, b: f64) -> bool {
    if __ferra_math_is_nan(a) {
        return false;
    }
    if __ferra_math_is_nan(b) {
        return true;
    }
    return a < b;
}
fn __ferra_sort_i32(v: &mut Vec<i32>) {
    let n = v.len();
    if n < 2 {
        return;
    }
    let mut aux: Vec<i32> = Vec::new();
    let mut i = 0;
    while i < n {
        aux.push(v[i]);
        i += 1;
    }
    let mut width = 1;
    while width < n {
        let mut lo = 0;
        while lo < n {
            let mut mid = lo + width;
            if mid > n {
                mid = n;
            }
            let mut hi = lo + 2 * width;
            if hi > n {
                hi = n;
            }
            let mut a = lo;
            let mut b = mid;
            let mut k = lo;
            while k < hi {
                if a < mid && (b >= hi || v[a] <= v[b]) {
                    aux[k] = v[a];
                    a += 1;
                } else {
                    aux[k] = v[b];
                    b += 1;
                }
                k += 1;
            }
            lo += 2 * width;
        }
        i = 0;
        while i < n {
            v[i] = aux[i];
            i += 1;
        }
        width = width * 2;
    }
}
fn __ferra_sort_f64(v: &mut Vec<f64>) {
    let n = v.len();
    if n < 2 {
        return;
    }
    let mut aux: Vec<f64> = Vec::new();
    let mut i = 0;
    while i < n {
        aux.push(v[i]);
        i += 1;
    }
    let mut width = 1;
    while width < n {
        let mut lo = 0;
        while lo < n {
            let mut mid = lo + width;
            if mid > n {
                mid = n;
            }
            let mut hi = lo + 2 * width;
            if hi > n {
                hi = n;
            }
            let mut a = lo;
            let mut b = mid;
            let mut k = lo;
            while k < hi {
                if a < mid && (b >= hi || !__ferra_math_less(v[b], v[a])) {
                    aux[k] = v[a];
                    a += 1;
                } else {
                    aux[k] = v[b];
                    b += 1;
                }
                k += 1;
            }
            lo += 2 * width;
        }
        i = 0;
        while i < n {
            v[i] = aux[i];
            i += 1;
        }
        width = width * 2;
    }
}
fn __ferra_sort_string(v: &mut Vec<String>) {
    let n = v.len();
    if n < 2 {
        return;
    }
    let mut aux: Vec<String> = Vec::new();
    let mut i = 0;
    while i < n {
        aux.push(v[i].clone());
        i += 1;
    }
    let mut width = 1;
    while width < n {
        let mut lo = 0;
        while lo < n {
            let mut mid = lo + width;
            if mid > n {
                mid = n;
            }
            let mut hi = lo + 2 * width;
            if hi > n {
                hi = n;
            }
            let mut a = lo;
            let mut b = mid;
            let mut k = lo;
            while k < hi {
                if a < mid && (b >= hi || v[a] <= v[b]) {
                    aux[k] = v[a].clone();
                    a += 1;
                } else {
                    aux[k] = v[b].clone();
                    b += 1;
                }
                k += 1;
            }
            lo += 2 * width;
        }
        i = 0;
        while i < n {
            v[i] = aux[i].clone();
            i += 1;
        }
        width = width * 2;
    }
}
fn __ferra_sort_bool(v: &mut Vec<bool>) {
    let n = v.len();
    if n < 2 {
        return;
    }
    let mut aux: Vec<bool> = Vec::new();
    let mut i = 0;
    while i < n {
        aux.push(v[i]);
        i += 1;
    }
    let mut width = 1;
    while width < n {
        let mut lo = 0;
        while lo < n {
            let mut mid = lo + width;
            if mid > n {
                mid = n;
            }
            let mut hi = lo + 2 * width;
            if hi > n {
                hi = n;
            }
            let mut a = lo;
            let mut b = mid;
            let mut k = lo;
            while k < hi {
                if a < mid && (b >= hi || v[b] || !v[a]) {
                    aux[k] = v[a];
                    a += 1;
                } else {
                    aux[k] = v[b];
                    b += 1;
                }
                k += 1;
            }
            lo += 2 * width;
        }
        i = 0;
        while i < n {
            v[i] = aux[i];
            i += 1;
        }
        width = width * 2;
    }
}
"#;

/// v4.7 `std::io` buffered reader/writer prelude.
pub const IO_PRELUDE: &str = r#"// v4.7 std::io buffered reader/writer prelude (docs/design/V4.7.md).
// Injected only when a program uses the buffered constructors,
// read_all, or names BufReader/BufWriter. Fields are an
// implementation detail; construct via std::io::buf_*.
// Buffer capacity is 8192 bytes. There is no drop-flush (Ferra
// has no Drop trait): call flush() explicitly.
pub struct BufReader {
    fd: i32,
    buf: String,
    pos: i32,
    eof: bool
}
pub struct BufWriter {
    fd: i32,
    buf: String
}
fn __ferra_io_substr(s: &str, start: i32, end: i32) -> String {
    let mut out = String::from("");
    let mut i = start;
    while i < end {
        out.push(s[i]);
        i += 1;
    }
    return out;
}
fn __ferra_io_read_all() -> Result<String, String> {
    let mut out = String::from("");
    let mut done = false;
    while !done {
        let chunk = std::io::read_fd(0, 8192)?;
        if chunk.len() == 0 {
            done = true;
        } else {
            out.push_str(&chunk);
        }
    }
    return Ok(out);
}
fn __ferra_buf_reader_stdin() -> BufReader {
    return BufReader { fd: 0, buf: String::from(""), pos: 0, eof: false };
}
fn __ferra_buf_reader_file(path: &str) -> Result<BufReader, String> {
    let fd = __ferra_io_open(path, 0);
    if fd < 0i64 {
        return Err(String::from("cannot open file"));
    }
    return Ok(BufReader { fd: fd as i32, buf: String::from(""), pos: 0, eof: false });
}
fn __ferra_buf_writer_stdout() -> BufWriter {
    return BufWriter { fd: 1, buf: String::from("") };
}
fn __ferra_buf_writer_stderr() -> BufWriter {
    return BufWriter { fd: 2, buf: String::from("") };
}
fn __ferra_buf_writer_file(path: &str) -> Result<BufWriter, String> {
    let fd = __ferra_io_open(path, 1);
    if fd < 0i64 {
        return Err(String::from("cannot open file"));
    }
    return Ok(BufWriter { fd: fd as i32, buf: String::from("") });
}
fn __ferra_buf_writer_append(path: &str) -> Result<BufWriter, String> {
    let fd = __ferra_io_open(path, 2);
    if fd < 0i64 {
        return Err(String::from("cannot open file"));
    }
    return Ok(BufWriter { fd: fd as i32, buf: String::from("") });
}
fn __ferra_buf_fill(r: &mut BufReader) -> Result<(), String> {
    if r.pos > 0 {
        r.buf = __ferra_io_substr(&r.buf.clone(), r.pos, r.buf.len());
        r.pos = 0;
    }
    let chunk = std::io::read_fd(r.fd, 8192)?;
    if chunk.len() == 0 {
        r.eof = true;
    } else {
        r.buf.push_str(&chunk);
    }
    return Ok(());
}
fn __ferra_buf_read_line(r: &mut BufReader) -> Result<String, String> {
    let mut done = false;
    let mut result = String::from("");
    while !done {
        let mut i = r.pos;
        let mut found = 0 - 1;
        while i < r.buf.len() {
            if r.buf[i] == 10 {
                found = i;
                i = r.buf.len();
            } else {
                i += 1;
            }
        }
        if found >= 0 {
            result = __ferra_io_substr(&r.buf.clone(), r.pos, found);
            r.pos = found + 1;
            done = true;
        } else if r.eof {
            result = __ferra_io_substr(&r.buf.clone(), r.pos, r.buf.len());
            r.pos = r.buf.len();
            done = true;
        } else {
            __ferra_buf_fill(&mut *r)?;
        }
    }
    return Ok(result);
}
fn __ferra_buf_read_bytes(r: &mut BufReader, n: i32) -> Result<String, String> {
    if n < 0 {
        return Err(String::from("invalid read size"));
    }
    let mut out = String::from("");
    let mut done = false;
    while !done && out.len() < n {
        let avail = r.buf.len() - r.pos;
        if avail > 0 {
            let want = n - out.len();
            let take = if avail < want { avail } else { want };
            out.push_str(&__ferra_io_substr(&r.buf.clone(), r.pos, r.pos + take));
            r.pos += take;
        } else if r.eof {
            done = true;
        } else {
            __ferra_buf_fill(&mut *r)?;
        }
    }
    return Ok(out);
}
fn __ferra_buf_flush(w: &mut BufWriter) -> Result<(), String> {
    if w.buf.len() > 0 {
        std::io::write_fd(w.fd, &w.buf)?;
        w.buf = String::from("");
    }
    return Ok(());
}
fn __ferra_buf_write(w: &mut BufWriter, s: &str) -> Result<(), String> {
    if w.buf.len() + s.len() > 8192 {
        __ferra_buf_flush(&mut *w)?;
    }
    if s.len() >= 8192 {
        return std::io::write_fd(w.fd, s);
    }
    w.buf.push_str(s);
    return Ok(());
}
fn __ferra_buf_write_line(w: &mut BufWriter, s: &str) -> Result<(), String> {
    __ferra_buf_write(&mut *w, s)?;
    return __ferra_buf_write(&mut *w, "\n");
}
"#;
