param(
    [string]$Version = $(if ($env:SNAPDB_VERSION) { $env:SNAPDB_VERSION } else { "latest" }),
    [string]$InstallDir = $(if ($env:SNAPDB_INSTALL_DIR) { $env:SNAPDB_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "snapdb\bin" }),
    [string]$Repo = $(if ($env:SNAPDB_REPO) { $env:SNAPDB_REPO } else { "flexs2n/SnapDB" }),
    [string]$DownloadBase = $(if ($env:SNAPDB_DOWNLOAD_BASE) { $env:SNAPDB_DOWNLOAD_BASE } else { "" }),
    [switch]$NoPathUpdate
)

$ErrorActionPreference = "Stop"

try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch {
}

$arch = $env:PROCESSOR_ARCHITECTURE
if ($arch -ne "AMD64" -and $arch -ne "ARM64") {
    throw "Unsupported Windows architecture: $arch"
}
$target = "x86_64-pc-windows-msvc"

if ($Version -eq "latest") {
    if ($DownloadBase) {
        throw "Version must be specified when using DownloadBase"
    }
    $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -Headers @{ "User-Agent" = "snapdb-installer" }
    $tag = $release.tag_name
    if (-not $tag) {
        throw "Could not resolve latest release tag for $Repo"
    }
} elseif ($Version.StartsWith("v")) {
    $tag = $Version
} else {
    $tag = "v$Version"
}

$archive = "snapdb-$tag-$target.zip"
$baseUrl = if ($DownloadBase) { $DownloadBase.TrimEnd("/") } else { "https://github.com/$Repo/releases/download/$tag" }

$tempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("snapdb-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tempDir | Out-Null

try {
    $archivePath = Join-Path $tempDir $archive
    $sumsPath = Join-Path $tempDir "SHA256SUMS.txt"

    Write-Host "Downloading $archive..."
    Invoke-WebRequest -Uri "$baseUrl/$archive" -OutFile $archivePath -UseBasicParsing
    Invoke-WebRequest -Uri "$baseUrl/SHA256SUMS.txt" -OutFile $sumsPath -UseBasicParsing

    $expected = $null
    foreach ($line in Get-Content $sumsPath) {
        if ($line -match "^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$") {
            if ($Matches[2] -eq $archive) {
                $expected = $Matches[1].ToLowerInvariant()
                break
            }
        }
    }

    if (-not $expected) {
        throw "Checksum entry for $archive not found in SHA256SUMS.txt"
    }

    $actual = (Get-FileHash -Path $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($expected -ne $actual) {
        throw "SHA-256 mismatch for $archive`n  expected: $expected`n  actual:   $actual"
    }

    $extractDir = Join-Path $tempDir "extracted"
    Expand-Archive -Path $archivePath -DestinationPath $extractDir -Force

    $binSrc = Get-ChildItem -Path $extractDir -Filter "snapdb.exe" -Recurse | Select-Object -First 1
    if (-not $binSrc) {
        throw "Expected snapdb.exe not found inside $archive"
    }

    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    $destBin = Join-Path $InstallDir "snapdb.exe"
    Copy-Item -Path $binSrc.FullName -Destination $destBin -Force

    if (-not $NoPathUpdate) {
        $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
        $entries = @()
        if ($userPath) {
            $entries = $userPath -split ";" | Where-Object { $_ -ne "" }
        }
        $alreadyPresent = $false
        foreach ($entry in $entries) {
            if ($entry.TrimEnd("\").Equals($InstallDir.TrimEnd("\"), [System.StringComparison]::OrdinalIgnoreCase)) {
                $alreadyPresent = $true
                break
            }
        }
        if (-not $alreadyPresent) {
            $newPath = if ($userPath) { "$userPath;$InstallDir" } else { $InstallDir }
            [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
            Write-Host "Added $InstallDir to your user PATH (restart your terminal to pick it up)."
        }
    }

    Write-Host "Installed snapdb $tag to $destBin"
} finally {
    if (Test-Path $tempDir) {
        Remove-Item -Recurse -Force $tempDir
    }
}
