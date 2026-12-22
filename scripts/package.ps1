<#
.SYNOPSIS
Empaqueta dragon-tui para Windows x64: compila en release y crea el zip de release.

.DESCRIPTION
Genera dist\dragon-tui-<version>-windows-x64.zip con dragon-tui.exe, install.ps1 y
README.md. Sin -Version usa la version de Cargo.toml.

.PARAMETER Version
Etiqueta de la release (por ejemplo v0.1.0-canary.4). Define el nombre del zip.

.PARAMETER SkipBuild
No ejecuta cargo build --release; usa el binario ya compilado.
#>
param(
    [string]$Version,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

if (-not $Version) {
    $match = Select-String -Path 'Cargo.toml' -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
    if (-not $match) { throw 'No encuentro la version en Cargo.toml.' }
    $Version = 'v' + $match.Matches[0].Groups[1].Value
}

if (-not $SkipBuild) {
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw 'cargo build --release ha fallado.' }
}

$exe = Join-Path $root 'target\release\dragon-tui.exe'
if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { throw "Falta $exe." }

$dist = Join-Path $root 'dist'
$stage = Join-Path $dist 'stage'
if (Test-Path -LiteralPath $dist) { Remove-Item -LiteralPath $dist -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null

Copy-Item -LiteralPath $exe -Destination $stage
Copy-Item -LiteralPath (Join-Path $root 'install.ps1') -Destination $stage
Copy-Item -LiteralPath (Join-Path $root 'README.md') -Destination $stage

$zip = Join-Path $dist "dragon-tui-$Version-windows-x64.zip"
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -Force
Remove-Item -LiteralPath $stage -Recurse -Force

Write-Host "Creado: $zip"
