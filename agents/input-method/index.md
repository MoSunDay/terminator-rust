Commit: c367a906467497c07e05f722545a878a7cf0a8c1

# 输入法

终端组合输入按窗口维护；应用报告输入位置并绘制预编辑文字。原生候选内容由输入法管理；X11 额外修正候选窗对当前输入行的遮挡。

- [input/ime.rs](../../crates/app/src/input/ime.rs)：纯函数计算位置，`sync` 在窗口渲染末尾发布 `PlatformOutput.ime`。
- [input/keyboard.rs](../../crates/app/src/input/keyboard.rs)：接收 `Preedit` / `Commit`，提交通过 `vtask::write` 写入原始 UTF-8，不走按键编码或括号粘贴。
- [render/screen.rs](../../crates/app/src/render/screen.rs)：读取终端帧，用同一位置绘制预编辑并报告候选窗位置。
- [render/preedit.rs](../../crates/app/src/render/preedit.rs)：沿用终端字体、单双宽单元格和 egui 组合下划线；先用终端有效背景色绘制不透明底色，再画文字。底色只覆盖组合区域，受面板裁剪限制，不修改终端缓冲。
- [render/preedit/placement.rs](../../crates/app/src/render/preedit/placement.rs)：纯函数计算下一输入位置及末行滚动预览，原始终端帧保持不变。
- [input/ime/x11.rs](../../crates/app/src/input/ime/x11.rs)：使用 `x11rb` 读取当前焦点和候选窗尺寸；[popup.rs](../../crates/app/src/input/ime/popup.rs) 计算当前显示器内的避让位置。
- [input/xim_guard/](../../crates/app/src/input/xim_guard/mod.rs) 与 [vendor/winit](../../vendor/winit/PATCHES.md)：Linux X11 XIM 服务端重启/崩溃防护（`XIfEvent` 死锁解卡 + `winit` `is_fallback`/焦点恢复补丁）。
- [ui/mod.rs](../../crates/app/src/ui/mod.rs)：重命名编辑器通过 `focus_rename_editor` 获取焦点。

## 状态和边界

`WindowUi.ime_anchor` 保存最近一次有效光标。组合期间始终优先取当前光标；隐藏光标或过渡帧才使用记住的位置，空闲且光标隐藏时清空。PTY 提交回显可能晚于下一次 Preedit，不能固定组合开始的位置，否则新预编辑会覆盖刚回显的已提交汉字。

`vt-pane::FrameCursor` 携带真实 `pending_wrap` 和 `autowrap`。启用 DECAWM 时，刚填满一行或剩余列放不下首个宽字符，预编辑从下一行开始。末行只滚动画面副本，为组合文字留出一行；取消后立即恢复原始画面，提交仍由 PTY/VT 执行。DECAWM 关闭时必须忽略 pending wrap，保留终端覆盖末列的行为。

组合期间缺少当前面板时，`effective_target` 使用上次面板与记住的位置。面板会话已退出时关闭 IME；空闲且光标隐藏时同样关闭，此时无法开始组合输入。

`should_interrupt_composition` 始终为 false。不要通过关再开 IME 来取消组合：winit macOS 会清掉客户端 marked text，X11 会重建未重新聚焦的 XIC，均可能破坏后续输入。重命名编辑器自己的 IME 输出优先；交接帧没有编辑器输出时保留终端输出，避免短暂关闭。不要用 `Response::request_focus()` 打断组合。

X11 只使用候选位置矩形的起点，所以报告光标单元格左下角；macOS / Wayland 使用完整光标矩形。平台坐标转换保留在 `anchor_rect`。X11 坐标更新要求 libX11 ≥ 1.8.2。由于 XIM 缺少输入行高度，候选窗向上弹出时可能覆盖当前行；X11 适配层读取实际尺寸，将重叠面板移到当前行下方或上方。仅在应用拥有 X 焦点、窗口 PID 匹配、候选窗可见且符合当前 IBus/Fcitx 的 class 和 override-redirect 属性时处理；候选归属不明确或协议查询失败时跳过。组合期间定时重绘，发现延迟显示的面板；坐标按像素密度转换，并使用当前显示器边界。

## 验证入口

- [状态回归测试](../../crates/app/src/input/ime/tests.rs)：同帧连续组合、新组合定位、临时隐藏光标、即时与延迟回显后的定位、不中断输入。
- `render/preedit.rs` 的绘制测试：底色顺序和透明度、单双宽范围、长文本裁剪、清空后无残留。
- [VT 边界测试](../../crates/vt-pane/src/term/tests.rs) 和 placement 测试：精确行尾、宽字符提前换行、DECAWM 关闭、末行预览与取消；popup 测试覆盖实际高度及负坐标显示器。
- [e2e-ime.sh](../../scripts/bin/e2e-ime.sh)：Xvfb + dbus + ibus/libpinyin 真 XIM 输入，覆盖遮挡与取消恢复的像素检查、提交、重命名及英文切换。使用独立 HOME、D-Bus 和可见的原生面板；M3c 验证延迟回显，M3d 验证隐藏/换行/底部/缩放，M3e 验证精确行尾/宽字符/末行的像素保留、取消和实际提交。`--bundle DIRECTORY` 直接验收发布包二进制。任何失败使整套非零退出；裸 Xvfb 不能验证组合输入。
- [e2e-ime-ior.sh](../../scripts/bin/e2e-ime-ior.sh)：Xvfb + 私有 dbus + fcitx5 + ior 静态 addon 的真 XIM 链路；S2 确认 ior 激活，I1 组合被吞且 fcitx5 候选面板映射（ior 用 panel preedit，不画客户端预编辑），I2 空格提交 你好 到 PTY，I3 Shift 切 ASCII 直通，I4 退出与持久化。`--bundle DIRECTORY` 直接验收发布包二进制；fixture 见 [setup-fcitx.sh](../../scripts/tests/ime/setup-fcitx.sh)。
- [e2e-ime-xim-restart.sh](../../scripts/bin/e2e-ime-xim-restart.sh)：XIM 服务端崩溃/重启韧性回归（R1 10 轮焦点风暴 + `kill -9 fcitx5`、R2 进程短暂暂停下的快速 `fcitx5 --replace` + 连续两次 replace 校验 `frontend:xim` 且 `focus:1`、R3 不切窗直接组合提交 你好、R4 存活与退出）；`--bundle DIRECTORY` 可测发布包。
- XIM spot 陷阱（2026-10-12，本机实测）：libX11 在 preedit callback
  风格（winit 协商的正是这种）下 IGNORE `XNSpotLocation`
  （freedesktop bug 1580，winit `ime/context.rs` 源码注释自述），
  ibus 候选面板停靠在窗口左下角且 `XSetICValues` 无法移动——本机
  libX11 1.7.5 必现（xterm 无 callback、spot 正常，可作对照），
  2026-10-07 的 M2 绿灯记录来自 libX11 1.8.12 的另一台机器。
  修复：`ime/popup.rs::follow_row` + `x11.rs::repair(composing)`——
  组合期间把距插入行 >24px 的停摆面板搬到 caret.bottom()+1px（下方
  放不下则上方），已贴行的面板不动（不打架原生定位）。
- 追赶循环必须覆盖整个组合期（2026-10-13，release gate 实证）：IME
  服务端在自己的触发点（每次候选更新）异步把面板挪回停靠点，这些
  动作不会唤醒我们的任何帧——“落位后停 16ms 跟进、靠输入事件驱动”
  的有界 Verify 循环在 dev 时序下碰巧赢，release 帧更快时服务端最后
  一次重停靠落在我们最后一次检查之后，面板停在 dock（e2e-ime M2 对
  release 包断言失败）。现行策略：composing 为真期间每帧 16ms 复查
  （`x11.rs::sync`），配合 `popup.rs::decide_move` 幂等闩锁（测得在
  目标 2px 内/与上次命令一致就不 XMoveWindow）让每趟复查零 X 写入；
  非 composing 帧 repair 早退，普通帧零 X 流量（get_input_focus/pid
  往返也不再发生）。
- XIM 提交后的重臂 = 纯 focus bounce（2026-11-03 定案，M1–M7 全绿）：
  ibus XIM 提交过一次后，该 IC 的 preedit 回调就再也不来（winit 侧
  无感知）。**禁止用 `IMEAllowed(false)+true` 重建 IC**——winit 的
  set_ime_allowed 会 remove+create context，ibus 服务端随即楔死：按键
  仍被 XFilterEvent 吃掉（面板照常弹出）但 preedit 回调永远不达客户端
  （M3e 探针 4/4 复现，e2e-ime 卡在“underline is missing”数周的真凶
  之一）。正确做法：本进程持有焦点时 `XSetInputFocus` 到 root 再还回
  （x11.rs begin/finish_focus_bounce，_NET_WM_PID 自校验），winit 的
  XI2 FocusOut/FocusIn 处理器对同一个 IC 调 XUnsetICFocus/XSetICFocus，
  服务端 preedit 状态就此复位。焦点不在本进程时跳过即可——将来的
  FocusIn 自然armed。keyboard.rs 每帧先 finish_rearm 再 restart。
- XIM 取消是静默的：Escape/BackSpace 把 preedit 清空时 ibus 不发
  preedit-done（探针实测事件流止于最后一个 Update，面板已消失）。两个
  恢复信号：候选面板消失（x11.rs repair 里 cached 面板过了
  CANDIDATE_GRACE 且全树探测为空 → sync 返回 vanished，ime.rs 清
  pane/editor 闩——末行 preview-scroll 靠它回滚，M3e-l）；以及
  keyboard.rs 的 raw-key 恢复：闩存续期间任何原生 Key 按下都证明组合
  已死（活组合的每个键都被 XIM 过滤，M1），直接清闩，组合若真活着下
  一个 Update 会重新闩上。`WindowUi.ime_pos` + drop_moved_preedit 兜底
  “程序移走了光标”类陈旧预编辑；screen.rs 必须先清后读 text/composing
  （同帧生效，不留一帧陈旧 preview）。
- XIM 服务端生命周期陷阱与永久修复（2026-11-01 首见；2026-12-06 分析 winit 0.30.13；2026-12-09 实机复现并彻底修复）：
  1. **libX11 `XIfEvent` 永久死锁**：XIM 服务端退出/重启销毁通信窗后，若 `DestroyNotify` 经 `XFilterEvent` 处理前触发了 `XSetICFocus`/`XUnsetICFocus`/`XSetICValues` 等同步 XIM 调用，libX11 `_XimXRead` 会进入 `XIfEvent(dpy, &ev, _XimXCheckIfEvent, im)` 无限 `poll(nfds=1, timeout=-1)`（不匹配 `DestroyNotify`、不检查 `BadWindow`、持有 `LockDisplay` 同时拖死 Vulkan WSI 渲染线程）。修复：双层防护——[vendor/winit](../../vendor/winit/PATCHES.md) 在同步 XIM 调用前 `drain_server_destroy_events` 抢先派发队列中外部窗口的 `DestroyNotify`；[xim_guard](../../crates/app/src/input/xim_guard/mod.rs) 兜底 TOCTOU 竞态（通过 `register_xlib_error_hook` 拦截死对端 `BadWindow` 避免 `winit` panic，独立 `x11rb` 监控线程空闲 0% CPU 监听 XIM owner `DestroyNotify` 与 `XIM_SERVERS`，确认主线程持续卡在 `poll(1, -1)` 后向本应用主窗发 `ClientMessage(_XIM_PROTOCOL, format=32, [0, _XIM_PROTOCOL, ...])`，令 `_XimXRead` 查空 property 返回 `False` 干净退出 `XIfEvent`）。
  2. **winit 0.30.13 `is_fallback=true` 永久掉线与重启后 `focus:0`**：旧 `xim_destroy_callback` 先 `set_instantiate_callback` 再 `replace_im` 并无条件写死 `is_fallback=true`（新服务端已就绪时同步触发 instantiate 并反注册，随后被覆盖为 `is_fallback=true`，导致下一次重启跳过恢复永久掉线，即 2026-12-06 实机“卡死态”）；且 `replace_im` 重建 IC 后未重聚焦。修复：[vendor/winit](../../vendor/winit/PATCHES.md) 改为先 `replace_im` 并仅在 `is_fallback`/失败时注册 instantiate、`xim_instantiate_callback` 仅在 `!is_fallback` 时反注册、追踪 `focused_window` 并在 `replace_im` 后立即 `XSetICFocus` 恢复 `focus:1`、事件处理中的 `focus`/`unfocus`/`remove_context` 改警告不 `.expect()` panic。
  3. 判别命令仍为 `gdbus call --session -d org.fcitx.Fcitx5 -o /controller -m org.fcitx.Fcitx.Controller1.DebugInfo`；回归验证见 [e2e-ime-xim-restart.sh](../../scripts/bin/e2e-ime-xim-restart.sh)（R1–R4）。
- fcitx5 + ior（2026-12-06 实测，e2e-ime-ior.sh 在 debug 与发布包二进制上全绿）：ior 是 `Category=Input Method` 的静态 addon（`/usr/share/fcitx5/inputmethod/ior.conf`），引擎数据在 `/usr/share/fcitx5/ior/`；fcitx5 只从 profile 组加载它——profile 不含 ior 时 `SetCurrentIM ior` 静默无效，且窗口创建 IC 前 `CurrentInputMethod` 返回空。ior 用 panel preedit（`panel.setPreedit`），终端侧不画客户端预编辑；提交经 fcitx5 XIM 的 compound-text 编码（client encoding index 0）下发，winit `lookup_utf8` 正常解码为 UTF-8。ASCII 模式由 ior 在 Shift 按下时切换（fcitx5 不吞 Shift）。
- [测试索引](../e2e-suites.md)；[已实测能力](../verified-end-to-end.md)。原生窗口实测覆盖 IBus；Fcitx 已有实机运行证据（2026-11-01，IC 注册 + 提交上屏），ior 经 fcitx5 的真 XIM 链路已由 e2e-ime-ior.sh 覆盖（2026-12-06，debug 与发布包二进制全绿）；像素级 e2e 仍仅 IBus。macOS 原生候选窗仍需实机验证，Linux XIM 与交叉编译不能代替。
