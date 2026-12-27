# GSH 本地助手 · Windows x64

双击 `GSH-Local.exe` 打开独立的纯 Rust Win32 原生窗口（无需 WebView2，**无需安装 Codex 或联网云端 API**）。保留旁边的 `runtime` 目录，并需要可用的 Vulkan 驱动。

`GSH-Local.exe` 用 Rust 实现 Win32 界面、本地编排和窗口工具核心，调用 Rust 编写的 `gsh-windows.exe`。模型在 C++ 编写的 `gsh-live.exe` 中通过 llama.cpp 和 Vulkan 推理。对话和操作记录只保留在当前进程中。应用未接入 Codex 的线程存储、任务管理或跨会话记忆。

模型权重独立存放。默认先找应用旁边的 `models`，再找上级目录的 `models`，也可用 `GSH_MODELS` 指定。

- `models/gemma-4-E2B-it-qat-q4_0-gguf/`：`gemma-4-E2B_q4_0-it.gguf` + `gemma-4-E2B-it-mmproj.gguf`（视觉 + 原生 16 kHz 语音多模态，支持 4 槽位 KV 复用与中段旧图摘除）。

默认启动时预热模型。设置 `GSH_PRELOAD=0` 可推迟到发送首条消息时加载。「新对话」（`Ctrl+N`）清空本次对话并卸载模型，关闭应用会清理它启动的推理和窗口进程。模型推理可以离线运行。打开网页或使用另行配置的网络服务会联网。

## 核心能力（`live-v3`）

- **4 槽位 KV 复用 + 视觉纸带修剪**：基于 `llama.cpp` 统一 `F16` KV（`n_seq_max=4`, `swa_full=true`），支持微秒级 `Fork`（`seq_cp`）、`Drop`（`seq_rm`）和中段旧图摘除 `PruneImages`（`seq_rm` + `seq_add`），多步操作期间自动修剪早期截图而不重算文本历史。
- **连续执行** 默认在同一条推理序列里交替生成文字和操作。收到完整命令后，GSH 执行并追加实际返回的文字或画面，再由模型继续生成。没有固定操作次数上限。模型可以直接回答，用户可以插话或按 `Esc` 停止。上下文容量仍有限，压缩后再次耗尽会暂停。
- **可选协作** 在右上角启用「多步蜂后接管」或设置 `GSH_HIVE=1` 后，默认第 7 次工具调用结束时转交蜂后。蜂后和工蜂使用同一组模型权重，各自保留独立上下文。蜂后可以直接查看画面、控件和页面文字，也能派发子任务。工蜂报告会附带工具的实际回执。输入已发送或画面有变化，都不足以证明用户的目标已达成。
- **双子工蜂** 蜂群仍需通过菜单或 `GSH_HIVE=1` 启用。进入工蜂层后默认双分支，需搭配同次构建的 `gsh-live.exe`。监听者独立解码并接收公开草稿，提交前可接管，接管后保留自己的后缀并核对输入状态。当 `screen.actions` 批次还有后续事件时，监听者还能根据新画面接管剩余步骤。已发出的输入无法撤销，短批次可能在判断前结束，模型也可能漏判或反复抢占。用户插话或停止时释放已按下的键和按钮。顶层可继续直接委派或向下分解两层。双分支额外占用上下文和算力，启动前设 `GSH_TWINS=0` 可用普通工蜂。
- **键鼠通道** `screen.actions` 省略 `via` 时，普通单窗恰好在前台会使用真实键鼠，后台使用窗口事件。临时网页默认走网页通道。要保持定向输入可指定 `via:"window"`。
- **实时感知（流式预填充）**：连接窗口后，通过 GPU 变化事件在空闲时预先编码并推测预填充最新画面（画面更新时自动回滚替换，不膨胀上下文），发消息时直接命中 KV 缓存。
- **运行中实时插话（Live Steering）**：执行任务期间无需停止整轮，直接输入新指令按 `Enter`（或点击绿色发送按钮）即可在下一个边界注入最新指示与实时画面继续执行；按 `Esc` 立即停止。
- **原生语音输入（`Ctrl+M` 或麦克风按钮）**：纯 Rust Win32 `waveIn` 16 kHz 内存录音（单次最长 30 秒，到达上限自动停止并发送），原始音频直接送入 `mtmd` 原生理解；若使用无音频能力模型，可回退到 `GSH_ASR_URL`（本地 Whisper 兼容接口）或 Windows 内置离线语音识别。
- **隔离语音实验链路（默认关闭）**。在解压目录打开 PowerShell，首次执行 `.\voice-lab\install-sensevoice.ps1` 下载并校验 SenseVoiceSmall Q8 权重和运行时。之后双击 `GSH-VoiceLab.cmd`，用 `Ctrl+M` 开始和结束录音。默认用 CPU 离线处理整段录音，可在启动前设 `$env:GSH_VOICE_LAB_SENSEVOICE_BACKEND = 'vulkan'`。设置 `GSH_VOICE_LAB_XASR_STREAM_URL` 可接入 X-ASR 流式服务。显式设置 `GSH_VOICE_LAB_SENSEVOICE_URL` 会把音频发送到该 HTTP 服务。主模型只收到文字和标明不确定性的语言、情绪及声音事件线索。
- **屏幕卡片沟通（Skydive 风格 `annotate` + 语音联动）**：模型可在目标窗口上方绘制点击穿透、不抢焦点的半透明空间标注（高亮框、圆圈、箭头、编号钉、聚光灯）以及毛玻璃深色**回复卡片（`reply`）**与**提问卡片（`question`）**——支持标题、多行正文、编号选项芯片（`options`，方便直接语音说编号回答）、可选坐标锚点连线以及底部「按 Ctrl+M 语音回答」提示；按住语音输入时会在目标窗口显示「正在聆听语音…」提示，语音轮回复也会自动以卡片镜像呈现在目标窗口上；顶栏出现「清除标注」按钮可一键关闭。
- **原生高刷 GPU 操作动画（DSH 风格 `action-fx`，支持 240Hz/360Hz VSync）**：基于 **DirectComposition + Direct2D 1.1 + DirectWrite + DXGI Waitable SwapChain** 硬件合成，自动锁定显示器原生刷新率（1080p 实测单帧 ~0.6ms，空闲 0% CPU）；每个后台操作（Win32 原生控件与 Chromium 私有管道 `pageInput`）都会在目标窗口外圈点亮 DSH 风格钴蓝流光接管边框，并绘制二次贝塞尔弧线滑行虚拟光标、GPU 线性渐变彗星尾迹、点击涟漪与控件锁定框、偏移侧边翻页胶囊与流动方向箭头、拖动轨迹虚实线与目标箭头、输入预览气泡与闪烁光标、3D 按键键帽和右上角状态提示；严格点击穿透、不抢焦点且强制 `WDA_EXCLUDEFROMCAPTURE`（绝不污染 WGC 截图与 GPU 差分）。可在右上角菜单随时开关「操作动画与屏幕卡片」（默认开启，环境变量 `GSH_ANIMATIONS=0` 默认关闭）。
- 对话区支持 Markdown 渲染、划选复制（`Ctrl+C`）、回复复制以及高清操作截图翻页预览（左右方向键切换，`Esc` 关闭）；右上角菜单展示推理耗时、实时感知预填充状态、多步蜂后状态、操作动画开关和视觉纸带修剪统计。

常用环境变量包括 `GSH_CONTEXT`、`GSH_IMAGE_TOKENS`、`GSH_TAPE_KEEP`（默认 `2`）、`GSH_ESCALATE_STEPS`（默认 `6`，设为 `0` 表示首个工具调用后即可转蜂后）、`GSH_HIVE`（`1` 默认开启蜂后接管）、`GSH_ANIMATIONS`（`0` 关闭默认操作动画与屏幕卡片）、`GSH_DEVICE`、`GSH_GPU_LAYERS`、`GSH_VISION_CPU`、`GSH_ASR_URL`、`GSH_ASR_MODEL`、`GSH_ASR_KEY`、`GSH_VOICE_LAB`、`GSH_VOICE_LAB_XASR_URL`、`GSH_VOICE_LAB_XASR_STREAM_URL`、`GSH_VOICE_LAB_SENSEVOICE_URL`。

实验链路的详细说明见 [voice-lab/README.md](voice-lab/README.md)。从源码仓库启动时，先在仓库根目录运行 `.\GSH\Local\voice-lab\install-sensevoice.ps1`，再运行 `.\GSH-VoiceLab.cmd`。该入口不改变主模型或现有 `GSH_ASR_URL` 路径。
