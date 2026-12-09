#!/usr/bin/env bash
# Headless e2e for the ior input method through fcitx5 + XIM (ior is a
# static-only fcitx5 Input Method addon; the terminal only sees XIM).
#   S1: shell is live (marker via the control socket, NOT xdotool - the
#       IME is active from frame one and eats plain latin keys).
#   S2: ior is the active input method (the profile lists it; fcitx5
#       answers CurrentInputMethod only after the app created its IC).
#   I1: composing 'nihao' with NO commit key never reaches the pane
#       (XFilterEvent consumed it) and the fcitx5 candidate panel is
#       mapped (ior draws panel preedit, not client preedit).
#   I2: space commits the ior candidate (你好) and the raw UTF-8 lands in
#       the pty; no raw latin leaks.
#   I3: bare Shift toggles ior to ASCII and an ASCII marker types through
#       the still-active IME.
#   I4: window stayed alive the whole time; Ctrl+Shift+Q quits; state
#       persisted.
# Usage: scripts/bin/e2e-ime-ior.sh [--bundle DIRECTORY]
#       (needs Xvfb, xdotool, dbus, x11-utils/xprop+xwininfo, fcitx5 and
#        the ior addon + dictionary). E2E_KEEP=1 keeps the scratch dir.
set -euo pipefail
cd "$(dirname "$0")/../.."

. scripts/tests/ime/setup-fcitx.sh

# --- I1: composition swallows the keys + panel preedit is visible --------
step "I1: composing 'nihao' never reaches the pane"
xdotool type --delay 150 'nihao'
sleep 0.8
if cap | grep -q 'nihao'; then
    ime_diag
    cap | grep -n . | tail -5
    fail "I1: 'nihao' reached the pane - the XIM filter is NOT engaged"
fi
# ior draws its preedit in the fcitx5 candidate panel (panel preedit),
# not as client preedit, so the native panel must be mapped now.
PANEL=$(xwininfo -root -tree 2>/dev/null | grep -c 'Fcitx5 Input Window' || true)
[ "${PANEL:-0}" -ge 1 ] || { ime_diag; \
    fail "I1: fcitx5 candidate panel is not mapped during composition"; }
echo "I1 ok: composition swallowed the keystrokes, candidate panel mapped"

# --- I2: commit round-trip ------------------------------------------------
step "I2: space commits the ior candidate"
xdotool key --clearmodifiers space
sleep 0.8
wait_capture '你好' || { cap | grep -n . | tail -5; ime_diag; \
    fail "I2: committed 你好 never reached the pane"; }
cap | grep -q 'nihao' && { cap | grep -n . | tail -5; \
    fail "I2: raw 'nihao' reached the pane"; }
echo "commit round-trip ok (你好 in capture)"
xdotool key --clearmodifiers ctrl+c   # clear the committed line
sleep 0.4

# --- I3: English passthrough through the still-active IME -----------------
# ior toggles Chinese/ASCII on a bare Shift press; the IME stays active.
step "I3: bare Shift toggles ior to ASCII, ASCII passes through"
MK="IOR_OK_$((RANDOM % 30000))"
xdotool key --clearmodifiers Shift_L
sleep 0.6
xdotool type --delay 120 "echo $MK"
xdotool key Return
wait_capture "$MK" || { cap | grep -n . | tail -5; ime_diag; \
    fail "I3: ASCII marker '$MK' did not pass through the active IME"; }
echo "ASCII passthrough ok ($MK in capture)"

# --- I4: alive throughout + quit -----------------------------------------
step "I4: liveness + Ctrl+Shift+Q quits"
xdotool search --name '^terminator-rust$' | grep -q . || fail "I4: window vanished mid-test"
kill -0 "$APP_PID" 2>/dev/null || fail "I4: app process died mid-test"
xdotool key --clearmodifiers ctrl+shift+q
for _ in $(seq 1 40); do
    kill -0 "$APP_PID" 2>/dev/null || break
    sleep 0.25
done
kill -0 "$APP_PID" 2>/dev/null && { "$CTL" list || true; \
    fail "I4: app still alive 10s after Ctrl+Shift+Q"; }
APP_PID=""
[ -s "$HOME/.terminator-rust/state.json" ] || fail "I4: state.json missing/empty after quit"
echo "app quit on Ctrl+Shift+Q, state persisted"

echo "e2e-ime-ior: ALL GREEN (S1-S2, I1-I4)"
