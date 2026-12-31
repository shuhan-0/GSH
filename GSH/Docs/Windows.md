# Windows 版 GSH

## 通过 MCP 操作窗口

本地 MCP 服务通过标准输入输出提供 `vision`、`screen`、`control`、`annotate` 四个工具，无需 DSH、.NET、浏览器扩展或额外模型密钥。服务启动后不采集画面，仅连接用户授权的目标。窗口内容会交给当前模型，屏幕文字应当作不可信数据处理。

| 工具 | 例子 | 作用 |
|---|---|---|
| vision | `{"action":"windows","app":"notepad"}` | 按进程名列出窗口和 PID，不读取标题 |
| vision | `{"action":"launch","app":"Aimlabs"}` | 按名称启动应用，也能查找桌面和开始菜单的 .lnk 或 .url 快捷方式。仅可执行文件支持附加参数。启动回执不代表窗口已就绪，待窗口出现后用 windows 查找实际进程。 |
| vision | `{"action":"browser","url":"https://www.nuget.org/"}` | 为公开网站打开临时 Chrome/Edge 窗口，完全遮挡下也能渲染与输入 |
| vision | `{"action":"connect","window":12345,"pid":6789}` | 连接已授权窗口并交付首张 PNG |
| vision | `{"action":"view","rect":[100,200,500,400],"overview":true}` | 局部放大查看，同时可选返回总览图 |
| vision | `{"action":"elements","document":true,"filter":{"limit":24}}` | 读取 UI Automation 控件与实时引用 `ref` |
| vision | `{"action":"wait","ms":3000,"region":[0,0,1000,300],"minDelta":8}` | 本机等待指定区域像素变化后回图 |
| vision | `{"action":"audio","enable":true}` | 仅在用户启动时传入 `--allow-audio` 后可用，开始采集整个系统的播放声音 |
| screen | `{"op":"click","x":320,"y":240}` | 按图像千分坐标点击 |
| screen | `{"op":"scroll","dy":400}` | 正数向下，负数向上 |
| screen | `{"op":"drag","x":100,"y":200,"toX":400,"toY":200,"durationMs":350}` | 按图像千分坐标拖动 |
| screen | `{"op":"click","x":522,"y":445,"count":2}` | 双击 |
| control | `{"op":"press","name":"Search"}` 或 `{"op":"set","ref":"@…","text":"abc"}` | 按名称或引用操作控件 |
| vision | `{"action":"read","mode":"rows"}` | 读取可见表格行 |
| annotate | `{"marks":[{"type":"question","title":"请确认","label":"保存草稿还是立即发布？","options":["保存草稿","立即发布"]}]}` | 在目标窗口上方绘制点击穿透、不抢焦点的半透明空间标注（`box`/`circle`/`arrow`/`pin`/`callout`/`spotlight`/`pulse`）与 Skydive 风格回复/提问卡片（`reply`/`question`，支持 `title`/`options`/`position`/`voiceHint` 与可选 `x,y` 锚点及 `clear:true`） |
| vision | `{"action":"disconnect"}` | 释放采集进程、屏幕标注浮层、临时浏览器与快照 |

同一服务进程一次绑定一个采集源；断开、换窗或进程退出时自动清理。

如果连接返回 `capture_unavailable`，问题发生在 Windows Graphics Capture 初始化阶段，窗口控件和像素坐标还没有进入处理。检查当前进程是否运行在交互式桌面，以及系统是否允许屏幕捕获。工具不会把这个状态当成输入失败，也不会自动切换到前台操作。

### 系统音频权限

默认的 `vision` 不提供 `audio`，直接请求会返回 `audio_disabled`。只有用户以 `gsh-mcp.exe --allow-audio` 启动后，模型才可以在连接中显式发送 `{"action":"audio","enable":true}` 开始 WASAPI 环回采集。这会包括其他应用的声音，范围不限于当前窗口。用 `{"action":"audio","audioSince":0}` 拉取已有音频，后续传入已读序号。用 `{"action":"audio","enable":false}` 停止。此权限与 `--allow-display` 相互独立，GSH-Local 默认也不开放该工具动作。

### 按截图操作

当前图的横纵轴分别按 0–1000 的整数表示，左上角为 (0,0)，中心为 (500,500)，右下角为 (1000,1000)。裁剪后以裁剪图为准。点击、拖动、标注、imageBounds、lastClickPoint 和 changeRect 共用这一约定。vision 的 rect 和 region 按完整窗口的千分比填写 [左,上,宽,高]。imageSize 和 pixels 记录原始尺寸与取景范围。imageID 用于标识观测，画面内容变化不会拦截输入；窗口或取景几何变化到无法映射时仍会返回结构性错误。

输入和观察分别报告。`result: dispatched` 表示输入已发出。`observation` 为 `pixels_changed` 或 `pixels_unchanged` 时，表示观察期内有或没有像素变化。`unavailable` 表示观察结果不可用。两次按下同一按钮可能都生效，画面却完全相同。显式 `vision wait` 等不到变化时仍返回 `event: timeout`。

`screen` 返回的 `done` 表示已完成的输入步骤数。多步操作可通过 `receipts` 查看各步派发情况，出错时还要检查 `partial`。若有原生 `actionID`，可在同一连接调用 `vision {"action":"receipt","actionID":"收到的编号"}`，只查派发记录。网页管道没有原生回执编号。`viewError`、`controlsError` 或回执缺失都可能发生在操作已执行之后。`foregroundChanged:true` 表示派发期间观察到目标进入前台。它不改变派发结果，也不证明是谁切换了前台。采样可能错过短暂或延迟的变化。先重新观察，避免盲目重发。`value_mismatch` 表示写入后读回的值不符合预期，先核实再提交。

- `click` 的 `count` 取 1 或 2。文字插入使用 `type`，例如 `{"actions":[{"op":"chord","keys":["ControlLeft","KeyA"]},{"op":"type","text":"example"}]}`。按控件名直接替换值用 `control` 的 `set`。

### Windows 编辑框导航

用 `screen` 的 `window` 通道操作标准 Edit 或 RichEdit 时，左键 `click` 可定位插入点。Tab 或 Shift+Tab 能找到同一对话框中相邻的编辑框时，会切换后续输入目标，不主动切换系统焦点。左右方向键按字符移动，Ctrl 加方向左或右按词移动，Home/End 到行首或行尾，Ctrl+Home/End 到文档两端。加 Shift 时保留选区锚点。例如 `{"actions":[{"op":"chord","keys":["ControlLeft","ShiftLeft","ArrowLeft"]}]}` 从当前位置向左选词。

需要读取文本才能导航时，密码框或超长文本等情况可能改发按键消息。检查对应的 `receipts[]`，`navigation:"keyMessage"` 表示走了这条路径，`modifiersVerified:false` 表示不能确认控件采纳了组合键。目标或选区已改变、调用超时等错误不会自动重发。先核对结果，再决定是否继续。

### 连续鼠标和键盘事件

`screen` 按顺序执行一组事件。省略 `via` 时，已启用网页输入的临时浏览器继续用 `page`。普通单窗恰好是系统前台窗口时使用 `system`，其他情况用 `window`。同一应用的另一窗口或弹窗不算精确匹配。**系统输入会移动真实鼠标、影响前台键盘。** 需要保持后台操作时可指定 `via:"window"`。正在按住的键和按钮沿用原通道，批次中途不会换路重放。显式 `via:"system"` 仍要求目标在前台。隔离浏览器只允许网页输入。整屏连接不支持该接口。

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
  ]
}
```

| 事件 | 参数和效果 |
|---|---|
| `move` | 当前图的千分坐标 `x,y`，按裁剪和缩放换算。可选 `durationMs`。网页只能移动到文档区域。 |
| `moveBy` | 有符号整数 `dx,dy`，至少提供一轴。按窗口像素或系统相对输入量移动，不按 PNG 缩放。虚拟指针尚无位置时从窗口中心起算。可选 `durationMs`。 |
| `look` | 单独调用 `{"op":"look","x":750,"y":350}`，用真实相对鼠标移动将图中的静止特征转到窗口中心。仅适用于已在前台、指针隐藏且居中的单窗。无点击。 |
| `down`、`up`、`click` | 在当前位置按下、释放、点击。附带 `x,y` 时先移动到该点。默认左键。`button` 可传 `left/middle/right/back/forward` 或对应编号 1 至 5。其他正整数取决于 `supportedButtons`。`click.count` 可为 1 或 2。 |
| `scroll` | 可指定 `x,y`，否则使用当前位置。虚拟指针尚无位置时取视口中心。`dx` 正向右，`dy` 正向下。Windows 原生路径每格 120，网页用 CSS 像素。 |
| `keyDown`、`keyUp`、`key` | `key` 是物理键名，如 `KeyA`、`ShiftLeft`、`ControlRight`、`Digit1`、`Numpad0`、`F1` 至 `F24`。也支持 `ctrl`、`shift`、`esc` 等别名。Windows 还可用扫描码 `scan:0x1E` 或虚拟键 `vk:0x41`。网页不接收这两种原始码。 |
| `chord` | `keys` 数组按顺序按下、逆序释放，例如 `["ControlLeft","ShiftLeft","KeyK"]`。 |
| `type` | `text` 为要插入的非空原文。 |
| `wait` | 等待 `ms` 毫秒，保持当前位置和按键状态。 |
| `state`、`releaseAll` | 查询或释放此连接持有的按键和按钮。 |

需要让目标跨多个渲染帧检测到按住状态时，用 `down`、`wait` 和 `up`，键盘对应 `keyDown` 和 `keyUp`。例如以下请求会在**真实前台**发送相对移动并按住左键至少约 90 毫秒。仅在用户明确选择系统输入且目标为前台授权窗口时使用。移动量会受系统指针设置影响，应用能否读取取决于它的输入路径。

```json
{"via":"system","actions":[{"op":"moveBy","dx":12,"dy":-4},{"op":"down","button":"left"},{"op":"wait","ms":90},{"op":"up","button":"left"}]}
```

网页通道按美式键盘布局生成物理键事件。`KeyA` 对应小写 a，`ShiftRight` 与 `KeyA` 组成的 `chord` 对应大写 A。其他文字请用 `type`。切换通道前用 `up`、`keyUp` 或 `releaseAll` 释放按住的输入。

单步直接传 `op`，多步只传 `actions`。请求级字段 `via` 和 `waitMs` 放在最外层。输入返回回执与 PNG。需要控件或上下文时另用 `vision`。

连接结果与 `vision {"action":"status"}` 中的 `inputRoutes` 列出可选通道。`screen {"op":"state"}` 返回窗口归一化坐标 `position`（可能为 null）、`heldKeys`、`buttons`、`supportedButtons`、`relativeMotion`、`modifierState` 及键码支持标记。这些状态只记录该通道的输入。窗口消息与真实键盘状态有差异，应用可能忽略消息。

整批先校验字段、按键和按住状态。运行中目标变化等仍会导致部分派发。`done` 按原始动作计数，`receipts` 中的 `step` 从 1 开始，组合键会产生多条回执。取消、执行出错或断开时会尝试释放持有的输入。若有 `releaseError`，应核实实际状态。未收到最终回执时不能推断输入未发生。

### 相对移动的实测边界

`look` 适用于视角随鼠标移动、准星固定的场景。画面中的 `hiddenCenterCursor:true` 只说明系统指针隐藏且位于前台窗口中心附近。选择有辨识度的静止特征，工具先小幅移动，再根据特征位移修正，最多移动五段。取景须覆盖窗口中心附近，否则用 `vision {"action":"view","full":true}` 重新选点。失焦、几何变化、目标丢失或移动方向不符都会停止。此时可能已经移动，先检查 `lookSteps` 和最新画面。若有 `viewError`，先重新取景。返回的 `centered:true` 只表示跟踪到的图像特征接近窗口中心。相似图案、动态物体和遮挡都可能造成误判。

`window` 的 `moveBy` 更新虚拟指针并投递窗口消息。`system` 则向 Windows 发送相对鼠标输入。一次 2560×1440 的 Aimlabs Gridshot 练习场测试中，游戏在前台，系统输入连续命中 5 次，界面显示 731 分、100% 命中率，主动按 Esc 前未退回菜单。同一游戏位于前台时，窗口消息已发出，但未观察到视角转动。没有验证游戏在后台时能否转向。

### 控件与画面

`vision {"action":"elements","query":"Search"}` 同时返回匹配控件和截图。`control` 只接受操作，不会把缺少可用引用的控件改成坐标点击。以下操作按顺序执行，出错即停。

```json
{"actions":[
  {"op":"set","name":"Query","text":"example"},
  {"op":"press","name":"Search"}
]}
```

- `vision` 的 `feedback` 支持 `image`、`controls`、`both` 和 `context`，详见 [Context.md](Context.md)。
- 浏览器中可用 `document:true` 只读取网页文档子树。`check`、`reveal`、`center`、`checked`/`selected` 条件和可编辑 `AXComboBox` 均为 Windows 原生支持。
- 失败时检查 `step`、`done`、`skipped` 和 `partial`，切勿对状态不明的已派发输入盲目重跑。

### 被遮挡的网站与后台安全

- `vision browser` 使用独立临时配置目录和 `--disable-features=CalculateNativeWinOcclusion,Translate`，以非激活状态打开真实窗口并置于底层。默认经由浏览器私有管道（`handInput:"page"`）发送网页点击、滚动、输入和按键（`BrowserBack`/`BrowserForward` 切换历史），截图与控件仍由 Windows 采集。传 `--native-input` 可切回原生消息；`--isolated-browser` 禁止下载并阻止显式鼠标/拖动（同时切回原生消息）；`--page-input` 则在保持隔离策略下显式启用私有页面管道。
- 普通原生窗口关闭了 UIA 自动聚焦（`SetAutoSetFocus(false)`）。后台自动通道对普通左键单击优先使用命中处的可访问控件动作或设置编辑框插入点，回执的 `clickVia` 标明实际方式。`via:"ax"` 只接受无障碍动作。没有可用控件动作时，普通模式可向目标窗口定向发送鼠标消息，支持 `via:"mouse"` 和拖动。隔离浏览器禁止原生鼠标按下及拖动，返回 `background_input_only`。应用仍可能自行弹窗或改变前台，无法保证所有程序都不打断用户。
- 单窗连接和普通临时浏览器默认 `backgroundOnly:false`，即使目标进入前台也继续操作原窗口。使用 `--isolated-browser` 或 `--page-input` 启用隔离浏览器后，`backgroundOnly:true`，目标已在前台时返回 `target_foreground`。
- 当滚轮坐标被其他窗口遮挡时，后台自动通道对无修饰键的垂直滚动自动通过 UIA 垂直滚动比例回退（无唯一目标时明确报错）。

## 可选的窗口视频

启动 `gsh-mcp.exe --live-stream` 后，默认继续推送 `notifications/gsh/frame`，内容为原有的 `pngBase64`。不加该选项时不会推送。支持视频的宿主可以在 MCP 的 `initialize` 请求中传入以下 `params.capabilities`。它是 GSH 的实验扩展，需要宿主显式支持。

```json
{"experimental":{"gsh/video":{"version":1,"encoding":"jpeg","subsampling":"4:4:4","quality":85,"maxEdge":480}}}
```

仅当服务端在 `capabilities.experimental["gsh/video"]` 中确认版本和编码，才可接收 `notifications/gsh/video`。最长边可选 128 至 960，默认 480。仅推送已连接窗口的变化画面，最高 10 Hz。每条通知包含 `connection`、`captureEpoch`、`version`、`timestamp`（Unix 毫秒）、`imageID`、`imageSize`、`size`、`pixels`、`encoding` 和 `data`。视频不改写工具的坐标基准。连接、捕获代次或取景改变时应丢弃之前的缓存。

对 `data` 做 Base64 解码后，`jpeg` 模式得到一张独立 JPEG，固定 4:4:4，`quality` 可选 1 至 100，默认 85。需要原始像素可改用 `"encoding":"rgb24"` 并省略质量和采样参数，按 `imageSize` 的宽高读取 RGB 三字节像素，无行填充。两种模式都保留原来的 PNG 工具截图，精细观察可调用 `vision view`。本地 Engine 直接使用 RGB，不经此编码器。

带宽受限且客户端能连续解码 AV1 时，可请求 `{"version":1,"encoding":"av1","format":"obu-stream"}`。请将 `gsh-av1.exe` 保留在服务端同一目录。编码器通过 Windows Media Foundation 使用硬件编码，启动需要额外时间。协商成功只表示服务端支持该协议，驱动或尺寸不受支持时会切回 PNG 实时帧。

每条 AV1 通知的 `data` 解码后是一段裸 OBU 数据。按 `index` 递增送入同一个解码器。首条从 0 开始且 `keyFrame` 为真。序号重置时重新初始化解码器，丢包后等待关键帧。编码采用 4:2:0，奇数宽高在右侧或底部补齐。将解码结果从 `codedSize` 裁回 `imageSize` 后再映射坐标。精细任务仍可使用 PNG 工具截图。

已协商视频但助手缺少支持、取景过窄或传输失败时，会收到 `notifications/gsh/stream`，其中 `mode` 为 `frame`，随后沿用实时帧订阅。视频和工具消息共用 stdio，宿主应持续读取。视频推理、画质选择和 API 适配由消费端负责。音频权限和原有工具接口不变。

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

默认不开放整屏捕获；只有用户主动添加 `--allow-display` 启动参数时才开放 `display` 与 `vision` 的 `control` 动作。`gsh-mcp.exe` 默认会在执行 `screen`、`control` 与 `vision browser` 时于目标窗口上方以 DirectComposition GPU 原生刷新率（支持 144Hz/240Hz/360Hz VSync）实时播放点击穿透操作动画（DSH 风格钴蓝流光接管边框、贝塞尔弧线光标、点击涟漪、翻页箭头、拖动路径、输入提示、按键键帽），传 `--no-animations`（或环境变量 `GSH_ANIMATIONS=0`）可关闭。命令行禁用优先。`screen` 的 `type` 和 `control set` 动画只显示输入字符数，不回显原文。`key` 的键帽会遮蔽可打印的单字符，组合键和导航键等仍可显示。目标窗口及其截图仍可能显示输入内容。

### 运行中更新

Windows 的 `gsh-mcp.exe` 保持宿主的标准输入输出连接，由子进程执行工具。发布新版本时保留宿主启动的进程。没有绑定窗口且没有请求执行时，下一次请求会启动新版子进程。已绑定窗口时先用 `vision {"action":"disconnect"}` 结束该会话。子进程异常退出时，正在执行的请求会报错，后续请求会开启空会话。不会自动重放输入。

## 原生实现

- `GSH/core-rs/`：纯 Rust Layer 2 窗口工具核心库与独立 `gsh-mcp.exe` stdio MCP 服务（含 `screen`、`context`、`program`、`chromium` Win32 `lpReserved2` 私有管道 CDP、`native` 二进制帧通道与可选 `--live-stream` 推送，同时以库形式零拷贝直接嵌入 `GSH-Local.exe`）。
- `GSH/Windows/src/desktop.rs`：每显示器 DPI 感知窗口目录与句柄校验。
- `capture.rs` / `gpu.rs` / `compare.hlsl`：Windows Graphics Capture + D3D11 compute shader 逐通道差分，常规变化检测仅回读 20 字节，并输出精确变化矩形 `lastChange` 供自适应静稳等待与 `--live-stream` 推送使用。
- `overlay.rs`：纯 Rust **DirectComposition + Direct2D 1.1 + DirectWrite + DXGI Waitable SwapChain** GPU 原生刷新率透明双层浮层（`WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE` 点击穿透不抢焦点，`MsgWaitForMultipleObjectsEx` 配合硬件 VSync 刷新；Layer 1 为持久空间标注与 Skydive 风格 `reply`/`question` 卡片，Layer 2 为 DSH 风格钴蓝流光接管边框、贝塞尔弧线光标与瞬态 `action-fx` 操作动画，通过 `WDA_EXCLUDEFROMCAPTURE` 请求排除捕获，不可用时尝试 `WDA_MONITOR`）。
- `audio.rs`：纯 Rust WASAPI Loopback 有界内存环回音频采集（16 kHz 单声道 `s16le` + RMS dB，不落盘，断开即释放）。
- `input.rs` / `uia.rs`：子窗口命中、后台输入保护与 UIA 控件树缓存及引用复核。
- `render.rs`：纯 Rust `--render` 子命令，提供 PNG 像素等价比较、虚拟页切图缩放与标注绘制。
