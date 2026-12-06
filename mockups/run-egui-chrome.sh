#!/usr/bin/env bash
# run-egui-chrome.sh — build and run the egui chrome mock.
#
# The mock carries its own `[workspace]` table (`mockups/egui-chrome/Cargo.toml`),
# so the real build never compiles egui: what is compiled here stays here. The
# first build pays the ~290 crates of `eframe`; after that it is seconds.
#
# Usage: mockups/run-egui-chrome.sh [--bin widgets|main|bench] [--release] [--build]
#                               [--fps 10|60|max]
#
# Default is `--bin widgets`: the chrome built out of widgets, which is the one
# with the context menu `B56` weighs — right click a card in the sidebar. `main`
# is the same chrome painted by hand, the way `render.rs` draws it today, so the
# comparison is about the widgets and not the colours. `bench` prints the cost of
# one rebuild with no window and no GPU, and its number only means something with
# `--release`.
#
# `--fps` sets `MOCK_FPS`: 10 is the idle floor, and input repaints immediately,
# which is what keeps hover and the text cursor usable. `--build` stops after the
# compile (how CI would use it: no display to open a window on).
set -euo pipefail

HERE=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
DIR=$HERE/egui-chrome

BIN=widgets
RELEASE=0
BUILD_ONLY=0
FPS=

usage() {
    # the header above: from line 2 up to the line that sets the shell options
    awk 'NR > 1 { if ($0 == "set -euo pipefail") exit; sub(/^# ?/, ""); print }' "${BASH_SOURCE[0]}"
}

# a value this script would have to guess is a value it refuses instead
die() {
    printf 'run-egui-chrome.sh: %s\n' "$*" >&2
    exit 2
}

while (($#)); do
    case $1 in
        --bin)
            (($# >= 2)) || die "--bin needs a value: widgets, main or bench"
            BIN=$2
            shift
            ;;
        --fps)
            (($# >= 2)) || die "--fps needs a value: 10, 60 or max"
            FPS=$2
            shift
            ;;
        --release) RELEASE=1 ;;
        --build) BUILD_ONLY=1 ;;
        -h | --help)
            usage
            exit 0
            ;;
        *) die "unknown argument: $1 (try --help)" ;;
    esac
    shift
done

case $BIN in
    widgets | main | bench) ;;
    *) die "--bin takes widgets, main or bench (got '$BIN')" ;;
esac
if [[ -n $FPS ]]; then
    case $FPS in
        10 | 60 | max) ;;
        *) die "--fps takes 10, 60 or max (got '$FPS')" ;;
    esac
fi

CARGO_FLAGS=()
if ((RELEASE)); then
    TARGET_DIR=$DIR/target/release
    CARGO_FLAGS=(--release)
else
    TARGET_DIR=$DIR/target/debug
fi

cd -- "$DIR"
cargo build "${CARGO_FLAGS[@]}" --bin "$BIN"

if ((BUILD_ONLY)); then
    printf 'built: %s/%s\n' "$TARGET_DIR" "$BIN"
    exit 0
fi

# the binary just built is run directly: `cargo run` would re-check the whole
# graph to hand back the same file
if [[ $BIN == bench ]]; then
    exec -- "$TARGET_DIR/bench"
fi

if [[ -z ${DISPLAY:-}${WAYLAND_DISPLAY:-} ]]; then
    cat >&2 <<'EOF'
run-egui-chrome.sh: neither DISPLAY nor WAYLAND_DISPLAY is set, so there is no
window to open on. Use --bin bench (or --build) without a display.
EOF
    exit 1
fi

if [[ -n $FPS ]]; then
    MOCK_FPS=$FPS
    export MOCK_FPS
fi

exec -- "$TARGET_DIR/$BIN"
