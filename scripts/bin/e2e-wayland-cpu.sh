#!/usr/bin/env bash
# e2e-wayland-cpu.sh - Wayland hidden/occluded CPU spin & IPC regression gate.
#
# Drives terminator-rust inside an isolated headless sway compositor
# (WLR_BACKENDS=headless, private XDG_RUNTIME_DIR) so it never touches the
# caller's Wayland/X11 session. Verifies the four contracts broken by the
# eframe ControlFlow::Poll + winit FrameCallbackState::Requested spin bug:
#   W1: Hidden on workspace 1 (viewing workspace 2) with cursor blink ON:
#       main-thread avg < 1.0%, max1s <= 2.0%, 0 rendered frames (was 100%).
#   W2: While hidden, `ctl list` / `ctl send` / `ctl capture` succeed within
#       2s and live PTY output is drained into VT state (was 5s timeout).
#   W3: While hidden with a 60Hz spinner, main-thread avg < 2.0%, process
#       avg < 5.0%, 0 rendered frames (was 100%).
#   W4: Switching back to workspace 1 un-occludes via wl_callback::done and
#       resumes live rendering (`frame-stats` advances).
#   W5: Visible idle on workspace 1 (cursor blink ON): no blink-edge triple-
#       fire (`max_fps <= 1.5`), and on `native` proc_avg < 1.0%, main_avg < 1.0%.
#   W6: Visible 10Hz spinner steady state (governor ON): `main_avg < 1.0%`,
#       and on `native` `proc_avg < 1.0%` with live output continuing.
#
# Usage: scripts/bin/e2e-wayland-cpu.sh [--bundle DIRECTORY]
# Env:
#   APP_BIN / CTL_BIN        Override binary paths (skip cargo build)
#   WAYLAND_GPU_BACKEND      `native` (default) or `gl` (pixman + llvmpipe)
#   WL_SAMPLE_S              Per-phase CPU sample duration in seconds (default 4)
#   E2E_KEEP=1               Keep scratch directory on exit
set -euo pipefail
cd "$(dirname "$0")/../.."

BUNDLE=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        --bundle)
            BUNDLE="${2:?--bundle requires a directory}"
            shift 2
            ;;
        *)
            echo "usage: $0 [--bundle DIRECTORY]" >&2
            exit 2
            ;;
    esac
done

if [ -n "$BUNDLE" ]; then
    APP="$BUNDLE/bin/terminator-rust"
    CTL="$BUNDLE/bin/terminator-ctl"
else
    APP=${APP_BIN:-target/debug/terminator-rust}
    CTL=${CTL_BIN:-target/debug/terminator-ctl}
    if [ -z "${APP_BIN:-}" ] || [ -z "${CTL_BIN:-}" ]; then
        echo "== cargo build -p app -p ctl --bins"
        cargo build -p app -p ctl --bins >/dev/null
    fi
fi

[ -x "$APP" ] || { echo "FAIL: app binary not executable: $APP" >&2; exit 1; }
[ -x "$CTL" ] || { echo "FAIL: ctl binary not executable: $CTL" >&2; exit 1; }
command -v sway >/dev/null 2>&1 || { echo "SKIP: sway not installed" >&2; exit 3; }
command -v swaymsg >/dev/null 2>&1 || { echo "SKIP: swaymsg not installed" >&2; exit 3; }

WAYLAND_GPU_BACKEND=${WAYLAND_GPU_BACKEND:-native}
WL_SAMPLE_S=${WL_SAMPLE_S:-4}
ROOT=$(mktemp -d /tmp/term-e2e-wl-cpu-XXXXXX)
RT="$ROOT/rt"
mkdir -p "$RT" "$ROOT/home"
chmod 700 "$RT"
cat >"$ROOT/sway.cfg" <<'EOF'
default_border none
EOF

SWAY_PID=""
APP_PID=""
cleanup() {
    local rc=$?
    [ -n "$APP_PID" ] && kill "$APP_PID" 2>/dev/null || true
    [ -n "$SWAY_PID" ] && kill "$SWAY_PID" 2>/dev/null || true
    sleep 0.2
    [ -n "$APP_PID" ] && kill -9 "$APP_PID" 2>/dev/null || true
    [ -n "$SWAY_PID" ] && kill -9 "$SWAY_PID" 2>/dev/null || true
    if [ "${E2E_KEEP:-0}" = "1" ] || [ "$rc" -ne 0 ]; then
        echo "kept scratch dir: $ROOT" >&2
    else
        rm -rf "$ROOT"
    fi
}
trap cleanup EXIT

fail() {
    echo "FAIL: $*" >&2
    tail -n 30 "$ROOT/app.log" >&2 || true
    exit 1
}
step() { echo "== $*"; }

SWAY_ENV=(
    XDG_RUNTIME_DIR="$RT"
    HOME="$ROOT/home"
    WLR_BACKENDS=headless
    WLR_LIBINPUT_NO_DEVICES=1
)
if [ "$WAYLAND_GPU_BACKEND" = "gl" ]; then
    SWAY_ENV+=(WLR_RENDERER=pixman)
fi

step "starting isolated headless sway (backend=$WAYLAND_GPU_BACKEND)"
env -u WAYLAND_DISPLAY -u DISPLAY -u SWAYSOCK "${SWAY_ENV[@]}" \
    sway -c "$ROOT/sway.cfg" >"$ROOT/sway.log" 2>&1 &
SWAY_PID=$!

WL_SOCK=""
SWAY_SOCK=""
for _ in $(seq 1 50); do
    WL_SOCK=$(find "$RT" -maxdepth 1 -name 'wayland-*' ! -name '*.lock' -printf '%f\n' 2>/dev/null | head -n 1 || true)
    SWAY_SOCK=$(find "$RT" -maxdepth 1 -name 'sway-ipc.*' 2>/dev/null | head -n 1 || true)
    [ -n "$WL_SOCK" ] && [ -n "$SWAY_SOCK" ] && break
    sleep 0.1
done
[ -n "$WL_SOCK" ] && [ -n "$SWAY_SOCK" ] || { tail -n 20 "$ROOT/sway.log" >&2; fail "headless sway never came up"; }

SOCK="$ROOT/ipc.sock"
APP_ENV=(
    "${SWAY_ENV[@]}"
    WAYLAND_DISPLAY="$WL_SOCK"
    SWAYSOCK="$SWAY_SOCK"
    TERMINATOR_SOCK="$SOCK"
    TERMINATOR_FRAME_STATS=1
    SHELL=/bin/bash
    RUST_LOG=info
)
if [ "$WAYLAND_GPU_BACKEND" = "gl" ]; then
    APP_ENV+=(WGPU_BACKEND=gl)
fi

env -u DISPLAY "${APP_ENV[@]}" setsid "$APP" >"$ROOT/app.log" 2>&1 &
APP_PID=$!
for _ in $(seq 1 60); do [ -S "$SOCK" ] && break; sleep 0.2; done
[ -S "$SOCK" ] || fail "ipc socket never appeared at $SOCK"
sleep 2.0

ctl() { env "${APP_ENV[@]}" "$CTL" "$@"; }
sway_cmd() { swaymsg -s "$SWAY_SOCK" "$@" >/dev/null; }
frame_lines() { grep -c 'frame-stats ' "$ROOT/app.log" || true; }
max_fps_since() {
    tail -n "+$(( $1 + 1 ))" "$ROOT/app.log" | python3 -c '
import re, sys
fps = [float(m.group(1)) for m in (re.search(r"fps=([0-9.]+)", l) for l in sys.stdin) if m]
print(max(fps) if fps else 0.0)
'
}
sample_main() {
    python3 scripts/bin/cpu-sample.py --pid "$APP_PID" --seconds "$1" --thread-max1s "$APP_PID" --json
}
parse_metrics() {
    python3 -c 'import json,sys
d = json.loads(sys.argv[1])
t = d["thread_max1s"]
print(d["avg_pct"], t["avg_pct"], t["max1s_pct"])' "$1"
}
float_lt() { python3 -c 'import sys; sys.exit(0 if float(sys.argv[1]) < float(sys.argv[2]) else 1)' "$1" "$2"; }
float_le() { python3 -c 'import sys; sys.exit(0 if float(sys.argv[1]) <= float(sys.argv[2]) else 1)' "$1" "$2"; }

PANE=$(timeout 3 env "${APP_ENV[@]}" "$CTL" list --json | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["id"])') \
    || fail "visible ctl list failed"
[ "$(frame_lines)" -gt 0 ] || fail "no visible startup frame-stats lines"

# --- W1: hidden idle (cursor blink enabled) -------------------------------
step "W1: switch to workspace 2 (hidden idle, cursor blink ON)"
sway_cmd workspace 2
sleep 1.5
f_before=$(frame_lines)
J=$(sample_main "$WL_SAMPLE_S")
f_after=$(frame_lines)
read -r proc_avg main_avg main_max1s <<<"$(parse_metrics "$J")"
echo "W1 hidden idle: proc_avg=${proc_avg}% main_avg=${main_avg}% main_max1s=${main_max1s}% frames=$((f_after - f_before))"
[ "$f_after" -eq "$f_before" ] || fail "W1: rendered $((f_after - f_before)) frame(s) while hidden"
float_lt "$main_avg" 1.0 || fail "W1: hidden idle main_avg=${main_avg}% >= 1.0% (Wayland Poll spin)"
float_le "$main_max1s" 2.0 || fail "W1: hidden idle main_max1s=${main_max1s}% > 2.0%"

# --- W2: hidden IPC responsiveness + PTY drain ----------------------------
step "W2: IPC list/send/capture while hidden on workspace 1"
MARKER="WL_HIDDEN_OK_$RANDOM"
timeout 2 env "${APP_ENV[@]}" "$CTL" list --json >/dev/null || fail "W2: ctl list timed out while hidden"
timeout 2 env "${APP_ENV[@]}" "$CTL" send "$PANE" --text "echo $MARKER"$'\n' >/dev/null || fail "W2: ctl send failed while hidden"
seen=""
for _ in $(seq 1 20); do
    if timeout 2 env "${APP_ENV[@]}" "$CTL" capture "$PANE" | grep -qF -- "$MARKER"; then
        seen=yes
        break
    fi
    sleep 0.1
done
[ -n "$seen" ] || fail "W2: marker $MARKER never appeared in hidden capture"
echo "W2 ok: hidden IPC responsive and PTY drained ($MARKER)"

# --- W3: hidden 60Hz spinner ----------------------------------------------
step "W3: hidden 60Hz spinner (must stay occluded, zero GPU, low CPU)"
timeout 2 env "${APP_ENV[@]}" "$CTL" send "$PANE" --text \
    "python3 -c 'import sys,time
for i in range(450):
    sys.stdout.write(f\"wlspin {i}\\r\"); sys.stdout.flush(); time.sleep(0.016)'"$'\n' >/dev/null
sleep 1.0
f_before=$(frame_lines)
J=$(sample_main "$WL_SAMPLE_S")
f_after=$(frame_lines)
read -r proc_avg main_avg main_max1s <<<"$(parse_metrics "$J")"
echo "W3 hidden 60Hz spinner: proc_avg=${proc_avg}% main_avg=${main_avg}% main_max1s=${main_max1s}% frames=$((f_after - f_before))"
[ "$f_after" -eq "$f_before" ] || fail "W3: rendered $((f_after - f_before)) frame(s) while hidden"
float_lt "$main_avg" 2.0 || fail "W3: hidden spinner main_avg=${main_avg}% >= 2.0%"
float_lt "$proc_avg" 5.0 || fail "W3: hidden spinner proc_avg=${proc_avg}% >= 5.0%"

# --- W4: restore to workspace 1 (un-occlude & resume frames) --------------
step "W4: switch back to workspace 1 (un-occlude and resume rendering)"
f_before=$(frame_lines)
sway_cmd workspace 1
resumed=""
for _ in $(seq 1 30); do
    f_now=$(frame_lines)
    if [ "$f_now" -gt "$f_before" ]; then
        resumed=yes
        break
    fi
    sleep 0.15
done
[ -n "$resumed" ] || fail "W4: frames did not resume after switching back to workspace 1"
timeout 2 env "${APP_ENV[@]}" "$CTL" list --json >/dev/null || fail "W4: ctl list failed after restore"
echo "W4 ok: resumed rendering on workspace 1 (frame-stats lines $f_before -> $(frame_lines))"

# --- W5: visible idle with cursor blink ON (no triple-fire, <1% native) ---
step "W5: visible idle with cursor blink ON (fps <= 1.5, native proc_avg < 1.0%)"
timeout 2 env "${APP_ENV[@]}" "$CTL" send "$PANE" --text $'\003' >/dev/null
sleep 2.5
mark=$(wc -l < "$ROOT/app.log")
J=$(sample_main 5)
w5_maxfps=$(max_fps_since "$mark")
read -r proc_avg main_avg main_max1s <<<"$(parse_metrics "$J")"
echo "W5 visible idle (blink): proc_avg=${proc_avg}% main_avg=${main_avg}% main_max1s=${main_max1s}% max_fps=${w5_maxfps}"
float_le "$w5_maxfps" 1.5 || fail "W5: visible idle blink max_fps=${w5_maxfps} > 1.5 (predicted_dt blink-edge triple-fire)"
if [ "$WAYLAND_GPU_BACKEND" = "native" ]; then
    float_lt "$proc_avg" 1.0 || fail "W5: visible idle proc_avg=${proc_avg}% >= 1.0%"
    float_lt "$main_avg" 1.0 || fail "W5: visible idle main_avg=${main_avg}% >= 1.0%"
fi

# --- W6: visible 10Hz spinner steady state (<1% CPU under governor) -------
step "W6: visible 10Hz spinner steady state (governor must hold < 1.0%)"
timeout 2 env "${APP_ENV[@]}" "$CTL" send "$PANE" --text \
    "python3 -c 'import sys,time
for i in range(180):
    sys.stdout.write(f\"wl10 {i}\\r\"); sys.stdout.flush(); time.sleep(0.1)'"$'\n' >/dev/null
sleep 4.0
mark=$(wc -l < "$ROOT/app.log")
f_before=$(frame_lines)
J=$(sample_main 6)
f_after=$(frame_lines)
w6_maxfps=$(max_fps_since "$mark")
read -r proc_avg main_avg main_max1s <<<"$(parse_metrics "$J")"
echo "W6 visible 10Hz spinner: proc_avg=${proc_avg}% main_avg=${main_avg}% main_max1s=${main_max1s}% frames=$((f_after - f_before)) max_fps=${w6_maxfps}"
[ "$f_after" -gt "$f_before" ] || fail "W6: no frames rendered during visible 10Hz spinner"
timeout 2 env "${APP_ENV[@]}" "$CTL" capture "$PANE" | grep -q 'wl10 ' || fail "W6: spinner output missing from capture"
float_lt "$main_avg" 1.0 || fail "W6: visible 10Hz spinner main_avg=${main_avg}% >= 1.0%"
if [ "$WAYLAND_GPU_BACKEND" = "native" ]; then
    float_lt "$proc_avg" 1.0 || fail "W6: visible 10Hz spinner proc_avg=${proc_avg}% >= 1.0%"
fi
timeout 2 env "${APP_ENV[@]}" "$CTL" send "$PANE" --text $'\003' >/dev/null
echo "e2e-wayland-cpu: ALL GREEN (W1-W6)"
