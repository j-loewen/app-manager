<#
.SYNOPSIS
  Packages a release build of App Manager for Windows into dist/:
    app-manager-<version>-windows-x64.zip   portable: unzip and run
    app-manager-<version>-setup.exe         Inno Setup installer
    app-manager-<version>-x64.msix          MSIX package (signed if a certificate is given)
    app-manager.cer                         public part of the signing certificate
    SHA256SUMS

.DESCRIPTION
  Run `cargo build --release --locked -p app-manager` first. Needs Inno Setup 6
  (ISCC.exe) and the Windows SDK (makeappx, makepri, signtool).
  The MSIX is signed when -CertPfx is given; the password comes from
  $env:MSIX_CERT_PASSWORD. The manifest's publisher is then the certificate's
  subject.

.EXAMPLE
  ./packaging/windows/package.ps1
  ./packaging/windows/package.ps1 -CertPfx C:\keys\app-manager.pfx
#>
[CmdletBinding()]
param(
    [string] $Version,
    [string] $Exe = 'target/release/app-manager.exe',
    [string] $OutDir = 'dist',
    [string] $CertPfx,
    # Publisher used for an unsigned MSIX; must equal the certificate subject.
    [string] $Publisher = 'CN=j-loewen',
    [string] $TimestampUrl = 'http://timestamp.digicert.com',
    # Which packages to build.
    [ValidateSet('zip', 'setup', 'msix')]
    [string[]] $Formats = @('zip', 'setup', 'msix')
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot/../..").Path
Set-Location $root

function Invoke-Tool([string] $Tool, [string[]] $Arguments) {
    $output = & $Tool @Arguments 2>&1
    if ($LASTEXITCODE -ne 0) {
        $output | Write-Host
        throw "$(Split-Path $Tool -Leaf) failed with exit code $LASTEXITCODE"
    }
}

function Find-SdkTool([string] $Name) {
    $found = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\$Name" -ErrorAction SilentlyContinue |
        Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1
    if (-not $found) { throw "$Name not found; install the Windows SDK" }
    $found.FullName
}

function Find-Iscc {
    $explicit = @($env:ISCC, (Get-Command iscc.exe -ErrorAction SilentlyContinue).Source) |
        Where-Object { $_ -and (Test-Path $_) }
    $installed = @(
        "${env:ProgramFiles(x86)}\Inno Setup *\ISCC.exe"
        "$env:ProgramFiles\Inno Setup *\ISCC.exe"
        "$env:LOCALAPPDATA\Programs\Inno Setup *\ISCC.exe"
    ) | ForEach-Object { Get-Item $_ -ErrorAction SilentlyContinue } |
        Sort-Object FullName -Descending | ForEach-Object FullName
    $found = @($explicit) + @($installed) | Select-Object -First 1
    if (-not $found) { throw 'ISCC.exe (Inno Setup) not found; install it or set $env:ISCC' }
    $found
}

if (-not (Test-Path $Exe)) { throw "$Exe not found; run cargo build --release --locked -p app-manager first" }
if (-not $Version) {
    $meta = cargo metadata --no-deps --format-version 1 --locked | ConvertFrom-Json
    $Version = ($meta.packages | Where-Object name -eq 'app-manager').version
}
# Windows wants four numbers: 0.2.0-rc.1 -> 0.2.0.0
$numeric = ($Version -replace '[-+].*$', '') + '.0'
Write-Host "Packaging App Manager $Version ($numeric)"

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

# --- Installer ---------------------------------------------------------------
if ('setup' -in $Formats) {
    Invoke-Tool (Find-Iscc) @(
        '/Q'
        "/DAppVersion=$Version"
        "/DAppVersionNumeric=$numeric"
        "/DSourceExe=$((Resolve-Path $Exe).Path)"
        "/DOutputDir=$($out.FullName)"
        'packaging/windows/app-manager.iss'
    )
    Write-Host "  $(Join-Path $out "app-manager-$Version-setup.exe")"
}

# --- MSIX --------------------------------------------------------------------
if ('msix' -in $Formats) {
    $cert = $null
    if ($CertPfx) {
        $cert = [System.Security.Cryptography.X509Certificates.X509Certificate2]::new(
            (Resolve-Path $CertPfx).Path, $env:MSIX_CERT_PASSWORD)
        $Publisher = $cert.Subject
    }
    $msixDir = New-Item -ItemType Directory -Force "$stage/msix"
    Copy-Item $Exe $msixDir
    Copy-Item packaging/windows/Assets $msixDir -Recurse
    (Get-Content packaging/windows/AppxManifest.xml -Raw).
        Replace('{VERSION}', $numeric).
        Replace('{PUBLISHER}', [System.Security.SecurityElement]::Escape($Publisher)) |
        Set-Content "$msixDir/AppxManifest.xml" -Encoding utf8NoBOM -NoNewline

    # resources.pri lets Windows pick the sized logos (taskbar, Start, Settings).
    $makepri = Find-SdkTool makepri.exe
    $priConfig = "$stage/priconfig.xml"
    Invoke-Tool $makepri @('createconfig', '/cf', $priConfig, '/dq', 'en-US', '/pv', '10.0.0', '/o')
    [xml] $xml = Get-Content $priConfig
    $packaging = $xml.SelectSingleNode('//packaging')   # no split resource packages
    if ($packaging) { [void] $packaging.ParentNode.RemoveChild($packaging) }
    $xml.Save($priConfig)
    Invoke-Tool $makepri @('new', '/pr', $msixDir.FullName, '/cf', $priConfig,
        '/mn', "$msixDir\AppxManifest.xml", '/of', "$msixDir\resources.pri", '/o')

    $msix = Join-Path $out "app-manager-$Version-x64.msix"
    Invoke-Tool (Find-SdkTool makeappx.exe) @('pack', '/o', '/h', 'SHA256', '/d', $msixDir.FullName, '/p', $msix)
    if ($cert) {
        $sign = @('sign', '/fd', 'SHA256', '/f', (Resolve-Path $CertPfx).Path, '/p', $env:MSIX_CERT_PASSWORD)
        if ($TimestampUrl) { $sign += @('/tr', $TimestampUrl, '/td', 'SHA256') }
        Invoke-Tool (Find-SdkTool signtool.exe) ($sign + $msix)
        [System.IO.File]::WriteAllBytes((Join-Path $out 'app-manager.cer'),
            $cert.Export([System.Security.Cryptography.X509Certificates.X509ContentType]::Cert))
        Write-Host "  $msix (signed by $Publisher)"
    } else {
        Write-Warning "MSIX is unsigned (no -CertPfx); Windows installs it only after signing"
        Write-Host "  $msix"
    }
}

# --- Checksums ---------------------------------------------------------------
$sums = Get-ChildItem $out -File | Sort-Object Name | ForEach-Object {
    "$((Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower())  $($_.Name)"
}
[System.IO.File]::WriteAllText((Join-Path $out 'SHA256SUMS'), ($sums -join "`n") + "`n")
Get-Content (Join-Path $out 'SHA256SUMS')
