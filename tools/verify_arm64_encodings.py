#!/usr/bin/env python3
"""Verify the AArch64 encoder words from WINDOWS-MACOS.md §2.6.3 with capstone.

Disassembles every doc example word (plus the §2.6.6 stub-helper words
and a few encoder-produced words) and checks the mnemonic and operands
match the doc. Capstone prints immediates in hex (e.g. `#0x2a` for 42),
so immediates are compared numerically, not by string.

Run: PYTHONPATH=$HOME/.local/lib/python3.12/site-packages python3 \
         tools/verify_arm64_encodings.py
Exit status is 0 only if every case matches.
"""

import re
import sys

from capstone import Cs, CS_ARCH_ARM64, CS_MODE_LITTLE_ENDIAN
import capstone

# (word, expected disassembly as capstone renders it; immediates may be
# written in decimal — they are compared numerically.)
CASES = [
    # Data-processing, immediate (§2.6.3).
    (0x9100A820, "add x0, x1, #42"),
    (0xD100A820, "sub x0, x1, #42"),
    (0xB1000420, "adds x0, x1, #1"),
    (0xF100A83F, "cmp x1, #42"),
    (0xD2A24680, "mov x0, #0x12340000"),  # movz alias
    (0xF2A24680, "movk x0, #0x1234, lsl #16"),
    (0x92800000, "mov x0, #-1"),  # movn alias
    (0x92401C20, "and x0, x1, #0xff"),
    (0xB2400420, "orr x0, x1, #3"),
    (0xD2400420, "eor x0, x1, #3"),
    (0xF2401C3F, "tst x1, #0xff"),
    # Data-processing, register.
    (0x8B020020, "add x0, x1, x2"),
    (0x8B020C20, "add x0, x1, x2, lsl #3"),
    (0xCB020020, "sub x0, x1, x2"),
    (0xEB02003F, "cmp x1, x2"),
    (0xAB01001F, "cmn x0, x1"),
    (0xCB0103E0, "neg x0, x1"),
    (0x8A020020, "and x0, x1, x2"),
    (0xAA020020, "orr x0, x1, x2"),
    (0xCA020020, "eor x0, x1, x2"),
    (0xEA01001F, "tst x0, x1"),
    (0xAA0103E0, "mov x0, x1"),
    (0x9A820020, "csel x0, x1, x2, eq"),
    (0x9A820420, "csinc x0, x1, x2, eq"),
    (0xDA820020, "csinv x0, x1, x2, eq"),
    (0xDA820420, "csneg x0, x1, x2, eq"),
    (0x9B020C20, "madd x0, x1, x2, x3"),
    (0x9B028C20, "msub x0, x1, x2, x3"),
    (0x9B027C20, "mul x0, x1, x2"),
    (0x9AC20C20, "sdiv x0, x1, x2"),
    (0x9AC20820, "udiv x0, x1, x2"),
    (0x9AC22020, "lsl x0, x1, x2"),
    (0x9AC22420, "lsr x0, x1, x2"),
    (0x9AC22820, "asr x0, x1, x2"),
    (0x93407C20, "sxtw x0, w1"),
    (0xD37DF020, "lsl x0, x1, #3"),
    (0xD343FC20, "lsr x0, x1, #3"),
    (0x9343FC20, "asr x0, x1, #3"),
    # Loads and stores.
    (0xF9400820, "ldr x0, [x1, #16]"),
    (0xF9000820, "str x0, [x1, #16]"),
    (0xB9400420, "ldr w0, [x1, #4]"),
    (0xB9000420, "str w0, [x1, #4]"),
    (0x39400020, "ldrb w0, [x1]"),
    (0x39000020, "strb w0, [x1]"),
    (0x79400020, "ldrh w0, [x1]"),
    (0x79000020, "strh w0, [x1]"),
    (0xB9800420, "ldrsw x0, [x1, #4]"),
    (0xF8410FE0, "ldr x0, [sp, #16]!"),
    (0xF81F0FE0, "str x0, [sp, #-16]!"),
    (0xF84107E0, "ldr x0, [sp], #16"),
    (0xF80107E0, "str x0, [sp], #16"),
    (0xF8408020, "ldur x0, [x1, #8]"),
    (0xF81F8020, "stur x0, [x1, #-8]"),
    (0xF8410BE0, "ldtr x0, [sp, #16]"),
    (0xA9410440, "ldp x0, x1, [x2, #16]"),
    (0xA90107E0, "stp x0, x1, [sp, #16]"),
    (0xA9BF07E0, "stp x0, x1, [sp, #-16]!"),
    (0xA8C17BFD, "ldp x29, x30, [sp], #16"),
    (0xA9BF7BFD, "stp x29, x30, [sp, #-16]!"),
    (0xA9BF47F0, "stp x16, x17, [sp, #-16]!"),
    (0x18000050, "ldr w16, #8"),
    # Branches, calls, returns.
    (0x10000800, "adr x0, #0x100"),
    (0xB0000000, "adrp x0, #0x1000"),
    (0x14000000, "b #0"),
    (0x94000000, "bl #0"),
    (0x14000040, "b #0x100"),
    (0x54000200, "b.eq #0x40"),
    (0x54000201, "b.ne #0x40"),
    (0x5400020A, "b.ge #0x40"),
    (0x5400020B, "b.lt #0x40"),
    (0xB4000200, "cbz x0, #0x40"),
    (0xB5000200, "cbnz x0, #0x40"),
    (0x36280200, "tbz w0, #5, #0x40"),
    (0x37280200, "tbnz w0, #5, #0x40"),
    (0xB6180101, "tbz x1, #35, #0x20"),
    (0xD65F03C0, "ret"),
    (0xD65F0200, "ret x16"),
    (0xD61F0200, "br x16"),
    (0xD63F0200, "blr x16"),
    (0xD503201F, "nop"),
    # Floating-point.
    (0x1E220020, "scvtf s0, w1"),
    (0x9E620020, "scvtf d0, x1"),
    (0x1E230020, "ucvtf s0, w1"),
    (0x1E380020, "fcvtzs w0, s1"),
    (0x9E780020, "fcvtzs x0, d1"),
    (0x1E390020, "fcvtzu w0, s1"),
    (0x1E300020, "fcvtms w0, s1"),
    (0x1E222820, "fadd s0, s1, s2"),
    (0x1E223820, "fsub s0, s1, s2"),
    (0x1E220820, "fmul s0, s1, s2"),
    (0x1E221820, "fdiv s0, s1, s2"),
    (0x1E622820, "fadd d0, d1, d2"),
    (0x1E224820, "fmax s0, s1, s2"),
    (0x1E225820, "fmin s0, s1, s2"),
    (0x1F420C20, "fmadd d0, d1, d2, d3"),
    (0x1F428C20, "fmsub d0, d1, d2, d3"),
    (0x1E222020, "fcmp s1, s2"),
    (0x1E622020, "fcmp d1, d2"),
    (0x1E22C020, "fcvt d0, s1"),
    (0x1E624020, "fcvt s0, d1"),
    (0x1E204020, "fmov s0, s1"),
    (0x1E604020, "fmov d0, d1"),
    (0x1E20C020, "fabs s0, s1"),
    (0x1E214020, "fneg s0, s1"),
    (0x1E21C020, "fsqrt s0, s1"),
    (0x1E61C020, "fsqrt d0, d1"),
    (0x1E244020, "frintn s0, s1"),
    (0x1E24C020, "frintp s0, s1"),
    (0x1E254020, "frintm s0, s1"),
    (0x1E25C020, "frintz s0, s1"),
    (0x1E270020, "fmov s0, w1"),
    (0x1E260020, "fmov w0, s1"),
    (0x9E670020, "fmov d0, x1"),
    (0x9E660020, "fmov x0, d1"),
    (0x1E2E1000, "fmov s0, #1.0"),
    (0x1E6E1000, "fmov d0, #1.0"),
    # Stub-helper words (§2.6.6).
    (0x90000010, "adrp x16, #0"),
    (0xF9400210, "ldr x16, [x16]"),
    (0x90000011, "adrp x17, #0"),
    (0x91000231, "add x17, x17, #0"),
    # Encoder-produced words (not in the doc table).
    (0x927C0C20, "and x0, x1, #0xf0"),  # rotated logical-imm run
    (0x12001C20, "and w0, w1, #0xff"),  # 32-bit logical immediate
    (0x531D7020, "lsl w0, w1, #3"),  # 32-bit immediate shift
    (0xD29BDE00, "mov x0, #0xdef0"),  # mov_imm64 first word
    (0xF2B35780, "movk x0, #0x9abc, lsl #16"),  # mov_imm64 second word
    # Load/store exclusive + yield (the allocator lock, §2.6.12).
    (0xC85FFD2B, "ldaxr x11, [x9]"),
    (0xC80C7D2A, "stxr w12, x10, [x9]"),
    (0xC89FFD3F, "stlr xzr, [x9]"),
    (0xD503203F, "yield"),
]

_HEX = re.compile(r"#?-?0x[0-9a-fA-F]+")
_FLOAT = re.compile(r"#-?\d+\.\d+")


def _num(m):
    s = m.group(0)
    neg = s.startswith("#-") or s.startswith("-")
    v = int(s.lstrip("#-"), 16)
    return "#" + str(-v if neg else v)


def normalize(text):
    """Rewrite every immediate numerically so `#0x2a` == `#42`,
    `#1.00000000` == `#1.0`, `#-0x10` == `#-16`."""
    text = _HEX.sub(_num, text)

    def _flt(m):
        return "#" + repr(float(m.group(0)[1:]))

    return _FLOAT.sub(_flt, text)


def main():
    md = Cs(CS_ARCH_ARM64, CS_MODE_LITTLE_ENDIAN)
    print(f"capstone {capstone.__version__}, {len(CASES)} cases")
    failures = 0
    for word, expected in CASES:
        insns = list(md.disasm(word.to_bytes(4, "little"), 0))
        got = (
            (insns[0].mnemonic + " " + insns[0].op_str).strip()
            if insns
            else "<no decode>"
        )
        if normalize(got) != normalize(expected):
            failures += 1
            print(f"FAIL 0x{word:08X}: got {got!r}, want {expected!r}")
    if failures:
        print(f"{failures}/{len(CASES)} FAILED")
        return 1
    print(f"all {len(CASES)} encodings verified")
    return 0


if __name__ == "__main__":
    sys.exit(main())
