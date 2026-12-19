# 性能测量（P0 CPU 优化）

## 目标 / 验收口径（三层）
- **tier1 断言（gate 实跑：`release.yml` → `scripts/deploy/verify-release.sh` → `e2e-idle-cpu.sh`）**
  - S1：`max1s < 1%`（单核）**且 frames == 0** —— 唯一以 **max1s**
    断言的 `<1%` 硬门（`IDLE_GPU_BACKEND=gl` 软件后端，无宿主驱动地板；
    见下方 GPU BACKEND 段）。
  - S2 / S13：`fps <= 65`（基础 16ms pacing floor；governor 只会再抬高）。
    S2 在 gl 后端另断言 process 平均 CPU `< 80%`（软件光栅的真实账单）；
    S13 的 CPU 只记录。
  - S14（10Hz 输出稳态）：**主线程平均** `< 1.0%` 且 `fps <= 12` ——
    CPU 预算调速器的 `<1%` 硬门；`max1s <= 2.0%` 只作 1 秒突发上限。
    `/proc` tick 是 100Hz，一个 10ms jiffy 在 1 秒桶里恰为 1.0%，短桶
    可读出 1–2%；持续成本由平均承担。gl 下 process 平均也必须 `< 30%`
    （llvmpipe 光栅线程的真实账单，见 M6）；native 只记录。启动日志必须是
    `cpu governor: enabled`，否则 S14 直接 FAIL（继承的显式 floor /
    target=0 会让该门变得空洞）。
  - S15（8 pane 空闲）：`frames == 0` 且 process **avg < 1%**（`max1s <= 1.0%`，
    一个 10ms jiffy 恰为 1.0%，只有持续成本才会抬高 avg）。
  - S7：runaway 兜底断言 `max1s <= 50%`；CPU 只记录。
  - WAKE：`ctl send` 回声 <= 2s 到达 `ctl capture`（无 tick 后唤醒路径的活体证明）。
- **tier2 记录（无阈值）**：矩阵里其余可跑场景（S1b/S3/S4/S8/S11）与真机
  `scripts/deploy/measure-cpu-remote.sh` 的 s1..s15 全部只报数字。真机 idle 地板是宿主
  驱动线程（NVIDIA `[vkps] Update` ~0.3-0.4%/核、**零帧**），native 下 `<1%` 不可达，
  这是环境成本不是应用回归。tier1 的 `<1%` 只在 gl 沙箱成立；`ci.yml` 不跑本 gate。
- **tier3 未实现**：S5/S6/S9/S10/S12（本地 e2e 扩展，见矩阵"判定"）。
- 口径：max1s = 连续整数秒桶内 `cpu秒 / 该桶覆盖墙秒 * 100`，100.0 = 跑满一核；
  avg = 全窗口 cpu秒/墙秒；线程展开 = 同窗口 `/proc/<pid>/task/*/stat` 的 utime+stime 增量。
- 不得写入推断数字；基线表只填真实采样结果。

## 工具
### [cpu-sample.py](../../scripts/bin/cpu-sample.py)
```
python3 scripts/bin/cpu-sample.py --pid PID --seconds N \
    [--interval 0.1] [--json] [--top-threads 5]
```
- 数据源 `/proc/<pid>/stat` 字段 14/15，CLK_TCK 取 `os.sysconf('SC_CLK_TCK')`；线程名取 `comm`（内核截断 15 字符）。
- `--json` 单行对象：`{"pid","seconds","avg_pct","max1s_pct","ticks_total","threads":[{"tid","comm","pct"}]}`；
  note（中途退出/SIGINT）一律走 stderr，stdout 只有一个 JSON 对象。
- 退出码：0 正常（进程中途退出仍是 0 + note）、2 pid 不存在/不可读、130 SIGINT（打印部分结果）。

### [measure-cpu-remote.sh](../../scripts/deploy/measure-cpu-remote.sh)
| 变量 | 默认 | 说明 |
| --- | --- | --- |
| DEPLOY_HOST | 必填（LOCAL=1 时免） | ssh 目标（如 `m@192.168.31.196`） |
| APP | terminator-rust | exe 名或完整路径（多安装时用全路径消歧） |
| CTL | terminator-ctl | 远端 ctl 命令/路径 |
| SCEN | s1 | 逗号分隔场景 id |
| CPU_SAMPLE | scripts/bin/cpu-sample.py | 相对远端仓库根的采样器路径 |
| ROOT | ~/terminator-rust | 远端仓库根 |
| SAMPLE_SECONDS | 10 | 每个场景的采样窗口 |
| SAMPLER_ARGS | 空 | 追加给采样器的参数（如 `--json`） |
| WM_CLASS | terminator-rust | xdotool `--class` 匹配 |
| LOCAL | 空 | 设 1 用本地 bash 跑拼装后的脚本（驱动自测，免 ssh/DEPLOY_HOST） |

- **每个场景一次 ssh 调用**（沙箱/工具环境会跨调用回收进程，setup+采样+teardown 必须在一个远端脚本里）；
  不用任何 `pkill -f`。示例：
  `DEPLOY_HOST=m@box SCEN=s1,s2 SAMPLE_SECONDS=30 SAMPLER_ARGS=--json scripts/deploy/measure-cpu-remote.sh`
- PID 发现：扫描 `/proc/*/exe` 匹配 APP（同名多进程取最新 starttime，多个不同 exe 路径直接拒绝）；
  socket/DISPLAY/XAUTHORITY 从 `/proc/<pid>/environ` 取，**不假设 ipc.sock 位置**；`$CTL instances` 仅作信息性交叉核对
  （主 socket 的 PID 列是 `-`，不可作依据）。
- 远端退出码：0 正常 / 2 环境失败（无 pid、无 pane、无 ctl）/ 3 跳过（缺 xdotool·DISPLAY，或 s7 这类本地专属场景）；
  本地驱动退出码 1 = 有场景失败。`LOCAL=1` 仅用于驱动自测（用本地 bash 代替 ssh）。
- fps 观测：应用 stderr 里的 `frame-stats` 行（见下）；远端或本地日志 `| grep frame-stats`。
- **本脚本只记录、不断言（tier2）**：真机 idle 地板属宿主驱动线程，脚本里没有阈值门；
  阈值 gate 是 `scripts/bin/e2e-idle-cpu.sh`（tier1，见下）。

## 场景矩阵 S1–S15
| id | 场景 | 做法 | 判定 |
| --- | --- | --- | --- |
| S1 | 空转（单窗单 pane） | 远程 s1：直接采样 | 断言 max1s < 1% 且 frames == 0（tier1，唯一 `<1%` 硬门） |
| S2 | 单 pane 60Hz spinner | 远程 s2：`ctl send` 循环 `printf "spin %s\r"` + `sleep 0.016` | 记录（tier2） |
| S3 | S2 + 窗口最大化 | 远程 s3：`xdotool windowsize 100% 100%` + `windowactivate`（WM 相关，best-effort，失败只警告） | 记录（tier2） |
| S4 | 全屏 TUI 风格重绘 | 远程 s4：`ESC[H` + 40 行 `seq`/`sed`，60Hz（payload 用双反斜杠转义，同 e2e-bg-seams） | 记录（tier2） |
| S5 | 4 pane 网格、仅一个 pane 有输出 | 待补：shape_cache 只重绘自身 pane（本地 e2e 扩展；远程脚本 reserve `SCEN=s5`） | 未实现（tier3） |
| S6 | 双 OS 窗口、各一个 pane | 待补：多 viewport 渲染路径（本地 e2e） | 未实现（tier3） |
| S7 | 编辑器打开且无 composition（pane 重命名） | 本地 IME e2e（pane-header 双击几何依赖实时布局，远程不做；`SCEN=s7` 打印 SKIP 并退出 3） | 记录 + runaway 断言 50%（tier1） |
| S8 | 连续鼠标移动 | 远程 s8：`xdotool mousemove_relative --sync 20 0` 循环（每 15 步绝对回位防屏幕边缘卡住；`timeout 1` 兜底） | 记录（tier2） |
| S9 | scrollback 复审（Shift+PgUp/PgDn 静止视图 + 滚动） | 待补：本地 e2e（键注入 + 视口条像素） | 未实现（tier3） |
| S10 | 大范围选择 + Copy | 待补：本地 e2e（选择/ctx.copy_text 路径） | 未实现（tier3） |
| S11 | 边缘 resize 手势 | 远程 s11：右边缘 `mousedown 1`，按住时 +/- 拖动，采样结束 `mouseup 1`（EXIT trap 兜底释放） | 记录（tier2） |
| S12 | tab chip 拖动 / 跨窗拖拽 | 待补：本地 e2e（drag/drop overlay 每帧重绘） | 未实现（tier3） |
| S13 | `cat` 40k 行输出洪泛 | 远程 s13（需 `S13_ALLOW_FLOOD=1`，会写 live pane）：远端生成 4 万行文件后 `ctl send cat <file>` | 断言 fps <= 65；CPU 仅记录（输出带宽受限） |
| S14 | 10Hz spinner 稳态 | 本地 S14：`printf "spin10 %s\r"` + `sleep 0.1`，等待 900ms 交互闩锁 + EMA 收敛后采样；远程 s14（需 `S14_ALLOW_TYPE=1`，24s live spinner）同一 payload | 启动日志 `cpu governor: enabled`（gl 且未显式 target/floor 时还要求 `target 0.3% ... software adapter`）+ 主线程 avg < 1%、max1s <= 2%（突发上限）、fps <= 12；gl 下 process avg < 30% |
| S15 | 8 pane 空闲 | 本地 S15：`Ctrl+Shift+E` x7（windowfocus 后真键），settle 后采样；远程 s15 需 `S15_ALLOW_SPLITS=1`（live 窗口会留下 8 pane） | 断言 frames == 0、process avg < 1%、max1s <= 1% |

## 环境开关
- `TERMINATOR_FRAME_STATS=1`：开启后每秒向 stderr 写一行
  `frame-stats frames=<n> fps=<fps:.1> pass_avg_us=<avg:.0> pass_max_us=<max>`（crates/app/src/render/stats.rs）；
  未开启时零开销。fps 是"根窗口 pass"的频率，含第二窗口在根 pass 内的渲染。
- `TERMINATOR_FRAME_FLOOR_MS`（默认 16）：输出驱动帧的最小间隔（真节流），上限 1000；
  未设置时按 16ms ≈ 60fps。`0` = 关闭节流：不等待，仍是单遍立即唤醒（输出块**不做合并**）。
- 与像素 e2e 的 `TERMINATOR_NO_MOTION`/`TERMINATOR_OPAQUE` 无关，测量场景不要设这两个。

### e2e 采样开关（`scripts/bin/e2e-idle-cpu.sh`）
| 变量 | 默认 | 说明 |
| --- | --- | --- |
| `IDLE_GPU_BACKEND` | `gl` | 整个沙箱 run 用软件后端（llvmpipe；`WGPU_BACKEND` 写进 app 启动 env，S1 之外的阶段也跑它）：宿主 NVIDIA Vulkan 驱动线程 `[vkps] Update` 有 ~0.3-0.4% 单核、**零帧**的常驻地板，会把应用自身成本埋在噪声里；`native` 测真实驱动。判定"我们代码是否为 0"用 `gl`，报告真机成本用 `native` |
| `IDLE_SAMPLE_S` | 8 | S1 窗口秒数 |
| `IDLE_SETTLE_S` | 6 | setup（`ctl list`/`capture`）流量与首帧 GL 光栅抖动之后的静默期；缺它时一个 10ms jiffy 就会顶到 max1s 1.0%。10ms jiffy = 1.0% 正好是门槛：冷启动的 release 包（25MB 二进制 + 17MB 字体页入/解析）实测偶发 1 jiffy，verify-release 首跑红、重跑绿即属此列（2026-10-16 记录）；持续 ≥2 jiffy 才是真回归。S1 现在把首窗抬高时**自动重采一次并取更优窗口**（fps 断言仍是整段单次判定），把偶发 jiffy 的冷启动假阳性概率降下来；两个窗口都 ≥ 门槛才是真回归/真失败 |
| `IDLE_MAX1S_PCT` | 1.0 | S1 门槛（% 单核） |
| `IDLE_MAX_FPS` | 0 | S1 帧数上限（帧必须是 0 才叫空闲） |
| `S7_SAMPLE_S` / `S7_MAX1S_PCT` | 5 / 50 | S7 重命名编辑器窗口与 runaway 兜底 |
| `PIN_SAMPLE_S` | 5 | S1b 常驻探针窗口 |
| `MAX_FPS_SPIN` / `MAX_FPS_BUSY` | 65 / 65 | S2 / S13 帧率上限（配合 floor 16ms ≈ 62.5fps；governor 只降不升） |
| `S14_SAMPLE_S` / `S14_AVG_PCT` / `S14_MAX1S_PCT` / `MAX_FPS_SPIN10` | 5 / 1.0 / 2.0 / 12 | S14 窗口、主线程平均门槛、1 秒突发上限、帧率上限（首窗超限自动重采一次取更优窗口） |
| `S2_MAX_PROC_PCT` / `S14_MAX_PROC_PCT` | 80 / 30 | gl/软件后端下 S2、S14 的 process 平均 CPU 上限；native 只记录 |
| `S14_SPIN_N` / `S14` settle | 240 / 固定 6s | 24s payload；6s（脚本常量，**不是**环境变量）让 900ms 交互闩锁结束且 8 样本 EMA 收敛（软件后端可能已在 1fps，3s 会抓到启动 ramp） |
| `S15_PANES` / `S15_SETTLE_S` / `S15_SAMPLE_S` / `S15_MAX1S_PCT` | 8 / 3 / 8 / 1.0 | 分裂数、静默期、采样窗（超限重采一次取更优）、process CPU 的 avg 与 max1s 上限（皆 % 单核） |
| `APP_BIN` / `CTL_BIN` | target/debug/… | 指向 release 包（`verify-release.sh` 用它） |

- S1/S7 走 `e2e_sandbox` → `TERMINATOR_OPAQUE=1` + `TERMINATOR_NO_MOTION=1`：
  空闲/编辑器场景必须是**帧静止**态；悬停/光标动画由别的像素用例覆盖。
- 软件后端下 llvmpipe 多线程可到 ~600%/核，因此 process 门槛只限制
  **平均**（S2 < 80%、S14 < 30%）并只在 gl 后端生效；瞬时 max1s 会被
  光栅突发拉爆（实测 S2 单桶 122%），不能作为 60Hz 门。S14 的 `<1%`
  断言的是主线程（app 自己的循环），native 的 process 只记录可比成本。
  S15 的 8 pane 空闲没有帧，llvmpipe 不跑，process 可以直接断言。

## egui 0.36 重绘语义（修正）
- 零延迟 `request_repaint` 只是把 `outstanding` 置 1，同一轮里每个输出事件仍渲染**两遍**（0.36 context.rs）；
  带延迟的请求会先减去 `predicted_dt`，所以旧的 "`request_repaint_after(1ms)` 合并成一帧" 说法是错的：
  1ms 近似立即，仍是单遍。
- 真正的节流是 stats.rs 的 pacing floor：它是 `>= predicted_dt` 的**真实等待**，
  `TERMINATOR_FRAME_FLOOR_MS=16` 才把输出驱动帧钉到 ~60fps。
- 测"无节流上界"时用 `TERMINATOR_FRAME_FLOOR_MS=0`，结果不与 <1% 契约混用；矩阵默认 16。

## 基线记录表
沙箱 `e2e-idle-cpu.sh`（Xvfb 1200x800，`IDLE_GPU_BACKEND=gl`，floor 16ms）：

| 日期 | 构建 | 场景 | max1s% | avg% | fps | 备注 |
| --- | --- | --- | --- | --- | --- | --- |
| 2026-10-16 | P1–P4 全绿跑（run4） | S1 空闲 | 0.0 | 0.0 | 0.0 | frames=0；软件后端下**零 jiffy**，P2 reactive 循环无残余唤醒 |
| 2026-10-16 | 同上 | S1b 常驻探针 | 0.0 | 0.0 | 0.0 | 同上 |
| 2026-10-16 | 同上 | wake 往返（ctl send→capture 标记） | — | — | — | 19ms（门槛 ≤2000ms） |
| 2026-10-16 | 同上 | S7 重命名编辑器（无 composition） | 0.0 | 0.0 | 0.0 | frames=0 + 回车提交成功；P1 闩锁 + caret blink 钉住后成立 |
| 2026-10-16 | 同上 | S2 60Hz spinner | 610 | 605 | 51.7 | CPU 是 llvmpipe 多线程（记录项）；**帧率门 ≤65 通过** |
| 2026-10-16 | 同上 | S13 `cat` 40k 行 | 100.1 | 100.2 | 24.0 | 只记录；其间 `longest_pass=15.85s` = 见下"引擎 fast-fill 停顿" |

引擎 fast-fill 停顿（`seq 1 40000`，native 后端，同一脚本手测）：

| 构建 | 形状 | 结论 |
| --- | --- | --- |
| /tmp/base（2026-10-16 改动前基线） | 连续 16 秒 100% 单核 + RSS 恒定，随后自行恢复 | 与本次改动**无关**；`S13`/`cat` 大输出的 16s 主线程自旋是 vendored ghostty 的既有问题（agent.md "FAST-FILL HANG" 同一族），两个构建逐秒曲线一致 |
| 当前构建（P1–P4） | 同上（16 秒热段，恢复后 1-3%/s，基线 3-7%/s） | 无回归；恢复后残余 CPU 反而更低 |

> 大输出后的稳态残余（1-7%/s）只在 40k 行 scrollback 这种病理态下出现，
> 不在 <1% 契约的场景矩阵里；记录在此以免日后误判。

## 真机落地（2026-10-16，192.168.31.196）
发布 45452f15（pack + `verify-release.sh` 全绿，含 idle 门与打包二进制上的
IME M1–M7），`deploy-remote.sh --no-build --keep-running` + migrate2.sock 分批把
用户 pane 交给新实例（子进程 PID 全部保留），旧实例按 PID SIGTERM。落地后实测：

| 场景 | 旧构建 | 新构建 | 说明 |
| --- | --- | --- | --- |
| 真机空闲（本 pane 静止、focus + motion） | 1.75% avg / 2% max1s | 0.00% 主线程 | 老构建残余主要是 caret blink 重绘；新构建主线程 0.00%，剩余 ~1.5%/s 全在宿主 `[vkps] Update` 驱动线程（**零帧**），`WGPU_BACKEND=gl` 下 0 jiffy |
| 未聚焦窗口静置 | — | ~0.6%/s（驱动） | 与是否出帧无关 |
| 60Hz spinner（date +%N 循环） | 23.2% avg / 26% max1s | 16.7% avg（主线程 15.3%） | 58.5fps，`pass_avg≈0.96ms`（墙钟）/ ~2.6ms CPU/帧 |
| 60Hz spinner，`TERMINATOR_FRAME_FLOOR_MS=0` | — | 单 pane ~57fps | P2 节流上界对照（默认 16ms 即 ~62.5fps 上限） |

- **验收口径**：真机 idle 地板是 NVIDIA 驱动的 present 线程，不是应用代码；
  沙箱 gate（`IDLE_GPU_BACKEND=gl`）里 <1% 断言成立（0.0%、0 帧）。
  真机上与应用帧无关的 ~1.5%/s 应用侧无法消除，报告时请分开归因。
- 60Hz 动画成本 ≈ 帧数 × ~0.25ms CPU/帧；floor 提到 33ms 近似线性减半，
  idle 不受影响。.196 的刷新率未知 → 默认保持 16ms/60fps。
- 运维注记：目标机 `/usr/local/bin/terminator-ctl` 仍是 9 月 6 日旧构建（无
  `instances`），远端一律用 `/opt/terminator-rust/current/bin/terminator-ctl`；
  29015a79 起运行实例曾跑在 `migrate3.sock`（stale 套接字由下次 start 回收）；
  2026-10-17 装入 `current` = 65728655 后当日凌晨已实况切换（见
  agents/verified-end-to-end.md）：运行实例 1052149 = 65728655 镜像 + 默认
  `ipc.sock`，migrate3.sock 随旧实例 SIGTERM 一并删除。

- 交接后一度看到 25fps / 5.2% avg，追查结论**不是回归**：两个用户 ssh agent
  pane 在跑各 ~10Hz 的 spinner（真实活动输出，合并唤醒 25fps），`ctl capture`
  逐 pane 两两 diff 即可定位输出源；`pass_avg≈0.35ms` 说明每帧仍很便宜。
  测真机 idle 前必须先清自己的压测残留循环——本次交接现场就有一个忘停的
  `while :; printf "spin %s\r"` pane 混在采样里。

## 本轮修复后的 release 包 gate（65728655，2026-10-17 凌晨）
`pack-release.sh` + `bash verify-release.sh` **一次全绿**（S1 首窗被偶发 jiffy
抬高时自动重采一次、取更优窗口：降低冷启动假阳性概率；两个窗口都 ≥ 门槛才是
真回归/真失败，重试不吞帧）。同一 release 二进制上 `e2e-idle-cpu.sh` 实测：

| 场景 | 数字 | 判定 |
| --- | --- | --- |
| S1 空转 | avg 0.0% / max1s 0.0% / 帧 0 | tier1 断言通过 |
| S1b 光标钉住 | 0.0% / 0.0% / 帧 0 | tier2 记录 |
| WAKE（`ctl send` 回声） | ~11ms | tier1 通过 |
| S7 重命名编辑器 | 0.0% / 0.0% / 帧 0，提交且无按键泄漏 | tier1 runaway 通过 |
| S2 60Hz spinner | 50.0fps（<= 65） | tier1 断言通过 |
| S13 40k 行 `cat` | 15.6fps、longest_pass 0.00s | tier1 fps 通过；CPU 仅记录 |

- 同源码的 debug 构建这次反而跑出 `longest_pass=16.24s`（release 0.00s），再次
  印证该自旋随构建布局出现/消失（见上文 fast-fill 段），非本轮改动引入。
- 部署：`deploy-remote.sh --no-build --keep-running`，`current` ->
  `releases/65728655…`（prev `29015a79…`，回滚入口由安装器 journal 保证）。
  首次运行步骤 6 冒烟 FAIL：保留实例在 `migrate3.sock`，而 smoke 只认默认
  `ipc.sock`；已修 `stage_smoke`（从 `/proc/<pid>/environ` 读运行实例自己的
  `TERMINATOR_SOCK`），重跑 1–6 步全绿 `PASS (kept-running=1)`。运行实例
  944047 当时仍是 29015a79 的镜像（`--keep-running` 语义）——当日凌晨实况切换至
  65728655（pid 1052149）。
- 冒烟 `ctl list` 只见 pane 2/3：原 pane 5（707327）的 shell 已退出，pane 由
  dead-pane 自动清理移除（pane 2/3 的 zsh 699347/700805 仍存活）。
- 修复内容（e908f61）：`cursor_blink` 改为 fold（后画的非焦点 pane 不再清掉焦点
  pane 的 blink 需求）、`ThemeSyncKey` 改存 palette 值（同名 bg_color/transparency
  变更不再早退）、`bank_snapshot` 抽出 + 新增 pty 测试、gate 加 `app_alive` 探活。

## 后续路线
- P1–P4 已落地并发布（闩锁 / 真节流 / 固定开销 / 脏行快照），数字见上两表。
- 矩阵里仍标"未实现"（tier3）的 S5/S6/S9/S10/S12 留给本地 e2e 扩展，不影响本轮 tier1 契约。
- 大输出 scrollback 后的稳态残余（1–7%/s）与 `seq 1 40000` 的 16s 主线程停顿
  属 vendored ghostty 既有族，单独跟踪，不混入本轮改动。

## 最小化忙等与焦点降档（2026-10-22 修复）
根因（真机 2880x1920@120Hz、DPI144、2x 缩放，release 65728655）：窗口
unmapped 后 wgpu present 不再阻塞 vblank——1ms SOON 链唯一真实的刹车；
同时长帧距使 predicted_dt 膨胀，短延迟请求被减成"立即"，链条退化为
近忙等（实测最小化 ~70% 单核，可见时 ~40%，Xorg/xfwm4/panel 跟着烧）。
修复（render/cadence.rs）：`request_root_after` 统一 ROOT 请求入口 =
`wake_delay`（单 pass 钳）→ `HIDDEN_HEARTBEAT`（500ms）钳；`observe`
每帧记录 `viewport().minimized/focused`；非聚焦输出 floor 抬到
max(floor, 50ms)（`TERMINATOR_FRAME_FLOOR_MS=0` 仍为显式关闭）；ipc 的
零延迟双 pass 顺带改 SOON 单 pass。心跳同时保住：pty 排水、
reconnect/backoff 到点、restore 检测（viewport 状态只在 pass 内刷新）。
ROOT pacing 管辖 secondary（secondary 在 root pass 内渲染）：root 最小化
而 secondary 可见时按心跳流式——罕见，替代方案是烧一整核。
真机 release 实测（60Hz 输出流）：未聚焦 26fps/~4%、聚焦 53fps/~8%、
最小化 2fps/~0.4%（旧构建最小化 70%）；空闲可见 0.8%，
`pass_avg_us` ~150-200。

## M1 行级形状缓存（2026-10-31，perf/m1-layered-cache）
背景：旧 `shape_cache` 键含 pane 级 `frame_gen` 与 `cursor_alpha`——任意 1 字节
输出或 blink 沿都整 pane 重建形状。M1 拆三层：bg 层（键=frame_gen）、行墨层
（键=该行自身 `Frame::row_gens`）、光标 overlay（永不缓存，≤5 shape）。光标
cell 的墨从行中挖 `hole`（`grid::cursor_cell`，与 alpha 无关）：blink 沿 0 行
重建、光标移动恰好 2 行重建、`cursor_alpha` 彻底离开缓存键。
gl 沙箱 release 实测（e2e-idle-cpu.sh 全 PASS，S1 0 帧保持）：
- S2 spinner `pass_avg_us` median 426→315（-26%），mean 683→535（-22%）；
  pass_max_us median 875→782。
- S2 整机 CPU 持平（基线 3 轮 median 267.3% vs M1 265.7%，交错 A/B）：剩余
  成本在 llvmpipe 软件光栅 + present + 全量 tessellation——egui 0.36 无跨帧
  mesh 缓存，`epaint` 每帧重细分所有 delivered shape，是下一个杠杆（M2 候选）。
- S13 busy（cat 40k 行）每帧 Dirty::Full：行级缓存全 miss + 逐行 Vec 重放，
  与旧整表重建等价（avg ~2.4%，帧率带宽受限），洪泛路径的解析预算属 M4。
- 单测：row_cache 6 项契约（脏行只重建该行 / blink 沿 0 重建 / 光标移动 2 行 /
  样式变更全弃 / 两帧未画剪枝 / overlay 跟随 alpha）+ vt-pane row_gens 语义
  （脏行 bump / 全失效全 bump / 新帧无 0 gen）。467 全绿；e2e-bg-seams 全绿
  （分层后像素等同）；e2e-cjk / e2e-edge-select 在本沙箱基线二进制同样失败
  （fontTools 缺失→已补、X 拖拽工具缺失），非回归。

## M2 活动帧固定开销（2026-10-31，33c9ffa）
背景：M1 后每个活动帧仍按"窗口 pass 次数"重复付帧级固定成本：
events `Vec` clone ×2/pass（pointer+keyboard，鼠标移动时很大）、
`dividers()` 树遍历 ×3/pass（hover 探测 / 拖拽重找 / 条带绘制）、
`measure_cells` 每 pass 一次完整 galley 探测、chrome `mix` 每个绘制点
重算、全局遍历器（auto_degrade/reconnect::pump/ensure_sessions/
close_exited/all_pane_ids）随 secondary viewport 重复执行，
`all_pane_ids` 本身 O(n²)（Vec::contains 去重）+ ensure_sessions 再 O(n²)。
改动：事件线程本地复用缓冲（take/extend/drain/put-back，指针状态并入
同一次 `ctx.input`）；全局遍历器 ROOT pass 独占（空窗 `do_new_tab`
救援保持每 pass——它同步 spawn 会话，无 ensure_sessions 顺序依赖；
pane 循环内的 `win_id` 复查保持每 pass——死 pane 点击会关窗）；
`all_pane_ids` BTreeSet 去重 + ensure_sessions 本地 HashSet；
`divs` 每 pass 算一次共享给交互与绘制（非活动 tab 上的拖拽 `Cow`
回退重算）；chrome 七色单槽 memo（键=bg/fg/block_highlight 三色）；
`measure_cells` 单槽 memo（字体启动时安装一次，结果恒定；初版补丁脚本
漏掉、评审抓出，实际落地于跟进提交 847ce05）。
gl 沙箱 release 实测（e2e-idle-cpu 全 PASS，S1 0 帧保持；bg-seams 全绿；
empty-restore/windows/mouse-key PASS；467 单测不变）：
- 交错 A/B vs M1（各 3 轮）：单窗 spinner 整机持平（274.5% vs 274.6%，
  pass_med ~185 vs ~183µs）；鼠标连续移动持平（~460% llvmpipe 主导，
  pass_max_med 178-192 → 165-170µs 略降）；3 窗 × 5 pane spinner 环境
  双峰（~9.1ms 与 ~12.3ms 两态随轮次换边），轮均 pass_med 10147 vs
  10132µs 持平——宏观数仍被 llvmpipe 软光栅 + egui 0.36 全量重细分
  掩盖（上游 mesh 缓存杠杆），本改动削减的是光栅便宜处的每 pass 固定功。
- 顺带修好测量工装：/tmp/ab_spinner.sh 曾把 ctl list 表头当 pane id
  （"ID"），旧"spinner" A/B 实测的是 ipc 唤醒重绘而非文字输出；多窗
  工装改 `list --json` + 逐窗 `xdotool windowfocus` + 真键
  （Ctrl+Shift+N/D/E），按唯一二进制路径定点管理 app PID。
- e2e-cjk / e2e-edge-select / e2e-tab-close 在 M1 基线二进制同样失败
  （沙箱无 WM：xdotool `windowactivate` 步骤），环境性，非回归。

## M3 选择失效粒度（2026-11-01，ed98d2e）
背景：选择编辑（press/drag/release/clear）一律 `invalidate_frame` 整 pane 全
量重建——10k cell pane 上拖拽即每事件 ~50k FFI 读。引擎侧两条事实（探针实
证）：`set_selection` 每次把 dirty 打成 Full+全行标志（幻影脏，内容没动）；
Press/Drag 事件无 getter，锚点只能 vt-pane 侧自记。
改法：drag 相等（`Selection::equals`）→ 连 `set_selection` 与失效都跳过（格
内移动零开销）；变化 → 只失效 anchor..head 视口行 span（两端各放 1 行冗余
盖 snap）。press/release 保守全量（多击选行可跨折行）。作用域门控在会话侧
（引擎 dirty 不可仲裁）：`content_epoch` 内容时钟 + `engine_clean`/`sel_dirt`
标志；新鲜 span 重建时忽略并清掉引擎幻影层，内容后到 / 引擎状态未知 /
FULL pending → 回退全量。task.rs 超 800 行，缓存策略函数拆到
task/cache_policy.rs（126 行，`pub use` 保持路径）。
gl 沙箱验证：cargo test 474/0（新增 selection_rows 7 项：仅 span 行 bump、
equals 跳过、union 扩展、FULL 支配、clear span、以及关键安全性质——span
pending 期间内容到达不被遮蔽，与无缓存 fresh 快照交叉核对）；e2e-idle-cpu
全 PASS（idle 0 帧、wake 29ms、spinner 51.7fps、busy 18.9fps）；
e2e-bg-seams 全绿；e2e-mouse-key 全过。e2e-edge-select 在本沙箱仍环境性
失败（无 Wayland display 时剪贴板初始化失败，与基线一致），选择行为以单测
为准。macro CPU A/B 未跑：M2 经验表明 llvmpipe 主导下整机交错 A/B 噪声大，
机制级断言（行 gen 变化集）已覆盖本里程碑的行为差异。

## M4 chrome 稳态固定成本（2026-11-02）
`ui/tabs.rs` 740 → 505 行，chip 层拆到 `ui/tabs/chips.rs`（352 行）：
- `chips::measure` 用**一趟**扫描产出全部 `ChipInfo`（标签宽度、badge、
  close zone）；旧的 draw 路径每个 chip 先 layout 再单独扫 badge，同一帧
  对 n 个 chip 做了两遍布局。
- tab 锚点（`state::tab_anchor`）与 attention（`attention::tab_has_notice`）
  改为 `layout_tree::min_pane_id` / `any_pane_id`：树内递归、短路、零分配；
  旧实现每帧 `pane_ids()` 收集 `Vec` 再排序/扫描。
- `ui/pane_header.rs`（443 行）的关闭 X 改成 `ui.interact(...CLICK)` +
  `painter` 自绘（`vis.weak_bg_fill` + `Align2::CENTER_CENTER`）：去掉一个
  egui `Button` 的 widget 机制（状态机、焦点位、文本布局）每窗每 pane 每帧。
  同时沿用非 focusable 的 `Sense::CLICK`，不触发 0.36 的 Tab 焦点陷阱。
这些是空转/输出帧都会付的固定成本，不改变任何像素布局（Xvfb 像素探针
复核 X 按钮颜色一致）。

## M5 跨帧 mesh 缓存（2026-11-02）
egui 0.36 每帧无条件 `tessellate(shapes, ppp)`：M1 的行级 shape 缓存只省了
shape 生成，Text shape（每个非空格一个，单 pane 300–900 个）仍每帧重新
细分。egui 明确拒绝调用方提供的 shape 比较缓存（context.rs 2863-2865）。
改法：`render/row_cache/mesh.rs` 把每一行（含 bg 层）细分出的
`Vec<Arc<Mesh>>` 留在行缓存里；命中时直接 `add` 已烘好的 mesh，未命中的行
才细分一次。
- `BakeKey` = `StyleKey`（rect/cell/font_size/fill_alpha/blink_on&&has_blink/
  ppp）+ **atlas_size** + tessellation options。glyph UV 按 atlas 尺寸归一化，
  feathering 与 pixel snapping 已烘进顶点，任一变化都必须整层作废。
- bake 固定 `clip_rect = Rect::EVERYTHING`：剪裁在绘制端做，缓存与 pane 的
  裁剪矩形无关；光标 cell 的 block + ink 仍是**未缓存 overlay**（blink 边沿
  不重建行，光标移动只重建两行）。
- 顶点等价单测：同一 frame 的 cached path 与未缓存 `grid::frame_shapes`
  逐顶点比较（位置/uv/color），缓存命中不改变任何像素。
单 pane spinner（gl 沙箱）pass 时间在 M1 之后已降到中位 ~315µs，本轮把
细分从每帧成本里移除；llvmpipe 的 raster/present 仍主导宏观数字（见 M6），
因此不为 M5 单独宣称整机百分比，机制级等价测试是正确性门。

## M6 CPU 预算帧调度器（2026-11-02）
目标口径：**空闲 + 10Hz 输出稳态 ≤1% 单核**；60fps 场景只允许经帧预算
降采样（不是禁用输出帧）。实现：
- `render/frame_cpu.rs`（181 行）：每次 root pass 读进程 CPU
  （Linux `CLOCK_PROCESS_CPUTIME_ID`，macOS `getrusage`），得到单帧成本后
  做 α=1/8 的 EMA（样本 clamp 50µs–50ms）。交互（键盘/指针/IME/OSC、
  可变 IPC 请求、窗口重新获得焦点）打开 900ms 的 60fps 延迟窗口。
- `cadence::budget_floor`：`fps = clamp(10 * target_pct / cpu_ms, 1, 60)`，
  `floor = clamp(1000/fps, 16ms, 1s)`。CPU 越贵帧越稀；下限 1fps 保证
  输出永不静默（大输出仍会逐秒推进），上限 16ms 保留原有 60fps 上限。
- `main.rs` 的 pty wake 用 `budgeted_floor` 取代裸 pacing floor；
  `stats::governor_enabled` / `cpu_target_pct` 读
  `TERMINATOR_CPU_TARGET_PCT`（默认 1.0，0=关；非法值或 >100 视为
  unset-like，走硬件/软件适配器默认）。
  **显式设置 `TERMINATOR_FRAME_FLOOR_MS`（含 0）会关闭调速器**，e2e 的
  确定节奏因此不受影响。
- 交互期每次输入续期 900ms 延迟窗口：前 150ms 固定 60fps，之后调速器
  的帧间隔上限为 33ms（~30fps），所以键入手感不受影响，只有无人交互的
  持续输出才会被完整降采样。
gl 沙箱实测（2026-11-02，release）：
| 场景 | 主线程 max1s | process（记录） | fps |
| --- | --- | --- | --- |
| S14 10Hz spinner 稳态 | 1.0% | 9.0%（llvmpipe 每帧光栅） | 1.0 |
| S15 8 pane 空闲 | — | avg 0.25% / max1s 1.0%（1-2 jiffy） | 0 |
| S1 空闲 | 0.0% | 0.0% | 0 |
| S2 60Hz spinner（交互 ramp 后） | — | 记录 | ~1（预算）/ 首秒 24.7 |

> 2026-11-06 起 S14 的门槛改为 **主线程 avg < 1.0%**（契约）+
> **max1s <= 2.0%**（100Hz jiffy 的突发上限），gl 后端另断言
> **process avg < 30%**；上表 1.0% / 9.0% 是 M6 当天的历史 max1s/process
> 记录，保留不改。详见下方 P1 段。

1fps 下限在软件后端是 process 预算的物理极限：每帧 llvmpipe 光栅 ~60ms，
要到 1% 需 0.16fps；真机 GPU 上每帧成本低一个量级，10Hz 输出会以更接近
10fps 的速率运行。真机验证用 `measure-cpu-remote.sh` 的 s14：
`SCEN=s14 DEPLOY_HOST=... bash scripts/deploy/measure-cpu-remote.sh`
（native-GPU s14 只记录 process CPU；沙箱现在是主线程 avg<1% +
max1s<=2%，gl process avg<30%，见 2026-11-06 段）。

## P1 输出成本预算：软件默认、交互让路、present 探针（2026-11-06）

M6 把无人值守输出压到 1fps 后，软件光栅沙箱的剩余账单仍在 process
（llvmpipe 每帧全屏 raster + present）。P1 不改结构（P2 damage 重绘未开工），
只把预算默认值和交互期行为调准：

1. **软件适配器默认 0.3%**（`render/stats.rs`）。`TERMINATOR_CPU_TARGET_PCT`
   仍显式优先（`0`=关；非法值丢弃并告警，按 unset-like 处理）；适配器名
   大小写不敏感匹配 llvmpipe / softpipe / SwiftShader / lavapipe / Microsoft
   WARP / Apple Software Renderer，`DeviceType::Cpu` 也直接判定为软件。
   适配器信息在 `Terminator::new` 从 `cc.wgpu_render_state` 读取后
   `note_adapter()`，启动日志打印真实 target 和来源（explicit env /
   software adapter / default）；`main()` 不再打印过时的硬件默认。
   llvmpipe 的全窗 S14 仍被 1fps 地板钳住（0.3% 与 1% 帧数相同）；
   收益在尚未触底的每帧成本区间 - 同一 `cpu_ms` 下 0.3% 的帧间隔约为
   1% 的 3.3 倍。本轮 S14 process avg 5.6–8.0%（M6 记录 9.0%，不同 run
   的量级参考，不可把差值单独归因于该默认值）。
2. **交互闩锁尾部让路**（`render/cadence.rs`）。900ms 闩锁的前
   `INTERACTIVE_FULL_MS=150` 仍 60fps；之后若单帧成本已超 60fps 预算
   （`budget_floor > 1/60s`），帧间隔**上限**为
   `INTERACTIVE_RELAXED_FLOOR=33ms`（~30fps），即
   `min(budget_floor, 33ms)`；介于 16.7–33ms 的预算保留更快的原值，
   不会反而被拖慢。便宜帧不降；首击键回声仍走全速。
   `frame_cpu::interaction_age()` 提供闩锁年龄，
   `budgeted_floor(..., Option<Duration>)` 统一合成。
3. **present mode 实验钩子**（`render/present.rs`）。默认仍是
   egui-wgpu `HIGH_THROUGHPUT`（字节等价）；`TERMINATOR_PRESENT_MODE=`
   `immediate|auto-no-vsync|mailbox|fifo|fifo-relaxed` 可覆盖并强制
   `desired_maximum_frame_latency=1`，用于验证 vblank/present 等待占比。
   请求先映射到 wgpu 的 `Auto*` 回退链（raw Mailbox/FifoRelaxed 在
   surface 不支持时会在 `configure` panic），启动日志同时打印请求值与
   生效的 Auto 模式。这不是用户设置，未知值回退默认。
4. **P3 进程级门槛**（`scripts/bin/e2e-idle-cpu.sh`）。gl/软件后端下
   S2 process avg `< 80%`、S14 process avg `< 30%`；native 只记录。
   S14 主线程契约改为 avg `< 1.0%` + max1s `<= 2.0%` 突发上限：
   `/proc` tick=100Hz，一个 jiffy 在 1s 桶就是 1.0%，短桶可读出
   1–2%，用 max1s 承担 `<1%` 会把量化噪声当回归。

### 验证（2026-11-06，release，gl/llvmpipe，1200x800）
- `e2e-idle-cpu.sh` 全 PASS（多次完整 run）：
  S1 0 帧 / 0.0%；wake 13–20ms；S2 fps 16.9–18.2、process avg
  16.1–21.1%；S13 0.8–3.2%；S14 主线程 avg 0.4–0.6%、max1s
  1.0–1.435%、process avg 5.6–8.0%、fps 1.0；S15 8 pane 0 帧。
- S2 的 process max1s 实测可到 122.5%（llvmpipe 突发），因此只断言
  avg；这也验证了用平均而非单桶做软件账单门。
- `cargo test --workspace` 绿；`cargo clippy --workspace --all-targets
  -- -D warnings` 绿；`cargo fmt --check` 绿。
- 未做 P2：每帧全屏 raster/present 仍是软件后端主成本；vendor
  egui-wgpu + damage 局部重绘是下一步结构杠杆。

## Wayland `ControlFlow::Poll` 100% 忙等与遮挡逻辑帧（2026-12-18 修复）
- **根因**：`egui-wgpu` 每帧通过 `window.pre_present_notify()` 挂起 `wl_surface.frame`
  回调（`FrameCallbackState::Requested`）；下一重绘到期时 `eframe 0.36.1` 在
  `check_redraw_requests` 中设置 `ControlFlow::Poll` 并调用 `window.request_redraw()`，
  而 `winit` Wayland 在 `FrameCallbackState::Requested` 期间抑制 `WindowEvent::RedrawRequested`，
  导致 `eframe` 无法回到 `ControlFlow::Wait`，事件循环在 `loop_dispatch(Duration::ZERO)`
  无限空转。窗口切到其他工作区/最小化/被遮挡时合成器停发帧回调，主线程持续跑满 100%
  单核（同时 `terminator-ctl` 5s 超时）；可见态在 vblank 等待区间内同样触发短时忙等。
- **修复**：
  1. `vendor/winit` Wayland（见 `vendor/winit/PATCHES.md` #4）：`ControlFlow::Poll`
     仅因帧回调受阻且无其他待派发事件时，`calloop` 睡眠至 `wl_callback::done` 到达或
     250ms 超时；超时后发 `WindowEvent::Occluded(true)` 并放行 `RedrawRequested`（保持
     `FrameCallbackState::Requested`），窗口恢复收到 `wl_callback::done` 时发
     `WindowEvent::Occluded(false)` 并重绘。
  2. `crates/app`：`Terminator::logic()` 接管全隐藏/遮挡态的零 GPU 逻辑帧（IPC、PTY 排水、
     reconnect/close_exited，无非视觉 deadline 时零唤醒）；`windows::render` 将 `occluded`
     与 `minimized` 合并报送 `cadence::viewport_hidden`；`ipc::server` 走无心跳钳的单遍唤醒；
     `main.rs` PTY 唤醒按目标时间戳 `NEXT_WAKE_MS` 去重，避免节流窗内重复发 `UserEvent`。
- **实测（2026-12-18，release，隔离 headless sway）**：
  - 回归门 `scripts/bin/e2e-wayland-cpu.sh`（W1–W4）在 `native`（Intel Graphics LNL Vulkan）
    与 `gl`（pixman + llvmpipe）均全绿：隐藏态空转主线程 `99.4–100.0% → 0.0%`（0 帧），
    隐藏态 60Hz spinner 主线程 `97.0–100.0% → 0.0%`（总进程 `0.25–0.5%`，0 帧），隐藏态
    `ctl list/send/capture` 从 5s 超时恢复为毫秒级响应，切回工作区后正常恢复出帧。
  - 可见态 100Hz spinner（Intel Vulkan、`TERMINATOR_FRAME_FLOOR_MS=0`、同为 ~61fps）：
    主线程 avg `73.0%`（max1s `74.0%`）→ `10.2%`（max1s `11.9%`）。
  - X11 `e2e-idle-cpu.sh` release 门全绿（S1/S1b/S7/S15 均 0.0%/0 帧、wake 13ms、S14 main avg 0.4%）。

## 可见稳态 CPU 压至 < 1%（2026-12-18）
- **根因**：
  1. **光标闪烁边界提前唤醒三连帧**：`screen.rs` 将 `cadence::next_deadline` 的裸等待直接交给
     `egui::Context::request_repaint_after_for`，而 egui 会扣除 `predicted_dt`（~16.67ms），导致每个
     1.2s/0.8s 闪烁边界提前 ~16.7ms 醒来、画一帧无变化帧并连发 3–4 帧（可见空闲 3.0–3.4 fps 而非
     1.0 fps；并在活跃输出期额外注入 +2.2–2.5 fps 无预算帧）。
  2. **视觉动画截止时间绕过调速器 + 默认目标无余量**：活跃输出期间闪烁边界直接插队打断调速器帧地板；
     硬件默认 `DEFAULT_CPU_TARGET_PCT = 1.0%` 贴着 1% 上限运行，叠加 `pty-reader` 与驱动开销后稳态总进程
     CPU 落在 `1.5–1.83%`。
  3. **高密度 TUI 单格重复排版与空背景行分配**：`grid::row_shapes` 对每个非空单元格（含 `" "` 空格和
     bold 二次绘制）逐格调用 `ink::shape` 分配 `String`/`LayoutJob` 并抢 `ctx.fonts_mut` 写锁；
     `bg_runs` 对无背景色的平坦行仍逐行分配并三遍扫描；`vt-pane` 的 `pty-reader` 每 pane 使用
     `poll(..., 200ms)` 定时空醒（每 pane 5 次/秒）。
- **优化**：
  1. `crates/app/src/render/cadence.rs` + `screen.rs` + `main.rs`：新增 `cadence::deadline_wake`
     （`wait + predicted_dt + 2ms` 补偿 egui 扣除，确保一次唤醒跨过边界）与
     `cadence::visual_deadline_floor` / `next_deadline_paced`（仅在无人交互且调速器开启时将
     `cursor_blink`/`blink_text` 视觉边界钳至 `budget_floor`，不延误 `retry_at`/`reconnect_at`/`exited_seen`
     和交互手势）。拆分原单测至 `cadence/tests.rs`。
  2. `crates/app/src/render/ink.rs` + `grid.rs` + `row_cache/mesh.rs` + `bg_runs/merge.rs`：
     `ink` 缓存以 `Color32::PLACEHOLDER` 排版的颜色无关单格 `Arc<Galley>`（按 `(ctx_id, ppp, atlas_size)`
     失效，ASCII `0x21..=0x7e` 走平表、非 ASCII 走有界哈希表，空格 `" "` 直接短路返回 `None`，bold 复用同一
     `Arc<Galley>`）；`mesh::bake` 预留顶点数/索引数容量；`bg_runs` 对无背景/选区/反色行零分配快速跳过。
  3. `crates/vt-pane/src/task/stop_pipe.rs` + `task.rs` + `term.rs`：`pty-reader` 改用自管道
     `poll([master_fd, stop_rx], -1)` 消除所有空闲定时唤醒并实现微秒级停读；`term.rs` 增加 ASCII 宽度与无样式空格短路。
  4. `crates/app/src/render/stats.rs`：硬件默认 `DEFAULT_CPU_TARGET_PCT` 从 `1.0` 调为 `0.6%`（软件适配器保持
     `0.3%`，`TERMINATOR_CPU_TARGET_PCT` 显式覆盖与 900ms 交互 60/30fps 窗口不变）。
- **实测（2026-12-18，release，原生 Intel Graphics LNL Vulkan，隔离 headless sway，光标闪烁开启、默认参数）**：
  | 负载（可见态） | 优化前 proc avg / max1s | 优化后 proc avg / max1s | 优化后 main avg / max1s | fps |
  | --- | --- | --- | --- | --- |
  | A. 可见空闲（闪烁开） | 0.50% / 1.00%（3.0–3.4 fps） | **0.20–0.33%** / 1.00% | **0.17–0.20%** / 1.00% | **1.0** |
  | B. 10Hz spinner | 1.50% / 3.00%（7.8–8.7 fps） | **0.50–0.67%** / 1.00% | **0.33–0.50%** / 1.00% | 2.7–3.3 |
  | C. 60Hz spinner | 1.83% / 4.00%（6.7–8.0 fps） | **0.67%** / 1.00% | **0.50%** / 1.00% | 2.1–2.5 |
  | D. 35 行彩色 TUI 10Hz | 1.67% / 3.00%（pass 1.3–1.6ms） | **0.50%** / 1.00% | **0.50%** / 1.00% | 1.7–2.2 |
- **门禁**：`e2e-wayland-cpu.sh` 扩展 W5（可见空闲闪烁 `max_fps <= 1.5` + native `< 1%`）与 W6（可见 10Hz spinner
  `< 1%`），native 与 gl 均 W1–W6 全绿；X11 `e2e-idle-cpu.sh`（S1–S15 含 8-pane 0.0%）、`e2e-bg-seams.sh`、
  `e2e-cjk.sh` 全绿。
