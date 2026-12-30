# GSH · 图形 Shell

GSH 让模型观察指定窗口、发送键鼠操作并读取结果。本地 MCP 可独立于 DSH 运行。两个平台都提供 `vision`、`screen` 和 `control`，Windows 还提供第四个工具 `annotate`。macOS 使用 ScreenCaptureKit 和 Metal，Windows 使用纯 Rust 原生程序（Windows Graphics Capture、D3D11、UI Automation）。

开发者可参阅 [GSH 架构原则与设计决策](GSH/Docs/Architecture.zh-CN.md)，了解当前实现、目标设计和待验证的问题。

## 直接安装给 AI

**[下载工具包](https://github.com/shuhan-0/GSH/releases/latest) · [给 AI 的安装与调用说明](GSH/Docs/Install.md) · [精简反馈与等待](GSH/Docs/Context.md)**

选择 Windows x64 或 macOS Apple Silicon 的 ZIP。Windows 直接运行 `gsh-mcp.exe`，无需 Node.js。macOS 直接运行 `gsh-mcp`。两个平台共用 Rust 工具核心。两个平台都无需安装模型、推理服务、.NET 或训练框架。

| 我想让模型做什么 | 入口 |
| --- | --- |
| 列出窗口、连接目标或临时浏览器、看图、读取控件与紧凑上下文 | `vision`（`windows`、`connect`、`browser`、`view`、`elements`、`read`、`context`、`wait`、`recall`、`disconnect`） |
| 按当前图 0–1000 千分坐标点击、拖动、输入、按键或滚动 | `screen`，例如 `{"op":"click","x":320,"y":240}`、`{"op":"scroll","dy":400}` |
| 按控件引用或名称操作 | `control`，例如 `{"op":"set","name":"Query","text":"Oslo"}`、`{"op":"press","name":"Search"}` |
| 在 Windows 目标窗口上标注位置或显示提示卡 | `annotate`（`marks` 绘制，`clear:true` 清除） |

`screen` 和 `control` 接受单个操作或 `{"actions":[... ]}`，列表内沿用完全相同的操作格式。操作返回派发信息和当前画面，模型据此判断结果。`vision` 的 `read` 可读取文本或表格。通过 `vision` 可以用 `feedback:"context"` 获取精简控件，用 `until` 在本机等到多个条件之一成立。完整观察暂存在当前连接（保留最近 64 个快照），需要时用 `vision recall` 取回。可通过 MCP 初始化返回的 `serverInfo.version` 核对实际版本。

操作窗口会把窗口内容交给当前模型。Windows 默认关闭系统音频，只有用户以 `--allow-audio` 启动 MCP 后，模型才可请求采集整个系统的播放声音，包括其他应用。用完调用 `vision {"action":"disconnect"}`。`screen.actions` 省略 `via` 时由 Core 选路。支持系统输入的普通单窗处于前台时会使用真实键鼠，后台采用定向窗口事件。需要固定后台路径可指定 `via:"window"`。临时浏览器有网页通道时默认使用 `page`，隔离模式仍要求目标留在后台。

## Windows 构建与 MCP

在项目根目录执行 `./build.ps1`（已有 Cargo 缓存时可加 `-Offline`），纯 Rust 编译 `gsh-windows.exe` 与 `gsh-mcp.exe` 并输出便携包 `build/windows/GSH-Windows.zip`（**零 Node.js、零 .NET 运行时依赖**）。解压后在客户端添加 STDIO 服务：

```powershell
codex mcp add gsh -- (Resolve-Path .\build\windows\gsh-mcp.exe).Path
```

连接示例：`vision {"action":"connect","app":"notepad"}`。访问公开网站时，`vision {"action":"browser","url":"https://www.nuget.org/"}` 会新建独立临时浏览器窗口，在完全遮挡下仍可绘制和通过私有管道输入。默认在同一后台页面继续导航，`fresh:true` 新建临时配置；`vision {"action":"disconnect"}` 会一并关闭临时浏览器。详见 [Windows 使用说明](GSH/Docs/Windows.md)。

## Windows 本地桌面助手（GSH-Local）

双击 `build/GSH-Local/GSH-Local.exe` 或 [GSH-Local.cmd](GSH-Local.cmd) 打开 Rust 编写的 Win32 原生窗口。对话编排和 GSH 工具核心在应用进程中运行，无需 WebView2、Node.js 或 Codex。窗口操作由 Rust 的 `gsh-windows.exe` 执行，推理由 C++ 的 `gsh-live.exe` 使用 llama.cpp 和 Vulkan 完成。模型权重单独放在 `build/models`。详见 [GSH-Local 使用说明](GSH/Local/README.md)。

默认在同一条推理序列中连续生成文字、操作和接收反馈，支持插话和按 `Esc` 停止。多步协作可在右上角开启。当前对话和工具记录随应用关闭而结束，尚不支持重新打开后恢复任务或跨会话记忆。

构建时先运行 `./build.ps1`，再准备好 llama.cpp b13368 Vulkan DLL 与 LLVM-MinGW `clang++.exe`，运行 `./GSH/Local/build.ps1`。生成的便携 ZIP 在 `build/GSH-Local-win-x64.zip`。运行 `./check.ps1` 执行全套 Rust（4 个 crate）与 DSH 单元测试，加 `-Live` 执行实机窗口与浏览器集成测试。

## macOS 与 DSH

GSH Studio 1.1.2 通过 ScreenCaptureKit 和 Metal 观察 macOS 窗口或屏幕。DSH 插件 0.7.18 在模型请求前附入更新画面。macOS 原生直连需要 macOS 15.2 以上及屏幕录制、辅助功能权限。

独立 MCP 使用 Rust、Xcode 工具链和 Python 3。运行 `bash check.sh --mcp-only` 检查，`bash build.sh --mcp-only` 生成不依赖 Node 的工具 ZIP。完整 DSH 构建另需 Node.js 与 npm。运行 `bash check.sh` 检查套件，`bash build.sh` 生成 `build/release/`（包含 `GSH Studio.app`、DSH 插件压缩包、MCP 工具 ZIP 与 `skills/gsh`）。运行 `bash GSH/verify.sh "build/release/GSH Studio.app" --headless` 检查签名、Metal 与协议。

## 使用边界

后台事件已派发只说明发送完成，仍需要目标控件接受输入。详见 [后台键盘](GSH/Docs/Hand.md#后台键盘)。

- [模型使用说明](DSH/skills/gsh/SKILL.md) · [参数参考](DSH/skills/gsh/REFERENCE.md)
- [应用与命令行](GSH/README.md) · [架构设计](GSH/DESIGN.md)
- [监听器和 PTC 验证](GSH/Docs/Stream-PTC.md) · [多行为接力](GSH/Docs/Cooperation.md)
