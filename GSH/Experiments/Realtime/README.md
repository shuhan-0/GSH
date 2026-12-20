# Windows 本地多模态操作

在项目根目录运行，Node 直接调用 GSH 单窗客户端。Windows 可用 PyTorch 或 llama.cpp Vulkan 推理，无需 DSH 或 WSL。推理进程只接收任务和窗口观察，鼠标键盘及控件调用都由 Windows GSH 派发。Codex 中原有的 GSH 工具可以独立使用。

## 模型自主操作

| 启动参数 | 谁决定下一步 | 向模型提供新画面 |
| --- | --- | --- |
| `--agent direct` | 模型生成计划、动作、查询和预设参数 | 本地 llama.cpp 序列可续写或恢复快照，支持 `qwen2` 和 `qwen4` |
| `--agent chat` | 同一套命令和观察规则 | 每步调用一次本地 llama-server 的聊天接口，携带消息历史 |
| `--agent guided` 或省略 | 宿主根据目标和控件组织候选，模型选择 | 保留原来的 PyTorch、GGUF 和外部 vLLM 三种路径 |

先按下方模型表准备权重、配套的视觉投影文件和 llama.cpp b13368 Windows x64 Vulkan 运行库。项目的 `build/windows/gsh-windows.exe` 由根目录的 `build.ps1` 构建。直接注入还需要 Windows x64 LLVM-MinGW 的 `clang++.exe`。构建脚本只在缺少头文件时下载，逐个检查 SHA256。可以用 `GSH_LLAMA_DIR` 指定放置 b13368 DLL 和解码器的目录。

```powershell
.\GSH\Experiments\Realtime\build-direct.ps1
node GSH/Experiments/Realtime/run.mjs --agent direct --model qwen4 --fast --session
```

会话每行接收一个 JSON 任务。也可以用 `--browser URL "目标"`、`--app 应用名 "目标"` 或任务文件替换 `--session`。下例需要 NuGet 示例包。可在启动前用 `$env:GSH_PRESET_DIR=(Resolve-Path GSH/Examples/Presets).Path` 指定示例目录。

```json
{"source":{"url":"https://www.nuget.org/"},"goal":"Discover and use an installed NuGet preset to search for Microsoft.Web.WebView2. Then report the version of the exact package on the results page.","maxSteps":8}
```

### 思考、语料与本地训练

这条路径只在实验程序里生效。Windows GSH、Codex 的 MCP 工具、预设和普通客户端都无需安装训练依赖。它们也不会自动保存这些语料或挂载权重。

在 `direct` 下，4B 常规模式每次计划和决策最多思考 384 个 token。`--fast` 保留原先的快速续写。显式的 `--think N` 优先，`--think 0` 关闭该阶段。`--fast --think 384` 可在 96 token 图像预算下单独测试思考。思考阶段不套命令语法，模型自行结束或达到预算后才生成一条受语法约束的命令。思考占用上下文和时间，可能提前触发压缩。日志只记 token 数、耗时和是否自行结束。不同模式使用不同的对话模板，比较的是两种运行配置的整体表现。

在 PowerShell 7 中用 [八个公开网页任务](learning-tasks.jsonl) 试验。前四个用于训练，后四个站点留出。每次采集使用新目录。以下命令会实际打开临时 Chrome 窗口并操作。

```powershell
$rt = 'GSH/Experiments/Realtime'
$tasks = Get-Content "$rt/learning-tasks.jsonl" -Encoding utf8
$args4 = @('--agent','direct','--model','qwen4','--fast','--think','384')
$tasks[0..3] | node "$rt/run.mjs" @args4 --corpus build/train --session
$tasks[4..7] | node "$rt/run.mjs" @args4 --corpus build/before --session
```

`--corpus` 显式启用本机留存，包括任务、模型配置、窗口原图、可访问控件和文字、命令与输入内容、动作位置的隐藏向量和分数、实际派发回执、后继画面以及结束原因。文件可能包含敏感内容。中断的记录保留在原处。没有结束记录的任务不参与训练。回答、派发成功和完成任务是三种不同的事件。

使用安装了 CPU 版 PyTorch、NumPy 与 Pillow 的 Python。先检查实际画面、命令和结果，再用 `experience.py 目录 --id 唯一前缀 --verdict pass或fail --reason "证据"` 逐项判定。可附加 `--accept 1 3` 明确认可原动作，或用 `--fix 4=scroll`、`--fix "5=click 15"` 指定纠正的动词或目标。步号来自当前记录。失败路线中正确的步骤也能采用。未审阅步骤不会自动变成模仿目标。标注存放在目录的 `verdicts.json`，通过事件文件的 SHA256 绑定原轨迹。留出集的标注只用于评估。

```powershell
python "$rt/experience.py" build/train
python "$rt/experience.py" build/before
# 完成逐项标注后运行。训练输出目录须为新目录。
python "$rt/learn.py" train build/train --out build/cycle
python "$rt/learn.py" evaluate build/before --out build/cycle
$tasks[4..7] | node "$rt/run.mjs" @args4 --lora build/cycle/actions.gsl --corpus build/after --session
python "$rt/experience.py" build/after
```

- [动作 LoRA](action-lora.hpp) 在冻结的 GGUF 输出层加上低秩增量。只作用于动作首 token 和 `click`、`fill` 编号的首位，不能直接修改后续数字、输入正文、思考或答案。导出的 `actions.gsl` 是本解码器的格式。未提供有效监督时仅训练视觉预测器。
- [视觉预测器](learn.py) 与 LoRA 使用同一批记录、独立优化器。它根据动作前截图和动作特征预测下一张图的特征，使用移动平均目标编码器。只取派发成功并能明确对应到后继画面的样本。与复制当前特征、同一编码器下不看动作的预测头比较。结果保存在 `held-out.json` 和 `held-out-effects.jsonl`，目前只做离线分析。
- `evaluate` 拒绝重复训练站点。它在原始轨迹的相同决策位置比较分数，认可的样本来自原模型，因此要分别查看纠正命中和原本正确却改坏的位置。实际操作一旦分叉，后续上下文就会不同。最终以两次独立运行的页面证据和完整答案判分。没有自动晋级、持续改写权重或由预测器选择下一步的机制。

### 选择历史策略

重新运行一次 `build-direct.ps1` 以更新解码器。只有 `--agent direct` 使用下面的快照和记忆评估。默认保留之前的连续模式，参数在启动会话时指定。

```powershell
node GSH/Experiments/Realtime/run.mjs --agent direct --model qwen4 --fast --history step --session
node GSH/Experiments/Realtime/run.mjs --agent direct --model qwen4 --fast --history async --session
node GSH/Experiments/Realtime/run.mjs --agent direct --model qwen4 --fast --history window --session
node GSH/Experiments/Realtime/run.mjs --agent direct --model qwen4 --fast --history delayed --session
```

| `--history` | 进入新画面时的处理 |
| --- | --- |
| `continuous` | 原始对照。续写历史，图片在前，动态文字在后，控件菜单相同的部分可省略 |
| `stream` | 仍保留历史，改用完整的当前菜单、最近的操作回执和图片前的动态文字。计划更改或超出容量时恢复 |
| `step` | 使用与 `stream` 相同的画面信息，每次重新观察都从计划快照开始 |
| `async` | 在 `step` 基础上，让相同权重在独立上下文中评估即将离开的画面 |
| `adaptive` | 平时沿用原始连续模式。当派发前上下文已达到容量的 75%，或在同一可访问视图上重复同一命令时，评估最近的观察并在下一屏恢复 |
| `window` | 使用 `stream` 的输入格式。新旧段落之间保留最近两屏的原图、当时的控件说明、操作请求与查询回复 |
| `delayed` | 在 `window` 基础上，换段前用同一模型独立回看一段连续画面，结合较晚的结果判断先前的信息价值 |
| `bookmark` | 在将要结束的上下文中让模型选择一张旧图，与刚离开的画面一起带到下一段。也可以不选 |

计划快照包含系统提示、技能、用户目标及模型当前的计划。解码器一起保存全注意力缓存、循环层状态、位置和 token 计数。后续的操作回执、笔记、局部提示、当前控件和图片放在快照后面。一次操作取得新画面后可以丢弃临时分支。`read`、`find` 和查预设等同屏查询仍在本步内追加。手动 `compact` 或用户更正会重新组装输入。最近八次派发记录只说明曾经发出操作，应用是否接受仍需从画面确认。

[记忆评估](history.mjs)在 GSH 操作和等待界面的同时使用同一份模型。评估从空序列开始，不能派发命令。用户中途修改要求时丢弃在途评估。执行与评估共用一条 GPU 序列，下一次推理前如果评估还没结束，需要等它完成。`async` 和 `adaptive` 依据目标、计划、旧笔记与可访问文字选零到三条原文，保留最多八条、合计 900 字符。仅存在于像素中的信息不在这两种策略的自动评估范围内。显式 `remember` 另存。

#### 保留近期画面与延迟评估

`window` 和 `delayed` 在同一段内连续解码。当模型准备操作或重新观察、已看到至少三屏且上下文达到 70% 时，下一屏从计划快照开始。两张旧图按时间先后排在新画面前，每张图都带原来的屏号。历史操作只是文本记录，不会被再次派发。若一次查询提前挤满上下文，直接恢复并尝试带回最近画面，容量不足时从最旧的一屏开始整屏舍弃。手动 `compact`、用户更正和局部提示过期时清空活跃段落。更早的原图仍能用 `recall` 调回。

`delayed` 在正常换段时回看最多八屏，包含过去的请求、查询回复以及后续可见结果。当前待派发的命令不会传给评估模型。模型可以写一行笔记或输出 `-` 跳过。执行模型收到的是未核实的笔记，保留最近四条、合计不超过 900 字符。评估超出上下文或输出被截断时不写笔记。实测曾出现引用尚未看到的屏号，重要事实仍需比对原图。

`bookmark` 使用相同的换段时机。模型在上一段执行状态的末尾续写一个屏号，选择最近八屏中要带回的旧画面，输出 0 只带刚离开的画面。这个选择与界面派发重叠，随后恢复计划，选择结果不经过操作命令解释器。选择超出容量或被截断时退回最近两屏。更早的画面仍可手动请求 `recall`。日志事件名为 `bookmark`，`reused` 应等于上一条决策的 `context`。此模式仅完成离线逻辑检查，尚未跑 4B 实机对照。

解码器在主存中按图像标识缓存最多八张图的模型视觉投影。换段仍要重算新位置上的注意力和循环层状态。`replayed` 记录上文重新注入的屏号，`projectionHits` 记录本次推理复用的投影数，包含可能与旧图相同的当前图。只有 `reused` 表示直接沿用的执行上下文 token 数。

`decisionMs` 是从窗口观察准备就绪并满足决策间隔后，到收到模型输出的耗时，包含等待记忆评估的时间。`roundTripMs` 只算本次执行请求，`restoreMs` 只算恢复状态。`review` 记录评估耗时 `reviewMs` 及到下一次调用或结束时还需等待的 `blockedMs`。每次评估应有 `reused: 0`。

常规日志含模型命令及其填写的内容。`GSH_TRACE_TEXT=1` 会额外记录选中的原文片段，同时启用 `GSH_DIAGNOSTICS=1` 还会记录可访问的页面正文。

### 计划、上下文和输入

[agent.mjs](agent.mjs) 借鉴了 Codex 的[规划工具](https://github.com/openai/codex/blob/8aedba0c4f5e0f52abb8e49388d9cc8b1f84ec1e/codex-rs/core/src/tools/handlers/plan.rs)、[按需查找工具](https://github.com/openai/codex/blob/8aedba0c4f5e0f52abb8e49388d9cc8b1f84ec1e/codex-rs/core/src/tools/handlers/tool_search.rs)和[任务期间的输入处理](https://github.com/openai/codex/blob/8aedba0c4f5e0f52abb8e49388d9cc8b1f84ec1e/codex-rs/core/src/session/turn.rs)。启动时先给模型系统提示、可选的 `skill` 和用户目标，让它写简短计划。第一屏随后送入。控件按窗口返回的顺序编号，每页 32 项。宿主按控件类型和可执行的参数生成解码语法，不解析用户目标来选站点、排序链接或推断输入值。

| 指令示例 | 作用 |
| --- | --- |
| `plan 检查输入后提交`、`remember 选定项为蓝色` | 更新计划、保存跨屏笔记 |
| `read`、`read 2`、`find 设置`、`controls 1` | 取当前可见文字、表格和控件。查找范围限于当前画面 |
| `recall 3 2`、`compact` | 取第 3 屏图片和第 2 页文字，或重建上下文。历史控件不会替换当前引用 |
| `tools`、`tools search`、`use nuget@1.0.0/find {"query":"Microsoft.Web.WebView2"}` | 发现预设，按签名生成参数，由同一个 GSH 预设解释器执行 |
| `fill 2 "some text"`、`click 4`、`scroll down`、`point 500 400`、`enter` | 对当前窗口操作。输入值是 JSON 字符串，坐标范围 0 到 1000 |
| `look`、`wait`、`finish 结果` | 刷新画面、等待变化、结束并回答 |

连续画面中相同的控件前缀可以省略，模型随时能重新展开。切换页面仍会绑定最新控件。每个任务在进程内保留历次画面，任务结束后释放引用。上下文不足、局部提示过期或用户更正目标时，按当前任务、计划、笔记、最近的画面标题和当前观察重建输入。超出单次上下文容量的观察会报错。笔记摘要保留末尾 900 个字符。会话中的 `pause`、`resume`、`+ 新要求`、`stop` 同样有效。

直接注入的 [Windows 解码器](direct.cpp) 用 [llama.cpp mtmd](https://github.com/ggml-org/llama.cpp/tree/b13368/tools/mtmd) 编码图片。模型生成换行符时，先把该 token 写入模型状态，再把整条命令发给 Node。Node 调用 GSH 或返回所需资料，通过[本地管道](direct.mjs)追加新文字和可选的 PNG。连续模式在容量允许时沿用原推理上下文。`--think 0` 在同一条 assistant 消息内续写，开启思考后每次观察追加 user 和 assistant 消息边界。仍需等待动作结果，当前实现只在命令边界接收反馈，空闲时没有持续视频推理。截断的动作不会执行。Windows 在派发前明确拒绝控件操作时可让模型重新决定。结果不明或组合步骤失败时停止。临时浏览器识别到人机验证页时终止当前任务，记录 `human_verification_required`。识别依赖页面标题和可访问控件，不能覆盖所有站点。

日志中 `generation` 变化表示重建了模型上下文，`reused` 是保留的前缀 token 数，`position` 是多模态位置，二者可能不同。`omittedChars` 统计省下的控件说明字符数。`decision` 会包含模型生成的命令和字段值。`GSH_DIAGNOSTICS=1` 还会输出可见控件和取回的正文。请按任务内容选择日志留存方式。

## 切换模型

```powershell
node GSH/Experiments/Realtime/run.mjs --model gemma --session
node GSH/Experiments/Realtime/run.mjs --model owl --session
node GSH/Experiments/Realtime/run.mjs --model qwen2 --session
node GSH/Experiments/Realtime/run.mjs --model qwen2 --fast --session
node GSH/Experiments/Realtime/run.mjs --model qwen4 --fast --session
node GSH/Experiments/Realtime/run.mjs --model ministral --session
```

| 参数 | 运行方式 | 模型来源 |
| --- | --- | --- |
| `native` 或省略 | Windows PyTorch，BF16 | [Qwen3.5-0.8B](https://huggingface.co/Qwen/Qwen3.5-0.8B) |
| `gemma` | Vulkan，官方 QAT Q4_0 | [Gemma 4 E2B IT](https://huggingface.co/google/gemma-4-E2B-it-qat-q4_0-gguf/tree/675cff42a74c774d6cb76f76d8eacb49b48c9b93) |
| `owl` | Vulkan，Q5_K_M，视觉 Q8_0 | [GUI-Owl 1.5 2B](https://huggingface.co/mPLUG/GUI-Owl-1.5-2B-Instruct) 基于 Qwen3-VL，[量化文件](https://huggingface.co/mradermacher/GUI-Owl-1.5-2B-Instruct-GGUF/tree/a0592aa615540e507a918bc6281fdbfc1b441361) |
| `qwen2` | Vulkan，Q5_K_M，视觉 F16 | [Qwen3.5-2B 量化文件](https://huggingface.co/unsloth/Qwen3.5-2B-GGUF/tree/f6d5376be1edb4d416d56da11e5397a961aca8ae) |
| `qwen4` | Vulkan，Q4_K_M，视觉 F16 | [Qwen3.5-4B 量化文件](https://huggingface.co/unsloth/Qwen3.5-4B-GGUF/tree/e87f176479d0855a907a41277aca2f8ee7a09523) |
| `ministral` | Vulkan，Q4_K_M，视觉 F16 | [Ministral 3 3B Instruct 2512 量化文件](https://huggingface.co/unsloth/Ministral-3-3B-Instruct-2512-GGUF/tree/7564922f37fa5bbb62b87f09a55c12f1f91d7a6a) |
| `vllm` | 对接已运行的本机服务 | 由服务端指定多模态模型 |

使用 llama-server 时，首个任务启动一个只监听 127.0.0.1 的私有服务，结束会话时关闭。模型文件与视觉投影文件要成对放在 `build/models/<仓库名>/`，文件名见 [api.mjs](api.mjs) 的 profiles。把 [llama.cpp b13368 的 Windows x64 Vulkan 版](https://github.com/ggml-org/llama.cpp/releases/tag/b13368) 解压到 `build/llama-b13368/`，或设置 `GSH_LLAMA_SERVER` 指向可执行文件。

本地 GGUF 加 `--fast` 后把每张新图的视觉预算从 280 调到 96 token。引导模式还会在有明确导航提示时省略重复文字和历史。自主模式在动作后获取新图，读取已有资料时可以只传文字。小字、图标和精细定位可能受影响，可以去掉 `--fast` 或通过 `GSH_IMAGE_TOKENS` 单独设置视觉预算。实际图片 token 数由模型和投影器决定。启动行提供 `serverPid` 以便对照 Windows 进程显存。

默认单并发，使用 `Vulkan0`、6144 token 上下文，每张图的预算上限为 280 token。可以用 `GSH_DEVICE` 选 GPU，用 `GSH_CONTEXT` 调上下文长度。用 `GSH_GPU_LAYERS` 指定 GPU 层数，或设 `GSH_VISION_CPU=1` 把视觉投影放到 CPU。这些方法改变任务的资源需求，不能保证固定的显存上限。`gpuFraction` 只对 PyTorch 有效。

如已有 vLLM，在 Windows 端使用 `--model vllm`。默认访问 `http://127.0.0.1:8000/v1`，可设置 `GSH_VLLM_URL`、`GSH_API_MODEL` 和 `GSH_API_KEY`。需要支持多图聊天和 `structured_outputs.choice` 的服务端。此选项不会开关 WSL，也不会启动或终止用户的服务。

## 试用

```powershell
node GSH/Experiments/Realtime/run.mjs --challenge
node GSH/Experiments/Realtime/run.mjs --browser https://www.nuget.org/ "Search NuGet for Microsoft.Web.WebView2. Enter the exact package name into the search box and click Search. When the results page appears, report the top package name and version."
node GSH/Experiments/Realtime/run.mjs --app notepad "Read the first line."
```

`--challenge` 临时编译一个后台测试窗口。模型点 Start 后才生成第一块随机颜色，每次点击后再随机变化。四个按钮的顺序不变，控件名不透露目标色。接收器报告命中数和前台事件。随后断开 GSH，在相同任务文本、相同首图及已有动作文字下，移除后续图片重新评分。这个小对照只能检验后续画面在这组决策中的作用。

`--browser` 用独立的临时浏览器，结束后关闭。`--app` 连接已有的后台窗口。目标应当未最小化，允许完全被遮挡。多个同名窗口可在任务文件中给出 `source.pid` 和 `source.window`。默认自动提供当前控件、组合填字与提交、分页、等待及适用的滚动、回车、坐标点击。模型可能选错，特别是小字、自由输入或复杂页面。要求只读时用 `"actions":[]`。

## 连续任务

```powershell
node GSH/Experiments/Realtime/run.mjs --session
```

每行输入一个完整任务 JSON，引导模式也可输入 `--challenge`。首个任务加载权重。看到 `task_ended` 后，窗口已断开，下一任务从新对话开始，本机权重仍在内存中。输入 `exit` 或结束输入流退出。单次任务也可把以下内容保存为 UTF-8 文件，用 `node GSH/Experiments/Realtime/run.mjs task.json` 启动。

```json
{"source":{"url":"https://www.nuget.org/"},"goal":"Search NuGet for Newtonsoft.Json. Enter the exact package name into the search box and click Search. When the results page appears, report the top package name and version.","intervalMs":350,"maxSteps":8,"waitMs":6000}
```

- `source` 也可写成 `{"app":"notepad"}`。每个任务只连一个窗口，目标进入前台、失联或动作回执不确定时停止。已经发送的输入不会撤销。
- `skill` 是可选的系统提示文本。`actions` 省略时自动发现控件。也可以传入具体动作，例如 `[{"op":"press","role":"AXButton","name":"Search"}]`。
- `gpuFraction` 设置 PyTorch 缓存分配器的单进程显存比例，默认 0.39，当前范围 0.25 到 0.50。同一会话沿用首个任务的设置。驱动、桌面、捕获和其他进程另占显存。过低可能无法加载模型。
- `intervalMs` 是相邻决策开始时间的最小间隔。引导模式默认 350 毫秒，自主模式默认 0。启动时检查可用内存至少 3.5 GiB。这些设置无法硬性限制整机 GPU 使用率。
- 临时浏览器默认拒绝下载，确实要下载时在任务中给出 `"allowDownloads":true`。这一设置只针对实验运行器创建的临时浏览器，已有窗口的浏览器设置保持原样。
- 为降低新标签激活窗口的概率，临时浏览器启动时会在独立脚本环境中把普通 HTTP(S) 链接的 `target="_blank"` 改成 `_self`。设 `"sameTab":false` 可保留原行为。此设置无法处理所有脚本开窗。页面数据和输入仍经 GSH。用户已有的浏览器和常规 MCP 入口不启用这项设置。
- `maxSteps` 默认 8。模型选择等待时，GSH 订阅画面变化，最多等 `waitMs` 毫秒，默认 6000。未变化时不连续提交相同画面。超时或预算用尽只表示停止。

## 人工接手与操作预设

会话运行中另起一行输入 `pause`，等当前已发送的操作结束后再接手。需要继续时把目标送回后台，输入 `resume`。输入 `+ 新要求` 可随时追加或更正指令，保留原目标并更新最近补充。输入 `stop` 结束当前任务，保留会话。已提交的操作无法撤销。中途暂停或更正会使尚未派发的模型决定失效，恢复时重新观察窗口。

对于经常重复的动作，把现有 GSH 步骤存入任务的 `presets`。下面的例子对应 Windows 测试接收器。模型看到名称和说明，选择一次就可以完成整组操作。`when` 只决定何时展示给模型。只有模型主动选择才会派发，离开窗口后预设释放。

```json
{"presets":[{"name":"record","description":"Record sample and confirm","when":{"role":"AXButton","name":"Confirm test"},"steps":[{"op":"set","role":"AXTextField","name":"Input","text":"GSH-record-42"},{"op":"press","role":"AXButton","name":"Confirm test"},{"op":"wait","role":"AXStaticText","name":"DONE GSH-record-42","ms":1800}]}]}
```

也可以用 `{"op":"hand","commands":"scroll 480 600 -120\nwait 150"}` 精细控制位置、滚动和时间。预设与手动限定的 `actions` 同时存在时，以后者为准。这里没有模拟独立手柄或第二套物理键盘。

## 引导模式的画面和上下文

可以把可复用的操作写成[预设包](../../Docs/Presets.md)，用 `offer` 指定适用界面。任务里的 `context` 决定何时加入局部提示、跨页保留哪条数据。参见[完整的 NuGet 示例](preset-example.json)。局部提示失效时，运行器重置旧对话并带回当前任务、最新画面与已记住的结果。诊断日志中的 `context_changed` 和 `retained` 分别表示重建和保留项。命名数据在换页时仍然有效，会话切到下一项任务时清空。

每次决策读最新窗口图和 UI Automation 控件。临时浏览器只枚举网页文档内的控件。表格单元格按几何位置排成行，重复的值留在各自行里。跨行、跨列或多表并排时有可能配错。宿主把可用动作映射到单个 token。PyTorch 只计算候选对应的输出层，API 使用约束解码。模型可以选用目标里的原文，也可以生成字段值。只有动作通道会触发 GSH，普通回答不会执行。

GSH 取得回执和新画面后，在动作边界补充观察。PyTorch 直接持有注意力缓存和线性注意力的卷积、循环状态，单独跟踪图像位置和序列长度。在 3072 token 上限附近重建上下文时会报告 `context_rotated`。API 模式按消息追加观察，每次会重发历史，由服务端决定实际复用量。日志的 `request` 是本地会话标识，`reused` 来自引擎报告。API 端上下文溢出时，尝试用当前观察重建一次并标记 `rotated`。两种方式都没有在任意生成位置抢占推理。

宿主从任务文字提取明确点名的控件，记录已经派发的动作，以此决定先展示哪些控件。模型仍可选择 T 查看全部。页面切换前最多保留最近三条局部文字观察。最终回答会按问题选择当前页或跨页证据。控件匹配和跨页判断使用启发式规则，复杂说法可能识别不准。派发成功、模型选 Z 和 `task_ended` 都不能单独证明达成目标。

模型选 Z 后停止派发，清掉菜单上下文，再用相同权重回答。文字充足的网页默认只给最终回答传可见文字，其他场景继续给图。可设 `"answerImage":true` 强制在最终回答里也用图。只读任务直接看图作答。屏幕缩小到最大 512 × 384，控件文字也会截断，长任务和精细读图可能丢信息。

日志里的 `ms` 是单次模型处理时间，`dispatchAndViewMs` 是派发和取图时间。会话中的 `elapsedMs` 包含连接、执行和释放窗口，不含首次加载模型。日志会包含控件名和回答。调试时 `GSH_DIAGNOSTICS=1` 还会输出可见文字和候选，请按任务内容决定是否保留。

## 本机对照与复测

### 4B 近期画面重放与延迟评估

2026-12-20，使用下节相同的 Windows、Vulkan、Qwen3.5 4B Q4_K_M、6144 token 上下文、96 token 图像预算和独立临时 Chrome 窗口。沿用五项可比任务和 20 步上限，各跑一遍正序和逆序。计划单独生成，未安装站点专用操作脚本。这里的连续组使用 `stream`，与另两组共用当前控件说明、操作回执和图文顺序。三组均复测。每题按实际操作及完整回答核对。

| 策略 | 完整达标 | 带图决策中位 / P90 | 重放旧图时的决策中位 | 整题中位 | 推理进程专用显存峰值 |
| --- | --- | --- | --- | --- | --- |
| `stream` | 2/10 | 358 / 427 ms | 无重放 | 15.18 s | 3959 MiB |
| `window` | 1/10 | 357 / 525 ms | 753 ms | 20.22 s | 3968 MiB |
| `delayed` | 0/10 | 344 / 1278 ms | 1920 ms | 24.43 s | 3976 MiB |

`stream` 首轮完成 Python 文档查询与 Wikipedia 跨页取证，次轮将发射日期答成了登月日期。`window` 仅次轮完成跨页取证。单位换算中它看到了 77.67139903 却回答 77.710，第二次又将换算方向弄反。`delayed` 两次走到制造商页面都输出了占位符。页面路径和执行步数不同，整题耗时含失败任务。五个任务重复两遍无法说明普遍优劣。

`window` 共重放 17 次，恢复计划快照的中位耗时约 2.07 ms。重放仍需重新处理文字、图像位置及其上下文。`delayed` 重放 21 次，其中 19 次进行了独立评估。评估的 138 张图均复用了视觉投影，19 次评估均从 0 个执行 token 开始。评估累计用时 34.64 s，主流程等待 23.52 s，约 32% 和界面操作重叠。13 次生成完整笔记，9 次写入了新内容。模型曾只看到第 1 到 8 屏就把自行计算的数字归到第 9 屏。图像顺序的离线检查中，缓存命中和重新计算给出了相同答案，但交换旧图顺序后，模型对首图颜色只答对了两次中的一次。

首批 `window` 的客户端误把追加标记为重置，打断了历史记录。该批五题全部作废，修正后整组重跑。首轮 `stream` 没有使用受影响的指令。原始日志及汇总保存在本机 `build/rt-4b-recent.json` 与 `build/rt-qwen4*.out`。复测可使用下节命令，替换 `--history` 的值，逆序时把下标改为 `5,4,3,2,0`。

### 4B 长序任务的历史策略对照

2026-12-20 在本机使用 Windows Vulkan、llama.cpp b13368、Qwen3.5 4B Q4_K_M 和 F16 视觉投影。每组单独启动进程，任务间复用权重。上下文容量 6144 token，图片预算 96 token，最多 20 次决策，另有一次计划。没有加载站点预设或向任务提供控件脚本。完整达标要求实际执行指定操作并交付全部正确结果。提前中止、只走到最后一页、答对部分字段都算失败。

[六项原始输入](long-tasks.jsonl)在观察轨迹前保存，SHA256 为 `e918c35fc3ef5eecf270d69f908b7f39736692f2d813d9bd19ef3bd1a21fe427`。首轮的四组按六项计，continuous 和 stream 各 1/6，step 和 async 各 0/6。下表按所有组都运行的五项计算，两轮顺序相反。五个网站各做两次，不能作十个独立新任务解读。

PyPI 一题各组的停止原因不同。`continuous` 收到了验证页截图，多次操作后在第 20 次决策时看到了搜索结果页，随后用尽步数，未完成两个包的查询。日志不足以判断页面放行的原因，也无法据此推断模型把验证页当成了普通表单。`step` 收到了验证页截图，之后因滚动目标被遮挡而停止。此后我在实验宿主中加入了验证页检测，`async` 与 `stream` 在宿主识别到该页后即终止，模型没有收到该页截图。这两次无法评价模型处理该页的能力。`adaptive` 和逆序复测均未再访问该站。

| 策略 | 两轮达标 | 带图决策中位 / P90 | 整题中位耗时 | 推理进程专用显存峰值 |
| --- | --- | --- | --- | --- |
| 原连续 continuous | 2/10 | 332 / 422 ms | 20.07 s | 3929 MiB |
| 连续加完整当前信息 stream | 3/10 | 377 / 441 ms | 17.46 s | 3975 MiB |
| 每步恢复 step | 0/10 | 342 / 419 ms | 17.30 s | 3942 MiB |
| 每步恢复加异步记忆 async | 0/10 | 345.5 / 430 ms | 16.31 s | 3991 MiB |
| 自适应 adaptive | 0/10 | 329 / 450 ms | 18.73 s | 3991 MiB |

决策计时包含记忆评估未完成时的等待，剔除计划和纯文本操作，保留被丢弃的决策。整题计时包含浏览器开关、观察、GSH 派发、等待、生成和失败路径，不含权重加载。各组实际走过的路线不同，快速失败也会缩短整题耗时。GPU 数据取两次会话中较高的 Windows GPU Process Memory 专用显存，按进程号核对，约 0.1 秒一次，可能漏掉瞬时峰值。前四组首次的整段进程采样也覆盖了被验证拦下的任务。显存数值不代表整机上限。

百分比计算的固定入口在十次运行中都返回了 404，各策略都自行找到了站内计算页。只有 `continuous` 两次都完成了三次计算并按顺序报告结果。NuGet 双包查询和跨类别单位换算没有一组完整达标。`stream` 两次完成跨文章取证，一次完成 Python 文档查找。对照了实际打开的页面、控件、读取的正文和最终回答，包括 [Python 方法签名](https://docs.python.org/3/library/string.html#string.Formatter.format)、[登月舱条目](https://en.wikipedia.org/wiki/Lunar_Module_Eagle)和[制造商条目](https://en.wikipedia.org/wiki/Grumman)。`step` 把执行上下文峰值控制在 1840 token，恢复计划的中位耗时为 1.88 ms，但出现了反复填入字段描述和重复滚动。`stream` 与 `step` 使用相同的当前信息，可对照保留历史的影响。`stream` 相对 `continuous` 同时变更了图文顺序、提示、菜单和回执，无法分离各自的贡献。首轮 `continuous` 跑在加入快照支持之前的解码器上，逆序复测用更新后的解码器。

`async` 的 131 次评估都从 0 个复用 token 开始，其中 56 次增加了原文。评估中位耗时 249 ms，合计 30.86 s，主流程等候合计 4.10 s，约 87% 与其他工作重叠。一次跨页取证保留了月日却缺少年份，最终把另一事件的年份填了进来。`adaptive` 共评估 18 次，其中一次保留了页面侧栏、漏掉了已经显示的计算结果。恢复成本低并不能保证保留正确的信息。

用 PowerShell 7 复测时，下面的命令只保留五个可比任务。每个任务都会实际在独立临时浏览器窗口中运行，网络和网页变化会影响结果。

```powershell
$tasks=Get-Content GSH/Experiments/Realtime/long-tasks.jsonl -Encoding utf8
$tasks[0,2,3,4,5] | node GSH/Experiments/Realtime/run.mjs --agent direct --model qwen4 --fast --think 0 --history stream --session
```


### 自主模式的边界

2026-12-20 使用 Windows、Vulkan、`--fast`、6144 token 和 Qwen3.5 4B Q4_K_M。在相同文字和红色首帧之后，直接注入蓝色或绿色，两个分支都正确，且第二次输入都沿用了首帧完整的 108 个 token。另用同一串 12 张 256 × 256 单色图、相同目标和输出选项比较后端。两边都识别正确 12/12。分别剔除前两次后，直接注入的中位往返为 119 ms，逐轮聊天为 237.5 ms。该对照包含编解码、模板及传输差异，只代表短指令。

```powershell
$env:GSH_TEST_MODEL='qwen4'
$env:GSH_COMPARE_CHAT='1'
node --test GSH/Experiments/Realtime/injection.test.mjs
```

[当时五项网页任务](unseen.jsonl)在查看轨迹前确定，运行器不引用这份文件。要求操作路径和报告内容都达标，连接失败也计入总数。2B 和 4B 引导模式、2B 和 4B 直接注入、4B 逐轮聊天均为 **0/5**。4B 直接注入能读到表格但只返回了占位符，另一项找对文档却抄错段落。所有组都有一个网站连接超时。4B 引导模式有一项在首次决策前检测到目标处于前台。未查明切换原因。

| 同批任务 | 带图决策中位往返 | 任务中位耗时，含失败 | 推理进程专用显存采样峰值 |
| --- | --- | --- | --- |
| 2B 直接注入 | 202 ms | 8.60 s | 2488 MiB |
| 4B 直接注入 | 340 ms | 12.94 s | 3897 MiB |
| 4B 逐轮聊天 | 510 ms | 15.97 s | 3690 MiB |

这里计入全部带图决策，排除纯文本计划和检索。真实任务路线不同，耗时不能直接归因给某一个优化。显存按推理进程 PID 在 Windows 约每 0.23 秒采样，包含桌面和 Chrome 的整卡峰值超出 4 GiB。4B 逐轮聊天时系统可用内存一度只有 1393 MiB。

之后改为先绑定单标签临时空白窗口再导航，并允许复用相同的控件前缀。另测两项常规交互，4B 直接注入在计算器遇到 404 后自行找到页面，填写两个数字、提交，按页面读出 `17.5% × 2840 = 497`。在 crates.io 搜索时，过期控件输入被丢弃，随后误入博客，未完成。单独的 NuGet 示例中，模型查找并调用预设，三个步骤都执行成功，版本回答与结果页一致。上述三个临时窗口没有被采样到前台，采样有可能漏掉瞬时激活。保持原先五项成绩，后续另加了针对明确未派发的控件错误反馈。

### Windows GSH 1.3 的七项任务

在 PowerShell 7 运行以下命令。要对照完整视觉预算，去掉 `--fast`。不加载 NuGet 示例包。每项任务在单独的临时浏览器窗口中执行，网站状态和网络延迟会影响结果。

```powershell
Get-Content -Encoding utf8 GSH/Experiments/Realtime/tasks.jsonl,GSH/Experiments/Realtime/navigation.jsonl |
    node GSH/Experiments/Realtime/run.mjs --model qwen2 --fast --session
```

在原来的五项上加入[两项从官网首页开始的版本查找](navigation.jsonl)。按控件、屏幕上的文字、实际到达的页面和最终答案逐项核对。宿主提供候选动作、提取原文、匹配表格与搜索框、按目标给版本链接排序。搜索、表格和导航逻辑根据这些任务调过。数据用于比较同一台机器上的操作配置，不代表新网站的成功概率。

2026-12-20 在 Windows、RX 9060 XT 8 GB、llama.cpp Vulkan b13368 上顺序实测。每种配置每题运行一次。下面保留同版的所有结果。

| 配置 | 完整通过 | 热决策中位数 / P90 | 任务耗时中位数 | 推理进程专用显存采样峰值 |
| --- | --- | --- | --- | --- |
| Qwen3.5 2B Q5_K_M | 6/7 | 232 / 269 ms | 6.78 s | 2251 MiB |
| Qwen3.5 2B Q5_K_M 快速 | 7/7 | 136 / 215 ms | 6.48 s | 2226 MiB |
| Qwen3.5 4B Q4_K_M 快速 | 6/7 | 236 / 385 ms | 7.20 s | 3650 MiB |
| Ministral 3 3B Q4_K_M 快速 | 2/7 | 148 / 295 ms | 5.62 s | 3631 MiB |

每次都读取窗口图，统计从向引擎发送请求到拿到动作字母的往返。每个进程排除首次决策，保留菜单切换与因画面过期被丢弃的决策。任务总耗时包括失败、临时窗口开关、页面加载、推理、等待和回答，不含模型初次加载。任务间复用权重，每项最多 7 次决策，决策起始时间至少间隔 350 ms。按进程号核对 Windows GPU Process Memory 的 Dedicated Usage，采样间隔约 0.23 秒。整卡采样峰值依次为 4314、4302、5703、5714 MiB，包含桌面、Chrome 和其他程序。采样可能漏掉尖峰。

常规 2B 到达 Python 发布页后又跳走，快速 4B 在下载页耗尽步数。Ministral 完成了首个包搜索和 Rust 书名作者，另两项在点击所需链接前就结束，Go 任务停在首页，SQLite 把第二个版本选错，Python 官网滚动后未确认变化。此前快速模式在另一轮分别通过 6、4、1 项，出现空搜索和页面跳转超时，之后调整了填字前的候选菜单、过期动作处理和等待新文档的时间。网页状态和每次动作路径都可能不同。

预设另测。2B 在 NuGet 首页选择了示例包的一次搜索，按顺序完成填字、提交和等待。结果页中还有另一项名称接近的包，`within` 限定后才保留正确的版本字段。日志记录两次 `context_changed`，详情页保留 `results` 和 `listedVersion`。这次两个页面的目标版本相同，仅凭最终答案无法证明模型用了历史数据。

### 较早的五项基准

[五条任务原文](tasks.jsonl) 覆盖搜索、跨页核对、带滚动的文档导航和中文自主查找。可以在 PowerShell 7 里逐个运行模型。临时浏览器会实际访问公开网页并点击，测试期间网页内容可能变化。

```powershell
Get-Content -Encoding utf8 GSH/Experiments/Realtime/tasks.jsonl | node GSH/Experiments/Realtime/run.mjs --model qwen2 --session
```

2026-12-20 在 RX 9060 XT 8 GB 上用同一套 GSH 提示与动作菜单，下表取同轮每个模型、每项任务各一次。每个任务最多 7 次决策，间隔至少 350 毫秒。前四项参与过调试，最后一项从 Go 首页自由导航，未指定点击路径。Windows 控件文字、宿主动作提示和屏幕图像共同参与任务。这组样本只能比较本机配置。

| 配置 | 五项中完整通过 | 热决策中位数 | 全部任务总耗时的中位数 | 采样的整卡显存峰值相对启动前增量 |
| --- | --- | --- | --- | --- |
| Qwen3.5 2B Q5_K_M | 4 | 245 ms | 7.01 s | 2402 MiB |
| GUI-Owl 1.5 2B Q5_K_M | 3 | 214 ms | 11.24 s | 2703 MiB |
| Gemma 4 E2B QAT Q4_0 | 2 | 166 ms | 6.76 s | 2787 MiB |
| Qwen3.5 0.8B BF16 | 1 | 172 ms | 7.14 s | 2940 MiB |

按实际访问目标页面、完整答案及准确标识符判分。Gemma 和 0.8B 在第一个包名中保留了控件文字的额外空格，忽略该空格两者各多通过一项。GUI-Owl 在 Rust 书页回答未知，Gemma 复述目录后截断。0.8B 还读错一个函数名并给了三位作者。Go 首页任务四者均未完成。热决策统计去除每个进程首次推理后的图像动作往返，不含等待和执行。任务耗时包含失败、启动和关闭临时窗口、网页加载与最终回答，不含模型加载。显存为系统适配器采样，含其他进程的变化。

后续为原始表格控件加入按行读取。涉及文件大小时，若摘要有唯一匹配文件名，尝试跨滚动保留该名称，找到同一行的大小后才交给模型回答。另从 Go 下载页直接开始，四个模型均滚动两次并答对了 MSI 文件名和 63 MB。此项单独核对，不计入前述站点导航得分。动态上下文在操作边界生效，模型仍可能误读或提前结束。

## 在新环境准备

1. 按 [Windows 使用说明](../../Docs/Windows.md) 构建 GSH。在本机已有离线依赖时可运行 `.\build.ps1 -Offline`。
2. 准备支持本机 GPU 的 Windows PyTorch 和 Pillow。验证环境是 Python 3.12、PyTorch 2.14.0+rocm10.1.0、RX 9060 XT。使用 `GSH_PYTHON` 指向解释器，或把绝对路径写入本机的 `build/realtime-python.txt`。也会查找项目的 `.venv/Scripts/python.exe` 和 PATH 中的 `python.exe`。
3. 在项目根目录安装隔离的推理依赖。以下命令假设已设置 `GSH_PYTHON`，并已安装 uv。

```powershell
uv pip install --python $env:GSH_PYTHON --target build/realtime-deps transformers==5.19.0 tokenizers==0.23.3 huggingface-hub==2.3.0 safetensors==0.8.0
```

4. 将 [Qwen3.5-0.8B 原始模型](https://huggingface.co/Qwen/Qwen3.5-0.8B/tree/2fc06364715b967f1860aea9cf38778875588b17) 的权重、索引、配置、图像处理和分词文件放入 `build/models/Qwen3.5-0.8B`，或用 `GSH_MODEL` 指向同一模型的另一目录。已核验的单个 safetensors 分片 SHA-256 为 `04b1c301231dd422b8860db31311ab2721511346a32cb1e079c4c4e5f1fe4696`。引擎离线加载 BF16 权重，不需要微调或 LoRA。

引擎依赖此版本 Transformers 的 Qwen3.5 实现。视觉块投影用等价矩阵乘法，Windows HIP 下用短卷积直接计算替换逐长度的内核搜索，只影响推理子进程。升级推理依赖时需要复核卷积状态更新和多模态位置计算。模型、Python 环境与本地路径配置均不包含在 GSH 便携包中。
