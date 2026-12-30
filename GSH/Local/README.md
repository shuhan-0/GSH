# GSH 本地助手 · Windows x64

双击 `GSH-Local.exe` 打开独立的纯 Rust Win32 原生窗口（无需 WebView2，**无需安装 Codex 或联网云端 API**）。保留旁边的 `runtime` 目录，并需要可用的 Vulkan 驱动。

`GSH-Local.exe` 用 Rust 实现 Win32 界面、本地编排和窗口工具核心，调用 Rust 编写的 `gsh-windows.exe`。模型在 C++ 编写的 `gsh-live.exe` 中通过 llama.cpp 和 Vulkan 推理。对话和操作记录只保留在当前进程中。应用未接入 Codex 的线程存储、任务管理或跨会话记忆。

模型权重独立存放。先检查应用旁边的 `models`，如果没有完整模型，再检查上级目录的 `models`。也可用 `GSH_MODELS` 指定目录。在选定的目录中优先加载 E4B，可在新对话中切换到已安装的 E2B。

- **E4B** 的 `models/gemma-4-E4B-it-qat-q4_0-gguf/` 目录包含 `gemma-4-E4B_q4_0-it.gguf` 和 `gemma-4-E4B-it-mmproj.gguf`。
- **E2B** 的 `models/gemma-4-E2B-it-qat-q4_0-gguf/` 目录包含 `gemma-4-E2B_q4_0-it.gguf` 和 `gemma-4-E2B-it-mmproj.gguf`。

默认启动时预热模型。设置 `GSH_PRELOAD=0` 可推迟到发送首条消息时加载。「新对话」（`Ctrl+N`）清空本次对话并卸载模型，关闭应用会清理它启动的推理和窗口进程。模型推理可以离线运行。打开网页或使用另行配置的网络服务会联网。

## 核心能力（`live-v3`）

- **直接调用工具**。模型使用 GSH Core 声明的 `vision`、`screen`、`control` 和 `annotate`。`vision` 负责观察，`screen` 发送键鼠事件，`control` 操作控件。单步传 `op`，批量传 `actions`。输入后返回回执和画面。助手只解码结构化调用，参数有误时将错误交给模型处理。普通回复文字不会触发电脑操作。
- **KV 复用与旧图修剪**。默认七个槽位，`GSH_TWINS=0` 时四个。首次委派时才准备工蜂前缀，后续工蜂可复用。多步操作期间自动修剪早期截图。
- **截图编码**。默认将视觉 token 的目标下限和上限都设为 560，避免较小窗口的图像编码过粗。实际数量随宽高比和分块取整而变化。原始截图和千分比坐标不变。启动前设置 `GSH_IMAGE_MIN_TOKENS=0` 可恢复模型原来的下限，减少小图的预填充开销。下限不会超过 `GSH_IMAGE_TOKENS` 指定的上限。
- **连续执行** 默认在同一条推理序列里交替生成文字和操作。收到完整命令后，GSH 执行并追加实际返回的文字或画面，再由模型继续生成。没有固定操作次数上限。模型可以直接回答，用户可以插话或按 `Esc` 停止。上下文容量仍有限，压缩后再次耗尽会暂停。
- **蜂群协作** 本地 E4B 和 E2B 默认开启，右上角菜单可关闭。普通对话直接回答。开启蜂群时，主模型首次提出电脑操作就交给蜂后，关闭时直接调用 GSH。蜂后和工蜂使用同一组模型权重，各自保留独立上下文。还没连接窗口时，工蜂先接收用户原始请求。工蜂交还操作权后，蜂后可以使用相同的 GSH 工具继续处理，也能派发子任务。工蜂报告会附带工具的实际回执。输入已发送或画面有变化，都不足以证明用户的目标已达成。
- 工具返回实际回执、错误和画面，模型自行决定下一步。相同调用与累计错误不触发自动停止。可用 Esc 停止。
- **工蜂新画面验证** 随附的协议 4 解码器默认开启。工蜂在一次工具调用或回答生成结束时检查实时画面。若期间收到不同的 PNG，就从本轮观察前的共享 KV 出发，在新图上批量核对候选 token，从首个分歧处继续生成。只换 ID 且 PNG 字节相同会直接复用原输出。模型仍可能选错动作。实时感知关闭或没有新图时不会触发复核。已派发的批次不由模型中途接管，仍可由用户停止。启动前设 `GSH_TWINS=0` 可关闭分支验证。旧协议 2/3 继续使用双子工蜂。
- 画面变化由模型判断。提交动作时 GSH 不再匹配截图版本或检查点击点像素；只有窗口/取景几何已经改变到无法映射时才返回 `capture_changed` 或 `refresh_view_first`，这不判断内容是否正确。绝对坐标按当前图的宽、高各分为 1000 份，中心是 (500,500)。moveBy 使用相对鼠标输入量。
- **键鼠通道** `screen` 省略 `via` 时，普通单窗恰好在前台会使用真实键鼠，后台使用窗口事件。临时网页默认走网页通道。要保持定向输入可指定 `via:"window"`。
- **实时感知（流式预填充）**：连接窗口后，通过 GPU 变化事件在空闲时预先编码并推测预填充最新画面（画面更新时自动回滚替换，不膨胀上下文），发消息时直接命中 KV 缓存。
- **运行中实时插话（Live Steering）**：执行任务期间无需停止整轮，直接输入新指令按 `Enter`（或点击绿色发送按钮）即可在下一个边界注入最新指示与实时画面继续执行；按 `Esc` 立即停止。
- **原生语音输入（`Ctrl+M` 或麦克风按钮）**：纯 Rust Win32 `waveIn` 16 kHz 内存录音（单次最长 30 秒，到达上限自动停止并发送），原始音频直接送入 `mtmd` 原生理解；若使用无音频能力模型，可回退到 `GSH_ASR_URL`（本地 Whisper 兼容接口）或 Windows 内置离线语音识别。
- **隔离语音实验链路（默认关闭）**。在解压目录打开 PowerShell，首次执行 `.\voice-lab\install-sensevoice.ps1` 下载并校验 SenseVoiceSmall Q8 权重和运行时。之后双击 `GSH-VoiceLab.cmd`，用 `Ctrl+M` 开始和结束录音。默认用 CPU 离线处理整段录音，可在启动前设 `$env:GSH_VOICE_LAB_SENSEVOICE_BACKEND = 'vulkan'`。设置 `GSH_VOICE_LAB_XASR_STREAM_URL` 可接入 X-ASR 流式服务。显式设置 `GSH_VOICE_LAB_SENSEVOICE_URL` 会把音频发送到该 HTTP 服务。主模型只收到文字和标明不确定性的语言、情绪及声音事件线索。
- **屏幕卡片沟通（Skydive 风格 `annotate` + 语音联动）**：模型可在目标窗口上方绘制点击穿透、不抢焦点的半透明空间标注（高亮框、圆圈、箭头、编号钉、聚光灯）以及毛玻璃深色**回复卡片（`reply`）**与**提问卡片（`question`）**——支持标题、多行正文、编号选项芯片（`options`，方便直接语音说编号回答）、可选坐标锚点连线以及底部「按 Ctrl+M 语音回答」提示；按住语音输入时会在目标窗口显示「正在聆听语音…」提示，语音轮回复也会自动以卡片镜像呈现在目标窗口上；顶栏出现「清除标注」按钮可一键关闭。
- **原生高刷 GPU 操作动画（DSH 风格 `action-fx`，支持 240Hz/360Hz VSync）**：基于 **DirectComposition + Direct2D 1.1 + DirectWrite + DXGI Waitable SwapChain** 硬件合成，自动锁定显示器原生刷新率（1080p 实测单帧 ~0.6ms，空闲 0% CPU）；每个后台操作（Win32 原生控件与 Chromium 私有管道 `pageInput`）都会在目标窗口外圈点亮 DSH 风格钴蓝流光接管边框，并绘制二次贝塞尔弧线滑行虚拟光标、GPU 线性渐变彗星尾迹、点击涟漪与控件锁定框、偏移侧边翻页胶囊与流动方向箭头、拖动轨迹虚实线与目标箭头、输入预览气泡与闪烁光标、3D 按键键帽和右上角状态提示；严格点击穿透、不抢焦点且强制 `WDA_EXCLUDEFROMCAPTURE`（绝不污染 WGC 截图与 GPU 差分）。可在右上角菜单随时开关「操作动画与屏幕卡片」（默认开启，环境变量 `GSH_ANIMATIONS=0` 默认关闭）。
- 对话区支持 Markdown 渲染、划选复制（`Ctrl+C`）、回复复制以及高清操作截图翻页预览（左右方向键切换，`Esc` 关闭）；右上角菜单展示推理耗时、实时感知预填充状态、蜂群状态、操作动画开关和视觉纸带修剪统计。

常用环境变量包括 `GSH_CONTEXT`、`GSH_IMAGE_TOKENS`、`GSH_TAPE_KEEP`（默认 `2`）、`GSH_HIVE`（`0` 关闭蜂群）、`GSH_ANIMATIONS`（`0` 关闭默认操作动画与屏幕卡片）、`GSH_DEVICE`、`GSH_GPU_LAYERS`、`GSH_VISION_CPU`、`GSH_ASR_URL`、`GSH_ASR_MODEL`、`GSH_ASR_KEY`、`GSH_VOICE_LAB`、`GSH_VOICE_LAB_XASR_URL`、`GSH_VOICE_LAB_XASR_STREAM_URL`、`GSH_VOICE_LAB_SENSEVOICE_URL`。

实验链路的详细说明见 [voice-lab/README.md](voice-lab/README.md)。从源码仓库启动时，先在仓库根目录运行 `.\GSH\Local\voice-lab\install-sensevoice.ps1`，再运行 `.\GSH-VoiceLab.cmd`。该入口不改变主模型或现有 `GSH_ASR_URL` 路径。
