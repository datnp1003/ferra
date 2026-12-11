#!/usr/bin/env python3
"""ML-KEM-768 / ML-DSA-65 interop check (docs/design/V4.4.md §8).

Drives the Ferra probe in tools/pqc-interop/ against the
independent `pqcrypto` package (compiled PQClean
implementations; test oracle only, not a Ferra dependency).

    pip install pqcrypto   # oracle, outside the repo
    python3 tools/pqc_interop.py [--ferra PATH]

Both directions are checked:
  Ferra encapsulate -> reference decapsulate
  reference encapsulate -> Ferra decapsulate
  Ferra sign -> reference verify
  reference sign -> Ferra verify
Note: pqcrypto's ML-DSA sign/verify is the FIPS 204 external
interface with empty context, so Ferra is driven with ctx="".
Exits non-zero on any mismatch.
"""
import argparse
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PROBE_DIR = ROOT / "tools" / "pqc-interop"


def run_probe(ferra: str, *args: str) -> list[str]:
    out = subprocess.run(
        [str(PROBE_DIR / "target" / "pqc_interop"), *args],
        capture_output=True, text=True, check=True,
    ).stdout.strip().splitlines()
    for line in out:
        if line.startswith("error:"):
            raise SystemExit(f"probe error: {line}")
    return out


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--ferra", default=str(ROOT / "target" / "release" / "ferra"))
    args = ap.parse_args()

    try:
        from pqcrypto.kem import ml_kem_768
        from pqcrypto.sign import ml_dsa_65
        import pqcrypto
    except ImportError:
        print("pqcrypto not installed (pip install pqcrypto)", file=sys.stderr)
        return 2
    print(f"oracle: pqcrypto {getattr(pqcrypto, '__version__', 'unknown')} "
          f"(PQClean ML-KEM-768 / ML-DSA-65)")

    subprocess.run([args.ferra, "build"], cwd=PROBE_DIR, check=True,
                   capture_output=True, text=True)
    print(f"probe built with {args.ferra}")

    # KEM direction 1: Ferra keygen + encapsulate, reference decapsulate.
    ek_hex, dk_hex = run_probe(args.ferra, "kem-keygen")
    k_hex, c_hex = run_probe(args.ferra, "kem-encaps", ek_hex)
    k_ref = ml_kem_768.decaps(bytes.fromhex(dk_hex), bytes.fromhex(c_hex))
    ok1 = k_ref.hex() == k_hex
    print(f"kem ferra-encaps -> ref-decaps: {'OK' if ok1 else 'MISMATCH'}")

    # KEM direction 2: reference keygen + encapsulate, Ferra decapsulate.
    pk_ref, sk_ref = ml_kem_768.keygen()
    c_ref, k_ref2 = ml_kem_768.encaps(pk_ref)
    (k_ferra,) = run_probe(args.ferra, "kem-decaps", sk_ref.hex(), c_ref.hex())
    ok2 = k_ferra == k_ref2.hex()
    print(f"kem ref-encaps -> ferra-decaps: {'OK' if ok2 else 'MISMATCH'}")

    msg = b"Ferra v4.4 interop"
    # DSA direction 1: Ferra keygen + sign (ctx empty), reference verify.
    pk_hex, sk_hex = run_probe(args.ferra, "dsa-keygen")
    (sig_hex,) = run_probe(args.ferra, "dsa-sign", sk_hex, msg.hex(), "")
    try:
        ml_dsa_65.verify(bytes.fromhex(pk_hex), msg, bytes.fromhex(sig_hex))
        ok3 = True
    except Exception:
        ok3 = False
    print(f"dsa ferra-sign -> ref-verify: {'OK' if ok3 else 'MISMATCH'}")

    # DSA direction 2: reference keygen + sign, Ferra verify.
    pk2, sk2 = ml_dsa_65.keygen()
    sig2 = ml_dsa_65.sign(sk2, msg)
    (verdict,) = run_probe(args.ferra, "dsa-verify", pk2.hex(), msg.hex(), "", sig2.hex())
    ok4 = verdict == "true"
    print(f"dsa ref-sign -> ferra-verify: {'OK' if ok4 else 'MISMATCH'}")

    if ok1 and ok2 and ok3 and ok4:
        print("interop: all 4 directions OK")
        return 0
    print("interop: FAILURES above", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
