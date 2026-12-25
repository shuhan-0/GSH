[CmdletBinding()]
param(
    [string]$ModelRoot = '',
    [ValidateSet(160, 480, 960, 1920)]
    [int]$ChunkMs = 160,
    [int]$Port = 8766,
    [ValidateSet('cpu', 'cuda')]
    [string]$Provider = 'cpu',
    [switch]$NoInstall,
    [switch]$TailProbe
)

$ErrorActionPreference = 'Stop'
if ([string]::IsNullOrWhiteSpace($ModelRoot)) {
    $repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
    $ModelRoot = Join-Path $repoRoot 'models\voice-lab'
}
$xasr = Join-Path $ModelRoot 'x-asr-zh-en'
$deployment = Join-Path $xasr 'deployment'
$python = Get-Command python -ErrorAction SilentlyContinue
if (-not $python) {
    throw '没有找到 python。请先安装 Python 3.10 或更高版本。'
}
if (-not (Test-Path (Join-Path $deployment 'infer_and_client\sherpa_streaming_server.py'))) {
    throw "没有找到 X-ASR 流式服务文件，请先运行 pull-models.ps1。"
}

$venv = Join-Path $deployment '.venv'
if (-not (Test-Path (Join-Path $venv 'Scripts\python.exe'))) {
    & $python.Source -m venv $venv
    if ($LASTEXITCODE -ne 0) { throw "创建 X-ASR Python 环境失败，退出码 $LASTEXITCODE" }
}
$venvPython = Join-Path $venv 'Scripts\python.exe'
if (-not $NoInstall) {
    & $venvPython -m pip install --upgrade pip
    if ($LASTEXITCODE -ne 0) { throw "升级 pip 失败，退出码 $LASTEXITCODE" }
    & $venvPython -m pip install -r (Join-Path $deployment 'requirements.txt')
    if ($LASTEXITCODE -ne 0) { throw "安装 X-ASR 依赖失败，退出码 $LASTEXITCODE" }
}

$modelDir = Join-Path $deployment "models\chunk-${ChunkMs}ms-model"
$args = @(
    (Join-Path $deployment 'infer_and_client\sherpa_streaming_server.py'),
    '--host', '127.0.0.1',
    '--port', $Port,
    '--tokens', (Join-Path $modelDir 'tokens.txt'),
    '--encoder', (Join-Path $modelDir "encoder-${ChunkMs}ms.onnx"),
    '--decoder', (Join-Path $modelDir "decoder-${ChunkMs}ms.onnx"),
    '--joiner', (Join-Path $modelDir "joiner-${ChunkMs}ms.onnx"),
    '--provider', $Provider,
    '--sample-rate', '16000',
    '--feature-dim', '80',
    '--num-threads', '1',
    '--decoding-method', 'greedy_search',
    '--model-type', 'zipformer2',
    '--enable-endpoint-detection', '0',
    '--text-format', 'none'
)
if ($TailProbe) {
    $args += @(
        '--enable-energy-tail-probe', '1',
        '--low-energy-rms', '0.003',
        '--speech-rms', '0.010',
        '--min-speech-ms', '200',
        '--min-silence-ms', '500',
        '--tail-probe-ms', '500',
        '--tail-probe-cooldown-ms', '1000'
    )
}
Push-Location $deployment
try {
    & $venvPython @args
}
finally {
    Pop-Location
}
