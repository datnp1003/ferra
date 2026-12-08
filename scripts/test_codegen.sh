#!/bin/sh
# Phase 3 codegen smoke test: build the Ferra test programs and diff
# their output against the expected results.
# Usage: sh scripts/test_codegen.sh  (run from the repo root)
set -e
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

cargo build --quiet
FERRA=./target/debug/ferra

echo "== check =="
$FERRA check examples/hello.fer
$FERRA check tests/fib.fer
$FERRA check tests/fizzbuzz.fer

echo "== hello =="
$FERRA build examples/hello.fer --output /tmp/ferra-test-hello
/tmp/ferra-test-hello > /tmp/ferra-test-hello.out
printf 'hello, ferra\n' > /tmp/ferra-test-hello.expected
diff /tmp/ferra-test-hello.out /tmp/ferra-test-hello.expected && echo "hello: ok"

echo "== fib(10) =="
$FERRA build tests/fib.fer --output /tmp/ferra-test-fib
/tmp/ferra-test-fib > /tmp/ferra-test-fib.out
printf '55\n' > /tmp/ferra-test-fib.expected
diff /tmp/ferra-test-fib.out /tmp/ferra-test-fib.expected && echo "fib(10) = 55: ok"

echo "== fizzbuzz =="
$FERRA build tests/fizzbuzz.fer --output /tmp/ferra-test-fizzbuzz
/tmp/ferra-test-fizzbuzz > /tmp/ferra-test-fizzbuzz.out
seq 1 100 | awk '{ if ($1 % 15 == 0) print "FizzBuzz"; else if ($1 % 3 == 0) print "Fizz"; else if ($1 % 5 == 0) print "Buzz"; else print $1 }' > /tmp/ferra-test-fizzbuzz.expected
diff /tmp/ferra-test-fizzbuzz.out /tmp/ferra-test-fizzbuzz.expected && echo "fizzbuzz 1..100: ok"

echo "== file type =="
file /tmp/ferra-test-fib | grep -q "ELF 64-bit LSB executable, x86-64" && echo "ELF 64-bit x86-64: ok"

echo "all codegen smoke tests passed"
