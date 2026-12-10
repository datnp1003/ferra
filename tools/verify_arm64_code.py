#!/usr/bin/env python3
"""Disassemble ARM64 code files emitted by the phase-3 emitter
(`src/arm64_emit.rs`, written to target/arm64_<name>.bin by its
unit tests) and fail on any undecodable word or any branch target
outside the code range.

Usage:
    PYTHONPATH=$HOME/.local/lib/python3.12/site-packages \
        python3 tools/verify_arm64_code.py target/arm64_*.bin

Branch targets may land in the provisional stub window that follows
the code: 21 stubs x 12 bytes = 252 bytes past the end of the code.
ADRP/ADR targets are data references and are not checked (the
provisional rodata layout is re-resolved by phase 4).
"""

import sys

STUB_BYTES = 21 * 12  # MAC_IMPORTS.len() * MAC64_STUB_SIZE

BRANCH_MNEMONICS = {
    "b",
    "bl",
    "cbz",
    "cbnz",
    "tbz",
    "tbnz",
}
# b.cond mnemonics: b.eq, b.ne, b.hs, ... — capstone reports them as
# "b.eq" etc., so any mnemonic starting with "b." is a branch too.


def check(path):
    from capstone import Cs, CS_ARCH_ARM64, CS_MODE_LITTLE_ENDIAN
    from capstone.arm64 import ARM64_OP_IMM

    with open(path, "rb") as f:
        data = f.read()
    if len(data) % 4 != 0:
        return f"{path}: code length {len(data)} is not a whole number of words"
    if len(data) == 0:
        return f"{path}: empty code"

    md = Cs(CS_ARCH_ARM64, CS_MODE_LITTLE_ENDIAN)
    md.detail = True
    # Provisional layout: code, then the stubs at the next 16-byte
    # boundary, 21 stubs x 12 bytes. Branch targets may land on a
    # stub start, i.e. anywhere in [0, stubs_end).
    stubs_start = (len(data) + 15) & ~15
    stubs_end = stubs_start + STUB_BYTES
    seen = set()
    n_insn = 0
    for insn in md.disasm(data, 0):
        n_insn += 1
        seen.add(insn.address)
        base = insn.mnemonic.split(".")[0]
        if insn.mnemonic.startswith("b.") or base in BRANCH_MNEMONICS:
            for op in insn.operands:
                if op.type == ARM64_OP_IMM:
                    target = op.imm
                    if not 0 <= target < stubs_end:
                        return (
                            f"{path}: {insn.mnemonic} at 0x{insn.address:x} "
                            f"targets 0x{target:x}, outside "
                            f"[0, {stubs_end})"
                        )
    # Every 4-byte word must decode to exactly one instruction:
    # capstone silently skips undecodable bytes, so a gap in the
    # address coverage means a bad word.
    expected = set(range(0, len(data), 4))
    missing = sorted(expected - seen)
    if missing:
        return f"{path}: {len(missing)} undecodable word(s), first at 0x{missing[0]:x}"
    if n_insn != len(data) // 4:
        return f"{path}: decoded {n_insn} instructions for {len(data) // 4} words"
    print(f"{path}: OK ({n_insn} words, 0 undecodable, 0 bad branch targets)")
    return None


def main(argv):
    if len(argv) < 2:
        print(__doc__)
        return 2
    errors = []
    for path in argv[1:]:
        err = check(path)
        if err:
            errors.append(err)
            print(err)
    if errors:
        print(f"FAIL: {len(errors)} file(s) failed")
        return 1
    print(f"PASS: {len(argv) - 1} file(s)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
