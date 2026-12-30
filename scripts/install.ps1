#Requires -Version 5.1
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

# Canonical AutoHouse GitHub repository ( override anytime via `$env:AH_GITHUB_REPO` ).
$DefaultGitHubRepo = "youba-eba/auto-house"
$GitHubRepo = if ($env:AH_GITHUB_REPO -and $env:AH_GITHUB_REPO.Trim()) {
    $env:AH_GITHUB_REPO.Trim()
} else {
    $DefaultGitHubRepo
}

if (-not $GitHubRepo -or $GitHubRepo -match "__GITHUB_REPO__") {
    throw "AutoHouse GitHub repository slot is not configured yet. Set `$DefaultGitHubRepo in scripts/install.ps1 ( or set `$env:AH_GITHUB_REPO = '<owner>/<repo>' ) after creating the GitHub repository."
}

# Detect true native OS architecture even when inbox Windows PowerShell 5.1 runs under x64 emulation on Windows 11 ARM64
$RegArch = try {
    (Get-ItemProperty -Path "HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment" -Name PROCESSOR_ARCHITECTURE -ErrorAction SilentlyContinue).PROCESSOR_ARCHITECTURE
} catch { $null }
$ArchRaw = if ($env:PROCESSOR_ARCHITEW6432) {
    $env:PROCESSOR_ARCHITEW6432.ToUpperInvariant()
} elseif ($RegArch) {
    "$RegArch".ToUpperInvariant()
} else {
    [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString().ToUpperInvariant()
}
$TargetTriple = switch ($ArchRaw) {
    "ARM64" { "aarch64-pc-windows-msvc" }
    default { "x86_64-pc-windows-msvc" }
}

Write-Host "[AutoHouse] Querying latest release from https://github.com/$GitHubRepo ..." -ForegroundColor Green
$ReleaseApi = "https://api.github.com/repos/$GitHubRepo/releases/latest"
$Release = Invoke-RestMethod -UseBasicParsing -Uri $ReleaseApi
$Tag = "$($Release.tag_name)".Trim()
if (-not $Tag) {
    throw "No published GitHub release tag found for $GitHubRepo."
}
$Version = $Tag.TrimStart("v")

$ArchiveName = "auto-house-v$Version-$TargetTriple.zip"
$BaseDownload = "https://github.com/$GitHubRepo/releases/download/$Tag"
$ArchiveUrl = "$BaseDownload/$ArchiveName"
$ChecksumUrl = "$BaseDownload/$ArchiveName.sha256"

$HomeRoot = Join-Path $env:USERPROFILE ".autohouse"
$BinDir = Join-Path $HomeRoot "bin"
New-Item -ItemType Directory -Force -Path $BinDir | Out-Null

$StageDir = Join-Path ([System.IO.Path]::GetTempPath()) ("ah_install_" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $StageDir | Out-Null

try {
    $ArchivePath = Join-Path $StageDir $ArchiveName
    $ChecksumPath = Join-Path $StageDir "$ArchiveName.sha256"

    Write-Host "[AutoHouse] Downloading $ArchiveName ..."
    Invoke-WebRequest -UseBasicParsing -Uri $ArchiveUrl -OutFile $ArchivePath

    Invoke-WebRequest -UseBasicParsing -Uri $ChecksumUrl -OutFile $ChecksumPath
    $ExpectedHash = ((Get-Content -LiteralPath $ChecksumPath -Raw).Trim() -split "\s+")[0].ToLowerInvariant()
    if ([string]::IsNullOrWhiteSpace($ExpectedHash) -or $ExpectedHash.Length -ne 64 -or ($ExpectedHash -notmatch "^[0-9a-f]{64}$")) {
        throw "Invalid or missing SHA-256 checksum manifest for $ArchiveName."
    }
    $ActualHash = (Get-FileHash -LiteralPath $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ActualHash -ne $ExpectedHash) {
        throw "SHA-256 checksum mismatch for $ArchiveName ( expected $ExpectedHash, got $ActualHash )."
    }

    Expand-Archive -LiteralPath $ArchivePath -DestinationPath $StageDir -Force
    $ExtractedExe = Join-Path $StageDir "ah.exe"
    if (-not (Test-Path -LiteralPath $ExtractedExe)) {
        throw "Downloaded archive did not contain ah.exe."
    }

    $DestExe = Join-Path $BinDir "ah.exe"
    if (Test-Path -LiteralPath $DestExe) {
        $PrevEap = $ErrorActionPreference
        $ErrorActionPreference = "Continue"
        try {
            & $DestExe --stop *> $null
        } catch {
        } finally {
            $ErrorActionPreference = $PrevEap
        }
    }

    $OldExe = "$DestExe.old.exe"
    $MovedOld = $false
    if (Test-Path -LiteralPath $OldExe) {
        Remove-Item -LiteralPath $OldExe -Force -ErrorAction SilentlyContinue
    }
    if (Test-Path -LiteralPath $DestExe) {
        try {
            Move-Item -LiteralPath $DestExe -Destination $OldExe -Force
            $MovedOld = $true
        } catch {
            $MovedOld = $false
        }
    }
    try {
        Copy-Item -LiteralPath $ExtractedExe -Destination $DestExe -Force
    } catch {
        if ($MovedOld -and (-not (Test-Path -LiteralPath $DestExe)) -and (Test-Path -LiteralPath $OldExe)) {
            Move-Item -LiteralPath $OldExe -Destination $DestExe -Force -ErrorAction SilentlyContinue
        }
        throw
    }
    if ($MovedOld) {
        Remove-Item -LiteralPath $OldExe -Force -ErrorAction SilentlyContinue
    }
    Unblock-File -LiteralPath $DestExe -ErrorAction SilentlyContinue

    $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $PathParts = if ($UserPath) { $UserPath -split ";" | Where-Object { $_ } } else { @() }
    if ($PathParts -notcontains $BinDir) {
        $NewUserPath = (($PathParts + $BinDir) -join ";")
        [Environment]::SetEnvironmentVariable("Path", $NewUserPath, "User")
        $env:Path = "$BinDir;$env:Path"
        Write-Host "[AutoHouse] Added $BinDir to User PATH."
    }

    $GeminiConfigDir = Join-Path $env:USERPROFILE ".gemini\config"
    if (Test-Path -LiteralPath $GeminiConfigDir) {
        & $DestExe -p antigravity | Out-Host
    }

    Write-Host "[AutoHouse] Installed ah v$Version -> $DestExe" -ForegroundColor Green
    Write-Host "  Next steps: run 'ah -l py' to activate Python support, or 'ah --purge' to uninstall completely."
} finally {
    Remove-Item -LiteralPath $StageDir -Recurse -Force -ErrorAction SilentlyContinue
}
