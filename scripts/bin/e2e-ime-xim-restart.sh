#!/usr/bin/env bash
# Headless e2e for XIM server crash/restart resilience (fcitx5 + ior):
#   R1: 10 rounds of focus storm + `kill -9 fcitx5` (reproduces the libX11
#       `_XimXRead` -> `XIfEvent` deadlock and `BadWindow` panic); app must
#       never freeze or crash, IPC stays responsive, and XIM reconnects.
#   R2: Fast-restart (`fcitx5 --replace` while app is momentarily paused)
#       followed by two more `--replace` cycles (reproduces winit's
#       `is_fallback = true` permanent XIM loss + unfocused `focus:0` IC);
#       every cycle must keep `frontend:xim` with `focus:1`.
#   R3: Without changing window focus after all restarts, `nihao` + Space
#       still composes through ior and commits 你好 into the pane.
#   R4: App stays alive throughout and quits cleanly on Ctrl+Shift+Q.
# Usage: scripts/bin/e2e-ime-xim-restart.sh [--bundle DIRECTORY]
set -euo pipefail
cd "$(dirname "$0")/../.."

. scripts/tests/ime/setup-fcitx.sh

check_ic() {
    gdbus call --session --dest org.fcitx.Fcitx5 --object-path /controller \
        --method org.fcitx.Fcitx.Controller1.DebugInfo 2>&1 \
        | grep -o "program:terminator-rust frontend:xim[^\\]*" || true
}

wait_ic() {
    local want_focus="${1:-0}"
    for _ in $(seq 1 40); do
        local ic
        ic=$(check_ic)
        if [ -n "$ic" ]; then
            if [ "$want_focus" -eq 0 ] || echo "$ic" | grep -q 'focus:1'; then
                echo "$ic"
                return 0
            fi
        fi
        sleep 0.15
    done
    return 1
}

start_fcitx_clean() {
    local tag="$1"
    setsid fcitx5 --replace >"$ROOT/fcitx5-$tag.log" 2>&1 &
    FCITX_PID=$!
    for _ in $(seq 1 60); do
        grep -q 'Loaded addon ior' "$ROOT/fcitx5-$tag.log" 2>/dev/null && break
        sleep 0.1
    done
    grep -q 'Loaded addon ior' "$ROOT/fcitx5-$tag.log" 2>/dev/null \
        || { tail -20 "$ROOT/fcitx5-$tag.log" 2>/dev/null || true; fail "fcitx5-$tag failed to load ior"; }
}

focus_storm() {
    DISPLAY="$DISPLAY" python3 - "$WID" <<'PY'
import ctypes, os, sys
wid = int(sys.argv[1])
x11 = ctypes.CDLL("libX11.so.6")
x11.XOpenDisplay.restype = ctypes.c_void_p
d = x11.XOpenDisplay(os.environ["DISPLAY"].encode())
if not d:
    sys.exit(0)
root = x11.XDefaultRootWindow(d)
for _ in range(35):
    x11.XSetInputFocus(d, root, 1, 0)
    x11.XFlush(d)
    x11.XSetInputFocus(d, wid, 1, 0)
    x11.XFlush(d)
x11.XCloseDisplay(d)
PY
}

# --- R1: focus storm + kill -9 fcitx5 (10 rounds) -------------------------
step "R1: 10 rounds of focus storm + kill -9 fcitx5 (deadlock & BadWindow guard)"
for round in $(seq 1 10); do
    focus_storm &
    STORM_PID=$!
    sleep 0.03
    kill -9 "$FCITX_PID" 2>/dev/null || true
    wait "$STORM_PID" 2>/dev/null || true
    kill -0 "$APP_PID" 2>/dev/null || { tail -30 "$ROOT/app.log"; fail "R1 round $round: app crashed"; }
    timeout 2 "$CTL" list >/dev/null 2>&1 || { tail -30 "$ROOT/app.log"; fail "R1 round $round: app froze (IPC timeout)"; }
    start_fcitx_clean "k$round"
    IC=$(wait_ic 0) || { tail -30 "$ROOT/app.log"; ime_diag; fail "R1 round $round: XIM IC did not reconnect"; }
done
xdotool windowfocus "$WID"
IC=$(wait_ic 1) || { tail -30 "$ROOT/app.log"; ime_diag; fail "R1: XIM IC did not regain focus:1"; }
echo "R1 ok: survived 10 crash+focus-storm rounds ($IC)"

# --- R2: fast replace while paused + 2 more replaces (is_fallback + focus:1)
step "R2: fast replace while paused + subsequent replaces preserve IC & focus:1"
kill -STOP "$APP_PID"
start_fcitx_clean "fast"
kill -CONT "$APP_PID"
IC=$(wait_ic 1) || { tail -30 "$ROOT/app.log"; ime_diag; fail "R2 fast-replace: missing IC or focus:1 (got: $(check_ic))"; }
echo "R2 fast-replace ok ($IC)"

for idx in 1 2; do
    start_fcitx_clean "rep$idx"
    kill -0 "$APP_PID" 2>/dev/null || { tail -30 "$ROOT/app.log"; fail "R2 replace #$idx: app crashed"; }
    timeout 2 "$CTL" list >/dev/null 2>&1 || { tail -30 "$ROOT/app.log"; fail "R2 replace #$idx: app froze"; }
    IC=$(wait_ic 1) || { tail -30 "$ROOT/app.log"; ime_diag; fail "R2 replace #$idx: missing IC or focus:1 (got: $(check_ic))"; }
    echo "R2 replace #$idx ok ($IC)"
done

# --- R3: post-restart Chinese commit without alt-tab ----------------------
step "R3: compose & commit 你好 after restarts without re-focusing window"
xdotool type --delay 150 'nihao'
sleep 0.7
if cap | grep -q 'nihao'; then
    ime_diag
    cap | grep -n . | tail -5
    fail "R3: raw 'nihao' leaked to pane after XIM restarts"
fi
xdotool key --clearmodifiers space
sleep 0.8
wait_capture '你好' || { cap | grep -n . | tail -5; ime_diag; fail "R3: 你好 never committed after XIM restarts"; }
echo "R3 ok: post-restart Chinese commit landed (你好)"

# --- R4: liveness + Ctrl+Shift+Q quits ------------------------------------
step "R4: liveness + Ctrl+Shift+Q quits"
xdotool key --clearmodifiers ctrl+shift+q
for _ in $(seq 1 40); do
    kill -0 "$APP_PID" 2>/dev/null || break
    sleep 0.25
done
kill -0 "$APP_PID" 2>/dev/null && fail "R4: app still alive 10s after Ctrl+Shift+Q"
APP_PID=""
[ -s "$HOME/.terminator-rust/state.json" ] || fail "R4: state.json missing/empty after quit"
echo "e2e-ime-xim-restart: ALL GREEN (R1-R4)"
