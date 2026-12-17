#!/bin/sh
# Generate the TEST-ONLY long-chain fixtures. Self-signed test
# material only; never use outside the test suite.
# Chain: leaf <- chain CA 1 <- chain CA 2 <- chain CA 3 <- chain root
# Presented chain file has 5 certs (leaf..root), trust anchor is root.
# Usage: generate-chain-certs.sh <output-dir>
set -eu
out="$1"; work="$(mktemp -d)"; trap 'rm -rf "$work"' EXIT
ec() { openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$work/$1-key.pem" 2>/dev/null; }
csr() { openssl req -new -key "$work/$1-key.pem" -subj "/CN=$2" -out "$work/$1.csr" 2>/dev/null; }
ca_ext() { printf 'basicConstraints=critical,CA:TRUE,pathlen:%s\nkeyUsage=critical,keyCertSign,cRLSign\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid:always\n' "$1" > "$work/ca$1.cnf"; }
ec root; ec ca3; ec ca2; ec ca1; ec leaf; ec other
csr root "Ferra Test Chain Root"; csr ca3 "Ferra Test Chain CA 3"; csr ca2 "Ferra Test Chain CA 2"; csr ca1 "Ferra Test Chain CA 1"; csr leaf "localhost"; csr other "Ferra Test Other CA"
ca_ext 3; openssl x509 -req -in "$work/root.csr" -signkey "$work/root-key.pem" -days 3650 -sha256 -extfile "$work/ca3.cnf" -out "$out/chain-root-cert.pem" 2>/dev/null
ca_ext 2; openssl x509 -req -in "$work/ca3.csr" -CA "$out/chain-root-cert.pem" -CAkey "$work/root-key.pem" -set_serial 1001 -days 3650 -sha256 -extfile "$work/ca2.cnf" -out "$out/chain-ca3-cert.pem" 2>/dev/null
ca_ext 1; openssl x509 -req -in "$work/ca2.csr" -CA "$out/chain-ca3-cert.pem" -CAkey "$work/ca3-key.pem" -set_serial 1001 -days 3650 -sha256 -extfile "$work/ca1.cnf" -out "$out/chain-ca2-cert.pem" 2>/dev/null
ca_ext 0; openssl x509 -req -in "$work/ca1.csr" -CA "$out/chain-ca2-cert.pem" -CAkey "$work/ca2-key.pem" -set_serial 1001 -days 3650 -sha256 -extfile "$work/ca0.cnf" -out "$out/chain-ca1-cert.pem" 2>/dev/null
printf 'basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,DNS:example.com,IP:127.0.0.1\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid:always\n' > "$work/leaf.cnf"
openssl x509 -req -in "$work/leaf.csr" -CA "$out/chain-ca1-cert.pem" -CAkey "$work/ca1-key.pem" -set_serial 1001 -days 3650 -sha256 -extfile "$work/leaf.cnf" -out "$work/leaf-cert.pem" 2>/dev/null
cat "$work/leaf-cert.pem" "$out/chain-ca1-cert.pem" "$out/chain-ca2-cert.pem" "$out/chain-ca3-cert.pem" "$out/chain-root-cert.pem" > "$out/chain-server-chain.pem"
# Cross-signed root: same subject and key as the root, but
# issued by an unrelated CA that is not a trust anchor
# (the example.com shape). The presented chain ends with
# this cert; validation must terminate because subject+key
# match the self-signed root in the trust store.
ca_ext 3; openssl x509 -req -in "$work/other.csr" -signkey "$work/other-key.pem" -days 3650 -sha256 -extfile "$work/ca3.cnf" -out "$out/chain-other-ca-cert.pem" 2>/dev/null
openssl x509 -req -in "$work/root.csr" -CA "$out/chain-other-ca-cert.pem" -CAkey "$work/other-key.pem" -set_serial 1002 -days 3650 -sha256 -extfile "$work/ca3.cnf" -out "$out/chain-cross-root-cert.pem" 2>/dev/null
cat "$work/leaf-cert.pem" "$out/chain-ca1-cert.pem" "$out/chain-ca2-cert.pem" "$out/chain-ca3-cert.pem" "$out/chain-cross-root-cert.pem" > "$out/chain-cross-server-chain.pem"
cp "$work/leaf-key.pem" "$out/chain-server-key.pem"
# Expired leaf (same key/issuer/SAN, validity in the past) via openssl ca.
mkdir -p "$work/ca/newcerts"; : > "$work/ca/index.txt"; echo 1000 > "$work/ca/serial"
cat > "$work/ca.cnf" <<EOF
[ca]
default_ca=CA_default
[CA_default]
dir=$work/ca
database=\$dir/index.txt
new_certs_dir=\$dir/newcerts
serial=\$dir/serial
certificate=$out/chain-ca1-cert.pem
private_key=$work/ca1-key.pem
default_md=sha256
policy=policy_any
copy_extensions=copy
[policy_any]
commonName=supplied
[req_ext]
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,DNS:example.com,IP:127.0.0.1
EOF
openssl req -new -key "$work/leaf-key.pem" -subj "/CN=localhost" -addext "subjectAltName=DNS:localhost,DNS:example.com,IP:127.0.0.1" -out "$work/expired.csr" 2>/dev/null
openssl ca -batch -config "$work/ca.cnf" -in "$work/expired.csr" -startdate 20200101000000Z -enddate 20210101000000Z -extensions req_ext -out "$work/expired-cert.pem" 2>/dev/null
awk '/BEGIN CERTIFICATE/,/END CERTIFICATE/' "$work/expired-cert.pem" > "$work/expired-pem.pem"
cat "$work/expired-pem.pem" "$out/chain-ca1-cert.pem" "$out/chain-ca2-cert.pem" "$out/chain-ca3-cert.pem" "$out/chain-root-cert.pem" > "$out/chain-expired-server-chain.pem"
# CA private keys are deliberately NOT copied out (not needed by tests).
