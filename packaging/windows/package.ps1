<#
.SYNOPSIS
  Packages a release build of App Manager for Windows into dist/:
    app-manager-<version>-windows-x64.zip   portable: unzip and run
    app-manager-<version>-x64.msi           installer for the current user
    SHA256SUMS

.DESCRIPTION
  Run `cargo build --release --locked -p app-manager` first. The MSI needs
  WiX 5 and two of its extensions:
    dotnet tool install --global wix --version 5.0.2
    wix extension add -g WixToolset.UI.wixext/5.0.2
    wix extension add -g WixToolset.Util.wixext/5.0.2

.EXAMPLE
  ./packaging/windows/package.ps1
#>
[CmdletBinding()]
param(
    [string] $Version,
    [string] $Exe = 'target/release/app-manager.exe',
    [string] $OutDir = 'dist',
    # Which packages to build.
    [ValidateSet('zip', 'msi')]
    [string[]] $Formats = @('zip', 'msi')
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot/../..").Path
Set-Location $root

if (-not (Test-Path $Exe)) { throw "$Exe not found; run cargo build --release --locked -p app-manager first" }
if (-not $Version) {
    $meta = cargo metadata --no-deps --format-version 1 --locked | ConvertFrom-Json
    $Version = ($meta.packages | Where-Object name -eq 'app-manager').version
}
# An MSI version has three numbers: 0.4.0-rc.1 -> 0.4.0
$numeric = $Version -replace '[-+].*$', ''
Write-Host "Packaging App Manager $Version"

$out = New-Item -ItemType Directory -Force $OutDir
Get-ChildItem $out | Remove-Item -Recurse -Force
$stage = Join-Path $root 'target/package'
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }

# --- ZIP ---------------------------------------------------------------------
if ('zip' -in $Formats) {
    $zipDir = New-Item -ItemType Directory -Force "$stage/zip"
    Copy-Item $Exe, LICENSE, README.md $zipDir
    $zip = Join-Path $out "app-manager-$Version-windows-x64.zip"
    Compress-Archive -Path "$zipDir/*" -DestinationPath $zip -CompressionLevel Optimal
    Write-Host "  $zip"
}

# --- MSI ---------------------------------------------------------------------
if ('msi' -in $Formats) {
    if (-not (Get-Command wix -ErrorAction SilentlyContinue)) { throw 'wix not found; see the description in package.ps1' }
    $msi = Join-Path $out "app-manager-$Version-x64.msi"
    wix build packaging/windows/app-manager.wxs -arch x64 -pdbtype none -o $msi `
        -intermediatefolder "$stage/wix" `
        -ext WixToolset.UI.wixext/5.0.2 -ext WixToolset.Util.wixext/5.0.2 `
        -d "Version=$numeric" -d "DisplayVersion=$Version" `
        -d "SourceExe=$((Resolve-Path $Exe).Path)" -d "RepoRoot=$root"
    if ($LASTEXITCODE) { throw "wix failed with exit code $LASTEXITCODE" }
    Write-Host "  $msi"
}

# --- Checksums ---------------------------------------------------------------
$sums = Get-ChildItem $out -File | Sort-Object Name | ForEach-Object {
    "$((Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower())  $($_.Name)"
}
[System.IO.File]::WriteAllText((Join-Path $out 'SHA256SUMS'), ($sums -join "`n") + "`n")
Get-Content (Join-Path $out 'SHA256SUMS')
