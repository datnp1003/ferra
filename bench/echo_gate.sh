#!/bin/bash
# Ferra v4.0 §9.5 gate: async echo server vs threaded echo server.
# Both servers bind a loopback port, echo each chunk back, and exit
# after N=16 connections. This harness drives both with the same
# workload (the same client: K=16 connections, M=100 messages of
# 64 bytes each) on this machine and reports both wall times.
# Gate: async must not be slower than threaded.
# Usage: bench/echo_gate.sh [ferra-binary]
#   (default: ./target/debug/ferra; pass ./target/release/ferra
#   for the release-gate numbers)
set -u
cd "$(dirname "$0")/.."
FERRA="${1:-./target/debug/ferra}"
K="${K:-16}"
M="${M:-100}"

run_one() {
    # $1 = name, $2 = .fer source, $3 = port, $4 = output binary
    local name="$1" src="$2" port="$3" bin="$4"
    "$FERRA" build "$src" --output "$bin" >/dev/null 2>&1 || {
        echo "$name: BUILD FAILED"; return 1
    }
    "$bin" > "/tmp/echo_${name}.log" 2>&1 &
    local pid=$!
    # Wait for the server to bind (poll the port).
    local i=0
    while ! python3 -c "import socket; s=socket.socket(); s.settimeout(0.2); s.connect(('127.0.0.1', $port)); s.close()" 2>/dev/null; do
        i=$((i + 1))
        if [ "$i" -gt 50 ]; then
            echo "$name: did not bind (log: $(cat /tmp/echo_${name}.log))"
            kill "$pid" 2>/dev/null
            return 1
        fi
        sleep 0.1
    done
    # Note: the readiness probe above opens one connection, which
    # the server counts as one of its N=16. The client below opens
    # K=16 more, so the server would see 17 — it exits after 16
    # and the last client connection would be refused. To keep the
    # count exact, the probe connection is the FIRST of the 16:
    # run the client with K-1 here and add the probe as connection 1.
    # Simpler and exact: the probe already consumed one accept, so
    # drive K-1 client connections and count the probe as one.
    local out
    out=$(python3 bench/echo_client.py "$port" $((K - 1)) "$M")
    local client_rc=$?
    wait "$pid"
    local server_rc=$?
    echo "$name: client=$out (rc=$client_rc) server_rc=$server_rc log=$(tail -1 /tmp/echo_${name}.log)"
    [ "$client_rc" -eq 0 ] && [ "$server_rc" -eq 0 ]
}

run_one threaded examples/threaded_echo_server.fer 18101 /tmp/v40smoke/threaded_echo
run_one async examples/async_echo_server.fer 18102 /tmp/v40smoke/async_echo
