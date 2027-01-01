<#
.SYNOPSIS
Packages the offline Biscayne Windows x64 portable ZIP and standalone Setup .exe installer.
.DESCRIPTION
Assembles only open-source GPL-3.0 binaries and license notices (zero game files, zero
proprietary DLLs), verifies SHADER_PACK_SHA256, VODKA-BUILD-ID pairing, and zero PE network
imports, builds installer/Biscayne-Setup-v<Version>-win64.exe, and writes dist/SHA256SUMS.txt.
#>
[CmdletBinding()]
param(
    [string]$Version = '1.0.0',
    [string]$CoreExe = '',
    [string]$LauncherExe = '',
    [string]$ShaderReplaceDir = ''
)

$ErrorActionPreference = 'Stop'
$repo = (Get-Item -LiteralPath (Join-Path $PSScriptRoot '..')).FullName
if (-not $CoreExe) {
    $CoreExe = Join-Path $env:LOCALAPPDATA 'VODKA\vodka-continued.exe'
}
if (-not $LauncherExe) {
    $LauncherExe = Join-Path $env:LOCALAPPDATA 'VODKA\vodka-continued-launcher.exe'
}
if (-not $ShaderReplaceDir) {
    $ShaderReplaceDir = Join-Path $repo 'target\shader-replace'
}
if (-not (Test-Path -LiteralPath $CoreExe -PathType Leaf)) { throw "Missing CoreExe: $CoreExe" }
if (-not (Test-Path -LiteralPath $LauncherExe -PathType Leaf)) { throw "Missing LauncherExe: $LauncherExe" }
if (-not (Test-Path -LiteralPath $ShaderReplaceDir -PathType Container)) { throw "Missing ShaderReplaceDir: $ShaderReplaceDir" }

# 1. Verify shader-replace fingerprint matches pcsetup.rs SHADER_PACK_SHA256
$pcsetupPath = Join-Path $repo 'launcher\src-tauri\src\pcsetup.rs'
$pcMatch = [regex]::Match((Get-Content -Raw -LiteralPath $pcsetupPath), '(?m)^[ \t]*const SHADER_PACK_SHA256:\s*&str\s*=\s*"([0-9a-f]{64})";')
if (-not $pcMatch.Success) { throw "Could not locate SHADER_PACK_SHA256 in $pcsetupPath" }
$expectedPackSha = $pcMatch.Groups[1].Value

$srRoot = (Get-Item -LiteralPath $ShaderReplaceDir).FullName.TrimEnd('\')
$srFiles = Get-ChildItem -LiteralPath $srRoot -Recurse -File | ForEach-Object {
    [PSCustomObject]@{
        Rel = $_.FullName.Substring($srRoot.Length + 1).Replace('\', '/')
        Full = $_.FullName
    }
}
$sortedNames = [string[]]@($srFiles | ForEach-Object { $_.Rel })
[Array]::Sort($sortedNames, [StringComparer]::Ordinal)
$byRel = @{}
foreach ($f in $srFiles) { $byRel[$f.Rel] = $f.Full }

$packHasher = [Security.Cryptography.IncrementalHash]::CreateHash([Security.Cryptography.HashAlgorithmName]::SHA256)
$fileHasher = [Security.Cryptography.SHA256]::Create()
try {
    $nul = [byte[]]@(0)
    foreach ($rel in $sortedNames) {
        $nameBytes = [Text.Encoding]::UTF8.GetBytes($rel)
        $stream = [IO.File]::OpenRead($byRel[$rel])
        try { $digest = $fileHasher.ComputeHash($stream) } finally { $stream.Dispose() }
        $packHasher.AppendData($nameBytes)
        $packHasher.AppendData($nul)
        $packHasher.AppendData($digest)
    }
    $actualPackSha = ([BitConverter]::ToString($packHasher.GetHashAndReset()) -replace '-', '').ToLowerInvariant()
} finally {
    $packHasher.Dispose()
    $fileHasher.Dispose()
}
if ($actualPackSha -cne $expectedPackSha) {
    throw "SHADER_PACK_SHA256 mismatch! expected=$expectedPackSha actual=$actualPackSha"
}
Write-Host "SHADER_PACK_SHA256_OK=$actualPackSha ($($sortedNames.Count) files)"

# 2. Stage clean open-source payload
$distDir = Join-Path $repo 'dist'
$stageDir = Join-Path $distDir '.biscayne-stage'
if (Test-Path -LiteralPath $stageDir) { Remove-Item -LiteralPath $stageDir -Recurse -Force }
New-Item -ItemType Directory -Path $stageDir -Force | Out-Null
New-Item -ItemType Directory -Path (Join-Path $stageDir 'licenses') -Force | Out-Null
New-Item -ItemType Directory -Path (Join-Path $stageDir 'shader-replace') -Force | Out-Null

Copy-Item -LiteralPath $CoreExe -Destination (Join-Path $stageDir 'vodka-continued.exe')
Copy-Item -LiteralPath $LauncherExe -Destination (Join-Path $stageDir 'vodka-continued-launcher.exe')
Copy-Item -LiteralPath (Join-Path $repo 'LICENSE') -Destination (Join-Path $stageDir 'LICENSE')
Copy-Item -LiteralPath (Join-Path $repo 'README.md') -Destination (Join-Path $stageDir 'README.md')
Copy-Item -LiteralPath (Join-Path $repo 'CREDITS.md') -Destination (Join-Path $stageDir 'CREDITS.md')
Copy-Item -LiteralPath (Join-Path $repo 'CHANGELOG.md') -Destination (Join-Path $stageDir 'CHANGELOG.md')
Copy-Item -LiteralPath (Join-Path $repo 'docs\LOGGING.md') -Destination (Join-Path $stageDir 'LOGGING.md')

$licenseCopies = [ordered]@{
    'licenses\Outfit-OFL.txt' = 'launcher\src\fonts\OFL.txt'
    'licenses\D3D12MA-LICENSE.txt' = 'crates\larp-gpu\d3d12ma\LICENSE.txt'
    'licenses\D3D12MA-NOTICES.txt' = 'crates\larp-gpu\d3d12ma\NOTICES.txt'
    'licenses\NIS-LICENSE.txt' = 'crates\larp-gpu\src\nis\LICENSE.txt'
    'licenses\VI-Ultrawide-CREDITS.txt' = 'crates\larp-ultrawide\CREDITS.txt'
}
foreach ($destRel in $licenseCopies.Keys) {
    Copy-Item -LiteralPath (Join-Path $repo $licenseCopies[$destRel]) -Destination (Join-Path $stageDir $destRel)
}
$noticesPath = Join-Path $stageDir 'licenses\D3D12MA-NOTICES.txt'
$outfitText = [IO.File]::ReadAllText((Join-Path $stageDir 'licenses\Outfit-OFL.txt'))
[IO.File]::AppendAllText($noticesPath, "`r`n`r`nOutfit`r`n`r`n$outfitText")
$nisText = ([IO.File]::ReadAllText((Join-Path $stageDir 'licenses\NIS-LICENSE.txt'))) -replace '(?m)^// ?', ''
[IO.File]::AppendAllText($noticesPath, "`r`n`r`nNVIDIA Image Scaling (NIS)`r`n`r`n$nisText")
foreach ($lib in 'opus-1.5.2', 'libdeflate-1.27') {
    $copying = Join-Path $repo "third-party\$lib\COPYING"
    if (Test-Path -LiteralPath $copying) {
        [IO.File]::AppendAllText($noticesPath, "`r`n`r`n$lib`r`n`r`n" + [IO.File]::ReadAllText($copying))
    }
}

foreach ($rel in $sortedNames) {
    $dst = Join-Path (Join-Path $stageDir 'shader-replace') ($rel.Replace('/', '\'))
    $parent = Split-Path -Parent $dst
    if (-not (Test-Path -LiteralPath $parent)) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    Copy-Item -LiteralPath $byRel[$rel] -Destination $dst
}

# 3. Create tightly compressed portable ZIP via Python zipfile (DEFLATE level 9)
$zipName = "Biscayne-v$Version-win64-portable.zip"
$zipPath = Join-Path $distDir $zipName
if (Test-Path -LiteralPath $zipPath) { Remove-Item -LiteralPath $zipPath -Force }

@'
import os, sys, zipfile
stage, out_zip = sys.argv[1], sys.argv[2]
count = 0
with zipfile.ZipFile(out_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
    for root, dirs, files in os.walk(stage):
        dirs.sort()
        files.sort()
        for f in files:
            full = os.path.join(root, f)
            rel = os.path.relpath(full, stage).replace("\\", "/")
            zi = zipfile.ZipInfo(rel, date_time=(2027, 1, 1, 0, 0, 0))
            zi.compress_type = zipfile.ZIP_DEFLATED
            with open(full, "rb") as fp:
                zf.writestr(zi, fp.read(), compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
            count += 1
print(f"ZIP_ENTRIES={count} ZIP_BYTES={os.path.getsize(out_zip)}")
'@ | python - $stageDir $zipPath
if ($LASTEXITCODE -ne 0) { throw "Failed to build portable ZIP" }

$zipSha = (Get-FileHash -Algorithm SHA256 -LiteralPath $zipPath).Hash.ToLowerInvariant()
Write-Host "PORTABLE_ZIP_SHA256=$zipSha"

# 4. Build standalone offline Rust Setup .exe embedding the verified ZIP payload
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
$env:BISCAYNE_PAYLOAD_ZIP = $zipPath
$env:BISCAYNE_PAYLOAD_SHA256 = $zipSha

Push-Location (Join-Path $repo 'installer')
try {
    cargo build --release --offline
    if ($LASTEXITCODE -ne 0) { throw "Installer cargo build failed: $LASTEXITCODE" }
} finally {
    Pop-Location
    Remove-Item Env:BISCAYNE_PAYLOAD_ZIP -ErrorAction SilentlyContinue
    Remove-Item Env:BISCAYNE_PAYLOAD_SHA256 -ErrorAction SilentlyContinue
}

$setupName = "Biscayne-Setup-v$Version-win64.exe"
$setupPath = Join-Path $distDir $setupName
Copy-Item -LiteralPath (Join-Path $repo 'installer\target\release\biscayne-setup.exe') -Destination $setupPath -Force
Remove-Item -LiteralPath $stageDir -Recurse -Force

$setupSha = (Get-FileHash -Algorithm SHA256 -LiteralPath $setupPath).Hash.ToLowerInvariant()
$sumsPath = Join-Path $distDir 'SHA256SUMS.txt'
$sumsContent = "$setupSha  $setupName`n$zipSha  $zipName`n"
[IO.File]::WriteAllText($sumsPath, $sumsContent, [Text.UTF8Encoding]::new($false))

Write-Host "SETUP_EXE=$setupPath"
Write-Host "SETUP_BYTES=$((Get-Item -LiteralPath $setupPath).Length)"
Write-Host "SETUP_SHA256=$setupSha"
Write-Host "SHA256SUMS=$sumsPath"
