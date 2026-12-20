# GSH · 图形 Shell

GSH 让模型观察指定窗口、在后台操作、读取结果。Windows 和 macOS 通过本地 MCP 提供 `vision`、`hand`、`gsh`，可以独立于 DSH 运行。macOS 使用 ScreenCaptureKit 和 Metal，Windows 使用 Windows Graphics Capture、D3D11 和 UI Automation。

## 直接安装给 AI

**[下载工具包](https://github.com/shuhan-0/GSH/releases/latest) · [给 AI 的安装与调用说明](GSH/Docs/Install.md) · [操作语言和预设](GSH/Docs/Presets.md)**

选择 Windows x64 或 macOS Apple Silicon 的 ZIP。工具包需要 Node.js 22+，无需安装模型、推理服务或训练框架。GitHub 的 Source code 包用于开发。可把以下文字交给支持本地工具的 AI。

> 请按 [GSH 安装说明](https://github.com/shuhan-0/GSH/blob/main/GSH/Docs/Install.md) 安装与本机匹配的 Release。把服务名设为 gsh，用 Node 启动解压目录的 GSH/mcp.mjs，通过 stdio 连接。验证三个工具已出现，调用 gsh 的 library 查看预设。先不操作我的窗口。

| 我想让模型做什么 | 入口 |
| --- | --- |
| 在已授权的一个窗口里看图或读取控件 | `vision` 的 `windows`、`connect`、`view` 和 `elements` |
| 模拟点击、按键、滚动、拖动 | `hand`，坐标取自最近的图 |
| 按名称填写表单、等待结果、一次读取多行 | `gsh` 的 `run`，可使用步骤或版本化预设 |
| 查看当前窗口能组合哪些操作 | 连接后调用 `gsh {"op":"library","here":true}`，自行决定是否采用候选及填入的内容 |

操作窗口会把窗口内容交给当前模型。用完调用 `vision {"action":"disconnect"}`。不同应用的后台输入支持程度不同，尤其要注意会自行切换到前台的新标签页和弹窗。

## Windows 与 ChatGPT

在项目根目录执行 `./build.ps1`。独立包为 `build/windows/GSH-Windows.zip`，无需安装 DSH。解压后保留子目录，在客户端添加 STDIO 服务，命令为 Node 可执行文件，参数为解压目录下 `GSH/mcp.mjs` 的绝对路径。也可在源码目录注册刚构建的版本。

```powershell
codex mcp add gsh -- (Get-Command node.exe).Source (Resolve-Path .\build\windows\GSH\mcp.mjs).Path
```

连接示例为 `vision {"action":"connect","app":"notepad"}`。若有多个窗口，按返回的编号连接。访问公开网站时，`vision {"action":"browser","url":"https://www.nuget.org/"}` 会新建独立临时浏览器窗口，可在完全遮挡下继续绘制。默认单窗、后台操作，空闲 15 分钟后释放。用完调用 `vision {"action":"disconnect"}`，临时浏览器也会关闭。

Windows MCP 默认回图。控件名称已知时可用 `gsh run` 一次完成填字、提交和等待结果，传 `"feedback":"controls"` 只取相关控件，按需再看图。窗口内容会交给当前模型，具体示例和后台操作限制见 [Windows 使用说明](GSH/Docs/Windows.md)。

[操作语言与预设包](GSH/Docs/Presets.md) 支持传参、跨包组合和带名字的观察结果。在 Codex 里调用 `gsh {"op":"library"}` 查看可用预设，或在项目根目录运行 `node GSH/presets.mjs`。

### Windows 本地模型

[本地多模态操作实验](GSH/Experiments/Realtime/README.md) 支持 Windows 原生 PyTorch、llama.cpp Vulkan 量化模型和本机 vLLM 接口。备好权重后，用 `node GSH/Experiments/Realtime/run.mjs --model qwen2 --fast --session` 连续处理任务。可换用 `qwen4` 或 `ministral`，运行中可暂停、补充要求和恢复。

要让模型自行规划、读取上下文和调用预设，可用 [Windows 直接注入模式](GSH/Experiments/Realtime/README.md#模型自主操作)。编译后运行 `node GSH/Experiments/Realtime/run.mjs --agent direct --model qwen4 --fast --session`。默认连续追加观察。也可以在 `--session` 之前加 [历史策略](GSH/Experiments/Realtime/README.md#选择历史策略) 参数，比较连续推理、逐步恢复和异步记忆评估。此功能仍在实验中。

4B 的 `--fast` 保留快速续写。用 `--think 384` 可单独开启思考。[语料采集、动作 LoRA 与视觉预测实验](GSH/Experiments/Realtime/README.md#思考语料与本地训练) 需要显式启用。日常使用 GSH 工具无需本地模型，默认不采集训练语料。

## macOS 与 DSH

GSH Studio 1.1.2 通过 ScreenCaptureKit 和 Metal 观察 macOS 窗口或屏幕。DSH 插件 0.7.18 在模型请求前附入更新画面，支持键鼠、控件和任务内预设。macOS 原生直连需要 macOS 15.2 以上及相应的屏幕录制、辅助功能权限。

### 构建与验证

需要 Xcode、Python 3、Node 和 npm。运行 `bash check.sh` 检查插件，`bash build.sh` 生成可配套使用的 `build/release/`，包括当前架构的 MCP 工具 ZIP。构建会替换这个输出目录，不修改已安装的 DSH。运行 `bash GSH/verify.sh "build/release/GSH Studio.app" --headless` 检查应用签名、Metal 和协议，不打开练习窗口。

发布目录包含 `GSH Studio.app`、插件压缩包和 `skills/gsh`。将插件装入 DSH 时，应让宿主的 `GSH_HOME` 指向放置应用的目录。默认位置是 `~/work/gsh`，源码插件默认使用项目根目录。优先查找 `GSH Studio.app`，兼容旧名称 `GSH Studio 1.1.2.app`。日常启动不运行测试源。测试程序由 verify.sh 独立编译。

## 使用边界

后台事件已派发只说明发送完成，build 24 支持跨空间单窗采集和后台输入，仍需要目标控件接受输入。详见[后台键盘](GSH/Docs/Hand.md#后台键盘)。模型生成期间只执行事先定义的监听动作，生成的文字不会直接触发输入。独立测试页面按需启动临时 Chrome。

- [模型使用说明](DSH/skills/gsh/SKILL.md) · [参数与预设](DSH/skills/gsh/REFERENCE.md)
- [应用与命令行](GSH/README.md) · [架构](GSH/DESIGN.md)
- [监听器和 PTC 验证](GSH/Docs/Stream-PTC.md) · [后台输入实验](GSH/Experiments/Desktop/receiver/README.md) · [流式实验](GSH/Experiments/Inline/README.md)
- [多行为接力与并发调度](GSH/Docs/Cooperation.md) · 可选宿主接口，需要 Studio 1.1.2 build 20 或更高版本
