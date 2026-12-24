# GSH 本地助手 · Windows x64

双击 `GSH-Local.exe` 打开独立的纯 Rust Win32 原生窗口（无需 WebView2，**无需安装 Codex 或联网云端 API**）。保留旁边的 `runtime` 目录，并需要可用的 Vulkan 驱动。

应用自带纯 Rust 进程内本地编排引擎（`GSH/Local/engine-rs`）与纯 Rust 窗口工具核心（`GSH/core-rs`，均直接嵌入 `GSH-Local.exe`，**零 Node.js 运行时、零 Codex、零 JSON/base64 跨进程中转**）、底层窗口守护进程 `gsh-windows.exe` 与精简 KV 原生推理内核 `gsh-live.exe`（`live-v3`）。模型权重独立存放，默认先找应用旁边的 `models`，再找上级目录的 `models`，也可用 `GSH_MODELS` 指定：

- `models/gemma-4-E2B-it-qat-q4_0-gguf/`：`gemma-4-E2B_q4_0-it.gguf` + `gemma-4-E2B-it-mmproj.gguf`（视觉 + 原生 16 kHz 语音多模态，支持 4 槽位 KV 复用与中段旧图摘除）。

启动时默认预热首个可用模型（含主槽位、工蜂基础槽位与 Vulkan 视觉/音频着色器）。`GSH_PRELOAD=0` 改为发送首条消息时加载。「新对话」（`Ctrl+N`）会清空本次对话并卸载模型，关闭应用会通过 Windows Job Object 清理全部子进程。纯本地推理完全离线；仅在模型显式打开外部网页时会联网。

## 核心能力（`live-v3`）

- **4 槽位 KV 复用 + 视觉纸带修剪**：基于 `llama.cpp` 统一 `F16` KV（`n_seq_max=4`, `swa_full=true`），支持微秒级 `Fork`（`seq_cp`）、`Drop`（`seq_rm`）和中段旧图摘除 `PruneImages`（`seq_rm` + `seq_add`），多步操作期间自动修剪早期截图而不重算文本历史。
- **懒升级多步协作（快路径 → 思考蜂后 + 一次性快工蜂）**：1–2 步简单任务直接在主槽位单槽完成（零额外开销）；复杂任务超过 2 步仍在调用工具时，自动在独立槽位拉起高空思考蜂后（只看顶级目标、最新画面和工蜂简报）并按需派生一次性快工蜂执行局部步骤，结束后即时释放槽位。右上角菜单可随时开关「多步蜂后接管」（也可用 `GSH_HIVE=0` 默认关闭）。
- **实时感知（流式预填充）**：连接窗口后，通过 GPU 变化事件在空闲时预先编码并推测预填充最新画面（画面更新时自动回滚替换，不膨胀上下文），发消息时直接命中 KV 缓存。
- **运行中实时插话（Live Steering）**：执行任务期间无需停止整轮，直接输入新指令按 `Enter`（或点击绿色发送按钮）即可在下一个边界注入最新指示与实时画面继续执行；按 `Esc` 立即停止。
- **原生语音输入（`Ctrl+M` 或麦克风按钮）**：纯 Rust Win32 `waveIn` 16 kHz 内存录音（单次最长 30 秒，到达上限自动停止并发送），原始音频直接送入 `mtmd` 原生理解；若使用无音频能力模型，可回退到 `GSH_ASR_URL`（本地 Whisper 兼容接口）或 Windows 内置离线语音识别。
- **屏幕标注沟通（`annotate`）**：模型可在目标窗口上方绘制点击穿透、不抢焦点的半透明高亮框、圆圈、箭头、步骤编号钉、聚光灯和中文气泡标签；顶栏出现「清除标注」按钮可一键关闭。
- 对话区支持 Markdown 渲染、划选复制（`Ctrl+C`）、回复复制以及高清操作截图翻页预览（左右方向键切换，`Esc` 关闭）；右上角菜单展示推理耗时、实时感知预填充状态、多步蜂后状态和视觉纸带修剪统计。

常用环境变量：`GSH_CONTEXT`、`GSH_IMAGE_TOKENS`、`GSH_TAPE_KEEP`（默认 `2`）、`GSH_ESCALATE_STEPS`（默认 `2`）、`GSH_HIVE`（`0` 关闭默认蜂后接管）、`GSH_DEVICE`、`GSH_GPU_LAYERS`、`GSH_VISION_CPU`、`GSH_ASR_URL`、`GSH_ASR_MODEL`、`GSH_ASR_KEY`。
