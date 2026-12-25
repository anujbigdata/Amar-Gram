#Requires -Version 5.1
<#
.SYNOPSIS
Builds the per-machine Windows x64 MSI installer for Amar Gram and its SHA-256 checksum.

.DESCRIPTION
Reads the workspace version from Cargo.toml, builds amar-gram.exe (x86_64-pc-windows-msvc
with the static C runtime when a Microsoft linker is available, otherwise
x86_64-pc-windows-gnullvm), stages it with LICENSE, a rendered README.txt, LICENSE.rtf and
amar-gram.ico, and compiles packaging/installer/AmarGram.wxs with the WiX Toolset into
Amar-Gram-v<version>-windows-x64-setup.msi in dist/.

The MSI installs per-machine to %ProgramFiles%\AmarGram with a Start Menu shortcut.
App data is unaffected: Amar Gram keeps its profile in %APPDATA%\AmarGram, and uninstalling
the MSI does not delete that profile.

Requires the WiX CLI (`winget install --id WiXToolset.WiXCLI -e`), Windows PowerShell 5.1+.

.PARAMETER Version
Release version without a leading "v". Must match the version in Cargo.toml.

.PARAMETER OutputDirectory
Directory for the MSI and checksum. Defaults to dist/ in the repository root.

.PARAMETER Target
Rust target triple. Defaults to x86_64-pc-windows-msvc when link.exe is on PATH,
otherwise x86_64-pc-windows-gnullvm (same selection as scripts/package-portable.ps1).

.PARAMETER SkipBuild
Package an existing target/<Target>/release/amar-gram.exe without rebuilding it.

.EXAMPLE
.\packaging\installer\build-installer.ps1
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

$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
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

$wixExe = $null
$wixCmd = Get-Command wix -ErrorAction SilentlyContinue
if ($wixCmd) {
    $wixExe = $wixCmd.Source
}
else {
    # The winget MSI installs under Program Files without necessarily updating this
    # session's PATH; fall back to the newest installed WiX Toolset there.
    $candidate = Get-ChildItem 'C:\Program Files\WiX Toolset*\bin\wix.exe' -ErrorAction SilentlyContinue |
        Sort-Object FullName -Descending | Select-Object -First 1
    if ($candidate) {
        $wixExe = $candidate.FullName
    }
}
if (-not $wixExe) {
    throw 'wix was not found on PATH or under Program Files. Install it with: winget install --id WiXToolset.WiXCLI -e'
}
# WiX v7 requires EULA acceptance per invocation (see https://wixtoolset.org/osmf/);
# the Open Source Maintenance Fee only applies to revenue-generating use over US$10k/year.
$wixAcceptEula = '-acceptEula', 'wix7'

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

$msiName = "Amar-Gram-v$Version-windows-x64-setup.msi"
$msiPath = Join-Path $outputDirFull $msiName
$checksumPath = "$msiPath.sha256"

$stagingRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("amar-gram-installer-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $stagingRoot -Force | Out-Null

try {
    Copy-Item -LiteralPath $exeSource -Destination (Join-Path $stagingRoot 'amar-gram.exe')
    Copy-Item -LiteralPath (Join-Path $repoRoot 'LICENSE') -Destination (Join-Path $stagingRoot 'LICENSE')
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'amar-gram.ico') -Destination (Join-Path $stagingRoot 'amar-gram.ico')

    $readmeTemplate = Get-Content -Raw -LiteralPath (Join-Path $repoRoot 'packaging\README.txt')
    $readmeText = $readmeTemplate.Replace('@VERSION@', $Version)
    $readmeText = ($readmeText -replace "`r`n", "`n") -replace "`n", "`r`n"
    [System.IO.File]::WriteAllText(
        (Join-Path $stagingRoot 'README.txt'),
        $readmeText,
        (New-Object System.Text.UTF8Encoding($false))
    )

    # WiX license pages need RTF; render the MIT license text as a simple RTF document.
    $licenseText = [System.IO.File]::ReadAllText((Join-Path $repoRoot 'LICENSE')) -replace "`r`n", "`n"
    $rtfBody = ($licenseText.Trim() -split "`n" | ForEach-Object {
        $escaped = $_ -replace '\\', '\\' -replace '\{', '\{' -replace '\}', '\}'
        "$escaped\par`n"
    }) -join ''
    $rtf = "{\rtf1\ansi\deff0`n{\fonttbl{\f0\fnil\fcharset0 Arial;}}`n\f0\fs20`n$rtfBody}"
    [System.IO.File]::WriteAllText((Join-Path $stagingRoot 'LICENSE.rtf'), $rtf, (New-Object System.Text.ASCIIEncoding))

    # The install-dir wizard lives in the UI extension; fetch it once if missing.
    $extensions = (& $wixExe @wixAcceptEula extension list 2>$null | Out-String)
    if ($extensions -notmatch 'WixToolset\.UI\.wixext') {
        Write-Host 'Adding WiX UI extension (one-time download)...'
        & $wixExe @wixAcceptEula extension add WixToolset.UI.wixext
        if ($LASTEXITCODE -ne 0) {
            throw "wix extension add failed with exit code $LASTEXITCODE"
        }
    }

    $stagedWxsPath = Join-Path $stagingRoot 'AmarGram.wxs'
    $wxsTemplate = [System.IO.File]::ReadAllText((Join-Path $PSScriptRoot 'AmarGram.wxs'))
    $wxsText = $wxsTemplate.Replace('__VERSION__', $Version).Replace('__STAGEDDIR__', $stagingRoot)
    [System.IO.File]::WriteAllText($stagedWxsPath, $wxsText, (New-Object System.Text.UTF8Encoding($false)))

    if (Test-Path -LiteralPath $msiPath) {
        Remove-Item -LiteralPath $msiPath -Force
    }
    if (Test-Path -LiteralPath $checksumPath) {
        Remove-Item -LiteralPath $checksumPath -Force
    }

    Write-Host "Building $msiName with WiX..."
    & $wixExe @wixAcceptEula build -arch x64 -ext WixToolset.UI.wixext -out $msiPath $stagedWxsPath
    if ($LASTEXITCODE -ne 0) {
        throw "wix build failed with exit code $LASTEXITCODE"
    }

    $hash = (Get-FileHash -LiteralPath $msiPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $checksumText = "$hash  $msiName`n"
    [System.IO.File]::WriteAllText($checksumPath, $checksumText, (New-Object System.Text.UTF8Encoding($false)))

    $msiSize = (Get-Item -LiteralPath $msiPath).Length
    Write-Host ''
    Write-Host "MSI installer: $msiPath ($msiSize bytes)"
    Write-Host "SHA-256 file:  $checksumPath"
    Write-Host "SHA-256:       $hash"
}
finally {
    if (Test-Path -LiteralPath $stagingRoot) {
        Remove-Item -LiteralPath $stagingRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}
