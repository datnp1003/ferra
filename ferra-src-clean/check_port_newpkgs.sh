#!/bin/sh
# check_port_newpkgs.sh — verify the NEW v4.2 package code (crypto
# SHA-384/RSA/P-384/P-521, TLS AES-GCM/secp256r1/RSA/P-384/P-521)
# builds and runs correctly under the Ferra-written compiler
# (port-stage3). The Rust e2e tests already cover these under the
# Rust compiler; this is the port-side gate (ROADMAP §0.1 port rule).
#
# Usage: sh check_port_newpkgs.sh [FERRA_BIN]
#   FERRA_BIN — Ferra-written compiler under test
#               (default ./ferra-src-clean/port-stage3)
# Requires: openssl, curl (for the TLS interop spot checks).
set -u
ROOT="${FERRA_ROOT:-$HOME/workspace/work/ferra-lang}"
S1="${1:-$ROOT/ferra-src-clean/port-stage3}"
WORK="${E2E_WORK:-/tmp/ferra-port-newpkgs}"
PASS=0
FAIL=0
ok() { PASS=$((PASS+1)); echo "MATCH $1"; }
bad() { FAIL=$((FAIL+1)); echo "FAIL $1"; }

[ -x "$S1" ] || { echo "FAIL ferra compiler missing: $S1"; exit 1; }
rm -rf "$WORK"
mkdir -p "$WORK"

# build_probe <fixture> <deps...> — copy the named packages + fixture
# into a probe dir, build with port-stage3, return the binary path.
# The probe binary is left in $WORK/<name>/target/probe.
build_probe() {
    _fixture=$1; _name=$2; shift 2
    _dir="$WORK/$_name"
    mkdir -p "$_dir/probe/src"
    for _dep in "$@"; do
        cp -r "$ROOT/packages/$_dep" "$_dir/$_dep"
    done
    _deps=""
    for _dep in "$@"; do
        _deps="$_deps$_dep = { path = \"../$_dep\" }\n"
    done
    printf '[package]\nname = "probe"\nversion = "0.1.0"\nedition = "1"\n\n[dependencies]\n%b' "$_deps" > "$_dir/probe/ferra.toml"
    cp "$ROOT/$_fixture" "$_dir/probe/src/main.fer"
    (cd "$_dir/probe" && "$S1" build >"$WORK/$_name.build.log" 2>&1)
    if [ $? -ne 0 ]; then
        echo "--- build log for $_name:"; cat "$WORK/$_name.build.log"
        return 1
    fi
    return 0
}

# Crypto fixtures: build + run, expect exit 0 and no FAIL lines.
for _f in crypto_basic crypto_p256 crypto_p384 crypto_rsa; do
    if build_probe "tests/$_f.fer" "$_f" crypto; then
        _out=$("$WORK/$_f/probe/target/probe" 2>&1)
        _code=$?
        # The fixture prints one line per check; error cases print
        # "err <message>" (e.g. "aes tamper err decryption failed")
        # and are expected — the pass criterion is exit 0 plus
        # every line ending in OK or starting an expected "err".
        _bad=$(echo "$_out" | grep -v " OK$\| err \|^random16 len 16$" | grep -v "^$" | head -3)
        if [ "$_code" -eq 0 ] && [ -z "$_bad" ]; then
            ok "$_f (port-stage3 build+run)"
            echo "  lines: $(echo "$_out" | wc -l), first: $(echo "$_out" | head -1)"
        else
            bad "$_f (port-stage3 run, code $_code)"
            echo "  unexpected: $_bad"
            echo "$_out" | head -10
        fi
    else
        bad "$_f (port-stage3 build)"
    fi
done

# TLS Ferra<->Ferra: build server + client probes with port-stage3,
# run server on a scratch port, run client against it.
if build_probe "tests/tls_server.fer" "tls-server" tls crypto dns; then
    if build_probe "tests/tls_client.fer" "tls-client" tls crypto dns; then
        _port=18560
        _srv="$WORK/tls-server/probe/target/probe"
        _cli="$WORK/tls-client/probe/target/probe"
        # The tls-server fixture takes (port, cert, key); tls-client
        # takes (port, host, ca, path). Serve the P-256 test cert.
        timeout 70 "$_srv" "$_port" "$ROOT/tests/tls-certs/server-cert.pem" "$ROOT/tests/tls-certs/server-key.pem" >"$WORK/tls-server.log" 2>&1 &
        _srvpid=$!
        sleep 1
        _out=$(timeout 60 "$_cli" "$_port" localhost "$ROOT/tests/tls-certs/ca-cert.pem" http 2>&1)
        _code=$?
        kill "$_srvpid" 2>/dev/null
        wait "$_srvpid" 2>/dev/null
        # The client in http mode prints "tls connected" and the
        # first response line ("status: HTTP/1.1 200 OK"); the
        # body ("hello from ferra tls") is not printed by the
        # fixture, so check the status line, not the body.
        if [ "$_code" -eq 0 ] && echo "$_out" | grep -q "tls connected" && echo "$_out" | grep -q "status: HTTP/1.1 200 OK"; then
            ok "tls ferra<->ferra (port-stage3)"
        else
            bad "tls ferra<->ferra (port-stage3, code $_code)"
            echo "$_out" | head -10
            echo "--- server log:"; cat "$WORK/tls-server.log" | head -10
        fi
        # P-384 / P-521 Ferra<->Ferra under port-stage3 (same
        # server/client binaries, different certs).
        _srv="$WORK/tls-server/probe/target/probe"
        _cli="$WORK/tls-client/probe/target/probe"
        for _curve in p384r1 p521r1; do
            _port=18561
            timeout 70 "$_srv" "$_port" "$ROOT/tests/tls-certs/$_curve-server-cert.pem" "$ROOT/tests/tls-certs/$_curve-server-key.pem" >"$WORK/tls-server-$_curve.log" 2>&1 &
            _srvpid=$!
            sleep 1
            _out=$(timeout 60 "$_cli" "$_port" localhost "$ROOT/tests/tls-certs/$_curve-ca-cert.pem" http 2>&1)
            _code=$?
            kill "$_srvpid" 2>/dev/null
            wait "$_srvpid" 2>/dev/null
            if [ "$_code" -eq 0 ] && echo "$_out" | grep -q "tls connected" && echo "$_out" | grep -q "status: HTTP/1.1 200 OK"; then
                ok "tls ferra<->ferra $_curve (port-stage3)"
            else
                bad "tls ferra<->ferra $_curve (port-stage3, code $_code)"
                echo "$_out" | head -10
            fi
            # Ferra server + curl, P-384/P-521 cert.
            timeout 70 "$_srv" "$_port" "$ROOT/tests/tls-certs/$_curve-server-cert.pem" "$ROOT/tests/tls-certs/$_curve-server-key.pem" >"$WORK/tls-server-$_curve-curl.log" 2>&1 &
            _srvpid=$!
            sleep 1
            _cout=$(curl -sk --cacert "$ROOT/tests/tls-certs/$_curve-ca-cert.pem" "https://localhost:$_port/" 2>&1)
            _ccode=$?
            kill "$_srvpid" 2>/dev/null
            wait "$_srvpid" 2>/dev/null
            if [ "$_ccode" -eq 0 ] && echo "$_cout" | grep -q "hello from ferra tls"; then
                ok "tls server $_curve answers curl (port-stage3)"
            else
                bad "tls server $_curve answers curl (port-stage3, code $_ccode)"
                echo "$_cout" | head -5
            fi
        done
    else
        bad "tls-client (port-stage3 build)"
    fi
else
    bad "tls-server (port-stage3 build)"
fi

echo "NEWPKGS: $PASS passed, $FAIL failed"
if [ "$FAIL" -gt 0 ]; then exit 1; fi
exit 0
