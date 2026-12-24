# 本机协议与行为程序

DSH 用户参阅[输入与取景](Hand.md)。下文说明底层协议。

## 生命周期

Studio 手动共享和 DSH 直连使用本机套接字。手动共享的默认地址为 DARWIN_USER_TEMP_DIR/gsh-studio/shell.sock。直连使用独立地址。临时暂停会清空旧画面与引用，恢复时核对 session 和 captureEpoch。练习窗口仅在测试构建中可用。

每次连接发送一行 UTF-8 JSON，接收一行 JSON。仅二进制 image 成功时，JSON 头后紧跟 bytes 指定长度的 PNG。请求上限 64 KiB，最多八个并行连接。成功为 {"ok":true,"result":{…}}，失败为 {"ok":false,"error":"…"}。先发送 {"op":"status"}，取 result.session。此后所有请求带 session。示例代码会自动绑定。版本不匹配要重新观察后再决策，遇到执行结果未知时不要直接重试。

## 订阅与取图

保留兼容字段 api=0.7。用 status.features 中的 vision.v1 识别新入口。以下为原生 CLI 示例，SDK 的同名方法接收关键字参数，image 返回字节字段 data。DSH 的 image 由服务端创建附件，省略输出文件名。

```sh
./gsh subscribe --rect 0.02 0.29 0.5 0.16 --ttl 60
./gsh next "$id" --session "$session"
./gsh image crop.png --subscription "$id" --version "$version" --session "$session"
./gsh unsubscribe "$id" --session "$session"
```

id 和 session 取自订阅结果，version 取自 ready 时的 next。省略订阅和版本时，image 读取当前已完成画布。版本标记内容或几何更新，frame 和 revision 各自计数。receivedAt 和 completedAt 是本机单调时钟秒数。size 为整张画布像素，pixels 为裁剪像素框，imageSize 为实际交付尺寸。rect 总是整张画布的归一化坐标，原点在左上。已保留区域可再裁剪。--max-edge 限制长边。

- first 默认锁定第一次匹配变化。--min-delta 选择相邻处理帧的单个 BGRA 通道最小差值，默认 1，范围 1 至 255。更高阈值可能错过慢变。采集源未交付的画面无法复原。coveredInputs 统计在等待处理时被覆盖的输入。
- --policy events 仅记录每个订阅最近 128 个事件。next ID --since N 返回游标之后的事件。gap 表示断档，--hz 1 至 60 可合并通知，merged 记录合并量。此模式没有过往图像。
- 从订阅时开始计时，默认 30 秒，允许 1 至 300 秒。同时最多 8 个订阅，保留像素预算共 128 MiB。过期返回 expired，未就绪返回 not_ready。切换、暂停、关闭会清理订阅。图片编码最多并发两次，PNG 上限 32000000 字节。
- DSH 私有附件最长约 120 秒，总量受 24 份及 128 MiB 限制。正常退出时清理，强制终止可能遗留临时文件。宿主读图后的副本由宿主管理。取消订阅不删除已交付的附件。
- 观察条件缺失、过期或截断而无法判断时，if 停止并返回 observation_unknown，wait 可在截止前重试。

## 客户端授权与回执

练习窗口直接用 `./gsh see`、`./gsh set Filename hello` 和 `./gsh press Start --expect DONE`。真实窗口先用 Studio 选择并启用读取。以下操作需在同一终端环境完成。

```sh
./gsh status
./gsh see
export GSH_CLIENT="$(uuidgen)"
./gsh request
```

核对 request 返回的 8 位编号与 Studio 显示一致，再在 Studio 手动授权。凭据是完整的随机 UUID，只交给本次客户端。不要写入日志、版本库或提示词。普通输入不撤权。需要人工操作终端时可先提交含 await_arm 的作业，再回到 Studio 授权。用完执行 `./gsh cancel` 和 `unset GSH_CLIENT`。Python 复用同一个 Shell 实例即可，实例会在未设置环境变量时自动生成凭据。

- `./gsh see` 默认读控件。来源为 lab 或 ax。AX 初始化失败且没有过滤条件时尝试 OCR，返回 source=ocr 与原因。OCR 框不生成控件引用。AX 结果为空或部分可读时可以另用 `./gsh ocr` 或 `./gsh snapshot view.png`。
- `./gsh see --name Export --role AXButton` 精确过滤，可另加 --identifier。可操作候选带有 @ 开头的短引用。取返回的 ref 作为 press 或 set 的第一个参数。协议直接传 ref 字段。引用仅在当前会话有效，保留最近 512 个。派发时重新遍历并核对窗口、元素、角色、名称及几何。无匹配、歧义或查询不完整时停止。
- `./gsh press Export --id trial-42 --expect "DONE 42" --timeout 5` 只发送一次。expect 要求派发前没有、派发后出现精确名称，使用控件树，最长 10 秒。最好让界面回显本次唯一编号。仅凭 DONE 无法证明业务成功。不会把 OCR 字样自动当成可点击对象。
- `./gsh receipt trial-42` 可查看单次动作。pending 表示准备中，refused 表示派发前拒绝，dispatched 表示已派发，verified 表示观察到期待变化，unknown 表示已经尝试但结果不明。超时返回 unknown 时 CLI 退出码为 2。AX 调用失败也可能返回错误，请查回执。使用 --id 以便在连接中断时核对。会话只记最近 256 个 ID，切换来源或重启会清除。查询不到记录不能证明动作没有发生。日志含 ID，请使用不带业务内容的编号。
- `./gsh ocr --fast --fresh` 强制重新识别当前画布。默认缓存最多四个裁剪与识别模式组合，最多两秒，相交块变动即失效。命中时保留识别时的 revision，标记 cached 和 ageMs。stale 表示识别期间区域曾有变化或 GPU 正在写，建议重新看。status 返回 api、axTrusted、ocrRuns 和 ocrHits。

## 命令与字段

| 命令 | 请求语义与结果 |
|---|---|
| status | session、frame、revision、size、seq、mode、controls、audio、采样和接收统计。revision 为已提交 GPU 的源版本，frame 为已处理源帧计数 |
| events | since 为已消费的事件序号。按序返回至多 256 项及 gap。缺历史就重新检查。watch 是 SDK 以 100 ms 周期读取此事件环，不轮询截图 |
| snapshot | rect 可选，返回单帧 PNG 的 base64、裁剪像素框和 revision。CLI 需要给一个未存在的输出文件 |
| focus | 改变视觉关注框，不改变系统前台窗口。rect 为 [x,y,w,h]，坐标相对于整张画布，左上为原点，范围 0 到 1 |
| ocr | rect 可选，fast=true 为快速英文，否则中英识别。结果 rect 相对于此次裁剪，含文字和置信度。首次高精度识别可能编译模型超过 20 秒 |
| see、ax | 返回 items、complete、reason 和来源。complete 仅表示本轮遍历结束，系统可能仍会隐藏控件。练习窗口返回内建控件，其他应用通过 Accessibility 查询。最多遍历 160 节点，限制时间，不保证完整。bounds 是相对窗口的点坐标，不能直接作为画布像素坐标 |
| audio | 开启后按 since 取内存中的最新分片，返回单声道 48 kHz、16 位有符号小端 PCM 的 base64、seq、gap、db。重开音频后从零读。超过约 2 秒或容量会丢弃旧分片 |
| press、set | 可用 ref，或 name 精确匹配已启用的唯一控件，set 另给 text。练习窗口支持 Start、Reset、Interrupt 和 Filename |
| move、click、scroll | x、y 为选定窗口外框的归一化坐标，范围 [0,1)。scroll 另传整数 delta，有符号 32 位像素值。系统边框与画布留白可能导致坐标不一致，优先使用目标控件 |
| key、type | key 支持命名按键和组合键。type 按 UTF-16 分批发送 |
| run | steps 是有界 JSON 数组，timeout 为整个作业秒数，默认 30，最高 300。返回 id。命令行默认等待，--background 立即返回 |
| jobs、cancel | 最近 24 条作业。cancel 取消当前作业并撤销外部控制，可指定 id 防止误取消 |

## 作业语言

步骤按顺序执行。每层最多 64 项、深度最多 6、至多 256 个已执行步骤。程序只能使用已注册的操作，不能执行任意终端命令。支持的条件为 state（仅练习窗口）、element（启用的精确控件名）、text（OCR 子串）、changed、stable（毫秒）或 loud（dBFS）。观察区域 rect 可限制像素变化、静稳和 OCR，变化及静稳按相交块判断。一次选择一个条件。OCR 默认对纯 ASCII 查询使用快速模式，可传 fast=false 覆盖。外层作业超时独立计时。

- wait 在本地等待条件，timeout 为秒，默认 10，最高 120。verify 立即检查。支持 then 子步骤。
- race 的 cases 包含 1–8 个条件，按数组顺序轮询并执行首个命中的 then。较慢的 OCR 可能延后其他条件，硬性撤销路径独立运行。
- if 选择 then 或 else。repeat 的 times 为 1–20，子数组名为 steps。sleep 的 ms 为 0–5000。halt 结束当前作业并报告失败。
- 动作可加 require 条件。外部动作还可携带 revision 要求视觉版本一致。反馈 dispatched 只确认派发。done 表示程序执行完毕，需要业务结果时必须显式加入 verify。
- await_arm 在作业中等待用户授权。可在终端先提交作业，然后在 Studio 授权。后台模式按目标进程派发，前台模式要求相应焦点。点击「撤销控制」或「停止」可以手动终止。已送出的事件不保证可撤回。

## Python SDK

从 GSH 目录运行。仅用标准库。下面的例子只读取所选窗口。

```python
from SDK.gsh import Shell

client = Shell()
print(client.call("status"))
client.call("focus", rect=[0.25, 0.25, 0.5, 0.5])
client.wait(stable=300, rect=[0.25, 0.25, 0.5, 0.5], timeout=10)
print(client.call("ocr", fast=True))
for event in client.watch(3, kind="change"):
    print(event)
```

SDK 的 snapshot 返回 PNG 字节，audio 返回带原始 PCM 字节的字典。Examples/sensor.py 和 Examples/export.json 只能用于练习窗口。Examples/inspect.json 仅验证局部稳定。
