[CmdletBinding(DefaultParameterSetName = 'Data')]
param(
    [Parameter(Mandatory, Position = 0, ParameterSetName = 'Data')][string]$DataRoot,
    [Parameter(Mandatory, ParameterSetName = 'Models')][string]$ModelRoot,
    [Parameter(Mandatory, Position = 1)][string]$TorchWheel
)
$ErrorActionPreference = 'Stop'
$wheel = Get-Item -LiteralPath $TorchWheel
if ($wheel.Name -ne 'torch-2.9.1+cu128-cp312-cp312-win_amd64.whl') {
    throw 'Expected the Windows x64 CPython 3.12 CUDA 12.8 wheel for torch 2.9.1.'
}
if (!$ModelRoot) { $ModelRoot = Join-Path $DataRoot 'models' }
$envPath = Join-Path $ModelRoot 'worker-env'
$py = Join-Path $envPath 'Scripts/python.exe'
if (!(Test-Path $py)) {
    py -3.12 -m venv $envPath
    if ($LASTEXITCODE) { throw 'Python 3.12 environment creation failed.' }
}
& $py -m pip install $wheel.FullName 'https://download.pytorch.org/whl/cu128/torchaudio-2.9.1%2Bcu128-cp312-cp312-win_amd64.whl' 'torchcodec>=0.8,<0.9'
if ($LASTEXITCODE) { throw 'GPU dependency install failed.' }
# Expose the CUDA DLLs shipped by PyTorch to CTranslate2 in this venv.
$cudaPathFile = Join-Path $envPath 'Lib/site-packages/classroom_cuda.pth'
$cudaPath = 'import os, sys; os.environ["PATH"] = os.path.join(sys.prefix, "Lib", "site-packages", "torch", "lib") + os.pathsep + os.environ.get("PATH", "")'
Set-Content -LiteralPath $cudaPathFile -Value $cudaPath -Encoding ascii
# faster-whisper 1.2.1 still uses the audio metadata argument removed by PyAV 19.
& $py -m pip install 'torch==2.9.1+cu128' 'torchaudio==2.9.1+cu128' 'torchcodec>=0.8,<0.9' qwen-asr 'pyannote.audio>=4,<5' 'faster-whisper==1.2.1' 'av<19' PyMuPDF Pillow pillow-heif keyring imageio-ffmpeg
if ($LASTEXITCODE) { throw 'AI dependencies install failed.' }
& $py -m pip check
if ($LASTEXITCODE) { throw 'Dependency verification failed.' }
& $py -c "import torch, qwen_asr, pyannote.audio; print(torch.__version__, torch.cuda.is_available())"
exit $LASTEXITCODE
