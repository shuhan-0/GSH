# GSH 隔离语音实验链路

这条链路默认关闭。它只在设置 `GSH_VOICE_LAB=1` 后生效，因此不会改变原有的 Gemma 原生语音路径、`GSH_ASR_URL` 回退路径或主模型。

## 启动

X-ASR 流式服务和 SenseVoiceSmall HTTP 服务都运行在本机时，可以这样启动 GSH Local：

```powershell
$env:GSH_VOICE_LAB = "1"
$env:GSH_VOICE_LAB_XASR_STREAM_URL = "ws://127.0.0.1:8766"
$env:GSH_VOICE_LAB_SENSEVOICE_URL = "http://127.0.0.1:8002/v1/audio/transcriptions"
.\GSH-VoiceLab.cmd
```

也可以设置上面两个端点后直接运行 `GSH-VoiceLab.cmd`。它只为新进程设置 `GSH_VOICE_LAB=1`，不会修改当前 PowerShell 会话。

退出实验时关闭终端，或执行：

```powershell
Remove-Item Env:GSH_VOICE_LAB -ErrorAction SilentlyContinue
Remove-Item Env:GSH_VOICE_LAB_XASR_URL -ErrorAction SilentlyContinue
Remove-Item Env:GSH_VOICE_LAB_XASR_STREAM_URL -ErrorAction SilentlyContinue
Remove-Item Env:GSH_VOICE_LAB_SENSEVOICE_URL -ErrorAction SilentlyContinue
```

也可以使用不带 `VOICE_LAB` 前缀的别名 `GSH_XASR_URL` 和 `GSH_SENSEVOICE_URL`。为了保持实验和现有配置隔离，建议优先使用带前缀的变量。

## 权重和 X-ASR 服务

默认下载 Hugging Face 上的 X-ASR-zh-en 160 ms 部署模型、SenseVoiceSmall GGUF 和 FSMN-VAD 权重：

```powershell
.\GSH\Local\voice-lab\pull-models.ps1
```

可以用 `-ChunkMs 480`、`-ChunkMs 960` 或 `-ChunkMs 1920` 选择其他 X-ASR 流式块大小。`-IncludeSenseVoicePt` 会额外下载 FunASR 使用的 SenseVoiceSmall PyTorch 文件。

下载完成后，X-ASR 的官方 WebSocket 服务可以这样启动：

```powershell
.\GSH\Local\voice-lab\start-xasr.ps1 -TailProbe
```

服务采用 X-ASR 官方协议。GSH 发送开始 JSON、16 kHz 单声道 int16 PCM 二进制块和结束 JSON。服务返回的 partial 文本会更新 `voiceLab.partial`，final 文本会在录音结束时进入主模型上下文。

## 端点契约

录音期间，麦克风的 80 ms PCM 块会通过 X-ASR WebSocket 旁路实时发送。录音结束后，GSH 会把完整 WAV 发送给 SenseVoiceSmall HTTP 端点。若配置了传统 X-ASR HTTP 端点，它仍然作为流式失败时的回退路径。HTTP 端点字段名是 `file`，内容是 16 kHz、单声道 WAV。若设置了模型名，会额外发送 `model` 字段。若设置了 key，会发送 Bearer Authorization 头。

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

主模型仍然是原来的 Gemma 或当前选择的模型。它收到最终转写以及类似下面的辅助观察：

```text
[语音旁路观察]
最终转写：请打开设置页面
语言：zh
情绪线索：NEUTRAL
声音事件：Speech
X-ASR 转写：请打开设置页面
SenseVoice 转写：请打开设置页面
转写是否冲突：false
```

这些字段被明确标成辅助线索。原始音频不会经过这条旁路传给主模型。

## 当前边界

- X-ASR 已经接上逐块 WebSocket 推送。SenseVoiceSmall 仍然在录音结束后做整段情绪和声音事件分析，因为它和 X-ASR 的流式协议不同。
- `pull-models.ps1` 只负责权重和 X-ASR 部署文件。SenseVoiceSmall GGUF 需要一个兼容 HTTP 端点，仓库没有把 FunASR 或 GGUF 推理运行时嵌入 GSH。
- 如果 WebSocket 服务不可用，GSH 会继续尝试已有的 X-ASR HTTP 回退路径。没有可用转写时才会结束这一轮语音输入。
- `Ctrl+M`、实时插话、主模型 KV、工具调用和屏幕标注仍沿用原来的代码路径。
