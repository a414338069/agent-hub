param(
    [string]$OutDir = (Join-Path $env:LOCALAPPDATA 'Programs\agent-hub')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
Push-Location -LiteralPath $repo
try {
    $iconResource = Join-Path $repo 'assets\agent-hub.ico'
    if (-not (Test-Path -LiteralPath $iconResource -PathType Leaf)) {
        throw "missing icon resource: $iconResource"
    }

    & cargo build --release --bin agent-hub
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release --bin agent-hub failed with exit code $LASTEXITCODE"
    }

    & cargo build --release --features desktop --bin agent-hub-desktop
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release --features desktop --bin agent-hub-desktop failed with exit code $LASTEXITCODE"
    }

    $metadataText = & cargo metadata --format-version 1 --no-deps
    if ($LASTEXITCODE -ne 0) {
        throw "cargo metadata failed with exit code $LASTEXITCODE"
    }
    $metadata = ($metadataText -join "`n") | ConvertFrom-Json
    $profileDir = Join-Path ([string]$metadata.target_directory) 'release'

    $rustcVersion = (& rustc -vV) -join "`n"
    if ($LASTEXITCODE -ne 0) {
        throw "rustc -vV failed with exit code $LASTEXITCODE"
    }
    $requiresWebView2LoaderDll = ($rustcVersion -match '(?m)^host:\s+\S+-gnu\s*$')

    # The explicit payload manifest keeps test/ and test-kit/ out of the
    # distributable green directory and makes every copied byte hashed below.
    $payload = @(
        [pscustomobject]@{ RelativePath = 'agent-hub-desktop.exe'; Source = (Join-Path $profileDir 'agent-hub-desktop.exe') }
        [pscustomobject]@{ RelativePath = 'agent-hub.exe'; Source = (Join-Path $profileDir 'agent-hub.exe') }
        [pscustomobject]@{ RelativePath = 'skills\hub-architect\SKILL.md'; Source = (Join-Path $repo 'skills\hub-architect\SKILL.md') }
        [pscustomobject]@{ RelativePath = 'skills\hub-tech-lead\SKILL.md'; Source = (Join-Path $repo 'skills\hub-tech-lead\SKILL.md') }
    )
    $webView2LoaderSource = Join-Path $profileDir 'WebView2Loader.dll'
    if ($requiresWebView2LoaderDll -or (Test-Path -LiteralPath $webView2LoaderSource -PathType Leaf)) {
        $payload += [pscustomobject]@{ RelativePath = 'WebView2Loader.dll'; Source = $webView2LoaderSource }
    }
    $bridgeRoot = Join-Path $repo 'dsh-hub-bridge'
    foreach ($relative in @('package.json', 'cordis.patch.yml', 'index.js', 'client.js', 'README.md')) {
        $payload += [pscustomobject]@{
            RelativePath = Join-Path 'dsh-hub-bridge' $relative
            Source = Join-Path $bridgeRoot $relative
        }
    }
    $bridgeLib = Join-Path $bridgeRoot 'lib'
    foreach ($file in Get-ChildItem -LiteralPath $bridgeLib -File -Filter '*.js' | Sort-Object Name) {
        $payload += [pscustomobject]@{
            RelativePath = Join-Path 'dsh-hub-bridge\lib' $file.Name
            Source = $file.FullName
        }
    }
    $piBridgeRoot = Join-Path $repo 'pi-hub-bridge'
    foreach ($relative in @('package.json', 'README.md', 'index.js', 'worker.mjs')) {
        $payload += [pscustomobject]@{
            RelativePath = Join-Path 'pi-hub-bridge' $relative
            Source = Join-Path $piBridgeRoot $relative
        }
    }
    $piBridgeLib = Join-Path $piBridgeRoot 'lib'
    foreach ($file in Get-ChildItem -LiteralPath $piBridgeLib -File -Filter '*.js' | Sort-Object Name) {
        $payload += [pscustomobject]@{
            RelativePath = Join-Path 'pi-hub-bridge\lib' $file.Name
            Source = $file.FullName
        }
    }
    $codexBridgeRoot = Join-Path $repo 'codex-hub-bridge'
    foreach ($relative in @('package.json', 'README.md', 'worker.mjs')) {
        $payload += [pscustomobject]@{
            RelativePath = Join-Path 'codex-hub-bridge' $relative
            Source = Join-Path $codexBridgeRoot $relative
        }
    }
    $codexBridgeLib = Join-Path $codexBridgeRoot 'lib'
    foreach ($file in Get-ChildItem -LiteralPath $codexBridgeLib -File -Filter '*.js' | Sort-Object Name) {
        $payload += [pscustomobject]@{
            RelativePath = Join-Path 'codex-hub-bridge\lib' $file.Name
            Source = $file.FullName
        }
    }
    $claudeBridgeRoot = Join-Path $repo 'claude-hub-bridge'
    foreach ($relative in @('package.json', 'README.md', 'worker.mjs')) {
        $payload += [pscustomobject]@{
            RelativePath = Join-Path 'claude-hub-bridge' $relative
            Source = Join-Path $claudeBridgeRoot $relative
        }
    }
    $claudeBridgeLib = Join-Path $claudeBridgeRoot 'lib'
    foreach ($file in Get-ChildItem -LiteralPath $claudeBridgeLib -File -Filter '*.js' | Sort-Object Name) {
        $payload += [pscustomobject]@{
            RelativePath = Join-Path 'claude-hub-bridge\lib' $file.Name
            Source = $file.FullName
        }
    }

    foreach ($entry in $payload) {
        if (-not (Test-Path -LiteralPath $entry.Source -PathType Leaf)) {
            throw "missing packaged payload: $($entry.Source)"
        }
    }

    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
    $resolvedOutDir = (Resolve-Path -LiteralPath $OutDir).Path
    foreach ($excluded in @('test', 'test-kit')) {
        $excludedPath = Join-Path $resolvedOutDir "dsh-hub-bridge\$excluded"
        if (Test-Path -LiteralPath $excludedPath) {
            throw "refusing to package into $resolvedOutDir because excluded payload exists at $excludedPath"
        }
        $piExcludedPath = Join-Path $resolvedOutDir "pi-hub-bridge\$excluded"
        if (Test-Path -LiteralPath $piExcludedPath) {
            throw "refusing to package into $resolvedOutDir because excluded payload exists at $piExcludedPath"
        }
        $codexExcludedPath = Join-Path $resolvedOutDir "codex-hub-bridge\$excluded"
        if (Test-Path -LiteralPath $codexExcludedPath) {
            throw "refusing to package into $resolvedOutDir because excluded payload exists at $codexExcludedPath"
        }
        $claudeExcludedPath = Join-Path $resolvedOutDir "claude-hub-bridge\$excluded"
        if (Test-Path -LiteralPath $claudeExcludedPath) {
            throw "refusing to package into $resolvedOutDir because excluded payload exists at $claudeExcludedPath"
        }
    }
    foreach ($entry in $payload) {
        $target = Join-Path $resolvedOutDir $entry.RelativePath
        $parent = Split-Path -Parent $target
        if (-not (Test-Path -LiteralPath $parent -PathType Container)) {
            New-Item -ItemType Directory -Force -Path $parent | Out-Null
        }
        Copy-Item -LiteralPath $entry.Source -Destination $target -Force
    }

    $desktopExe = Join-Path $resolvedOutDir 'agent-hub-desktop.exe'
    $aclOutput = @(& icacls.exe $desktopExe 2>&1)
    if ($LASTEXITCODE -ne 0) {
        throw "icacls failed for $desktopExe (exit code $LASTEXITCODE): $($aclOutput -join ' ')"
    }
    if (($aclOutput -join "`n") -match 'Low Mandatory Level') {
        Write-Warning (
            "警告：$desktopExe 带有 Low Mandatory Level 完整性标签。" +
            "在低完整性目录运行桌面端时，Windows UIPI 可能拦截对 Explorer 的托盘注册，导致系统托盘图标不出现。" +
            "请将程序放到正常 Medium 完整性目录（如 %LOCALAPPDATA%\Programs\agent-hub）后重新运行。"
        )
    }

    $files = foreach ($entry in $payload) {
        $target = Join-Path $resolvedOutDir $entry.RelativePath
        $item = Get-Item -LiteralPath $target
        [pscustomobject]@{
            RelativePath = $entry.RelativePath
            Bytes = $item.Length
            SHA256 = (Get-FileHash -Algorithm SHA256 -LiteralPath $target).Hash
        }
    }

    Write-Output "Packaged into $resolvedOutDir"
    $files | Format-Table RelativePath, Bytes, SHA256 -AutoSize | Out-String | Write-Output
}
finally {
    Pop-Location
}
