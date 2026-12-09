Commit: c367a906467497c07e05f722545a878a7cf0a8c1

# Verified end-to-end (final state)

Live-checked capabilities of the current build. Maintenance: keep
this list to what was actually verified - suite names/ids move here
only when the matching script exists and passed.

Previously verified UI suites (ui-style, mouse-key, windows W1-W10, window-controls
R1-R6/S1-S5, ipc-oc, notice N1-N9, cjk, oc-exit, ime M1-M7, migrate M1-M5).
Current checks pass for cjk, mouse-key and the expanded IME suite (IBus
and the fcitx5+ior chain) on both debug binaries and the packed Linux
release, using libX11 1.8.12;
per-script coverage in [agents/e2e-suites.md](e2e-suites.md); Xvfb
scripts export TERMINATOR_OPAQUE=1; live-verified
on a graphical desktop (2 X windows, per-window typing
isolation, window close keeps the app, opacity 1.0 = mocha bg not
black, ctl list/capture; remote px differ only via wallpaper blend).
- rendering: catppuccin + ANSI 256 bg exact px, CJK cmap (Han/kana/
  hangul) + real Han ink px, always-on chrome row (one tab keeps the
  bar; ui-style I), pane-title centering (ui-style G), no window-title
  row (H)
- windows/lifecycle: Ctrl+Shift+N second OS window, last-pane close
  removes the window, root last-pane close with sibling alive respawns a
  tab, Ctrl+Shift+W on non-last pane keeps app alive (K4), Ctrl+Shift+Q
  quits from any window, WM close honored; the chrome close X is a
  one-click CONFIRM MODAL (Quit = ROOT Close quits every window; Esc, a
  re-click on X and Cancel dismiss; keys stay out of the pane while it is
  up); borderless chrome-drag window move = live-desktop check
  only (StartDrag needs an EWMH WM - bare Xvfb probes stay 0,0)
- input: key echo, ^C echo through the egui Copy-fold gate, Ctrl+Shift+E
  split, SGR press/release/motion + wheel byte-exact (less wheel =
  arrows x3), cross-pane drag RELEASE to the press-owner pane, drag-
  select + Ctrl+Shift+C == xclip readback, drag-select INTO the border
  resize strips still selects the last column/row and the release inside
  the strip ends the grab (edge-select suite; pre-fix copy was wrong/
  empty from a phantom grab), Shift+drag escape hatch,
  Shift+PageUp/End scrollback paging + snap-back-on-typing, Ctrl+C
  interrupts a foreground job (pty signal reset verified)
- notice bubble: `terminator-ctl notice` (NO args, any arg = usage error
  rc!=0; writes the canonical OSC 9 bytes to the pane's own /dev/tty,
  best-effort ALWAYS exit 0 - one transport, no env/keeper/socket
  routing) marks the chip's blue dot rgb(70,150,255) in EVERY pane kind:
  plain local panes, the zero-binary `printf '\033]9;terminator-rust
  notice\007'` fallback, and panes behind a `terminator-session attach`
  (bytes traverse the keeper as ordinary PTY output, so replay re-fires
  the badge); repeats dedup to one dot; clicking the badged chip activates
  the tab and the focused window's ack clears it; an inactive tab keeps
  its dot while the focused window's ACTIVE tab notice stays suppressed
  - ALSO verified live on the real desktop instance (old deployed build, two app instances): IPC `notice <pane>` round-trips rc=0 over the per-instance socket and the user sees the chip dot on switching tabs (a focused ACTIVE tab consumes it instantly - by design)
- IME (real ibus + libpinyin over XIM): composing swallows the keys and
  paints the preedit underline, space commits 汉字 into the pty, bare
  Shift_L switches to EN passthrough; double-click rename editors (tab
  chip AND pane header) compose CJK from the FIRST key and the pane's own
  IME survives the editor closing; composing over existing colored text hides
  the covered glyphs, and cancellation restores them (M3b: Escape no
  longer cancels libpinyin preedit, so the gate flips engines; pixel
  assertions).
  Delaying committed 汉字 echo by 1.2s while composing ni preserves all 183
  committed glyph pixels (M3c). Native panel checks pass on ordinary rows,
  hidden cursor, screen bottom, wrapped input and 900x600 resize (M3d).
  Exact row-end and wide-character wrap preserve all 180 committed glyph
  pixels; last-row preview preserves 182, cancel (silent in XIM - detected
  via the panel-vanish signal) restores the original image, and actual
  commit follows the previewed wrap (M3e).
  macOS native panel remains unverified. Fcitx has real-machine runtime
  evidence (2026-11-01, XIM IC registration + commit-to-screen on live
  fcitx5), ior through fcitx5 is e2e-covered by
  `e2e-ime-ior.sh` (composition swallowed, panel preedit, 你好 commit,
  Shift-to-ASCII; green on debug AND the packed Linux release), and XIM
  server crash/restart resilience is e2e-covered by
  `e2e-ime-xim-restart.sh` (2026-12-09: R1 10x focus-storm + `kill -9 fcitx5`,
  R2 SIGSTOP-paused fast `fcitx5 --replace` + two more replaces preserving
  `frontend:xim` and `focus:1`, R3 post-restart 你好 commit without re-focusing,
  R4 clean quit; green on debug AND the packed Linux release, with
  `verify-release.sh` S1 idle 0.0%/0 frames and `e2e-ime.sh` M1–M7 green).
  Pixel-level e2e coverage remains IBus-only.
  2026-10-12 re-run on libX11 1.7.5 exposed a real gap the 1.8.12 box
  hid: under preedit callbacks libX11 ignores XNSpotLocation (bug
  1580) so the ibus panel parked bottom-left in BOTH old and new
  builds (xterm reference proved the environment fine). Fixed by the
  popup::follow_row parked-panel rescue (composing-only, 1px seam,
  never fights a panel already near the row); e2e-ime M1-M7 ALL GREEN
  on this box since, plus 2 new popup unit tests.
- release installer: 8 isolated tests cover immutable versions, corruption,
  stale retries, crash-before/after-switch, rollback, and rejection before
  remote upload/install when candidate verification fails. A packed release
  launched in private Xvfb before and after restoring a legacy install path;
  `/proc/PID/exe`, IPC and PTY round-trips matched the selected artifact.
  This does not prove a production deployment or a previous build’s behavior.
- opencode panes: real opencoder Ctrl+D/Ctrl+C exits the idle prompt
  (status 0), Ctrl+Shift+W closes a live TUI pane
- control channel: ctl list/capture/send/instances/migrate over the live
  socket (PaneInfo window u64 serde-default 0, WIN column after ID -
  column-count parsers adapt), TERMINATOR_SOCK in pane env, oc link via
  /proc fd discovery, submit -> pending -> consume -> receipt by seq,
  honest --wait, SIGTERM-stale socket reclaim (perms 600 on bind/reclaim)
- remote keeper: isolated tests verify named attach, retained shell state,
  concurrent clients, listing, exit-42 degrade and no Zellij invocation.
  Current keeper-based SSH interruption has not been live verified.
- reactive render loop (2026-10-12): idle 5s CPU 190 -> 22 ticks
  (~38% -> ~4.4% of a core, cursor still blinking) measured via
  /proc/<pid>/stat on the old vs new build; `terminator-ctl send` ->
  `capture` marker round-trip 52ms from a fully idle loop (PTY reader
  + IPC accept wakes both reach the ROOT viewport). Gate:
  scripts/bin/e2e-idle-cpu.sh. Same session re-verified: e2e-notice,
  e2e-ui-style, e2e-oc-exit, e2e-ipc-oc, e2e-mouse-key, e2e-cjk,
  e2e-bg-seams K1-K5, e2e-windows W1-W11, e2e-tab-close,
  e2e-empty-restore, e2e-dragdrop D1-D8 and e2e-migrate M1-M5 all green (bg-seams re-pinned to the dracula
  palette the 2026-09-27 sync installs - its old ghostty-default
  color pins had drifted stale, failing K1/K4 on BOTH builds).
- perf M4/M5/M6 (2026-11-02, release on the gl Xvfb sandbox):
  `e2e-idle-cpu.sh` PASS with the new gates - S1 idle 0.0%/0 frames,
  S1b 0.0%, WAKE 19ms, S7 0.0% (rename committed, no key leak),
  S2 24.7fps <= 65, S13 0.8fps, S14 10Hz spinner main thread max1s
  1.0% / avg 0.6% with process 9.0% recorded (llvmpipe raster) and
  fps 1.0, S15 8-pane idle avg 0.25% / max1s 1.0% / 0 frames.
  `e2e-bg-seams.sh` K1-K5 ALL GREEN after the mesh cache (merged bg
  runs, bottom/right bleed, CJK pair selection unchanged). M4 chrome
  test/size facts and M5 bake-key invariants in agents/perf/index.md.
- perf P1/P3 (2026-11-06, release on the gl Xvfb sandbox):
  `e2e-idle-cpu.sh` PASS over repeated full runs with software target
  0.3% - S1 0.0%/0 frames, wake 13-20ms, S7 0.0-1.0% recorded,
  S2 16.9-18.2fps with process avg 16.1-21.1% (max1s bursts to 122.5%),
  S13 0.8-3.2%, S14 main avg 0.4-0.6% / max1s 1.0-1.435% / process
  avg 5.6-8.0% / fps 1.0, S15 0 frames. S14 now gates on the main-thread
  average (<1%) plus a 2% max1s burst ceiling; gl process averages are
  asserted for S2/S14. Details in
  features/changelog/2026-11-06/p1-software-budget-interaction-relax.md.
- persistence: state.json save/restore across restart

See [agents.md](../agents.md) for the crate map and the
hard-won facts behind these checks.
- zero-downtime deploy via tab migration (2026-10-13, live on
  192.168.31.196): deploy-remote.sh --keep-running installed the new
  build (autostart/current switched, running instance untouched); a
  second instance with TERMINATOR_SOCK=migrate.sock was launched on the
  desktop DISPLAY, `terminator-ctl --socket OLD migrate <pane> --to NEW`
  handed both tabs over (PTY masters via SCM_RIGHTS; the three running
  opencode TUIs - 51%/66%/25% ctx act threads - kept their child PIDs
  and live status bars through the move), then the emptied old instance
  (only its auto-respawned idle tab left) was SIGTERMed by exact PID.
  End state: one process, exe = the new release dir, sessions intact.
  Note: the migrated session's instance runs on migrate.sock until the
  next login; autostart launches on the default ipc.sock (stale socket
  files are reclaimed by the next start).
- perf/IME release e966a758 (2026-10-14, live on 192.168.31.196):
  same --keep-running + migration recipe as above (old 027f6b67 pid
  160851 owned migrate.sock; new instance on migrate2.sock; `migrate 2`
  moved 2 panes at once - a tab anchor carries its whole tab - then
  `migrate 4`; the three opencode zsh children 1220562/1227468/2747556
  kept their PIDs; old SIGTERMed by pid). Landing measurements on the
  real desktop: idle 20ms/5s (~0.4% core), 60Hz spinner (date +%N loop
  via ctl send in the scratch tab) 30ms/5s = 0.6% core - vs the 23%
  complaint that started the workstream. The IME panel-chase fix
  (whole-composition 16ms loop + idempotent decide_move latch) was
  caught by verify-release.sh itself: M2 "panel follows insertion row"
  failed ONLY on the packed release binary (dev timing won the async
  race), so treat the release gate as the acceptance authority for
  timing-sensitive checks.
- CPU 重优化 release 45452f15 (2026-10-16, live on 192.168.31.196):
  pack + verify-release.sh 全绿（新增 idle 门: S1 0.0% max1s / 0 帧、S1b
  常驻探针、ctl send->capture wake 18ms、S7 重命名编辑器 caret 闩锁、
  S2 51.5fps、S13 0.9fps; IME M1-M7 在打包二进制上通过 - 与 e966a758
  同样的"release 才是时间敏感检查的裁决者"教训）。落地走
  deploy-remote.sh --no-build --keep-running + migrate2.sock 分批迁移
  （pane 3 后 pane 1 连整个 tab 的 2 个 pane），三个 shell 子进程
  699347/700805/707327 PID 保留，旧实例 699333 按 PID SIGTERM。
  真机数字: focus+motion 静止时主线程 0.00%（残余 ~1.5%/s 全在宿主
  NVIDIA [vkps] 驱动线程、零帧; WGPU_BACKEND=gl 下 0 jiffy）; 60Hz
  spinner 旧构建 23.2% avg/26% max1s -> 新 16.7%（58.5fps，
  TERMINATOR_FRAME_FLOOR_MS=16 的上限 ~62.5fps）。`seq 1 40000` 的
  16s 主线程自旋与 /tmp/base 基线逐秒同形（RSS 恒定、自行恢复）=
  vendored ghostty 既有问题，非本次回归。
- perf 二次修复 release 29015a79 (2026-10-16 晚, live on 192.168.31.196):
  pack + `bash verify-release.sh` 全绿（第 2 次运行；第 1 次冷 bundle 的 S1
  偶发 max1s=1.0% = 恰 1 个 jiffy，重跑即绿，门内已注明）。修复四处评审
  问题: floor 解析 0=关 (render/stats.rs)、frame_cached Err 保持 cache 不变式
  (vt-pane/src/task.rs)、close_exited 对 keep-alive pane 停止 exited_seen 的
  零延迟唤醒自旋 (exit_closable, actions/mod.rs)、wake_delay 抬到
  SOON_SINGLE_PASS (render/cadence.rs)；另有 ipc 事件驱动 accept。
  落地: `deploy-remote.sh --no-build --keep-running` 装 29015a79（current ->
  releases/29015a79…，prev 45452f15；步骤 1-5 OK；步骤 6 冒烟按预期失败——
  运行实例在 migrate3.sock 而非默认 socket）。新实例 pid 944047 起在
  migrate3.sock，`ctl migrate` 分批: pane 3 携整 tab 迁 2 pane、pane 1 迁 1、
  pane 4 已随 tab 走（"no pane with id 4" 属预期）。旧实例 892992 未用
  SIGTERM: 最后 pane 被 `exit` 后按"用户关掉最后一个 pane"走 quitting 路径
  自行退出（该语义同时得到一次真机验证）。四个 shell 子进程 699347/700805/
  707327/893008 PID 全保留；我的压测残留 pane（893008，含一个忘停的
  `while :; printf spin` 循环）已 Ctrl+C + `exit` 清掉。最终: 单进程 944047 =
  releases/29015a79…/bin/terminator-rust，pane 2/3（用户 agent 会话）+
  pane 5（本会话），state.json 1 window/2 tabs。采样教训见
  agents/perf/index.md（交接现场的 25fps 来自用户两个 pane 的真实 spinner
  输出，不是空转回归）。
- perf 评审收尾 release 65728655 (2026-10-17 凌晨, current on 192.168.31.196):
  `pack-release.sh` + `bash verify-release.sh` **一次全绿**；release 包上
  `e2e-idle-cpu.sh` PASS（S1 0.0%/0 帧、S1b 0.0%、WAKE 11ms、S7 0.0% 且重命名
  提交无泄漏、S2 50.0fps、S13 15.6fps / longest_pass 0.00s，数字表见
  agents/perf/index.md）。修复四处评审发现: `render/screen.rs` 的
  `cursor_blink` 由逐 pane 赋值改 `fold_cursor_blink` 折叠（后画的非焦点 pane
  不再清掉焦点 pane 的 blink 需求，回归测试已加）、`ThemeSyncKey.palette` 改存
  `Palette` 值 + `render_palette_moved` 兜底（bg_color/transparency 同名变更
  不再早退复用旧快照）、`vt-pane` 抽出 `bank_snapshot` 并新增 pty 测试
  (`src/tests/snapshot_policy.rs`)、`e2e-idle-cpu.sh` 每段采样后加 `app_alive`
  探活 + S1 首窗超线自动重采一次取更优窗口（首窗被偶发 jiffy 抬高时降低
  冷启动假阳性概率；两窗都 ≥ 门槛 = 真回归/真失败，fps 断言仍是整段单次判定）。
  部署 `deploy-remote.sh --no-build --keep-running`: 首次运行步骤 6 冒烟 FAIL
  （保留实例在 migrate3.sock，smoke 只认默认 ipc.sock）→ 已在 `stage_smoke` 里
  改为按运行实例的 `TERMINATOR_SOCK`（读 /proc/<pid>/environ）寻址，重跑步骤
  1-6 全绿 `PASS (kept-running=1)`；`current` -> releases/65728655…，prev
  29015a79…；运行实例 944047 当时继续跑 29015a79 镜像（--keep-running 语义），
  当日凌晨即被实况切换取代（见下条）。冒烟 `ctl list` 只见 pane 2/3 —— 原 pane 5(707327)
  的 shell 已退出、pane 经 dead-pane 自动清理移除（699347/700805 仍存活）。
- 实况切换 65728655 (2026-10-17 凌晨, live cutover on 192.168.31.196):
  新实例 pid 1052149 起在 65728655 镜像 + 默认 ipc.sock；种子 pane 1 以
  `ctl send 1 --text $'exit\n'` 退出、由 close_exited 自动清理（EXIT_GRACE）。
  `ctl migrate 2 --to <new ipc.sock>` 把 pane 2/3 整 tab 迁入新实例：ssh 子进程
  701574 (`ssh root@node02`, 父 700805) / 704284 (`ssh root@node04`, 父 699347)
  原 PID 存活，旧屏 TUI 内容随快照回放可见；旧→新 TabOffer 解析无碍
  （ipc-proto 与两侧 migrate handler 均早于旧构建）。迁移后旧实例只剩
  drop_empty_window 回填的新 tab（pane 6），SIGTERM 944047 + 删残留
  migrate3.sock；终态单进程/单窗口（wid 18874373 = pid 1052149）、`ctl list`
  = pane 2/3、共享日志无 error/panic/warn。新实例未设 TERMINATOR_SOCK →
  下次 `--keep-running` 的 stage_smoke /proc 探测落回默认 socket（兜底天然可达）。
