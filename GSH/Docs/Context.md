# GSH · 精简反馈与本机等待

客户端管理完整对话历史时，可优先使用 `feedback:"context"` 和 `until`，减少无谓的截图传输与往返。

## 直接使用 MCP

先用 `vision windows` 找到目标窗口，再用 `vision connect` 与 `gsh run`（按实际应用的窗口号与控件名替换）：

```jsonl
{"action":"connect","window":12345,"feedback":"context"}
{"op":"run","steps":[{"op":"set","role":"AXTextField","name":"Query","text":"Oslo"},{"op":"press","role":"AXButton","name":"Search"}],"feedback":"context","until":[{"role":"AXLink","contains":"Oslo"},{"role":"AXStaticText","contains":"No results"}],"timeoutMs":10000,"filter":{"role":"AXLink","limit":4}}
```

GSH 在操作后先检查一次控件，再结合画面变化事件与本机轮询等待任一条件成立，返回首个命中的 `context.until.index`（从 0 起）与实际控件 `item`。匹配只表示控件存在，不保证语义成功；超时（`timeout:true`）或跳过（`skipped:true`）都不会撤销已发出的输入。

Windows 上 `feedback:"image"` 请求截图，`controls` 请求含 `ref` 的控件，`both` 请求两者，`context` 请求紧凑行。观察失败或等待超时都不能证明操作未执行。先检查 `result`、`partial` 与已完成的步骤。若原生操作返回 `actionID`，可在同一连接用 `vision {"action":"receipt","actionID":"收到的编号"}` 查询派发记录。回执缺失时重新观察，避免重复提交。

## 观察、差量与回查

以下各行传给 `vision`，将快照号替换为收到的 `context.snapshot`：

```jsonl
{"action":"context","filter":{"role":"AXLink","limit":6}}
{"action":"context","since":"c104ffb9-a-1","filter":{"role":"AXLink","limit":6}}
{"action":"recall","snapshot":"c104ffb9-a-1","filter":{"contains":"Oslo"}}
{"action":"recall","snapshot":"c104ffb9-a-1","raw":true,"offset":0}
```

- `context.items` 每项为 `[role, name, 可选状态]`，默认最多 16 项且按字符预算分页。Windows 临时浏览器默认只读网页文档子树，可用 `document` 覆盖。
- `since` 返回多重集差量 `added` / `removed`，未变时返回 `sameRows`，仅换序时返回 `reordered` 与当前页。范围变化或任一遍历不完整时返回完整当前页。
- `recall` 只读历史快照，可用 `next` 分页，或在出现 `clipped`/`observationsStored` 时用 `raw:true` 按安全 UTF-16 分块拼回完整 JSON。
- 当前连接最多保留最近 **64 个**快照（超限时淘汰最旧快照）；断开、换窗或目标切换时全部失效。过期返回 `snapshot_expired`，重新观察后再继续。
- 需要实时 `ref` 时调用 `vision elements`，需要截图坐标操作时用 `screen {}` 或 `vision view`。用完调用 `vision disconnect`。
