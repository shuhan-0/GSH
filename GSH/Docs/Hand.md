# 原生输入与自动附图

DSH 的 `hand` 按当前图归一化到 0–1000。GSH MCP 的 `screen` 也按当前图归一化到 0–1000。Windows 普通模式优先尝试明确命中的无障碍控件或编辑框插入点，未找到可操作控件时可向目标窗口投递鼠标消息。应用可能自行激活。若无障碍动作已经尝试执行但结果不明，不会再补点。

DSH 的 `click 500 500 ax` 和 `click 500 500 mouse` 分别对应 GSH 单点简写的 `via:"ax"` 和 `via:"mouse"`。前者只接受无障碍动作，后者请求窗口鼠标消息。隔离浏览器禁止原生鼠标按下和拖动。`clickVia` 标明点击路径。

连续按住、移动和释放请用 `screen.actions`。省略 `via` 时，普通单窗在精确前台且支持系统输入时使用 `system`，会影响真实键鼠。后台走 `window`，临时浏览器有网页通道时走 `page`。也可显式指定路径。编辑框导航、降级回执和系统相对移动见 [Windows.md](Windows.md)。

## 操作后看哪里

- `{"commands":"click 500 500","after":"full"}` 在当前图中间点击，下一次看整个采集源。
- `{"commands":"key enter","after":"zoom 100 200 900 750"}` 回车后看完整采集源的指定矩形，参数依次为左、上、右、下，范围 0–1000。
- `after:"same"` 保持取景并请求刷新。省略 after 沿用通常的变化检测，不额外等待。

after 和命令中的 zoom、full 二选一。原生路径在最后一个动作前订阅目标区域，动作后最多等待 180 毫秒的变化事件，然后请求下一次符合条件的附图。超时也会请求刷新。取景保持到再次修改。切换整屏输入目标时回到全图。图片额度、暂停和来源可用性仍然有效。

`result: dispatched` 表示输入已发出。动作后的 `observation` 只描述像素观察结果。监测到变化时为 `pixels_changed`，正常观察到期且没有变化时为 `pixels_unchanged`，未取得有效观察结果时为 `unavailable`。重复点击可能执行两次却留下相同画面，动画也可能在没有操作效果时改变画面。显式请求 `vision wait` 并等到期限仍无变化时，返回 `event: timeout`。

## 跨空间连接

`vision {"action":"windows","app":"Safari"}` 可按本地化名称、应用包名或 Bundle ID 查找。多窗时用 `vision {"action":"connect","window":371}` 直连实际返回的编号，默认后台。切换模型观察的窗口不需要切换用户的 Space。出现 first_frame_timeout 时原连接仍保留。

onScreen=false 表示当前未显示，可能位于其他空间。整屏控制只命中当前显示器上的窗口。目标 onDisplay=false 时改用 connect window。窗口全屏或恢复时，只要系统保留原窗口和采集流，画布会更新尺寸。应用重建窗口后要重新查编号。

窗口目录借助可选的 SkyLight 接口过滤内部窗口。接口不可用时，系统列表可能包含更多隐藏对象。最小化、系统暂停或应用停止绘制时无法保证实时更新。暂停后保留同一窗口的连接，等待新画面，不重复发送动作。

在本机跨空间测试中，独立 AppKit 和 WKWebView 窗口都收到了按键和点击。WKWebView 停留在后台数秒后进入 hidden，文字和滚动仍可生效，但系统交给 Metal 的网页区域可能已经变白。此时不要根据旧画面重复操作。真实 Safari 的行为需要独立验证。

## 后台键盘

整屏会话中用 vision control 指定 window 或图上选点，不用重新共享。前台控制的 systemFront 仅表示目标应用当前拥有系统前台，无法判断副屏遮挡或应用内哪个窗口正在收键。底层 hand status 的 targetFront 保留原有同一语义。

macOS 27 以上且相关私有接口可用时，WindowRoute 可以临时选择进程内按键窗口，动作结束尝试恢复。应用可能自行改变激活状态。用户在同一应用打字时仍可能相互影响。环境无法确认键盘目标时会返回路由错误。

## 独立 CLI

> 以下命令是旧版 DSH `hand` CLI，不是当前 GSH MCP 接口。GSH MCP 的 `screen`、`annotate` 以及 `vision` 返回的 `imageBounds` 统一使用当前图的 0–1000 千分坐标；不要把旧 CLI 的参数格式与 MCP 调用混用。

```sh
tools="$HOME/.dsh/skills/gsh/scripts"
export GSH_SESSION="$("$tools/gsh" status | python3 -c 'import sys,json;print(json.load(sys.stdin)["session"])')"
export GSH_CLIENT="$(uuidgen)"
"$tools/hand" controls
"$tools/hand" request
```

手动共享的 CLI 由 Studio 面板授权。客户端可查询 hand status。只在任务需要时选择下列动作，不要原样连续执行。不同 Shell 进程之间通过 --session 和 --client 显式绑定，或保留同一环境。不要公开完整客户端凭据。同一 macOS 用户的本地进程共享访问边界。

| 命令示例 | 语义 |
|---|---|
| hand set @引用 'Orchid' --look 150 | 设置控件，派发后等 150 毫秒再取图，viewError 表示仅回图失败 |
| hand press @引用 | 执行按钮动作 |
| hand scroll-to @引用 0.5 | 设置可写滚动条到中点 |
| hand release | 撤销当前客户端请求或授权 |
| hand request --scope foreground | 另外申请前台授权 |
| gsh image --max-edge 1200 | 取得图片与 imageID |
| hand click 77 202 --image 图片编号 --look 150 | 图片像素从左上开始。另支持 --button right、--count 2 |
| hand move 77 202 --image 图片编号 | 对目标进程发送鼠标移动事件，应用对悬停的响应可能不同 |
| hand scroll .5 .5 -240 --unit --dx 0 | 显式用整窗归一化坐标。每轴使用有符号 32 位像素值 |
| hand key cmd+shift+z | 组合键使用美式物理键位，支持 cmd、shift、opt、ctrl |
| hand type '内容' | 自动按 UTF-16 分批发送，不操作剪贴板 |
| hand receipt 动作编号 | 仅查询回执。dispatched 代表已派发。未知结果不要自动重放 |

同一会话保留最近 64 个 imageID 坐标映射。附件文件的过期时间独立。等比缩放后用 --display 宽 高。默认旧图仍可在同源、几何不变时派发，回执 stale 表示派发前版本已变。仅要求版本一致时用 --strict 或 --revision。--unit 直接按当前窗口归一化定位。裁剪和对称留白参与换算，来源变化、坐标落在留白或无法确定映射时报告原因。
