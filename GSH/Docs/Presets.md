# 操作语言与预设包

同一个预设可以在 Codex 里按名字运行，也可以让本地模型看到合适的动作后自行选择。包文件只保存操作和参数定义，运行中的窗口、控件引用、输入值和结果归当前任务所有。

## 先看它会做什么

在连接窗口后，用 `gsh {"op":"library","here":true}` 读取已安装预设和 `forms`。后者按位置列出紧邻的输入框和按钮，跳过重名、不可用或相邻关系不唯一的候选。它不分析任务目标，不读出已有输入值，也不触发提交。候选中的 `required` 列出模型需要补全的参数。没有候选时仍可按控件名称、引用或坐标操作。

例如模型在当前窗口看到了 `Query` 和 `Search`，可以在一次调用里提交并等待它指定的结果。把第一行的 `library` 改成 `run` 才会执行。旧的 `core@1.0.0/search` 仍支持按文档标题等待。

```jsonl
{"op":"library","preset":"ui@1.0.0/search","args":{"role":"AXTextField","field":"Query","value":"Oslo","button":"Search","resultRole":"AXLink","contains":"Oslo"}}
{"op":"run","preset":"ui@1.0.0/rows","args":{"limit":5},"feedback":"controls"}
```

### 在同一批动作里读回证据

`read` 是只读步骤，`as` 指定返回名称。按实际页面的角色和文字组合以下操作。模型也可以只用其中一步。

```json
{"op":"run","feedback":"controls","steps":[
  {"op":"press","role":"AXLink","name":"Details"},
  {"op":"wait","role":"AXDocument","contains":"Details","as":"page","ms":5000},
  {"op":"read","mode":"rows","contains":"Oslo","limit":3,"as":"rates","ms":2000},
  {"op":"read","role":"AXStaticText","within":{"role":"AXRow","contains":"Oslo"},"as":"description"}
]}
```

`observations` 按执行顺序返回。`rows` 用单元格的屏幕位置恢复行列顺序，按任一单元格的子串筛选，保留整行。应用没有提供可见单元格时可改读原文或查看图片。`text` 是默认模式，返回 `items` 中的角色和名称。默认最多 16 项，`limit` 可设为 1 到 100，`omitted` 表示省略数。没有匹配即停止，指定 `ms` 可等待数据出现。

`within` 要求唯一的外层控件，按矩形包含关系读取其内部项。缺少边界或控件重叠可能影响结果。多个外层匹配返回 `ambiguous_container`，不会任取其一。已经取得的观察仍会随错误返回，避免为了查结果而重复点击。所有预设定义见 [ui.gsh.json](../Presets/ui.gsh.json)。

在项目根目录运行下列命令。第一条列出预设，第二条展开操作，两者都不会连接窗口。

```powershell
node GSH/presets.mjs
node GSH/presets.mjs core@1.0.0/submit '{"field":"Input","value":"你好","button":"Confirm test"}'
```

Codex 可直接调用 `gsh`。下列三次调用依次列出、预览和执行。最后一条需要事先连接带相应控件的窗口，示例使用 Windows 测试接收器的控件名。

```jsonl
{"op":"library"}
{"op":"library","preset":"core@1.0.0/submit","args":{"field":"Input","value":"你好","button":"Confirm test"}}
{"op":"run","preset":"core@1.0.0/submit","args":{"field":"Input","value":"你好","button":"Confirm test"},"feedback":"controls"}
```

给 `save` 传入 `name`、`preset` 和 `args` 可以把展开后的操作存成本次连接的快捷方式。后续用 `run` 加 `name` 调用。`list` 列出当前连接的快捷方式，断开会清空。`library` 读取磁盘上的预设包。

## 写一个包

内置的 [core](../Presets/core.gsh.json) 提供填字提交、搜索后等结果、定点滚动和拖拽。把自己的 `*.gsh.json` 放到当前用户的 `~/.gsh/presets`，或用 `GSH_PRESET_DIR` 指定另一个目录。内置包始终可用。包名、精确版本、预设名共同构成标识，同一标识重复定义会报错。目录只扫描第一层。本地模型在任务开始时读取，MCP 在调用包时读取。

下面的操作先调用另一个包完成填字和提交，再等到状态文本包含指定词，记录此时的完整文字。

```json
{
  "gsh": 1,
  "name": "forms",
  "version": "1.0.0",
  "presets": {
    "confirm": {
      "description": "输入并核对确认结果",
      "params": {"value":"string"},
      "steps": [
        {"op":"call","preset":"core@1.0.0/submit","args":{"field":"Input","value":"$value","button":"Confirm test"}},
        {"op":"wait","role":"AXStaticText","contains":"DONE","as":"receipt","ms":2500}
      ]
    }
  }
}
```

| 写法 | 含义 |
| --- | --- |
| `"$value"` | 整个字段引用一个参数。可用类型为 `string`、`integer`、`boolean`。字面量开头的美元符号写成 `$$` |
| `{"op":"call","preset":"包名@版本/操作名","args":{...}}` | 展开子程序。缺参、类型错误、版本不存在或循环调用时停止展开 |
| `{"op":"call",...,"repeat":3}` | 按顺序重复对象步骤。次数也可引用整数参数 |
| `"scroll 480 600 -120"` | 固定的 [hand 命令](Windows.md)。多行命令仍可写在同一个字符串中 |
| `["drag","$x","$y",600,400,250]` | 带数字参数的动作，坐标基于当前画面的 0 到 1000，持续时间为毫秒 |
| `["type","$value"]` | 把值作为一段文字发送。含换行的参数不会变成第二条命令 |
| `{"op":"if","role":"AXButton","name":"Next","commands":"scroll 500 500 -120"}` | 精确匹配时执行固定的 hand 命令 |
| `{"op":"wait","role":"AXDocument","contains":"Results","as":"title"}` | 等待匹配，把该次观察保存在 `observations` 中。多个子串匹配取第一个，只用作观察 |

其他对象步骤沿用 `gsh run` 的 `press`、`set`、`check`、`reveal`、`center` 和 `wait`。手势中的显式鼠标事件和拖拽可能激活应用。程序失败时读 `done`、`skipped`、`step` 和已有的 `observations`。步骤号按展开后的顺序计算，已发出的操作可能已经生效。

## 在本地模型里按需加载

[NuGet 示例包](../Examples/Presets/nuget.gsh.json) 在首页出现时提供一次搜索。它用 `offer.when` 匹配唯一的文档标题，用 `$literal` 绑定目标中唯一的带点标识符或引号内原文。模型可选其他动作。没有唯一值时，这个预设不进入菜单。包里的 `context` 只有在对应动作可见时才加入提示。

以下命令在 PowerShell 里临时启用示例目录，运行真实后台搜索并在结束后还原设置。

```powershell
$previous = $env:GSH_PRESET_DIR
try {
    $env:GSH_PRESET_DIR = (Resolve-Path GSH/Examples/Presets).Path
    node GSH/Experiments/Realtime/run.mjs --model qwen2 --fast GSH/Experiments/Realtime/preset-example.json
} finally {
    $env:GSH_PRESET_DIR = $previous
}
```

也可以直接在[任务文件](../Experiments/Realtime/preset-example.json)的 `presets` 中指定 `{"preset":"core@1.0.0/scroll","args":{"x":480,"y":600,"delta":-360}}`。显式配置同一个包操作时优先用任务给出的参数。

任务里的 `context` 是一组观察规则。`when` 可以按控件名 `name` 或文字片段 `contains` 匹配，`role` 可选。`note` 随当前画面出现和退场。`as` 为匹配到的唯一文字命名，换页后仍可读取。同名结果使用最近一次观察。多个不同文字同时匹配时保留旧值，首次匹配不明确则不记入。控件文字与预设步骤中的命名结果都随任务结束清空。

例如搜索页上多个包都有版本号，可以先用 `within` 选出唯一一行，再在它的矩形内找版本字段。以控件的实际位置为准，窗口布局重叠或缺少矩形时可能无法匹配。

```json
{"within":{"role":"AXRow","contains":"exact match"},"when":{"role":"AXRow","contains":"Latest version:"},"as":"listedVersion"}
```

预设包在本地分发，当前没有远程仓库、依赖自动下载或手柄驱动。预设能对目标窗口发出真实操作，导入他人编写的包前可先展开检查。
