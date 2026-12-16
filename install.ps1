<#
.SYNOPSIS
Instala dragon-tui y el comando corto dt para el usuario actual (Windows, sin admin).

.DESCRIPTION
Copia dragon-tui.exe (junto al script en el zip de release, o en target\release
en el repositorio) a %LOCALAPPDATA%\dragon-tui\bin como dragon-tui.exe y dt.exe,
y anade ese directorio al PATH del usuario si todavia no esta.

.PARAMETER Uninstall
Quita los dos ejecutables, la entrada del PATH de usuario y los directorios
bin y dragon-tui si quedan vacios.

.PARAMETER Force
Instala aunque ya exista otro comando "dt" en el PATH.
#>
param(
    [switch]$Uninstall,
    [switch]$Force
)

$ErrorActionPreference = 'Stop'

$appExe   = 'dragon-tui.exe'
$shortExe = 'dt.exe'
$binDir   = Join-Path $env:LOCALAPPDATA 'dragon-tui\bin'
$appDir   = Split-Path -Parent $binDir

function ConvertTo-NormalDir([string]$path) {
    return $path.Trim().TrimEnd('\').ToLowerInvariant()
}

function Get-UserPathRaw {
    $raw = [Environment]::GetEnvironmentVariable('Path', 'User')
    if ($null -eq $raw) { return '' }
    return $raw
}

function Test-InUserPath([string]$dir) {
    $target = ConvertTo-NormalDir $dir
    foreach ($entry in (Get-UserPathRaw).Split(';')) {
        if ($entry.Trim() -ne '' -and (ConvertTo-NormalDir $entry) -eq $target) { return $true }
    }
    return $false
}

function Add-ToUserPath([string]$dir) {
    if (Test-InUserPath $dir) { return $false }
    $raw = Get-UserPathRaw
    if ($raw.Trim() -eq '') {
        $new = $dir
    } elseif ($raw.EndsWith(';')) {
        $new = $raw + $dir + ';'
    } else {
        $new = $raw + ';' + $dir
    }
    [Environment]::SetEnvironmentVariable('Path', $new, 'User')
    return $true
}

function Remove-FromUserPath([string]$dir) {
    $raw = Get-UserPathRaw
    $target = ConvertTo-NormalDir $dir
    $segments = @($raw.Split(';'))
    $kept = @($segments | Where-Object { $_.Trim() -eq '' -or (ConvertTo-NormalDir $_) -ne $target })
    if ($kept.Count -eq $segments.Count) { return $false }
    [Environment]::SetEnvironmentVariable('Path', ($kept -join ';'), 'User')
    return $true
}

function Find-SourceExe {
    $candidates = @(
        (Join-Path $PSScriptRoot $appExe),
        (Join-Path $PSScriptRoot 'target\release\dragon-tui.exe')
    )
    foreach ($candidate in $candidates) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) {
            return (Resolve-Path -LiteralPath $candidate).Path
        }
    }
    return $null
}

function Find-ForeignDt {
    $ours = ConvertTo-NormalDir (Join-Path $binDir $shortExe)
    foreach ($cmd in @(Get-Command dt -All -ErrorAction SilentlyContinue)) {
        $source = [string]$cmd.Source
        if ($source -ne '' -and (ConvertTo-NormalDir $source) -eq $ours) { continue }
        return $cmd
    }
    return $null
}

function Install-DragonTui {
    $source = Find-SourceExe
    if ($null -eq $source) {
        throw "No encuentro $appExe junto a install.ps1 ni en target\release. Descomprime el zip completo o compila con 'cargo build --release'."
    }

    $foreign = Find-ForeignDt
    if ($null -ne $foreign -and -not $Force) {
        $where = [string]$foreign.Source
        if ($where -eq '') { $where = [string]$foreign.Name }
        throw "Ya existe otro comando 'dt' en el PATH ($where). No lo sobrescribo. Usa -Force para instalar igualmente."
    }

    New-Item -ItemType Directory -Force -Path $binDir | Out-Null
    Copy-Item -LiteralPath $source -Destination (Join-Path $binDir $appExe) -Force
    Copy-Item -LiteralPath $source -Destination (Join-Path $binDir $shortExe) -Force

    $added = Add-ToUserPath $binDir

    Write-Host "Instalado en: $binDir"
    Write-Host "Comandos: dragon-tui y dt"
    if ($added) {
        Write-Host "Anadido al PATH de usuario."
    } else {
        Write-Host "El PATH de usuario ya contenia el directorio. Sin cambios."
    }
    if ($null -ne $foreign) {
        Write-Host "AVISO: habia otro 'dt' en el PATH; con el orden actual puede tener prioridad." -ForegroundColor Yellow
    }
    Write-Host "Abre una terminal nueva para usar 'dt'."
}

function Uninstall-DragonTui {
    $removed = 0
    foreach ($file in @($appExe, $shortExe)) {
        $path = Join-Path $binDir $file
        if (Test-Path -LiteralPath $path -PathType Leaf) {
            Remove-Item -LiteralPath $path -Force
            $removed++
            Write-Host "Eliminado: $path"
        }
    }

    if (Remove-FromUserPath $binDir) {
        Write-Host "Quitado del PATH de usuario."
    }

    foreach ($dir in @($binDir, $appDir)) {
        if ((Test-Path -LiteralPath $dir -PathType Container) -and
            @(Get-ChildItem -LiteralPath $dir -Force).Count -eq 0) {
            Remove-Item -LiteralPath $dir -Force
            Write-Host "Directorio vacio eliminado: $dir"
        }
    }

    if ($removed -eq 0) {
        Write-Host "No habia nada instalado en $binDir."
    } else {
        Write-Host "Desinstalacion completada. Abre una terminal nueva para que se refleje el cambio."
    }
}

try {
    if ($Uninstall) {
        Uninstall-DragonTui
    } else {
        Install-DragonTui
    }
    exit 0
} catch {
    Write-Host "Error: $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}
