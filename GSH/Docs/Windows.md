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
| vision | `{"action":"audio","enable":true}` | 按需开启/拉取有界 WASAPI 16 kHz 单声道系统环回音频环 |
| screen | `{"x":320,"y":240,"replace":true,"text":"hello","key":"enter"}` | 按最近一张截图的 PNG 像素点击、替换文本并回车（省略 `waitMs` 时采用 GPU 差分自适应静稳等待） |
| screen | `{"dy":400}` | 向下滚动（`dy > 0` 向下，`dy < 0` 向上；可附带 `x,y`） |
| screen | `{"x":100,"y":200,"toX":400,"toY":200,"durationMs":350}` | 按截图像素拖动 |
| gsh | `{"op":"press","name":"Search"}` / `{"op":"set","ref":"@…","text":"abc"}` | 按唯一名称、子串或引用操作控件 |
| gsh | `{"op":"run","steps":[...],"feedback":"context","until":[...]}` | 本机批量执行多个控件步骤并等待条件成立 |
| annotate | `{"marks":[{"type":"question","title":"请确认","label":"保存草稿还是立即发布？","options":["保存草稿","立即发布"]}]}` | 在目标窗口上方绘制点击穿透、不抢焦点的半透明空间标注（`box`/`circle`/`arrow`/`pin`/`callout`/`spotlight`/`pulse`）与 Skydive 风格回复/提问卡片（`reply`/`question`，支持 `title`/`options`/`position`/`voiceHint` 与可选 `x,y` 锚点及 `clear:true`） |
| vision | `{"action":"disconnect"}` | 释放采集进程、屏幕标注浮层、临时浏览器与快照 |

同一服务进程一次绑定一个采集源；断开、换窗或进程退出时自动清理。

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
- 普通原生窗口关闭了 UIA 自动聚焦（`SetAutoSetFocus(false)`）。`screen` 默认按 `background` 模式命中可访问控件或标准 Edit 插入点，不抢前台、不移动物理指针；仅在显式 `via:"mouse"` 或 `toX,toY` 拖动时使用鼠标消息（用户同时办公时应避免）。
- 临时浏览器与后台连接的单窗默认启用 `backgroundOnly:true`，派发前发现目标位于前台会拒绝并返回 `target_foreground`。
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

默认不开放整屏捕获；只有用户主动添加 `--allow-display` 启动参数时才开放 `display` 与 `control`。`gsh-mcp.exe` 默认会在执行 `screen`、`gsh` 与 `vision browser` 时于目标窗口上方以 DirectComposition GPU 原生刷新率（支持 144Hz/240Hz/360Hz VSync）实时播放点击穿透操作动画（DSH 风格钴蓝流光接管边框、贝塞尔弧线光标、点击涟漪、翻页箭头、拖动路径、输入预览、按键键帽），传 `--no-animations`（或环境变量 `GSH_ANIMATIONS=0`）可关闭。

## 原生实现

- `GSH/core-rs/`：纯 Rust Layer 2 窗口工具核心库与独立 `gsh-mcp.exe` stdio MCP 服务（含 `screen`、`context`、`program`、`chromium` Win32 `lpReserved2` 私有管道 CDP、`native` 二进制帧通道与可选 `--live-stream` 推送，同时以库形式零拷贝直接嵌入 `GSH-Local.exe`）。
- `GSH/Windows/src/desktop.rs`：每显示器 DPI 感知窗口目录与句柄校验。
- `capture.rs` / `gpu.rs` / `compare.hlsl`：Windows Graphics Capture + D3D11 compute shader 逐通道差分，常规变化检测仅回读 20 字节，并输出精确变化矩形 `lastChange` 供自适应静稳等待与 `--live-stream` 推送使用。
- `overlay.rs`：纯 Rust **DirectComposition + Direct2D 1.1 + DirectWrite + DXGI Waitable SwapChain** GPU 原生刷新率透明双层浮层（`WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE` 点击穿透不抢焦点，`MsgWaitForMultipleObjectsEx` 锁硬件 VSync 支持 240Hz/360Hz 且空闲 0% CPU；Layer 1 为持久空间标注与 Skydive 风格 `reply`/`question` 卡片，Layer 2 为 DSH 风格钴蓝流光接管边框、贝塞尔弧线光标与瞬态 `action-fx` 操作动画且始终强制 `WDA_EXCLUDEFROMCAPTURE` 绝不污染采集流）。
- `audio.rs`：纯 Rust WASAPI Loopback 有界内存环回音频采集（16 kHz 单声道 `s16le` + RMS dB，不落盘，断开即释放）。
- `input.rs` / `uia.rs`：子窗口命中、后台输入保护与 UIA 控件树缓存及引用复核。
- `render.rs`：纯 Rust `--render` 子命令，提供 PNG 像素等价比较、虚拟页切图缩放与标注绘制。
