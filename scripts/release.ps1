#Requires -Version 5.1
<#
.SYNOPSIS
Builds the release cratel.exe and packages it as a zip.

.DESCRIPTION
Runs `cargo build --release --locked`, then zips cratel.exe and LICENSE into
<target dir>\dist\cratel-v<version>-windows-x64.zip, where the version comes
from Cargo.toml. The release workflow runs the same script, so a local zip and
a published one are built the same way.

.PARAMETER Tag
Optional release tag (e.g. v0.2.0). When given, it must equal "v" plus the
Cargo.toml version, so a release can't ship an exe that reports another version.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File scripts\release.ps1
#>
param(
    [string]$Tag
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

# The version from the [package] section of Cargo.toml.
$inPackage = $false
$version = $null
foreach ($line in Get-Content (Join-Path $root 'Cargo.toml')) {
    if ($line -match '^\s*\[(.+)\]\s*$') {
        $inPackage = ($Matches[1] -eq 'package')
    }
    elseif ($inPackage -and $line -match '^\s*version\s*=\s*"([^"]+)"') {
        $version = $Matches[1]
        break
    }
}
if (-not $version) { throw 'No version found in the [package] section of Cargo.toml.' }

if ($Tag -and $Tag -ne "v$version") {
    throw "Tag '$Tag' does not match the Cargo.toml version $version (expected 'v$version')."
}

Push-Location $root
try {
    cargo build --release --locked
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed (exit code $LASTEXITCODE)." }
}
finally {
    Pop-Location
}

# Cargo honours CARGO_TARGET_DIR, so the script does too.
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
$exe = Join-Path $targetDir 'release\cratel.exe'
if (-not (Test-Path $exe)) { throw "Built exe not found: $exe" }

$name = "cratel-v$version-windows-x64"
$dist = Join-Path $targetDir 'dist'
$stage = Join-Path $dist $name
$zip = Join-Path $dist "$name.zip"

# Start clean, so a rerun replaces the previous zip.
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
if (Test-Path $zip) { Remove-Item -Force $zip }
New-Item -ItemType Directory -Force $stage | Out-Null

Copy-Item $exe, (Join-Path $root 'LICENSE') $stage
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip
Remove-Item -Recurse -Force $stage

Write-Host "Release zip: $zip" -ForegroundColor Green
