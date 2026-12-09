#!/usr/bin/env bash
# Shared, isolated fcitx5 + ior XIM fixture. Source from the repo root.
# ior is a static-only fcitx5 Input Method addon: fcitx5 reads
# /usr/share/fcitx5/{addon,inputmethod}/ior.conf at startup and the engine
# loads /usr/share/fcitx5/ior/{core.ior,core.gram}. No ibus involved.
APP=target/debug/terminator-rust
CTL=target/debug/terminator-ctl
BUILD_APP=1
if [ "$#" -gt 0 ]; then
    [ "$#" -eq 2 ] && [ "$1" = "--bundle" ] || {
        echo "usage: e2e-ime-ior.sh [--bundle DIRECTORY]" >&2; exit 2;
    }
    BUNDLE=$(cd "$2" && pwd)
    APP="$BUNDLE/bin/terminator-rust"
    CTL="$BUNDLE/bin/terminator-ctl"
    BUILD_APP=0
fi
ROOT=$(mktemp -d /tmp/term-e2e-ior-XXXXXX)
DISPLAY_N=""
XVFB_PID=""
APP_PID=""
FCITX_PID=""
DBUS_PID=""   # only set when THIS script started a private session bus

cleanup() {
    [ -n "$APP_PID" ] && kill "$APP_PID" 2>/dev/null || true
    [ -n "$FCITX_PID" ] && kill "$FCITX_PID" 2>/dev/null || true
    [ -n "$XVFB_PID" ] && kill "$XVFB_PID" 2>/dev/null || true
    [ -n "$DBUS_PID" ] && kill "$DBUS_PID" 2>/dev/null || true
    sleep 0.3
    if [ "${E2E_KEEP:-0}" = "1" ]; then
        echo "(E2E_KEEP=1: scratch dir kept at $ROOT)"
    else
        rm -rf "$ROOT"
    fi
}
trap cleanup EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }
step() { echo "== $*"; }

# IME diagnostics for the "IME not engaged" class of failures: which
# modifier string the app saw, which IM fcitx5 reports, whether the X
# server advertises fcitx as its XIM server, and the daemon log tail.
ime_diag() {
    echo "--- IME diagnostics ---"
    echo "XMODIFIERS=${XMODIFIERS:-<unset>}"
    echo "LANG=${LANG:-<unset>} LC_ALL=${LC_ALL:-<unset>} DISPLAY=${DISPLAY:-<unset>}"
    echo "current IM -> $(fcitx_im 2>&1 || true)"
    command -v fcitx5-remote >/dev/null 2>&1 && \
        echo "fcitx5-remote -> $(fcitx5-remote 2>&1 || true)"
    if command -v xprop >/dev/null 2>&1; then
        xprop -root 2>/dev/null | grep XIM_SERVERS || echo "no XIM_SERVERS root property"
    else
        echo "(xprop not installed - skipping the XIM_SERVERS probe)"
    fi
    echo "--- fcitx5 log tail ---"
    tail -20 "$ROOT/fcitx5.log" 2>/dev/null || true
    echo "-----------------------"
}

fcitx_im() {
    gdbus call --session --dest org.fcitx.Fcitx5 --object-path /controller \
        --method org.fcitx.Fcitx.Controller1.CurrentInputMethod 2>&1
}

if [ "$BUILD_APP" -eq 1 ]; then
    cargo build --target-dir target -p app -p ctl --bins >/dev/null
fi
[ -x "$APP" ] && [ -x "$CTL" ] || fail "test binaries are missing"

# ior ships as a static-only addon whose data lives outside the config
# dir. Fail early with a clear message: without these files fcitx5 drops
# ior from the group and `SetCurrentIM ior` becomes a silent no-op.
[ -f /usr/share/fcitx5/inputmethod/ior.conf ] \
    || fail "ior is not installed (/usr/share/fcitx5/inputmethod/ior.conf missing)"
[ -f /usr/share/fcitx5/ior/core.ior ] \
    || fail "ior dictionary is not installed (/usr/share/fcitx5/ior/core.ior missing)"
command -v fcitx5 >/dev/null 2>&1 || fail "fcitx5 is not installed"
command -v xprop >/dev/null 2>&1 || fail "xprop is not installed (x11-utils)"
command -v xwininfo >/dev/null 2>&1 || fail "xwininfo is not installed (x11-utils)"

export XDG_RUNTIME_DIR="$ROOT/runtime"
export HOME="$ROOT/home"
export XDG_CONFIG_HOME="$ROOT/config" XDG_CACHE_HOME="$ROOT/cache" XDG_DATA_HOME="$ROOT/data"
unset WAYLAND_DISPLAY
mkdir -p "$HOME/.terminator-rust" "$XDG_RUNTIME_DIR" "$HOME" \
    "$XDG_CONFIG_HOME/fcitx5" "$XDG_CACHE_HOME" "$XDG_DATA_HOME"
export SHELL=/bin/bash
SOCK="$XDG_RUNTIME_DIR/terminator-rust/ipc.sock"
export TERMINATOR_SOCK="$SOCK"
# Deterministic pixels: no compositor blending, no blink/fade animation.
export TERMINATOR_OPAQUE=1
export TERMINATOR_NO_MOTION=1
# XIM needs a UTF-8 locale the client can negotiate with; ior's candidate
# space expects a zh locale. Exported explicitly so the script does not
# depend on the invoking shell's environment.
export LANG=zh_CN.UTF-8
# winit turns "@im=NAME" into the XIM_SERVERS atom "@server=NAME" match.
export XMODIFIERS="@im=fcitx"
echo '{"theme":"dracula"}' >"$HOME/.terminator-rust/state.json"

# The profile MUST list ior: fcitx5 silently drops SetCurrentIM for an IM
# that is not in the current group (and an isolated config starts from an
# empty profile). ior is the only IM and the default, so it is active from
# the first frame - the same state as `fcitx5-remote -s ior`.
cat >"$XDG_CONFIG_HOME/fcitx5/profile" <<'PROFILE'
[Groups/0]
Name=Default
Default Layout=us
DefaultIM=ior

[Groups/0/Items/0]
Name=ior
Layout=

[GroupOrder]
0=Default
PROFILE

# --- Xvfb (random probe: stale sockets make fixed numbers refuse) --------
for _ in $(seq 1 12); do
    N=$((100 + RANDOM % 880))
    [ -S "/tmp/.X11-unix/X$N" ] && continue
    Xvfb ":$N" -screen 0 1200x800x24 >"$ROOT/xvfb.log" 2>&1 & XVFB_PID=$!
    sleep 0.7
    if kill -0 "$XVFB_PID" 2>/dev/null && DISPLAY=":$N" xdpyinfo >/dev/null 2>&1; then
        DISPLAY_N=":$N"
        break
    fi
    kill "$XVFB_PID" 2>/dev/null || true
    XVFB_PID=""
done
[ -n "$DISPLAY_N" ] || fail "no free X display for Xvfb"
export DISPLAY="$DISPLAY_N"

# Always isolate the bus: --replace must never replace the user's daemon.
OUT=$(dbus-daemon --session --fork --print-address=1 --print-pid=1)
DBUS_PID=$(echo "$OUT" | tail -1)
export DBUS_SESSION_BUS_ADDRESS=$(echo "$OUT" | head -1)

# --- fcitx5 + ior --------------------------------------------------------
step "fcitx5 (xim) + ior addon"
# Foreground + setsid so $! IS the daemon (no --daemonize pid guessing).
setsid fcitx5 --replace >"$ROOT/fcitx5.log" 2>&1 & FCITX_PID=$!
for _ in $(seq 1 40); do
    xprop -root 2>/dev/null | grep -q XIM_SERVERS && break
    sleep 0.25
done
xprop -root 2>/dev/null | grep XIM_SERVERS \
    || { ime_diag; fail "X server has no XIM_SERVERS (fcitx5 XIM server not up)"; }
xprop -root 2>/dev/null | grep XIM_SERVERS | grep -q fcitx \
    || { ime_diag; fail "fcitx5 did not register as the XIM server"; }
for _ in $(seq 1 40); do
    grep -q 'Loaded addon ior' "$ROOT/fcitx5.log" 2>/dev/null && break
    sleep 0.25
done
grep -q 'Loaded addon ior' "$ROOT/fcitx5.log" 2>/dev/null \
    || { ime_diag; fail "ior addon did not load"; }
echo "fcitx5 XIM server up, ior addon loaded"

# --- launch the app ------------------------------------------------------
step "launch app"
env DISPLAY="$DISPLAY_N" RUST_LOG=info \
  setsid "$APP" >"$ROOT/app.log" 2>&1 & APP_PID=$!
for _ in $(seq 1 40); do [ -S "$SOCK" ] && break; sleep 0.25; done
[ -S "$SOCK" ] || { tail "$ROOT/app.log"; fail "ipc socket never appeared"; }
sleep 2   # theme style + shell settle

WID=""
for _ in $(seq 1 60); do
    WID=$(xdotool search --name '^terminator-rust$' 2>/dev/null | head -1 || true)
    [ -n "$WID" ] && break
    sleep 0.5
done
[ -n "$WID" ] || { tail "$ROOT/app.log"; fail "app window not found"; }
xdotool windowfocus "$WID"
eval "$(xdotool getwindowgeometry --shell "$WID")"
export X Y WIDTH HEIGHT
echo "window $WID at ${X},${Y} ${WIDTH}x${HEIGHT}"

pane_id() { "$CTL" list --json 2>/dev/null | grep -o '"id": [0-9]*' | grep -o '[0-9]*' | head -1; }
PANE=$(pane_id)
[ -n "$PANE" ] || { "$CTL" list || true; fail "no pane listed"; }
cap() { "$CTL" capture "$PANE" 2>/dev/null || true; }
wait_capture() {  # wait_capture NEEDLE -> rc 0 once the capture holds NEEDLE
    for _ in $(seq 1 24); do
        cap | grep -q "$1" && return 0
        sleep 0.25
    done
    return 1
}

# --- S1: shell alive (control channel; the IME owns the keyboard) --------
step "S1: shell liveness via ctl (IME owns xdotool-typed keys)"
"$CTL" send "$PANE" --text "echo READY_IOR"$'\n' >/dev/null
wait_capture READY_IOR || { cap | tail -5; fail "shell not live (READY_IOR never echoed)"; }
echo "shell live, READY_IOR echoed"

# --- S2: ior is the active IM --------------------------------------------
# fcitx5 answers CurrentInputMethod only once an input context exists (the
# app's focused window), so this runs after the app is up. SetCurrentIM is
# retried because an IC created before the addon finished loading can keep
# the group's default until the next switch.
step "S2: ior is the active input method"
for _ in $(seq 1 12); do
    IM=$(fcitx_im 2>/dev/null || true)
    echo "$IM" | grep -q "'ior'" && break
    gdbus call --session --dest org.fcitx.Fcitx5 --object-path /controller \
        --method org.fcitx.Fcitx.Controller1.SetCurrentIM ior >/dev/null 2>&1 || true
    sleep 0.3
done
echo "$IM" | grep -q "'ior'" \
    || { ime_diag; fail "ior is not the active input method (got: ${IM:-<none>})"; }
echo "active IM: ior"
