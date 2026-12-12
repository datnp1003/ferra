# pg — PostgreSQL wire-protocol client in pure Ferra

Version 0.1.0. A PostgreSQL frontend/backend protocol (3.0) client
written entirely in Ferra on top of `std::net::TcpStream`, with the
sibling pure-Ferra packages `crypto` (SHA-256, HMAC-SHA-256, base64,
random bytes) and `dns` (hostname resolution) as path dependencies.
MD5 is implemented in this package because `crypto` has no MD5.

## What is supported

- **Startup**: protocol 3.0 `StartupMessage` with `user`, `database`
  (omitted when empty, so the server defaults it to the user name),
  `application_name` (default `ferra-pg`), and
  `client_encoding=UTF8`. `ParameterStatus` values are kept
  (`pg::server_param`), as are the backend pid/key (for
  `pg::send_cancel`) and the `ReadyForQuery` transaction status
  (`I` / `T` / `E`).
- **Authentication**, exactly:
  - trust / `AuthenticationOk`,
  - cleartext password,
  - MD5 password (`md5(md5(password + user) + salt)`),
  - SCRAM-SHA-256 (RFC 5802/7677) **without channel binding**: the
    gs2 header is `n,,`, an empty `n=` user name is sent
    (PostgreSQL ignores it, as with libpq), the client nonce is 18
    random bytes from `crypto::random_bytes`, the server nonce must
    extend the client nonce, iteration counts above 1,000,000 are
    rejected, and the server-final signature is verified.
  - Not supported: SCRAM-SHA-256-PLUS (needs TLS channel binding;
    this client has no TLS), GSSAPI, SSPI, SCM credentials, and any
    other SASL mechanism. An unsupported method is an error naming
    the method.
  - SASLprep password normalisation is **not** implemented: the
    password is used as its raw UTF-8 bytes. That is identical to
    SASLprep for ordinary ASCII passwords; a password whose
    SASLprep form differs from its raw bytes (some non-ASCII
    characters) may fail SCRAM authentication.
- **Simple query** (`pg::query`): one `Query` message, text-format
  results. Multiple statements are allowed by the protocol; only
  the last result set and command tag are kept.
- **Extended protocol** (`pg::query_params`):
  Parse/Bind/Describe(portal)/Execute/Sync on the unnamed
  statement/portal, parameters `$1, $2, ...` in text format with
  explicit type OIDs (`params_push_int` → int8, `params_push_float`
  → float8, `params_push_bool` → bool, `params_push_text` → text,
  `params_push_null`, and `params_push_text_typed` for a
  caller-chosen OID, 0 = server infers). One statement only, as the
  server requires for Parse. No prepared-statement reuse.
- **Typed row decoding**: columns keep their type OIDs
  (`pg::col_type_oid`, `pg::type_name`); cells are decoded by OID
  into int (int2/int4/int8/oid), float (float4/float8/numeric),
  bool, text (everything else, including uuid/date/timestamp/json/
  bytea as their text representation), or null. The raw text is
  always kept (`pg::get_text`, `pg::is_null`); `pg::get_int` /
  `get_float` / `get_bool` return `Err` for null or out-of-range
  cells and also parse text cells on demand. Float parsing handles
  `Infinity` / `-Infinity` / `NaN`; values with more than about 15
  significant digits may differ from the server's binary value by a
  few ulp (the raw text is exact).
- **Server errors**: `ErrorResponse` fields are preserved in
  `PgError` (severity, SQLSTATE code, message, detail, hint,
  position, schema/table/column/constraint, file/line/routine, plus
  every raw field in `field_codes`/`field_values`). After a query
  error the connection is drained to `ReadyForQuery` and stays
  usable. Notices and notifications are consumed; the last one is
  kept in `client.last_notice` (no LISTEN/NOTIFY delivery API).
- **Cancel**: `pg::send_cancel(host, port, backend_pid, backend_key)`
  sends a `CancelRequest` on a fresh connection.
- Hosts may be IPv4/IPv6 literals, `localhost`, or names resolved
  through `packages/dns` (`/etc/hosts`, then DNS). Read/write
  timeouts come from `cfg.timeout_ms` (0 = blocking). One backend
  message is capped at 256 MiB.

Not supported: TLS, binary-format parameters or results, COPY,
pipelining, connection pooling, and `COPY`-style streaming. Results
are buffered whole in memory.

## Usage

Connecting is three steps — resolve, connect, startup — because
`TcpStream` and structs cannot be `Result` payloads in Ferra
codegen (the same shape as `packages/tls`). `ResultSet` and
`PgError` are out-parameters for the same reason.

```ferra
let mut cfg = pg::new_config("127.0.0.1", 5432, "alice", "secret", "app");
cfg.timeout_ms = 10000;
let addrs = pg::resolve_addresses(&cfg)?;
let addr = addrs[0].clone();
let stream = std::net::TcpStream::connect(&addr)?;
let mut client = pg::new_client(stream);
let mut err = pg::empty_error();
pg::startup(&mut client, &cfg, &mut err)?;

let mut params = pg::new_params();
pg::params_push_int(&mut params, 42i64);
let mut result = pg::empty_result();
pg::query_params(
    &mut client,
    "select $1::int8 + 1 as n, 'hello' as greeting",
    &params,
    &mut result,
    &mut err,
)?;
println!("{} {}", pg::get_text(&result, 0, 0), pg::get_text(&result, 0, 1));
pg::close(&mut client);
```

(In `fn main`, which cannot use `?`, match on the `Result`s instead;
see `examples/demo/src/main.fer`.)

The message builders (`build_startup`, `build_simple_query`,
`build_parse`, `build_bind`, ...) and backend parsers
(`parse_row_description`, `parse_data_row`, `parse_error_body`) are
public so the exact wire bytes can be inspected and fixture-tested
without a server.

## Demo

`examples/demo` is a separate small package depending on `pg` by
path (`../..`):

```console
$ ferra build            # in examples/demo
$ ./target/pg-demo       # offline: prints protocol message sizes
                         # and an MD5 auth response; no server needed
$ ./target/pg-demo 127.0.0.1 5432 alice secret app
                         # live: connects and runs an extended-
                         # protocol query with $1 = 42
```

## Verification status

There is **no real PostgreSQL server on the development host** (no
`postgres`/`psql`/`docker` on PATH, no `/usr/lib/postgresql`), so
this package has **not** been verified against a live PostgreSQL.
What has been verified, with Ferra 4.5.0:

- `ferra test` in this package: 19 fixture tests covering exact
  frontend message bytes (startup, simple query, Parse/Bind/
  Describe/Execute/Sync, password/SASL messages, cancel/terminate),
  hand-built backend bodies (RowDescription, DataRow with typed and
  null cells, ErrorResponse fields, truncated bodies), MD5 against
  published digests, the MD5 password response against an
  independently computed value, and SCRAM-SHA-256 against the
  RFC 7677 example (client proof and server signature).
- The demo, plus a throwaway test program, run over real TCP
  sockets against a small mock PostgreSQL server written for
  development (not shipped): trust, cleartext, MD5, and
  SCRAM-SHA-256 authentication (the mock verifies the password /
  MD5 response / SCRAM proof and the client verifies the server
  signature), extended-protocol and simple queries, and a server
  error followed by a successful query on the same connection.

Still unverified until run against a real server: authentication
against PostgreSQL's own SCRAM verifier (including non-ASCII
passwords), server parameter/error behaviour in the wild, and
anything depending on a specific PostgreSQL version. The first
live check should be the demo command above against a local
PostgreSQL with `password_encryption = scram-sha-256` (the modern
default), then with `md5`.
