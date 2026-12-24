#Requires -Version 5.1
<#
.SYNOPSIS
Builds the Windows x64 portable zip for Amar Gram and its SHA-256 checksum.

.DESCRIPTION
Reads the workspace version from Cargo.toml, builds the amar-gram executable for
x86_64-pc-windows-msvc with the Microsoft C runtime linked statically, and stages
the executable, portable README, and license inside a versioned top-level folder.
The zip and a sha256sum-compatible checksum file are written to dist/ by default.

.PARAMETER Version
Release version without a leading "v". Must match the version in Cargo.toml.

.PARAMETER OutputDirectory
Directory for the zip and checksum. Defaults to dist/ in the repository root.

.PARAMETER SkipBuild
Package an existing target/x86_64-pc-windows-msvc/release/amar-gram.exe without
rebuilding it. The executable should have been built with -C target-feature=+crt-static.

.EXAMPLE
.\scripts\package-portable.ps1
#>
[CmdletBinding()]
param(
    [string]$Version,
    [string]$OutputDirectory,
    [string]$Target,
    [switch]$SkipBuild
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
$cargoTomlPath = Join-Path $repoRoot 'Cargo.toml'
$cargoToml = Get-Content -Raw -LiteralPath $cargoTomlPath
if ($cargoToml -notmatch '(?ms)^\[workspace\.package\]\s*.*?^version\s*=\s*"([^"]+)"') {
    throw "Could not read the workspace version from $cargoTomlPath"
}
$workspaceVersion = $Matches[1]

if ([string]::IsNullOrWhiteSpace($Version)) {
    $Version = $workspaceVersion
}
$Version = $Version.Trim()
if ($Version.StartsWith('v')) {
    throw "Pass the version without a leading 'v' (expected '$workspaceVersion', got '$Version')."
}
if ($Version -ne $workspaceVersion) {
    throw "Version '$Version' does not match Cargo.toml workspace version '$workspaceVersion'."
}

if ([string]::IsNullOrWhiteSpace($Target)) {
    if (Get-Command link.exe -ErrorAction SilentlyContinue) {
        $Target = 'x86_64-pc-windows-msvc'
    }
    else {
        $Target = 'x86_64-pc-windows-gnullvm'
    }
}
$bundleName = "Amar-Gram-v$Version-windows-x64"
$zipName = "$bundleName-portable.zip"
$exeSource = Join-Path $repoRoot "target\$Target\release\amar-gram.exe"

if (-not $SkipBuild) {
    $cargo = Get-Command cargo -ErrorAction SilentlyContinue
    if (-not $cargo) {
        throw 'cargo was not found on PATH. Install Rust from https://rustup.rs and try again.'
    }

    $previousRustFlags = $env:RUSTFLAGS
    Push-Location $repoRoot
    try {
        if ($Target -like '*-msvc') {
            $staticCrtFlag = '-C target-feature=+crt-static'
            if ([string]::IsNullOrWhiteSpace($previousRustFlags)) {
                $env:RUSTFLAGS = $staticCrtFlag
            }
            else {
                $env:RUSTFLAGS = "$previousRustFlags $staticCrtFlag"
            }
        }

        Write-Host "Building amar-gram $Version for $Target..."
        & cargo build --release --locked -p amar-gram --target $Target
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build failed with exit code $LASTEXITCODE"
        }
    }
    finally {
        if ($null -eq $previousRustFlags) {
            Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
        }
        else {
            $env:RUSTFLAGS = $previousRustFlags
        }
        Pop-Location
    }
}

if (-not (Test-Path -LiteralPath $exeSource -PathType Leaf)) {
    throw "Release executable not found: $exeSource"
}

if ([string]::IsNullOrWhiteSpace($OutputDirectory)) {
    $OutputDirectory = Join-Path $repoRoot 'dist'
}
$outputDirFull = [System.IO.Path]::GetFullPath($OutputDirectory)
New-Item -ItemType Directory -Path $outputDirFull -Force | Out-Null

$stagingRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("amar-gram-package-" + [Guid]::NewGuid().ToString('N'))
$bundleDir = Join-Path $stagingRoot $bundleName
$zipPath = Join-Path $outputDirFull $zipName
$checksumPath = "$zipPath.sha256"

Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

try {
    New-Item -ItemType Directory -Path $bundleDir -Force | Out-Null
    Copy-Item -LiteralPath $exeSource -Destination (Join-Path $bundleDir 'amar-gram.exe')
    Copy-Item -LiteralPath (Join-Path $repoRoot 'LICENSE') -Destination (Join-Path $bundleDir 'LICENSE')

    $readmeTemplate = Get-Content -Raw -LiteralPath (Join-Path $repoRoot 'packaging\README.txt')
    $readmeText = $readmeTemplate.Replace('@VERSION@', $Version)
    $readmeText = ($readmeText -replace "`r`n", "`n") -replace "`n", "`r`n"
    [System.IO.File]::WriteAllText(
        (Join-Path $bundleDir 'README.txt'),
        $readmeText,
        (New-Object System.Text.UTF8Encoding($false))
    )

    if (Test-Path -LiteralPath $zipPath) {
        Remove-Item -LiteralPath $zipPath -Force
    }
    if (Test-Path -LiteralPath $checksumPath) {
        Remove-Item -LiteralPath $checksumPath -Force
    }

    $zipStream = [System.IO.File]::Open($zipPath, [System.IO.FileMode]::CreateNew)
    try {
        $archive = New-Object System.IO.Compression.ZipArchive(
            $zipStream,
            [System.IO.Compression.ZipArchiveMode]::Create,
            $false
        )
        try {
            foreach ($fileName in @('amar-gram.exe', 'README.txt', 'LICENSE')) {
                $sourcePath = Join-Path $bundleDir $fileName
                # Use forward slashes explicitly so the archive extracts correctly everywhere.
                $entryName = "$bundleName/$fileName"
                [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                    $archive,
                    $sourcePath,
                    $entryName,
                    [System.IO.Compression.CompressionLevel]::Optimal
                ) | Out-Null
            }
        }
        finally {
            $archive.Dispose()
        }
    }
    finally {
        $zipStream.Dispose()
    }

    $hash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $checksumText = "$hash  $zipName`n"
    [System.IO.File]::WriteAllText(
        $checksumPath,
        $checksumText,
        (New-Object System.Text.UTF8Encoding($false))
    )

    $zipSize = (Get-Item -LiteralPath $zipPath).Length
    Write-Host ''
    Write-Host "Portable archive: $zipPath ($zipSize bytes)"
    Write-Host "SHA-256 file:     $checksumPath"
    Write-Host "SHA-256:          $hash"
}
finally {
    if (Test-Path -LiteralPath $stagingRoot) {
        Remove-Item -LiteralPath $stagingRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}
