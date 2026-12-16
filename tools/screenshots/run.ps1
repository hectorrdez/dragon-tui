# Regenera docs/screenshots/*.png con la TUI real (ConPTY + pyte + Pillow).
# Requisitos: cargo build --release, Python 3.13 y las fuentes de Windows (Cascadia Mono).
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$venv = Join-Path $here '.venv'
if (-not (Test-Path (Join-Path $venv 'Scripts\python.exe'))) {
    python -m venv $venv
    $env:PIP_CACHE_DIR = Join-Path $venv 'pipcache'
    & (Join-Path $venv 'Scripts\python.exe') -m pip install -q -r (Join-Path $here 'requirements.txt')
}
& (Join-Path $venv 'Scripts\python.exe') (Join-Path $here 'capture.py') @args
