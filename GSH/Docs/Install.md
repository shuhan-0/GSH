# GSH · AI 窗口工具

GSH 通过本地 stdio MCP 提供三个跨平台窗口工具。`vision` 看窗口与读控件，`screen` 按图像千分坐标点击、输入、滚动和拖动，`control` 按控件引用或唯一名称操作与批处理。Windows 另有 `annotate`，共四个工具。推理由你选择的模型完成。压缩包包含原生程序和共享库，使用时无需 DSH、Python、.NET、模型权重或额外 API 密钥。

## 让 AI 安装

可以把以下要求连同本文件交给拥有本机权限的 AI。

> 安装 GSH 作为当前客户端的本地 stdio MCP 服务。核对系统和架构，从官方发布页或本机构建选择对应的工具 ZIP，保留目录结构并解压到长期使用的位置。Windows 版直接用绝对路径启动解压目录下的 `gsh-mcp.exe`（无需 Node.js）。macOS 版直接运行解压目录中的 `gsh-mcp`，无需 Node.js。将服务名设为 `gsh`。已有同名服务时先核对原有配置，不要改动其他服务。确认 `tools/list` 包含 `vision`、`screen`、`control`（Windows 还含 `annotate`）。安装检查到此为止，无需操作任何窗口。

## 选包并启动

| 平台 | 文件 | 解压后的入口与组件 |
| --- | --- | --- |
| Windows 10/11 x64 | `GSH-Windows.zip` | `gsh-mcp.exe`、`gsh-windows.exe`、`gsh-av1.exe`（仅 AV1 视频需要） |
| macOS 15.2+，Apple Silicon | `GSH-macOS-arm64.zip` | `gsh-mcp`、`GSH Studio.app` |

解压后进入含本文件的目录。若设置过 `GSH_HOME`，确认它没有指向旧版本。

**输入方式**

`screen` 默认自动选路。支持系统事件的普通单窗处于前台时可能移动真实鼠标、发送系统键盘事件。需要定向投递时指定 `via:"window"`。临时浏览器支持 `page` 时默认使用网页通道。连接回执的 `inputRoutes` 给出可用路径，动作回执的 `via` 给出实际路径。

**macOS**

在解压根目录执行 `codex mcp add gsh -- "$PWD/gsh-mcp"`。若缺少入口文件，请核对所用发布包。

macOS 需要为原生程序授权屏幕录制与辅助功能。窗口连接后，`screen {"via":"window","actions":[{"op":"state"}]}` 可查询支持的按钮和按键。相对移动使用窗口内的 Quartz 点。支持左右修饰键、数字小键盘和 F1–F20，不支持 Windows 扫描码或虚拟键码。新版单窗助手声明 `system-input.v1` 时，Core 协商 `automatic`，仅在目标应用和焦点窗口身份均匹配时自动使用系统事件。旧助手继续定向投递。操作结束可用 `screen {"actions":[{"op":"releaseAll"}]}` 释放按住的键和按钮。

**Windows PowerShell**

```powershell
codex mcp add gsh -- (Resolve-Path .\gsh-mcp.exe).Path
codex mcp get gsh
```

Windows 上其他支持本地 stdio MCP 的客户端可参考下面的配置：

```json
{"mcpServers":{"gsh":{"command":"C:/absolute/path/to/gsh-mcp.exe","args":[]}}}
```

## 给模型的调用说明

用 `tools/list` 核对可用工具，用初始化结果中的 `serverInfo.version` 核对版本。Windows 默认禁止系统音频。只有用户明确需要采集所有应用的播放声音时才添加 `--allow-audio`，安装检查不需要此权限。详见 Windows 工具包内的 `Windows.md`。

1. **连接与观察（`vision`）**：
   - `vision {"action":"windows","app":"notepad"}` 按应用名列出窗口与 PID。
   - `vision {"action":"connect","window":12345,"feedback":"both"}` 连接已授权窗口。
   - Windows 上访问公开网站用 `vision {"action":"browser","url":"https://example.org/"}`，后续 `browser` 调用默认在同一后台标签继续导航，传 `fresh:true` 可新建临时配置。
   - 精简控件列表与本机等待见 [Context.md](Context.md)（`feedback:"context"`、`since`、`until`、`recall`）。
2. **截图坐标交互（`screen`）**：
   - 坐标 `x, y` 与 `toX, toY` 按当前图的宽和高分别取 **0–1000**，中心为 (500,500)。滚动 `dy` **正数向下、负数向上**。
   - `vision {"action":"view"}` 取图。`screen {"op":"click","x":320,"y":216}` 点击。`screen {"op":"scroll","dy":400}` 向下滚动。`screen {"op":"key","key":"BrowserBack"}` 在临时浏览器返回上一页。
   - `screen {"actions":[{"op":"type","text":"example"},{"op":"key","key":"Enter"}]}` 向焦点处输入文字并按回车。
3. **控件操作（`control`）**
   - `control {"op":"press","name":"Search"}` 操作唯一同名控件。`control {"op":"set","name":"Query","text":"Oslo"}` 替换字段内容。
   - 两个输入工具都可以用 `actions` 顺序执行同类操作。查看实际回执和操作后的截图。用 `vision {"action":"elements","query":"Search"}` 查找标签，用 `vision {"action":"read","mode":"rows"}` 读表格。
4. **Windows 标注（`annotate`）** 可用 `{"marks":[{"type":"circle","x":320,"y":216}]}` 圈出截图位置，用 `{"clear":true}` 清除。
5. **结束断开**：用完调用 `vision {"action":"disconnect"}` 释放原生进程并关闭临时浏览器。

如需移除 Codex 中的注册，执行 `codex mcp remove gsh`。
