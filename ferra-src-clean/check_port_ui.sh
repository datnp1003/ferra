#!/bin/sh
# check_port_ui.sh — verify the v4.3 GUI toolkit package
# (packages/ui) builds and runs correctly under the Ferra-written
# compiler (port-stage3). The Rust e2e tests (tests/ui_e2e.rs)
# cover the same fixtures under the Rust compiler; this is the
# port-side gate (ROADMAP §0.1 port rule; docs/design/V4.3.md
# §12 — v4.3 is library code, no compiler change, so the port
# obligation is same-output verification + re-bootstrap).
#
# Usage: sh check_port_ui.sh [FERRA_BIN]
#   FERRA_BIN — Ferra-written compiler under test
#               (default ./ferra-src-clean/port-stage3)
# Requires: python3 (icon regeneration; the PNGs are git-ignored).
set -u
ROOT="${FERRA_ROOT:-$HOME/workspace/work/ferra-lang}"
S1="${1:-$ROOT/ferra-src-clean/port-stage3}"
WORK="${E2E_WORK:-/tmp/ferra-port-ui}"
PASS=0
FAIL=0
ok() { PASS=$((PASS+1)); echo "MATCH $1"; }
bad() { FAIL=$((FAIL+1)); echo "FAIL $1"; }

[ -x "$S1" ] || { echo "FAIL ferra compiler missing: $S1"; exit 1; }
rm -rf "$WORK"
mkdir -p "$WORK"

# Copy the ui package and regenerate its icons (git-ignored PNGs).
cp -r "$ROOT/packages/ui" "$WORK/ui"
rm -rf "$WORK/ui/target"
python3 "$WORK/ui/tools/gen_icons.py" "$WORK/ui/themes/icons" >/dev/null || {
    echo "FAIL gen_icons.py"; exit 1;
}

# run_fixture <name> [arg] — build tests/<name>.fer as a probe
# depending on the copied ui package, run it, diff stdout against
# $WORK/<name>.expected (written by the caller).
run_fixture() {
    _name=$1; _arg=${2:-}
    _dir="$WORK/$_name"
    mkdir -p "$_dir/probe/src"
    printf '[package]\nname = "probe"\nversion = "0.1.0"\nedition = "1"\n\n[dependencies]\nui = { path = "../../ui" }\n' \
        > "$_dir/probe/ferra.toml"
    cp "$ROOT/tests/$_name.fer" "$_dir/probe/src/main.fer"
    (cd "$_dir/probe" && "$S1" build >"$WORK/$_name.build.log" 2>&1)
    if [ $? -ne 0 ]; then
        echo "--- build log for $_name:"; cat "$WORK/$_name.build.log"
        bad "$_name (port-stage3 build)"
        return
    fi
    if [ -n "$_arg" ]; then
        "$_dir/probe/target/probe" "$_arg" > "$WORK/$_name.out" 2>&1
    else
        "$_dir/probe/target/probe" > "$WORK/$_name.out" 2>&1
    fi
    if [ $? -ne 0 ]; then
        echo "--- run output for $_name:"; cat "$WORK/$_name.out"
        bad "$_name (port-stage3 run)"
        return
    fi
    if diff -u "$WORK/$_name.expected" "$WORK/$_name.out" > "$WORK/$_name.diff"; then
        ok "$_name (port-stage3 build+run)"
    else
        cat "$WORK/$_name.diff"
        bad "$_name (port-stage3 output)"
    fi
}

cat > "$WORK/ui_draw.expected" <<'EOF'
scene1 hash 2518407245 fill 13130286 outline 16777215 inside 924203 corner 65280
scene2 hash 425398853 tl 16711680 br 255 neg 16711680 oob 0
scene3 hash 1397692527 opaque 16711680 blit_alpha 65280 half 32768 transp 0
scene4 hash 405502283 in 13158600 out 657930 corner 66051
EOF
run_fixture ui_draw

cat > "$WORK/ui_text.expected" <<'EOF'
font bytes 760
width 40 80 height 8 16
text hash 434695027
textbg hash 52026464 width 32
clip hash 712786076
EOF
run_fixture ui_text

cat > "$WORK/ui_png.expected" <<'EOF'
rgb ok 4x2 px0 4294901760 pxlast 4281223784 hash 316927913
rgba ok 3x2 px0 4278190130 pxlast 935879730 hash 1784582989
palette ok 4x1 px0 4294901760 pxlast 4278850590 hash 4021637040
grey ok 4x1 px0 4278190080 pxlast 4282400832 hash 1708663929
grey_alpha ok 2x1 px0 4291348680 pxlast 1077031474 hash 1764347758
rgb_trns ok 2x1 px0 16711680 pxlast 4278255360 hash 3849345882
filters ok 4x6 px0 4278190080 pxlast 4289346710 hash 55765237
stored ok 3x2 px0 4291320366 pxlast 4291320366 hash 2615526281
fixed ok 8x8 px0 4278190208 pxlast 4292006528 hash 2680178053
dynamic ok 64x64 px0 4278190080 pxlast 4290822273 hash 2041790917
ancillary ok 2x1 px0 4294901760 pxlast 4294901760 hash 203931761
bad_sig err invalid png
bad_crc err invalid png
truncated err invalid png
interlaced err unsupported png
depth16 err unsupported png
oversized err png too large
unknown_critical err unsupported png
bad_adler err invalid png
bad_filter err invalid png
bad_palette_index err invalid png
EOF
run_fixture ui_png

cat > "$WORK/ui_widgets.expected" <<'EOF'
row 8 98 188 8
col 60 10 40 44
widgets hash 4293848321
click button true pressed 1
released pressed 0
click list true selected 1
click menu true highlighted 1
click input true
typed hi
enter true
scroll max 84
scroll min 0
click empty -1 focus -1
dragged 370 70
click close true bit 1
widgets2 hash 475257089
label Label
EOF
run_fixture ui_widgets

cat > "$WORK/ui_desktop.expected" <<'EOF'
theme ferra.theme name ferra
ferra hash 4231997658
theme windows.theme name windows
windows hash 3646977834
theme macos.theme name macos
macos hash 2975591033
icon ok 32x32 px 4294112761
click hit true changed true label Clicks: 1
launcher hash 1361403219
launcher entry app 1
dragged 170 100
close hit -1 win visible false
closed hash 1170989733
EOF
run_fixture ui_desktop "$WORK/ui"

echo "check_port_ui: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
