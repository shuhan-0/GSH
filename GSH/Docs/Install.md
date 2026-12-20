# GSH 1.4.0 · AI 窗口工具

GSH 给支持本地 MCP 的 AI 客户端提供三个工具。用 `vision` 看一个窗口，`hand` 操作坐标和按键，`gsh` 按名称操作控件、读取结果和调用预设。推理由你选择的模型完成。压缩包包含原生程序和共享库，使用时无需 DSH、Python、模型权重或额外 API 密钥。

## 让 AI 安装

可以把以下要求连同本文件交给拥有本机权限的 AI。

> 安装 GSH 作为当前客户端的本地 stdio MCP 服务。核对系统和架构，从 [官方发布页](https://github.com/shuhan-0/GSH/releases/latest) 选择对应的工具 ZIP，保留目录结构并解压到长期使用的位置。检查 Node.js 22 或更新版本。将服务名设为 gsh，用 node 的绝对路径启动解压目录下的 GSH/mcp.mjs，使用绝对路径。已有同名服务时先核对原有配置，不要改动其他服务。确认 tools/list 包含 vision、hand、gsh，再调用 gsh 的 library 查看预设。安装检查到此为止，无需操作任何窗口。

## 选包并启动

| 平台 | 文件 | 解压后的原生程序 |
| --- | --- | --- |
| Windows 10/11 x64 | `GSH-Windows-x64.zip` | `gsh-windows.exe` 和 `DSH/visual-context/gsh-render.exe` |
| macOS 15.2+，Apple Silicon | `GSH-macOS-arm64.zip` | `GSH Studio.app`、`gsh-views`、`gsh-sketch` |

下载 Releases 中的工具 ZIP。GitHub 自动生成的 Source code 需要自行构建。解压后进入含本文件和 `GSH` 子目录的目录。若设置过 `GSH_HOME`，确认它没有指向旧版本。本地 MCP 客户端通过标准输入输出保持服务运行。不要在浏览器地址栏执行命令。

在 Codex CLI 中选对应系统运行。配置后重新启动客户端或开启新会话。

**Windows PowerShell**

```powershell
node --version
node .\GSH\presets.mjs
codex mcp add gsh -- (Get-Command node.exe).Source (Resolve-Path .\GSH\mcp.mjs).Path
codex mcp get gsh
```

**macOS 终端**

```sh
node --version
node ./GSH/presets.mjs
codex mcp add gsh -- "$(command -v node)" "$PWD/GSH/mcp.mjs"
codex mcp get gsh
```

macOS 原生程序为本地构建，未公证。首次运行按系统提示允许屏幕录制和辅助功能。若系统阻止启动，可检查来源后自行从源码构建。只有解压工具丢失执行权限时才需要执行以下命令。

```sh
chmod +x "GSH Studio.app/Contents/MacOS/GSHInspector" DSH/visual-context/gsh-views DSH/visual-context/gsh-sketch
```

其他支持本地 stdio MCP 的客户端可参考下面的配置，替换两个绝对路径。Windows JSON 路径可用正斜杠。只接受远程 HTTP MCP 的客户端不能直接使用这个入口。

```json
{"mcpServers":{"gsh":{"command":"/absolute/path/to/node","args":["/absolute/path/to/GSH/mcp.mjs"]}}}
```

## 给模型的调用说明

1. 用 `gsh {"op":"library"}` 发现可用预设。安装预设本身不会触发动作。
2. 只连接用户指定的目标。用 `vision {"action":"windows","app":"chrome"}` 列出 Windows 目标，macOS 可用 `Safari`。用返回的编号替换 `vision {"action":"connect","window":12345,"feedback":"both"}` 中的示例编号。窗口内容会发送给当前模型。
3. 要看现有控件，用 `vision {"action":"elements","filter":{"limit":40}}`。想批量填写时，`gsh {"op":"library","here":true}` 会列出可能相邻的填写框和按钮。请根据实际页面自行选择，填写 `value` 后才调用。可以随时改用原始控件或按坐标操作。
4. 以下是三种独立调用。第一条只展开预设。第二条会实际提交，请按目标替换字段。第三条读取可见的表格行，依赖应用提供单元格和位置。

```jsonl
{"op":"library","preset":"ui@1.0.0/submit","args":{"role":"AXTextField","field":"Query","value":"example","button":"Search"}}
{"op":"run","preset":"ui@1.0.0/search","args":{"role":"AXTextField","field":"Query","value":"example","button":"Search","resultRole":"AXLink","contains":"Example"},"feedback":"controls"}
{"op":"run","preset":"ui@1.0.0/rows","args":{"limit":5},"feedback":"controls"}
```

5. 使用 `feedback:"controls"` 能节省图像传输。要用 `hand`，先调用 `vision {"action":"view"}`，按最近一张图的 0 到 1000 相对坐标操作。检查 `observations` 和实际页面。失败时先查看 `step`、`done` 和部分回执，避免重复提交。应用可能拒绝后台输入，也可能自行激活弹窗或新标签。
6. 用完调用 `vision {"action":"disconnect"}`。Windows 的 `vision browser` 仅用于新开的临时浏览器，断开时关闭。已有登录态请用 `connect`。自定义预设放入 `~/.gsh/presets`，详见[操作语言](https://github.com/shuhan-0/GSH/blob/main/GSH/Docs/Presets.md)。

如需移除 Codex 中的注册，执行 `codex mcp remove gsh`。这不会删除下载的文件。
