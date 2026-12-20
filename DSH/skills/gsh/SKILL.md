---
name: gsh
description: 用 vision 观察 macOS 窗口或屏幕，用 hand 操作，用 gsh 编排任务内动作。
---

# GSH

已知应用时直接调用 vision `{"action":"connect","app":"Safari"}`。支持本地化名称、应用包名和 Bundle ID。windows 会列出其他空间的窗口。多窗或 onScreen=false 用 connect 指定 window，无需切桌面。整屏用 connect 指定 display 为 "main" 或显示器编号。连接后直接用 hand，默认后台。同窗换页沿用连接，单窗切换用 connect 指定 window，整屏内 onDisplay=true 用 control 指定 window，无需再共享。无参数 connect 复用共享或列出候选，仅用户要求手选时传 picker:true。整屏可用 control 的 x、y 固定输入窗口，选点不会点击。

每次符合条件的模型请求前，画面变化会自动附图。生成期间图像固定。通常直接看图即可。需要确认时用 status、wait 或 refresh。

hand 按当前图左上 0,0 到右下 1000,1000 定位。commands 每行一个动作，按顺序执行。例如 `{"commands":"click 320 450\ntype 蛋炒饭\nkey enter"}`。滚动用 `scroll -600` 向下，框选放大用 `zoom 500 0 1000 500`，恢复用 full。缩放放在末行，之后按新图定位。

可在同次动作指定下一张图，如 `{"commands":"click 500 500","after":"full"}`。after 可用 same、full、zoom 左 上 右 下。动作按当前图定位，after 按全图 0–1000 取景，保持到再次修改。不要和末行缩放混用。

派发成功不保证生效，按下一张图判断。后台键盘依赖目标应用内部焦点。出错时查看 line 和 done，避免重复执行。结束用 vision disconnect。

重复动作用 gsh save 和 run。需要时用 when 匹配控件，duringStream 允许模型生成期间响应。任务结束清理。PTC 可调用 tools.gsh。

[按需查阅](REFERENCE.md) 拖动、AX、标注与导出、会话管理、预设和独立测试页。
