[CmdletBinding(DefaultParameterSetName = 'Data')]
param(
    [Parameter(Mandatory, Position = 0, ParameterSetName = 'Data')][string]$DataRoot,
    [Parameter(Mandatory, ParameterSetName = 'Models')][string]$ModelRoot,
    [Parameter(Mandatory, Position = 1)][string]$Wheelhouse
)

$ErrorActionPreference = 'Stop'
$wheels = (Resolve-Path -LiteralPath $Wheelhouse).Path
if (-not (Test-Path -LiteralPath $wheels -PathType Container)) {
    throw 'Wheelhouse must be a local directory.'
}
if (!$ModelRoot) { $ModelRoot = Join-Path (Resolve-Path -LiteralPath $DataRoot).Path 'models' }
$environment = Join-Path $ModelRoot 'starter-env'
$python = Join-Path $environment 'Scripts/python.exe'
if (-not (Test-Path -LiteralPath $python -PathType Leaf)) {
    py -3.12 -m venv $environment
    if ($LASTEXITCODE) { throw 'Cannot create the isolated Starter Python environment.' }
}
& $python -m pip --isolated install --no-index --find-links $wheels 'faster-whisper==1.2.1' 'av<19'
if ($LASTEXITCODE) { throw 'Starter dependencies are unavailable or incompatible in the local wheelhouse.' }
& $python -m pip --isolated check
if ($LASTEXITCODE) { throw 'Starter dependency verification failed.' }
& $python -c "import av, faster_whisper; print('Starter runtime imports OK')"
exit $LASTEXITCODE
