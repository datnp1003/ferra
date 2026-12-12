# redis

RESP client: `encode_command`, `parse_reply` (simple/error/integer/bulk/null/array), `command(addr, args)` over `std::net`. No real Redis was available on the build host; tests use RESP fixtures (mock replies), not a live server. Nested arrays and pub/sub are not supported; one reply per `command` call (64 KiB read).
