# ior input method through fcitx5: verified and e2e-covered

## Problem
ior (a static-only fcitx5 Input Method addon) looked unusable from
terminator-rust: under an isolated Xvfb profile that did not list ior,
`SetCurrentIM ior` silently did nothing and no commit reached the pane,
which resembled a client-side XIM bug. A native in-app ior mode was on
the table as a fallback.

## Findings
- ior's fcitx5 packaging is correct and needed no fix. `Category=Input
  Method` falls back to the InputMethod category, `loadStaticEntries`
  accepts `/usr/share/fcitx5/inputmethod/ior.conf`, and "Found 0 input
  method(s) in addon ior" is normal for a static-only addon.
- The earlier failures were harness artifacts, not app bugs: fcitx5
  drops `SetCurrentIM` for an IM missing from the current group (the
  isolated profile had no ior), `CurrentInputMethod` stays empty until a
  window creates an input context, and the commit check read a file the
  shell had not written yet (space is consumed by the IME, so a `cat`
  probe needs an EOF).
- terminator-rust already speaks ior through the existing XIM path:
  composition is swallowed, ior draws panel preedit in the fcitx5
  candidate window, space commits 你好 as raw UTF-8 into the pty, and a
  bare Shift toggles ior to ASCII passthrough.

## Change Summary
- New `scripts/tests/ime/setup-fcitx.sh` fixture: isolated HOME/Xvfb/
  private D-Bus, generated profile with ior as DefaultIM (active from the
  first frame), waits for the ior addon and the XIM_SERVERS registration.
- New `scripts/bin/e2e-ime-ior.sh` (S1-S2, I1-I4) with `--bundle
  DIRECTORY` support; green on the debug binary and on the packed Linux
  release binary.
- No app code changed. A running app normally re-opens its XIM link by
  itself after an fcitx5 restart (winit's instantiate callback rebuilds
  the input contexts); see the follow-up for the one stuck state.
- The suite is opt-in (needs fcitx5 + ior + Xvfb); it is not part of CI
  or `verify-release.sh`.

## Follow-up (same day): long-running instance stuck without XIM
- The instance started on 2026-11-23 could not use ior although fcitx5
  was healthy: fcitx5 listed no `frontend:xim` input context for it.
  Isolated-harness runs (sequential restarts, `--replace` loops, SIGKILL)
  all self-healed, so the exact trigger was not reproduced.
- Rescue without restart, verified live: `xprop -root -f XIM_SERVERS 32a
  -set XIM_SERVERS '@server=fcitx'` rewrites the root property, which
  fires the still-registered libX11 instantiate callback and rebuilds the
  context. Mechanism details live in
  [agents/input-method/index.md](../../../agents/input-method/index.md).
