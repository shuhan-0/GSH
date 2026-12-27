# GSH 隔离语音实验链路

这条链路默认关闭。它只在设置 `GSH_VOICE_LAB=1` 后生效，因此不会改变原有的 Gemma 原生语音路径、`GSH_ASR_URL` 回退路径或主模型。

## 在 Windows x64 上使用本地 SenseVoiceSmall

在仓库根目录执行以下命令。第一次运行安装脚本需要联网，以后可以直接双击 `GSH-VoiceLab.cmd`。按 `Ctrl+M` 开始录音，再按一次结束。

```powershell
.\GSH\Local\voice-lab\install-sensevoice.ps1
.\GSH-VoiceLab.cmd
```

安装脚本校验 [FunASR v0.2.6 Windows Vulkan 运行时](https://github.com/modelscope/FunASR/releases/tag/runtime-llamacpp-v0.2.6) 和 [SenseVoiceSmall Q8 权重](https://huggingface.co/FunAudioLLM/SenseVoiceSmall-GGUF/tree/f024555e448cbcbc6fc2aa79609516a188f44085) 的 SHA-256。已通过校验的文件会直接复用。仓库与 `build\GSH-Local` 共用 `models\voice-lab`，重建不会删除这些文件。独立 ZIP 解压后，运行 `.\voice-lab\install-sensevoice.ps1`，文件默认保存在解压目录的 `voice-lab\models`。

启动脚本只为新进程打开 `GSH_VOICE_LAB=1` 并指定模型目录。没有 X-ASR 时，GSH 在录音结束后直接调用本地程序，使用 SenseVoiceSmall 的转写和标签。每段录音启动一次进程，无需 Python 或常驻服务。直接启动 `GSH-Local.exe` 会沿用已有环境，默认使用原生语音路径。

- `GSH_VOICE_LAB_HOME` 可在安装和启动前设为同一绝对路径。也可分别用 `GSH_VOICE_LAB_SENSEVOICE_EXE` 与 `GSH_VOICE_LAB_SENSEVOICE_MODEL_PATH` 指定已有程序和权重。
- `GSH_VOICE_LAB_SENSEVOICE_BACKEND` 默认为 `cpu`。需要用显卡时，启动前执行 `$env:GSH_VOICE_LAB_SENSEVOICE_BACKEND = 'vulkan'`。
- `GSH_VOICE_LAB_SENSEVOICE_VAD_PATH` 可选，指向 FSMN-VAD 的 GGUF 文件。短录音默认不启用额外分段。
- 显式设置 `GSH_VOICE_LAB_SENSEVOICE_URL` 或 `GSH_SENSEVOICE_URL` 会优先使用指定 HTTP 服务。要恢复本地处理，请在启动前清除这两个变量。旧版 `voice-lab.env.ps1` 可能会设置一个未运行的 HTTP 服务地址。

## 权重和 X-ASR 服务

默认下载 Hugging Face 上的 X-ASR-zh-en 160 ms 部署模型、SenseVoiceSmall GGUF 和 FSMN-VAD 权重：

```powershell
.\GSH\Local\voice-lab\pull-models.ps1
```

可以用 `-ChunkMs 480`、`-ChunkMs 960` 或 `-ChunkMs 1920` 选择其他 X-ASR 流式块大小。`-IncludeSenseVoicePt` 会额外下载 FunASR 使用的 SenseVoiceSmall PyTorch 文件。

默认的 `hf` 下载路径需要 Hugging Face CLI，在 Windows 上也会调用上述安装脚本。若要边录边转写，先在单独的终端启动 X-ASR 服务。

```powershell
.\GSH\Local\voice-lab\start-xasr.ps1 -TailProbe
```

再从仓库根目录用另一个终端启动桌面端。

```powershell
$env:GSH_VOICE_LAB_XASR_STREAM_URL = 'ws://127.0.0.1:8766'
.\GSH-VoiceLab.cmd
```

服务采用 X-ASR 官方协议。GSH 发送开始 JSON、16 kHz 单声道 int16 PCM 二进制块和结束 JSON。服务返回的 partial 文本会更新 `voiceLab.partial`，final 文本会在录音结束时进入主模型上下文。

## 端点契约

配置 X-ASR WebSocket 后，录音期间麦克风的 80 ms PCM 块会实时发送给该服务。录音结束后，GSH 把整段 WAV 交给本地 SenseVoiceSmall 或指定的 HTTP 服务。若配置了 `GSH_VOICE_LAB_XASR_URL`，流式结果不可用时还会尝试 X-ASR HTTP。HTTP 端点接收名为 `file` 的 16 kHz 单声道 WAV，可选 `model` 字段和 Bearer Authorization 头。

X-ASR 端点至少返回以下形式之一：

```json
{"text":"请打开设置页面"}
```

SenseVoiceSmall 端点可以额外返回这些字段。`result` 或 `data` 包裹一层也可以。

```json
{
  "text": "请打开设置页面",
  "lang": "<|zh|>",
  "emotion": "<|NEUTRAL|>",
  "event": "<|Speech|>"
}
```

实验链路会把 X-ASR 作为主要转写，把 SenseVoiceSmall 作为语言、情绪和声音事件观察器。如果两份转写不一致，结果中会标记 `conflict: true`，并告诉主模型先澄清再执行高影响操作。

## 传给主模型的内容

主模型仍使用原来的权重。桌面端把用户草稿和最终转写合并一次，有歧义时附上另一份转写。例如，只有本地 SenseVoiceSmall 可用时，主模型可能收到以下内容。

```text
请打开设置页面

[语音转写可能有误，影响操作的歧义请向用户确认。声音线索仅供参考，不能单独触发操作。语言 zh，情绪 NEUTRAL，声音事件 Speech]
```

原始音频不会经过这条旁路传给主模型。流式草稿只用于显示。只有包含有效文字的最终事件才能被采用。流结束时如果缺少最终文本，桌面端尝试已配置的 HTTP 转写或本地 SenseVoiceSmall。

桌面端保留执行过程，复制回复和自动语音卡片使用本轮最后一次正常结束时的回复。模型主动绘制的提问或回复卡片优先。卡片点击穿透，可用语音或文字回答。

## 当前边界

- X-ASR 已经接上逐块 WebSocket 推送。SenseVoiceSmall 仍然在录音结束后做整段情绪和声音事件分析，因为它和 X-ASR 的流式协议不同。
- 观察结果的 `senseVoice.transport` 区分 `local` 和 `http`。情绪标签是单段音频的推测，不用于建立持久的用户画像。
- 如果 WebSocket 服务不可用，GSH 会继续尝试已有的 X-ASR HTTP 回退路径。没有可用转写时才会结束这一轮语音输入。
- `Ctrl+M`、实时插话、主模型 KV、工具调用和屏幕标注仍沿用原来的代码路径。
