# 原生动作流 motion.v1

## 一次拖动

DSH 通过 vision connect、vision control 得到 session 和 client，供 hand 使用。共享整屏时用 vision control 指定窗口或在 flow 传 --window。以下示例假设已绑定 GSH_SESSION 和 GSH_CLIENT，且 hand 在 PATH 中。ID 由发起者生成，每次动作使用新 ID。

```sh
hand flow --id drag-01 '[
  {"op":"move","x":0.18,"y":0.35},
  {"op":"down"},
  {"op":"move","x":0.75,"y":0.50,"ms":900},
  {"op":"up"}
]'
```

flow 同步返回，其他连接可并发查询或修正。当前会话的常规单动作截止时间为 15 秒。使用上层并发任务或长连接发送修正，逐轮串行调用可能来不及。

```sh
hand flow-status drag-01
hand flow-aim drag-01 .82 .49 --step 2 --version 0
hand flow-patch drag-01 --from 3 --version 1 '[{"op":"move","x":0.84,"y":0.5,"ms":120},{"op":"up"}]'
hand flow-stop drag-01
hand receipt drag-01
```

后四条展示可选操作。只有拖动仍在执行、目标步骤仍有效时才接受修正。stop 仅停止该流，保留连接。释放是结束按住状态，无法撤销应用已经处理的操作，拖放可能在当前位置落下。

## 传输约定

- 所有请求带 op、session、client 和 action_id。flow 附 steps。按窗口起始外框左上角归一化，x 和 y 取 [0,1)，向右向下为正。窗口移动后需要新流重新映射。
- move 的 ms 为持续毫秒，正时长需要已知起点，按单调时间平滑插值，约 60 Hz。down、up、click 支持 left、right、middle。省略位置时沿用本流上个点。scroll 使用有符号 dx 和 dy，macOS 是像素滚轮单位。wait 接收 ms。
- key、keyDown、keyUp 使用 key 字段，支持现有 Stroke 键名与 cmd+a 等组合。单独修饰键保持尚未实现。文字沿用 hand type。按住的键和鼠标须在完整路径上配对。中断时尝试释放。
- flow-status 的 next 是下一未领取步骤的零基下标，moving 是可调整的移动步骤，-1 表示当前没有。version 初值为 0。flow-aim 指定 step 和新 x、y，保持原截止时间。flow-patch 将 from 起的未领取后缀整体替换成 steps。每次修正成功递增版本。同版本并发修正只有第一条提交成功。迟到的修正不回放，查询新状态后由发起者决定是否重新提交。
- 前台流发到系统 HID 事件通道，与人共用指针和键盘，落点按真实桌面命中。后台流向 PID 派发，鼠标带窗口编号，键盘由应用内部焦点决定。无法保证后台应用接收或准确落入特定标签页。普通单步 hand 命令沿用旧派发方式。dispatched 只表示已投递。
- 单写者只覆盖本次 GSH 会话。主模型和预测工蜂共用 action_id，不各自派发点击。未来可让工蜂基于 frame、action_id、version、moving 提交建议，宿主跟踪额外调用次数与实际采纳率。本轮实现执行和修正接口，未启动预测模型。

## 无派发验证

运行 verify.sh 的 --headless 模式检查事件构造、负原点、轨迹、版本冲突、途中改落点、中断释放。python3 Tests/motion_cli.py 验证命令到 JSON 的转换。真实应用接收率、工蜂预测时延与人机同时操作仍需单独实测。
