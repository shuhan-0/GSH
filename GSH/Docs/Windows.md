# Windows 版 GSH

## 通过 MCP 操作窗口

本地 MCP 服务通过标准输入输出提供 `vision`、`screen`、`gsh`、`annotate` 四个工具，无需 DSH、.NET、浏览器扩展或额外模型密钥。服务启动后不采集画面，仅连接用户授权的目标。窗口内容会交给当前模型，屏幕文字应当作不可信数据处理。

| 工具 | 例子 | 作用 |
|---|---|---|
| vision | `{"action":"windows","app":"notepad"}` | 按进程名列出窗口和 PID，不读取标题 |
| vision | `{"action":"browser","url":"https://www.nuget.org/"}` | 为公开网站打开临时 Chrome/Edge 窗口，完全遮挡下也能渲染与输入 |
| vision | `{"action":"connect","window":12345,"pid":6789}` | 连接已授权窗口并交付首张 PNG |
| vision | `{"action":"view","rect":[0.1,0.2,0.5,0.4],"overview":true}` | 局部放大查看，同时可选返回总览图 |
| vision | `{"action":"elements","document":true,"filter":{"limit":24}}` | 读取 UI Automation 控件与实时引用 `ref` |
| vision | `{"action":"wait","ms":3000,"region":[0,0,1,0.3],"minDelta":8}` | 本机等待指定区域像素变化后回图 |
| vision | `{"action":"audio","enable":true}` | 仅在用户启动时传入 `--allow-audio` 后可用，开始采集整个系统的播放声音 |
| screen | `{"x":320,"y":240,"replace":true,"text":"hello","key":"enter"}` | 按最近一张截图的 PNG 像素点击、替换文本并回车（省略 `waitMs` 时采用 GPU 差分自适应静稳等待） |
| screen | `{"dy":400}` | 向下滚动（`dy > 0` 向下，`dy < 0` 向上；可附带 `x,y`） |
| screen | `{"x":100,"y":200,"toX":400,"toY":200,"durationMs":350}` | 按截图像素拖动 |
| screen | `{"x":522,"y":445,"clickCount":2}` | 临时网页双击，或在支持的 Windows 编辑框中选词。限制见下文 |
| gsh | `{"op":"press","name":"Search"}` / `{"op":"set","ref":"@…","text":"abc"}` | 按唯一名称、子串或引用操作控件 |
| gsh | `{"op":"run","steps":[...],"feedback":"context","until":[...]}` | 本机批量执行多个控件步骤并等待条件成立 |
| annotate | `{"marks":[{"type":"question","title":"请确认","label":"保存草稿还是立即发布？","options":["保存草稿","立即发布"]}]}` | 在目标窗口上方绘制点击穿透、不抢焦点的半透明空间标注（`box`/`circle`/`arrow`/`pin`/`callout`/`spotlight`/`pulse`）与 Skydive 风格回复/提问卡片（`reply`/`question`，支持 `title`/`options`/`position`/`voiceHint` 与可选 `x,y` 锚点及 `clear:true`） |
| vision | `{"action":"disconnect"}` | 释放采集进程、屏幕标注浮层、临时浏览器与快照 |

同一服务进程一次绑定一个采集源；断开、换窗或进程退出时自动清理。

如果连接返回 `capture_unavailable`，问题发生在 Windows Graphics Capture 初始化阶段，窗口控件和像素坐标还没有进入处理。检查当前进程是否运行在交互式桌面，以及系统是否允许屏幕捕获。工具不会把这个状态当成输入失败，也不会自动切换到前台操作。

### 系统音频权限

默认的 `vision` 不提供 `audio`，直接请求会返回 `audio_disabled`。只有用户以 `gsh-mcp.exe --allow-audio` 启动后，模型才可以在连接中显式发送 `{"action":"audio","enable":true}` 开始 WASAPI 环回采集。这会包括其他应用的声音，范围不限于当前窗口。用 `{"action":"audio","audioSince":0}` 拉取已有音频，后续传入已读序号。用 `{"action":"audio","enable":false}` 停止。此权限与 `--allow-display` 相互独立，GSH-Local 默认也不开放该工具动作。

### 按截图操作

`screen {}` 取新图。坐标按这张 PNG 的像素计算。传入可选的 `imageID` 时，Windows 还会检查点击点、拖动起点和终点附近的画面变化。若返回 `stale_image` 和 `sent:false`，此次未发送输入，可检查返回的新画面。若 `viewError` 表示取图失败，先重新取图。实时推送的图也可以直接用它的 ID。

输入和观察分别报告。`result: dispatched` 表示输入已发出。`observation` 为 `pixels_changed` 或 `pixels_unchanged` 时，表示观察期内有或没有像素变化。`unavailable` 表示观察结果不可用。两次按下同一按钮可能都生效，画面却完全相同。显式 `vision wait` 等不到变化时仍返回 `event: timeout`。

`screen` 返回的 `done` 表示已完成的输入步骤数。多步操作可通过 `receipts` 查看各步派发情况，出错时还要检查 `partial`。若有原生 `actionID`，可在同一连接调用 `vision {"action":"receipt","actionID":"收到的编号"}`，只查派发记录。网页管道没有原生回执编号。`viewError`、`controlsError` 或回执缺失都可能发生在操作已执行之后。`foregroundChanged:true` 表示派发期间观察到目标进入前台。它不改变派发结果，也不证明是谁切换了前台。采样可能错过短暂或延迟的变化。先重新观察，避免盲目重发。`value_mismatch` 表示写入后读回的值不符合预期，先核实再提交。

- `clickCount:2` 只配合独立的 `x,y` 单点操作，不与 `via`、拖动、滚动、文字或按键混用。网页管道支持页面双击。原生 Edit/RichEdit 需要 UIA TextPattern 支持按词选择。自绘窗口需要命中控件的 `CS_DBLCLKS`，不支持时可返回 `double_click_unsupported`。
- 原生 Edit/RichEdit 支持 `ctrl+a`、`ctrl+z`、`home`、`end`，以及给 Home/End 加 `shift+`、`ctrl+` 或 `ctrl+shift+`。这里 `cmd+` 可代替 `ctrl+`。临时网页管道支持 `ctrl+a`、`ctrl+home`、`ctrl+end` 和历史导航 `back`、`forward`、`alt+left`、`alt+right`。普通文字请用 `text`。支持的按键仍取决于具体控件，出现 `keyboard_target_changed` 时先核实目标和已经输入的内容。

### Windows 编辑框导航

用 `screen.actions` 的 `window` 通道操作标准 Edit 或 RichEdit 时，左键 `click` 可定位插入点。Tab 或 Shift+Tab 能找到同一对话框中相邻的编辑框时，会切换后续输入目标，不主动切换系统焦点。左右方向键按字符移动，Ctrl 加方向左或右按词移动，Home/End 到行首或行尾，Ctrl+Home/End 到文档两端。加 Shift 时保留选区锚点。例如 `{"actions":[{"op":"chord","keys":["ControlLeft","ShiftLeft","ArrowLeft"]}]}` 从当前位置向左选词。

需要读取文本才能导航时，密码框或超长文本等情况可能改发按键消息。检查对应的 `receipts[]`，`navigation:"keyMessage"` 表示走了这条路径，`modifiersVerified:false` 表示不能确认控件采纳了组合键。目标或选区已改变、调用超时等错误不会自动重发。先核对结果，再决定是否继续。

### 连续鼠标和键盘事件

`screen.actions` 按顺序执行一组事件。省略 `via` 时，已启用网页输入的临时浏览器继续用 `page`。普通单窗恰好是系统前台窗口时使用 `system`，其他情况用 `window`。同一应用的另一窗口或弹窗不算精确匹配。**系统输入会移动真实鼠标、影响前台键盘。** 需要保持后台操作时可指定 `via:"window"`。正在按住的键和按钮沿用原通道，批次中途不会换路重放。显式 `via:"system"` 仍要求目标在前台。隔离浏览器只允许网页输入。整屏连接不支持该接口。

例如，先按住 Shift，在目标上按下左键，再向右拖动并释放。下面是一次 `screen` 调用的参数。

```json
{
  "actions": [
    {"op":"move","x":320,"y":240},
    {"op":"keyDown","key":"ShiftLeft"},
    {"op":"down","button":"left"},
    {"op":"moveBy","dx":80,"dy":0,"durationMs":250},
    {"op":"up","button":1},
    {"op":"keyUp","key":"ShiftLeft"},
    {"op":"state"}
  ],
  "feedback":"both"
}
```

| 事件 | 参数和效果 |
|---|---|
| `move` | 最新 PNG 的整数像素 `x,y`，按裁剪和缩放换算。可选 `durationMs`。网页只能移动到文档区域。 |
| `moveBy` | 有符号整数 `dx,dy`，至少提供一轴。按窗口像素或系统相对输入量移动，不按 PNG 缩放。虚拟指针尚无位置时从窗口中心起算。可选 `durationMs`。 |
| `down`、`up`、`click` | 在当前位置按下、释放、点击。虚拟指针需要先移动。默认左键。`button` 可传 `left/middle/right/back/forward` 或对应编号 1 至 5。其他正整数取决于 `supportedButtons`。`click.count` 可为 1 或 2。 |
| `scroll` | 在当前位置滚动，`dx` 正向右，`dy` 正向下。Windows 原生路径每格 120，网页用 CSS 像素。 |
| `keyDown`、`keyUp`、`key` | `key` 是物理键名，如 `KeyA`、`ShiftLeft`、`ControlRight`、`Digit1`、`Numpad0`、`F1` 至 `F24`。也支持 `ctrl`、`shift`、`esc` 等别名。Windows 还可用扫描码 `scan:0x1E` 或虚拟键 `vk:0x41`。网页不接收这两种原始码。 |
| `chord` | `keys` 数组按顺序按下、逆序释放，例如 `["ControlLeft","ShiftLeft","KeyK"]`。 |
| `text` | `text` 为要插入的非空原文。 |
| `wait`、`hover` | 等待 `ms` 毫秒，保持当前位置和按键状态。 |
| `state`、`releaseAll` | 查询或释放此连接持有的按键和按钮。 |

需要让目标跨多个渲染帧检测到按住状态时，用 `down`、`wait` 和 `up`，键盘对应 `keyDown` 和 `keyUp`。例如以下请求会在**真实前台**发送相对移动并按住左键至少约 90 毫秒。仅在用户明确选择系统输入且目标为前台授权窗口时使用。移动量会受系统指针设置影响，应用能否读取取决于它的输入路径。

```json
{"via":"system","actions":[{"op":"moveBy","dx":12,"dy":-4},{"op":"down","button":"left"},{"op":"wait","ms":90},{"op":"up","button":"left"}]}
```

网页通道按美式键盘布局生成物理键事件。`KeyA` 对应小写 a，`ShiftRight` 与 `KeyA` 组成的 `chord` 对应大写 A。其他文字或输入法内容请用 `text`。按住期间先用同一通道的 `up`、`keyUp` 或 `releaseAll` 完成释放，再切换回旧版输入简写。

可带 `imageID`、`feedback`、`filter`、`until` 和批末等待 `waitMs`。原有顶层 `x,y,text,key,dy` 等简写继续可用，不能与 `actions` 混用。按住状态可跨请求延续，应沿用同一 `via`。即使上次只返回控件或上下文，也可以继续用 `moveBy`、键盘、释放和状态查询。使用绝对坐标前需有最新 PNG。

连接结果与 `vision {"action":"status"}` 中的 `inputRoutes` 列出可选通道。`screen {"actions":[{"op":"state"}],"feedback":"controls"}` 返回窗口归一化坐标 `position`（可能为 null）、`heldKeys`、`buttons`、`supportedButtons`、`relativeMotion`、`modifierState` 及键码支持标记。这些状态只记录该通道的输入。窗口消息与真实键盘状态有差异，应用可能忽略消息。

整批先校验字段、按键和按住状态。运行中目标变化等仍会导致部分派发。`done` 按原始动作计数，`receipts` 中的 `step` 从 1 开始，组合键会产生多条回执。取消、执行出错或断开时会尝试释放持有的输入。若有 `releaseError`，应核实实际状态。未收到最终回执时不能推断输入未发生。

### 相对移动的实测边界

`window` 的 `moveBy` 更新虚拟指针并投递窗口消息。`system` 则向 Windows 发送相对鼠标输入。一次 2560×1440 的 Aimlabs Gridshot 练习场测试中，游戏在前台，系统输入连续命中 5 次，界面显示 731 分、100% 命中率，主动按 Esc 前未退回菜单。同一游戏位于前台时，窗口消息已发出，但未观察到视角转动。没有验证游戏在后台时能否转向。

### 少看图，等到结果再返回

先用 `vision` 连接并核对控件名，再通过 `gsh run` 一次完成填字、提交和等待结果：

```json
{
  "op": "run",
  "steps": [
    {"op": "set", "role": "AXTextField", "name": "Enter packages to search", "text": "Microsoft.Web.WebView2", "ms": 5000},
    {"op": "press", "role": "AXButton", "name": "Search"},
    {"op": "wait", "role": "AXLink", "contains": "WebView2", "ms": 10000}
  ],
  "feedback": "controls",
  "filter": {"role": "AXLink", "contains": "WebView2", "limit": 5}
}
```

- `feedback` 支持 `image`（默认）、`controls`（仅控件与 `ref`）、`both`（图+控件）和 `context`（紧凑 `[role,name,flags?]` 行，详见 [Context.md](Context.md)）。
- 浏览器中可用 `document:true` 只读取网页文档子树。`check`、`reveal`、`center`、`checked`/`selected` 条件和可编辑 `AXComboBox` 均为 Windows 原生支持。
- 失败时检查 `step`、`done`、`skipped` 和 `partial`，切勿对状态不明的已派发输入盲目重跑。

### 被遮挡的网站与后台安全

- `vision browser` 使用独立临时配置目录和 `--disable-features=CalculateNativeWinOcclusion,Translate`，以非激活状态打开真实窗口并置于底层。默认经由浏览器私有管道（`handInput:"page"`）发送网页点击、滚动、输入和按键（`back`/`forward` 切换历史），截图与控件仍由 Windows 采集。传 `--native-input` 可切回原生消息；`--isolated-browser` 禁止下载并阻止显式鼠标/拖动（同时切回原生消息）；`--page-input` 则在保持隔离策略下显式启用私有页面管道。
- 普通原生窗口关闭了 UIA 自动聚焦（`SetAutoSetFocus(false)`）。`screen` 优先使用可访问控件动作或设置编辑框插入点，不移动物理指针。`via:"ax"` 只接受无障碍动作。没有可用控件动作时，普通模式可向目标窗口定向发送鼠标消息，支持 `via:"mouse"` 和拖动。隔离浏览器禁止原生鼠标按下及拖动，返回 `background_input_only`。应用仍可能自行弹窗或改变前台，无法保证所有程序都不打断用户。
- 单窗连接和普通临时浏览器默认 `backgroundOnly:false`，即使目标进入前台也继续操作原窗口。使用 `--isolated-browser` 或 `--page-input` 启用隔离浏览器后，`backgroundOnly:true`，目标已在前台时返回 `target_foreground`。
- 当滚轮坐标被其他窗口遮挡时，原生路径自动通过 UIA 垂直滚动比例回退（无唯一目标时明确报错）。

## 构建、测试与注册

本机构建和离线测试需要 Rust 1.88+（`x86_64-pc-windows-gnu` + LLVM-MinGW）。运行 Windows MCP 服务（`gsh-mcp.exe` + `gsh-windows.exe`）与 `GSH-Local.exe` **零 Node.js / .NET 运行时依赖**（仅运行 `check.ps1` 里的 DSH JS 测试与 `-Live` / `-WebView2Sdk` 夹具测试时会用到 Node.js 22+ 与系统自带 `.NET 4.x csc.exe`）：

```powershell
.\build.ps1
.\check.ps1
.\check.ps1 -Live
```

已有完整 Cargo 缓存时可加 `-Offline`。输出便携包为 `build/windows/GSH-Windows.zip`（内含 `gsh-mcp.exe` 与 `gsh-windows.exe`）。

```powershell
codex mcp add gsh -- (Resolve-Path .\build\windows\gsh-mcp.exe).Path
codex mcp get gsh
```

默认不开放整屏捕获；只有用户主动添加 `--allow-display` 启动参数时才开放 `display` 与 `control`。`gsh-mcp.exe` 默认会在执行 `screen`、`gsh` 与 `vision browser` 时于目标窗口上方以 DirectComposition GPU 原生刷新率（支持 144Hz/240Hz/360Hz VSync）实时播放点击穿透操作动画（DSH 风格钴蓝流光接管边框、贝塞尔弧线光标、点击涟漪、翻页箭头、拖动路径、输入提示、按键键帽），传 `--no-animations`（或环境变量 `GSH_ANIMATIONS=0`）可关闭。命令行禁用优先。`screen` 的 `text` 和 `gsh set` 动画只显示输入字符数，不回显原文。`key` 的键帽会遮蔽可打印的单字符，组合键和导航键等仍可显示。目标窗口及其截图仍可能显示输入内容。

## 原生实现

- `GSH/core-rs/`：纯 Rust Layer 2 窗口工具核心库与独立 `gsh-mcp.exe` stdio MCP 服务（含 `screen`、`context`、`program`、`chromium` Win32 `lpReserved2` 私有管道 CDP、`native` 二进制帧通道与可选 `--live-stream` 推送，同时以库形式零拷贝直接嵌入 `GSH-Local.exe`）。
- `GSH/Windows/src/desktop.rs`：每显示器 DPI 感知窗口目录与句柄校验。
- `capture.rs` / `gpu.rs` / `compare.hlsl`：Windows Graphics Capture + D3D11 compute shader 逐通道差分，常规变化检测仅回读 20 字节，并输出精确变化矩形 `lastChange` 供自适应静稳等待与 `--live-stream` 推送使用。
- `overlay.rs`：纯 Rust **DirectComposition + Direct2D 1.1 + DirectWrite + DXGI Waitable SwapChain** GPU 原生刷新率透明双层浮层（`WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE` 点击穿透不抢焦点，`MsgWaitForMultipleObjectsEx` 配合硬件 VSync 刷新；Layer 1 为持久空间标注与 Skydive 风格 `reply`/`question` 卡片，Layer 2 为 DSH 风格钴蓝流光接管边框、贝塞尔弧线光标与瞬态 `action-fx` 操作动画，通过 `WDA_EXCLUDEFROMCAPTURE` 请求排除捕获，不可用时尝试 `WDA_MONITOR`）。
- `audio.rs`：纯 Rust WASAPI Loopback 有界内存环回音频采集（16 kHz 单声道 `s16le` + RMS dB，不落盘，断开即释放）。
- `input.rs` / `uia.rs`：子窗口命中、后台输入保护与 UIA 控件树缓存及引用复核。
- `render.rs`：纯 Rust `--render` 子命令，提供 PNG 像素等价比较、虚拟页切图缩放与标注绘制。
