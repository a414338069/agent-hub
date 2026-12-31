param(
    [string]$StageDir = '',
    [string]$OutDir = (Join-Path $env:LOCALAPPDATA 'agent-hub-dist')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$stageWasAuto = $false
$stageFull = $StageDir
if ([string]::IsNullOrWhiteSpace($stageFull)) {
    $stageWasAuto = $true
    $stageFull = Join-Path ([IO.Path]::GetTempPath()) ('agent-hub-installer-stage-' + [guid]::NewGuid().ToString('N'))
}
$stageFull = [IO.Path]::GetFullPath($stageFull)
$outFull = [IO.Path]::GetFullPath($OutDir)

function Remove-OwnedTempTree {
    param([string]$Path, [string]$LeafPrefix)
    if (-not (Test-Path -LiteralPath $Path)) {
        return
    }
    $fullPath = [IO.Path]::GetFullPath($Path)
    $tempRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\') + '\'
    if (-not $fullPath.StartsWith($tempRoot, [StringComparison]::OrdinalIgnoreCase)) {
        throw "refusing to remove non-temp path: $fullPath"
    }
    if (-not (Split-Path -Leaf $fullPath).StartsWith($LeafPrefix, [StringComparison]::Ordinal)) {
        throw "refusing to remove unexpected temp path: $fullPath"
    }
    Remove-Item -LiteralPath $fullPath -Recurse -Force
}

try {
    & (Join-Path $PSScriptRoot 'package-desktop.ps1') -OutDir $stageFull
    if (-not (Test-Path -LiteralPath $stageFull -PathType Container)) {
        throw "packaging did not produce stage directory: $stageFull"
    }
    $rustcVersion = (& rustc -vV) -join "`n"
    if ($LASTEXITCODE -ne 0) {
        throw "rustc -vV failed with exit code $LASTEXITCODE"
    }
    $requiresWebView2LoaderDll = ($rustcVersion -match '(?m)^host:\s+\S+-gnu\s*$')

    $resolvedStage = (Resolve-Path -LiteralPath $stageFull).Path
    $requiredPayload = @(
        'agent-hub-desktop.exe'
        'agent-hub.exe'
        'skills\hub-architect\SKILL.md'
        'skills\hub-tech-lead\SKILL.md'
        'dsh-hub-bridge\package.json'
        'dsh-hub-bridge\cordis.patch.yml'
        'dsh-hub-bridge\index.js'
        'dsh-hub-bridge\client.js'
        'dsh-hub-bridge\README.md'
        'dsh-hub-bridge\lib\bridge.js'
        'pi-hub-bridge\package.json'
        'pi-hub-bridge\README.md'
        'pi-hub-bridge\index.js'
        'pi-hub-bridge\worker.mjs'
        'pi-hub-bridge\lib\config.js'
        'pi-hub-bridge\lib\http.js'
        'pi-hub-bridge\lib\messages.js'
        'pi-hub-bridge\lib\rpc-client.js'
        'pi-hub-bridge\lib\sse.js'
        'pi-hub-bridge\lib\usage.js'
        'codex-hub-bridge\package.json'
        'codex-hub-bridge\README.md'
        'codex-hub-bridge\worker.mjs'
        'codex-hub-bridge\lib\codex-runner.js'
        'codex-hub-bridge\lib\config.js'
        'codex-hub-bridge\lib\http.js'
        'codex-hub-bridge\lib\messages.js'
        'codex-hub-bridge\lib\sse.js'
        'codex-hub-bridge\lib\usage.js'
        'claude-hub-bridge\package.json'
        'claude-hub-bridge\README.md'
        'claude-hub-bridge\worker.mjs'
        'claude-hub-bridge\lib\claude-runner.js'
        'claude-hub-bridge\lib\config.js'
        'claude-hub-bridge\lib\http.js'
        'claude-hub-bridge\lib\messages.js'
        'claude-hub-bridge\lib\sse.js'
        'claude-hub-bridge\lib\usage.js'
    )
    if ($requiresWebView2LoaderDll) {
        $requiredPayload += 'WebView2Loader.dll'
    }
    foreach ($relative in $requiredPayload) {
        $required = Join-Path $resolvedStage $relative
        if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
            throw "installer payload is missing required file: $required"
        }
    }
    foreach ($excluded in @('test', 'test-kit')) {
        $excludedPath = Join-Path $resolvedStage "dsh-hub-bridge\$excluded"
        if (Test-Path -LiteralPath $excludedPath) {
            throw "stage contains excluded bridge directory: $excludedPath"
        }
        $piExcludedPath = Join-Path $resolvedStage "pi-hub-bridge\$excluded"
        if (Test-Path -LiteralPath $piExcludedPath) {
            throw "stage contains excluded Pi bridge directory: $piExcludedPath"
        }
        $codexExcludedPath = Join-Path $resolvedStage "codex-hub-bridge\$excluded"
        if (Test-Path -LiteralPath $codexExcludedPath) {
            throw "stage contains excluded Codex bridge directory: $codexExcludedPath"
        }
        $claudeExcludedPath = Join-Path $resolvedStage "claude-hub-bridge\$excluded"
        if (Test-Path -LiteralPath $claudeExcludedPath) {
            throw "stage contains excluded Claude bridge directory: $claudeExcludedPath"
        }
    }
    $issPath = Join-Path $PSScriptRoot 'agent-hub.iss'
    $iconPath = Join-Path $repo 'assets\agent-hub.ico'
    foreach ($asset in @($issPath, $iconPath)) {
        if (-not (Test-Path -LiteralPath $asset -PathType Leaf)) {
            throw "missing installer asset: $asset"
        }
    }

    New-Item -ItemType Directory -Force -Path $outFull | Out-Null
    $resolvedOut = (Resolve-Path -LiteralPath $outFull).Path

    $iscc = $null
    $isccCommand = Get-Command -Name 'ISCC.exe' -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($null -ne $isccCommand) {
        $iscc = [string]$isccCommand.Source
    }
    if ([string]::IsNullOrWhiteSpace($iscc)) {
        $candidates = @()
        $programFilesX86 = [Environment]::GetEnvironmentVariable('ProgramFiles(x86)')
        if (-not [string]::IsNullOrWhiteSpace($programFilesX86)) {
            $candidates += Join-Path $programFilesX86 'Inno Setup 6\ISCC.exe'
        }
        $programFiles = [Environment]::GetEnvironmentVariable('ProgramFiles')
        if (-not [string]::IsNullOrWhiteSpace($programFiles)) {
            $candidates += Join-Path $programFiles 'Inno Setup 6\ISCC.exe'
        }
        $candidates += Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'
        foreach ($candidate in $candidates) {
            if (Test-Path -LiteralPath $candidate -PathType Leaf) {
                $iscc = $candidate
                break
            }
        }
    }

    if (-not [string]::IsNullOrWhiteSpace($iscc)) {
        Write-Output "ISCC=$iscc"
        $compileArgs = @(
            "/O$resolvedOut"
            "/DStageDir=$resolvedStage"
        )
        $chineseIsl = Join-Path (Split-Path -Parent $iscc) 'Languages\ChineseSimplified.isl'
        if (Test-Path -LiteralPath $chineseIsl -PathType Leaf) {
            $compileArgs += "/DChineseIsl=$chineseIsl"
        }
        $compileArgs += $issPath
        & $iscc @compileArgs
        if ($LASTEXITCODE -ne 0) {
            throw "ISCC failed with exit code $LASTEXITCODE"
        }
        $setupPath = Join-Path $resolvedOut 'AgentHub-Setup-win-x64.exe'
        if (-not (Test-Path -LiteralPath $setupPath -PathType Leaf)) {
            throw "ISCC succeeded but did not produce $setupPath"
        }
        $setupItem = Get-Item -LiteralPath $setupPath
        $setupHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $setupPath).Hash
        Write-Output "INSTALLER_PATH=$setupPath"
        Write-Output "INSTALLER_BYTES=$($setupItem.Length)"
        Write-Output "INSTALLER_SHA256=$setupHash"
    }
    else {
        Write-Warning '未找到 Inno Setup 6 的 ISCC.exe，本次未生成 AgentHub-Setup-win-x64.exe。'
        Write-Output '请先执行：winget install JRSoftware.InnoSetup'
        Write-Output '安装 Inno Setup 后重跑本脚本即可编译安装包；本次自动生成便携 ZIP 作为回退。'

        $portableTemp = Join-Path ([IO.Path]::GetTempPath()) ('agent-hub-portable-' + [guid]::NewGuid().ToString('N'))
        try {
            $portableRoot = Join-Path $portableTemp 'agent-hub'
            New-Item -ItemType Directory -Force -Path $portableRoot | Out-Null
            foreach ($item in Get-ChildItem -LiteralPath $resolvedStage -Force) {
                Copy-Item -LiteralPath $item.FullName -Destination $portableRoot -Recurse -Force
            }
            $portableFiles = @(Get-ChildItem -LiteralPath $portableRoot -Recurse -File | Sort-Object FullName)
            $checksumLines = foreach ($file in $portableFiles) {
                $relative = $file.FullName.Substring($portableRoot.Length + 1).Replace('\', '/')
                $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $file.FullName).Hash
                "$hash  $relative"
            }
            Set-Content -LiteralPath (Join-Path $portableRoot 'SHA256SUMS.txt') -Value $checksumLines -Encoding ASCII

            $zipPath = Join-Path $resolvedOut 'AgentHub-portable-win-x64.zip'
            $tempZip = Join-Path $portableTemp 'AgentHub-portable-win-x64.zip'
            Add-Type -AssemblyName System.IO.Compression.FileSystem
            [System.IO.Compression.ZipFile]::CreateFromDirectory(
                $portableRoot,
                $tempZip,
                [System.IO.Compression.CompressionLevel]::Optimal,
                $true
            )
            Copy-Item -LiteralPath $tempZip -Destination $zipPath -Force

            $zipItem = Get-Item -LiteralPath $zipPath
            $zipHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $zipPath).Hash
            $sidecar = Join-Path $resolvedOut 'AgentHub-portable-win-x64.zip.sha256'
            Set-Content -LiteralPath $sidecar -Value "$zipHash  AgentHub-portable-win-x64.zip" -Encoding ASCII
            Write-Output "PORTABLE_ZIP=$zipPath"
            Write-Output "PORTABLE_BYTES=$($zipItem.Length)"
            Write-Output "PORTABLE_SHA256=$zipHash"
            Write-Output "PORTABLE_SHA256_FILE=$sidecar"
            Write-Output "PORTABLE_PAYLOAD_FILES=$($portableFiles.Count + 1)"
        }
        finally {
            Remove-OwnedTempTree -Path $portableTemp -LeafPrefix 'agent-hub-portable-'
        }
    }
}
finally {
    if ($stageWasAuto) {
        Remove-OwnedTempTree -Path $stageFull -LeafPrefix 'agent-hub-installer-stage-'
    }
}
