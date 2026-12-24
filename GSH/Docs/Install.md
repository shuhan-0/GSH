# GSH · AI 窗口工具

GSH 通过本地 stdio MCP 提供三个统一的窗口工具：`vision` 看窗口与读控件，`screen` 按截图像素点击、输入、滚动和拖动，`gsh` 按控件引用或唯一名称操作与批处理。推理由你选择的模型完成。压缩包包含原生程序和共享库，使用时无需 DSH、Python、.NET、模型权重或额外 API 密钥。

## 让 AI 安装

可以把以下要求连同本文件交给拥有本机权限的 AI。

> 安装 GSH 作为当前客户端的本地 stdio MCP 服务。核对系统和架构，从官方发布页或本机构建选择对应的工具 ZIP，保留目录结构并解压到长期使用的位置。Windows 版直接用绝对路径启动解压目录下的 `gsh-mcp.exe`（无需 Node.js）；将服务名设为 `gsh`。已有同名服务时先核对原有配置，不要改动其他服务。确认 `tools/list` 包含 `vision`、`screen`、`gsh`（Windows 还含 `annotate`）。安装检查到此为止，无需操作任何窗口。

## 选包并启动

| 平台 | 文件 | 解压后的原生程序 |
| --- | --- | --- |
| Windows 10/11 x64 | `GSH-Windows.zip` | `gsh-mcp.exe`、`gsh-windows.exe` |
| macOS 15.2+，Apple Silicon | `GSH-macOS-arm64.zip` | `GSH Studio.app`、`gsh-views`、`gsh-sketch` |

解压后进入含本文件的目录。若设置过 `GSH_HOME`，确认它没有指向旧版本。

**Windows PowerShell**

```powershell
codex mcp add gsh -- (Resolve-Path .\gsh-mcp.exe).Path
codex mcp get gsh
```

其他支持本地 stdio MCP 的客户端可参考下面的配置：

```json
{"mcpServers":{"gsh":{"command":"C:/absolute/path/to/gsh-mcp.exe","args":[]}}}
```

## 给模型的调用说明

运行 `tools/list` 检查实际版本（2.0.0-dev 提供统一的三工具接口 `vision`、`screen`、`gsh`）：

1. **连接与观察（`vision`）**：
   - `vision {"action":"windows","app":"notepad"}` 按应用名列出窗口与 PID。
   - `vision {"action":"connect","window":12345,"feedback":"both"}` 连接已授权窗口。
   - Windows 上访问公开网站用 `vision {"action":"browser","url":"https://example.org/"}`，后续 `browser` 调用默认在同一后台标签继续导航，传 `fresh:true` 可新建临时配置。
   - 精简控件列表与本机等待见 [Context.md](Context.md)（`feedback:"context"`、`since`、`until`、`recall`）。
2. **截图像素交互（`screen`）**：
   - 坐标 `x, y` 与 `toX, toY` 始终使用**最近一张截图的 PNG 像素坐标**；滚动 `dy` **正数向下、负数向上**。
   - `screen {}` 取最新截图；`screen {"x":320,"y":216,"replace":true,"text":"example","key":"enter"}` 点击输入框、全选替换并回车；`screen {"dy":400}` 向下滚动；`screen {"key":"back"}` 在临时浏览器返回上一页。
3. **控件名与批处理（`gsh`）**：
   - `gsh {"op":"press","name":"Search"}` 或传 `contains` 唯一子串 / `role` / `ref`。
   - `gsh {"op":"run","steps":[...],"feedback":"context","until":[...]}` 一次执行多个控件步骤并本机等待结果。
4. **结束断开**：用完调用 `vision {"action":"disconnect"}` 释放原生进程并关闭临时浏览器。

如需移除 Codex 中的注册，执行 `codex mcp remove gsh`。
