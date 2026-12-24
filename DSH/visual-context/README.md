# GSH 0.7.18 · 从 DSH 发起共享

Windows 版插件压缩包随根目录 `build.ps1` 构建，内含原生程序。应用名用进程名，例如 `notepad` 或 `notepad.exe`。支持单窗、整屏确认、自动附图和后台控制。Windows 不提供系统选窗器或前台模式。ChatGPT / Codex 可直接使用[独立 MCP 入口](../../GSH/Docs/Windows.md)，无需启动 DSH。下文的 macOS 权限和 Studio 面板仅适用于 Mac。


插件使用宿主提供的 LLM 和工具接口，加载时检查所需方法。升级 DSH 无需匹配单个 rc 版本。

优先使用本轮自动附图直接判断和操作。GSH 在每次符合条件的模型请求前检查更新，变化时附入最新可用画面，生成过程中画面固定。通常无需再调用截图、OCR 或 export。未附图可能是画面未变、限频、额度或连接问题。有疑问时查 status 或 refresh。

- 已知应用直接 `vision {"action":"connect","app":"Safari"}`。也可以先 `vision {"action":"windows"}` 查看各空间的应用名、PID、窗口编号和显示器。多窗时用 `vision {"action":"connect","window":42}` 指定一个。连接成功后直接用 hand，默认后台。
- 看整屏用 `vision {"action":"connect","display":"main"}`，副屏用显示器编号字符串。看图后用 `vision {"action":"control","x":420,"y":350}` 按当前画面 0–1000 坐标选中窗口，或用 control window。只改变输入目标，画面仍是整屏。再次 control 不带目标恢复按位置命中。
- 应用名支持本地化名称、应用包名和 Bundle ID。其他空间的窗口用 connect window 直接连接。整屏模式下，只有 onDisplay=true 的窗口可用 control 固定。
- 同窗换页沿用连接。切换原生窗口直接再次 connect 指定 window，不需要 disconnect。无参数 connect 复用已有共享，空闲时返回候选窗口。仅在用户要求手选时传 picker:true。

- 独立网页直接用 `vision {"action":"virtual","url":"https://example.org"}`。换来源前 disconnect。多会话各自可开虚拟页。
- 用 `hand {"commands":"click 320 450\ntype 蛋炒饭\nkey enter"}` 连续操作。每行一条，按顺序执行。需要看中间结果时分开调用。

坐标按当前图左上 (0,0) 到右下 (1000,1000) 计算。放大后重新按当前图定位。

```text
click 320 450
move 500 300
scroll -600
scroll 400 500 -300
drag 200 300 800 600 420
key cmd+a
type "含空格的文字"
wait 200
zoom 500 0 1000 500
```

scroll 负值向下，默认在画面中心。drag 最后一项和 wait 按毫秒计。zoom 指定左上与右下，full 恢复整图，两者放在末行。type 接原文或 JSON 字符串。

`ok` 只表示派发完成。出错看 line 和 done，先看结果再决定是否重试。原生键盘依赖应用内部焦点。vision wait 等画面变化，refresh 重看，status 查状态，disconnect 断开。


## 连接与底层接口

启用插件后，当前模型可以自行读取和后台操作指定窗口。窗口图像会随请求发送给当前模型服务商。直接连接需要 macOS 屏幕录制权限，键鼠需要辅助功能权限。系统权限不足时返回状态，不主动弹出设置窗口。手动在 Studio 共享的窗口也可被同一用户的本地 CLI 读取。

首次直接共享整屏时在 DSH 确认，可按模型记住。vision forget 清除整屏偏好并断开。显式使用系统选窗器时由 macOS 提示。原生连接默认空闲 900 秒释放。vision disconnect 结束附图并关闭插件启动的采集进程，手动共享由 Studio 停止。已发送的图片不会被撤回。

插件支持 GSH_HOME，默认查找 ~/work/gsh。level 0 暂停，1 预览，2 常规，3 原图。仅变化时附图，refresh 主动复看，wait 本地等待。

在同一次 hand 请求中可用 `after` 指定动作后的取景。示例与完整参数见[操作参考](../skills/gsh/REFERENCE.md)。
