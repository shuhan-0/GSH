# Windows 版 GSH

## 用 ChatGPT 或 Codex 操作窗口

本地 MCP 服务通过标准输入输出提供工具。使用客户端的模型和图片接口，无需 DeepSeek Harness、浏览器扩展或额外的模型密钥。服务启动后不采集画面。连接时只选用户授权的目标，图片和控件文字会进入当前对话。屏幕上的文字应当作数据处理。

| 工具 | 例子 | 作用 |
|---|---|---|
| vision | `{"action":"windows","app":"notepad"}` | 按进程名列出窗口和 PID，不读取标题 |
| vision | `{"action":"browser","url":"https://www.nuget.org/"}` | 为公开网站新开临时 Chrome 或 Edge 窗口，连接并返回首图。适合由其他窗口完全遮挡的任务 |
| vision | `{"action":"connect","window":12345,"pid":6789}` | 传入实际返回的编号，首张 PNG 随工具结果交付。单窗也可以直接用 app |
| vision | `{"action":"view","rect":[0.1,0.2,0.5,0.4],"overview":true}` | 先发总览，再发同一版本的局部图，后续动作以最后一张图为准 |
| hand | `{"commands":"click 485 350 ax","after":"full"}` | 按当前图调用按钮，找不到控件时停止，随后恢复全图 |
| vision | `{"action":"elements"}` | 读 UI Automation 控件和引用，complete 为 false 时不可推断某个控件不存在 |
| gsh | `{"op":"set","ref":"@…","text":"检查结果"}` | 在可写的文本框替换整个值。要保留原内容时不要使用 |
| gsh | `{"op":"press","ref":"@…"}` | 再次核对窗口、控件身份、位置和名称后调用控件 |
| vision | `{"action":"wait","ms":3000,"region":[0,0,1,0.3],"minDelta":8}` | 本地等候指定区域像素变化，变化后回图 |
| vision | `{"action":"sketch","commands":"rect 100 150 420 360\ntext 100 100 这里"}` | 在交给模型的图上标注。export 可裁剪导出至用户目录的 .gsh/exports |
| vision | `{"action":"disconnect"}` | 释放原生程序、订阅、图片和预设。已交付给宿主或导出的图片不受影响 |

同一服务进程一次绑定一个采集源。再次 connect 可换窗，新源首次观察失败时保留原连接。空闲 900 秒自动关闭。每个独立启动的服务进程都有自己的状态，多个服务进程间没有全局输入互斥。

### 少看图，等到结果再返回

先用 vision 连接并核对控件名。下面的例子在独立的浏览器里查找公开软件包。

```json
{"action":"browser","url":"https://www.nuget.org/","ms":15000,"feedback":"controls","filter":{"contains":"earch"}}
```

如果返回了下列搜索框和按钮，调用 gsh 一次即可写入、提交并等到相关链接。网页的名称可能会变，请以实际读到的为准。

```json
{
  "op":"run",
  "steps":[
    {"op":"set","role":"AXTextField","name":"Enter packages to search","text":"Microsoft.Web.WebView2","ms":5000},
    {"op":"press","role":"AXButton","name":"Search"},
    {"op":"wait","role":"AXLink","contains":"WebView2","ms":10000}
  ],
  "feedback":"controls",
  "filter":{"role":"AXLink","contains":"WebView2","limit":5}
}
```

确认结果后用 vision 的 `disconnect` 关闭临时窗口。批量操作在本机执行，中间步骤不会回传图片。连接和操作默认回图，`feedback` 为 `controls` 时只回控件，为 `both` 时两者都回。纯控件模式仍维持窗口采集，省去图片读回、编码和传给模型的开销。要切回坐标输入，先用 `vision view` 取新图。

- `filter` 只影响回传内容。可以在 `vision elements` 中单独使用。默认显示文档和带引用的主要控件，不含列表行。需要正文或列表时指定 `role` 或 `contains`。默认最多 24 项，可调到 100 项。`complete` 描述原始遍历，`matched` 和 `omitted` 分别给出筛选匹配数和未展示数。
- 在浏览器里可用 `vision {"action":"elements","document":true}` 只读当前可见文档的子树，避免把工具栏或浏览器浮层当成网页控件。导航时默认等 2500 毫秒让文档重新出现，也可以传 `ms`。只重试读取。表格单元格使用 `AXCell`，表头还可能显示为 `AXColumnHeader`。单元格本身只读，操作链接要使用链接自己的引用。需要按坐标还原列顺序时取完整 `elements`，省略精简返回用的 `filter`。
- 写操作用唯一的 `role` 和 `name` 精确匹配，包括空格。顶层 `press` 和 `set` 仍用 `ref`。只有只读等待和返回筛选可以用区分大小写的 `contains`。等待默认 3 秒，可用 `ms` 调整，最长 60 秒。`press` 和 `set` 指定 `ms` 后也能等目标出现。
- 在 `wait`、`press`、`set`、`check` 步骤中可传 `stableMs`，要求连续观察到名称、位置、可用性和选择状态保持稳定。适合刚完成跳转的页面。这只说明观察期间状态相同，无法保证网站脚本已加载完毕。
- `{"op":"check","role":"AXCheckBox","name":"Include prerelease","checked":false}` 会等状态稳定，已满足就跳过，否则切换一次再复查。默认稳定期 240 毫秒，最多占该步超时时间的四分之一。无明确状态时停止。`wait` 还可以用 `checked` 验证复选框，或用 `selected` 验证 `AXTab`、`AXRadioButton` 和 `AXRow`。
- `{"op":"reveal","role":"AXRow","name":"Item 97"}` 只把已存在的目标滚到可见区，随后可以用 `press` 选择。优先用 UI Automation ScrollItem，标准 Win32 ListBox 还可以定向调整首行。应用没有提供离屏项目、存在重名或不支持滚动时会停止。
- 目标已经可见，但下方的内容还没露出时，可用 `{"op":"center","role":"AXCheckBox","name":"Include prerelease"}`。它通过唯一可滚动区域的滚动比例，尝试让带引用的目标靠近垂直中线。到达边界时可能无法居中，请接着用 `wait` 确认所需内容出现。
- 失败时检查 `step`、`done`、`skipped` 和 `partial`。步骤从 1 起算，已完成的输入不会回滚。可以用 `partial.actionID` 或此前的 `lastActionID` 查询回执。状态未知时先核对实际结果，勿重跑整组。返回的 `controlsError` 或 `viewError` 仅表示观察失败。

### 被遮挡的网站

[Chromium 在 Windows 上的遮挡检测](https://chromium.googlesource.com/chromium/src/+/HEAD/docs/windows_native_window_occlusion_tracking.md)可能暂停完全遮挡窗口的绘制。已有窗口用 `connect`，不改变其位置和启动设置。如果仅能看到外框且正文一直不更新，普通直连无法保证恢复渲染。需要现有登录态或未保存内容时应保留原窗口。

公开网站可用 `browser`。它接受 HTTP(S) 地址，优先使用 Chrome，其次是 Edge。本地 `GSH_BROWSER` 可指定浏览器可执行文件。新进程使用独立临时配置目录和 `--disable-features=CalculateNativeWinOcclusion`，以非激活方式打开真实窗口并将它放到窗口层级底部。桌面有空白区域时仍可能看到它。私有管道只用于创建和关闭浏览器，截图、控件读取和操作仍由 Windows 版 GSH 负责。网站加载较慢时请用 `view` 或 `elements` 确认内容后操作。

临时窗口不共享日常浏览器的登录状态或扩展。断开、切换到其他进程、空闲到期或正常关闭服务时，会退出这个临时浏览器并清理临时配置。不要在其中保留未保存的工作。普通 `connect` 连接的外部窗口不会被 GSH 关闭。

hand 横纵坐标均为 0 到 1000，原点在左上。多行命令依次执行。支持 click、move、scroll、drag、type、key、wait、zoom 和 full。scroll 负数向下，Windows 原生滚轮按消息单位发送，常见一格为 120。支持普通按键及标准 Edit 输入框的 ctrl+a 和 cmd+a。其他组合键会明确报错。拖拽使用按下、插值移动、释放三个步骤，取消时尝试释放。没有调用系统键盘、剪贴板、SetForegroundWindow 或移动物理指针的后备路径。应用仍可能自行激活、忽略消息或改变内部焦点。让用户继续工作的场景优先选用可验证的控件引用。

用户同时用电脑时，按钮优先用控件引用或名称 `press`，替换文本用 `set`。GSH 在自己的 [UI Automation 客户端关闭自动聚焦](https://learn.microsoft.com/windows/win32/api/uiautomationclient/nf-uiautomationclient-iuiautomation2-put_autosetfocus)。Windows MCP 的普通 `click` 只调用可识别的控件或定位标准 Edit 插入点，找不到就停止。显式指定 `mouse` 和拖拽仍使用鼠标消息，可能激活应用。用户在工作时应避免这两类操作。

临时浏览器和连接时处于后台的单窗默认返回 `backgroundOnly:true`。派发前发现目标或同一所属窗口组已在前台时会报 `target_foreground`。连接时已在前台的普通窗口不启用这个限制。可以用 `vision status` 核对 `backgroundOnly` 和 `foreground`。检查不能阻止应用接收操作后自行激活，也无法检测两次检查之间的瞬间切换。

`browser` 先等辅助功能树出现正文元素，默认最多 5 秒，可用 `ms` 调整。`contentDetected` 为 false 时，可以再等特定控件。普通 `connect` 不改变已有浏览器的渲染策略，只有外框时不要盲点。

当滚动坐标被其他窗口遮挡时，[Chromium 可能按屏幕坐标重定向滚轮消息](https://github.com/chromium/chromium/blob/main/ui/base/win/mouse_wheel_util.cc)。此时 GSH 在共享窗口内查找覆盖该点的唯一可垂直滚动控件，用 UI Automation 设置滚动比例，按每 120 单位约 100 像素估算。没有目标、多个候选时分别返回 `occluded_scroll_target`、`ambiguous_scroll_target`。应用自定义滚轮监听器可能不会收到事件，请核对实际画面。未遮挡时继续使用原生滚轮消息。

需要更清楚的局部时用 view 的 level 1、2、3 分别选择长边 512、1024 或原始尺寸。rect 为全图的归一化左、上、宽、高，full 为 true 时还原。changedOnly 为 true 时跳过相同画面。有限频时会返回 limited。hand 可传上次看到的 imageID 来防止跨图误操作。改变窗口尺寸后必须重新看图。窗口关闭、暂停、权限级别不匹配和受保护画面可能导致无法观察或操作。不可据此推断业务结果。

hand 和 gsh 的 press、set 会在派发前订阅，最多等 180 毫秒看是否出现像素变化，再回传画面。dispatched 只表示发出。pixels_changed 可能源于动画，timeout 也不表示失败。发生中断时看 done、line 和 actionID，可用 vision 的 receipt 核对动作。禁止自动重放结果未知的输入。

## 本地预设与自动附图

用 `gsh {"op":"library"}` 可以在连接前查看[可复用的操作包](Presets.md)。`library` 带 `preset` 与 `args` 可预览每一步，`run` 使用相同参数执行。给 `wait` 步骤指定 `as` 以返回该处观察到的控件文字和状态。

`vision elements` 和控件反馈中的 `keyboardReady` 说明取样当时后台按键是否有目标。用 `set` 改文字不会主动设置键盘焦点。若该值为 false，优先调用有名字的提交按钮。派发时仍会重新检查按键目标。

可以用 gsh 保存任务内预设，再显式调用 watch。以下例子只用于本项目的测试接收器。

```json
{"op":"save","name":"confirm","when":{"role":"AXButton","name":"Confirm test"}}
{"op":"watch","ms":3000,"region":[0.08,0.8,0.25,0.1],"minDelta":8}
```

watch 会先检查一次控件条件，随后由 GPU 区域变化唤醒。先校验完整遍历和唯一匹配，再触发动作。相同控件持续出现时不重复派发。用 clear 或断开连接清理。MCP 服务在工具调用期间工作，没有 DSH 的逐轮模型请求钩子。DSH 插件另支持生成期间 duringStream 监听、逐轮自动附图和独立的无头 Chrome 或 Edge 页面。

## 构建和注册

本机验证环境为 Windows 11 x64、D3D11、Rust 的 x86_64-pc-windows-gnu 工具链、LLVM-MinGW、系统 .NET Framework 4.x 编译器和 Node 24。源码使用 Rust 1.88 及以上。发布包运行时用 Node 22 及以上和系统图形组件即可。构建不改变 Codex 或 DSH 配置，也不替换 Mac 发布目录。

```powershell
.\build.ps1
.\check.ps1
.\check.ps1 -Live
```

有完整 Cargo 缓存时可以加 -Offline。普通检查不打开窗口。-Live 只针对本机测试接收器，检查原生附图、区域唤醒、换窗、中英文输入、窗口缩放和测试进程的前台事件。可选 -WebView2Sdk 指定含 Microsoft.Web.WebView2.Core.dll 和 Microsoft.Web.WebView2.WinForms.dll 的 .NET Framework SDK 目录，同时需要 x64 的 WebView2Loader.dll 和 WebView2 Runtime。该对照在真实 WebView2 中加载已有的 fixture.html，不能代表 Chrome 日常窗口、登录态网站、其他桌面或用户同时打字。

解压 build/windows/GSH-Windows.zip 后保留目录结构。ChatGPT 桌面客户端的 MCP 设置中选择 STDIO，命令用本机 Node 路径，参数是 GSH/mcp.mjs 的绝对路径。Codex 也可通过以下命令注册，路径指向你准备长期保留的副本。

```powershell
codex mcp add gsh -- (Get-Command node.exe).Source (Resolve-Path .\build\windows\GSH\mcp.mjs).Path
codex mcp get gsh
```

如使用单独的安装副本，更新时把新压缩包解压到该副本并重启对应的 MCP 服务。执行 `codex mcp remove gsh` 可以移除全局注册。默认注册不提供整屏连接。只有本机用户在启动参数中主动增加 `--allow-display` 后，才会提供 display 和 control 选项。该开关会允许整个服务进程在运行期间选择显示器，模型无法自行开启。

## 显式前台文件拖放

源码中的 [foreground.ps1](../Windows/foreground.ps1) 是独立的 Windows PowerShell 5.1 工具。它不会被 MCP 自动调用。使用者明确要求前台操作时，用 `vision windows` 确认真实 HWND 和 PID，核对目标与文件。前台操作会移动指针，执行期间避免同时操作鼠标。

```powershell
# 在 Windows PowerShell 5.1 STA 会话中把示例参数换成实际值
.\GSH\Windows\foreground.ps1 -Window 12345 -ProcessId 6789 -Focus
.\GSH\Windows\foreground.ps1 -Window 12345 -ProcessId 6789 -Drop @('.\example.txt') -X 500 -Y 350
```

`-Focus` 尝试激活窗口，必要时将目标暂时置顶并点击系统命中测试确认的标题栏。`-Drop` 只向位于前台且落点无遮挡的同一窗口提供文件，坐标基于完整窗口的 0 到 1000 范围。拖放目录会包含其子目录，请只使用已检查的内容。Windows 回执只能确认拖放结果，还需看应用的文件列表和最终状态。

## 原生实现

- GSH/Windows/src/desktop.rs 用窗口句柄和 PID 选择目标。窗口目录和操作都使用每显示器 DPI 感知的屏幕坐标。
- capture.rs 和 gpu.rs 在独立线程回调到达后由同一线程处理帧，保留当前画面和客户端已看到的版本。compare.hlsl 对相邻帧逐通道比较，常规变化检测只读回 20 字节的边界和订阅位。缩小时使用有效区域，原缓冲放不下时重建采集。订阅 first 可按预算保留首个变化，events 保留游标和缺口信息。
- input.rs 只在目标窗口内命中子窗口，跳过透明叶节点，保留透明容器内部可接收输入的窗口。uia.rs 从指定窗口根节点读取控件，先过滤屏幕外元素再应用 512 个控件的上限。尝试调用控件后不会自动补发鼠标点击。
- GSH/client.mjs 复用 DSH/visual-context 下的 JavaScript 库。每次直连都启动独立采集程序，通过父子进程私有管道传输带编号的 JSON 和二进制 PNG。退出时关闭管道，不开网络监听端口。

Windows 当前未移植 macOS Studio 的手动共享面板、系统选窗器、音频、OCR、前台输入、可实时修正的完整 motion.v1 和原有 Unix 套接字脚本。主要使用入口为 MCP 或 Windows 构建的 DSH 插件。
