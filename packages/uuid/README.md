# uuid

UUID v4 (random, from `/dev/urandom`) and v7 (time-ordered, `std::time::unix_now_millis`), plus `parse`/`format_bytes`. `new_v4()`/`new_v7()` need Linux/macOS x86-64 (`std::io`/`std::time`); the pure functions work everywhere.
