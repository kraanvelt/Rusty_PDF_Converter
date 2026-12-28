[CmdletBinding()]
param(
    [switch]$Offline,
    [switch]$WithRaw,
    [string]$RawDirectory = "$PSScriptRoot\resources\images",
    [switch]$WithLibreOffice,
    [string]$LibreOfficePath = "$env:ProgramFiles\LibreOffice"
)
$ErrorActionPreference = 'Stop'
Push-Location $PSScriptRoot
$oldRustFlags = $env:CARGO_ENCODED_RUSTFLAGS
$oldCFlags = $env:CFLAGS_x86_64_pc_windows_msvc
try {
    # Keep account, project and registry paths out of Rust and native release strings.
    $flags = @('-C','target-feature=+crt-static',"--remap-path-prefix=$PSScriptRoot=/project")
    if ($env:CARGO_HOME) { $flags += "--remap-path-prefix=$env:CARGO_HOME=/cargo" }
    if ($env:USERPROFILE) { $flags += "--remap-path-prefix=$env:USERPROFILE=/build" }
    $env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]31
    $env:CFLAGS_x86_64_pc_windows_msvc = '/DNDEBUG'
    $cargoArgs = @('build','--release','--locked','--target-dir','target')
    if ($Offline) { $cargoArgs += '--offline' }
    & cargo @cargoArgs
    if ($LASTEXITCODE) { throw 'Build failed' }

    $exe = Get-Item -LiteralPath 'target\release\rusty-pdf-converter.exe'
    $name = 'Rusty PDF Converter'
    $version = $exe.VersionInfo.ProductVersion
    if ($exe.VersionInfo.ProductName -ne $name -or $version -notmatch '^\d+\.\d+\.\d+$') {
        throw 'Missing or unexpected Windows application metadata'
    }
    $suffix = if ($WithRaw) { '-raw' } else { '' }
    if ($WithLibreOffice) { $suffix += '-libreoffice' }
    $dist = Join-Path $PSScriptRoot 'dist'
    $archive = Join-Path $dist "RustyPDFConverter-$version-windows-x64$suffix.zip"
    $package = Join-Path $dist $name
    $stage = Join-Path $PSScriptRoot ("target\package-" + [guid]::NewGuid().ToString('N'))
    $folder = Join-Path $stage $name
    New-Item -ItemType Directory -Path $dist,$folder -Force | Out-Null
    Copy-Item -LiteralPath $exe.FullName -Destination (Join-Path $folder "$name.exe")
    Copy-Item -LiteralPath 'resources\THIRD-PARTY-NOTICES.txt','usage.txt','LICENSE' -Destination $folder
    Copy-Item -LiteralPath 'docs\Windows.md' -Destination (Join-Path $folder 'README.txt')
    Copy-Item -LiteralPath 'LOEMIND.md' -Destination (Join-Path $folder 'LOEMIND.txt')
    if ($WithRaw) {
        $images = Join-Path $folder 'resources\images'
        New-Item -ItemType Directory -Path $images -Force | Out-Null
        foreach ($file in 'raw_r.dll','THIRD-PARTY.txt','LICENSE.LibRaw.txt','LICENSE.rawpy.txt') {
            Copy-Item -LiteralPath (Join-Path $RawDirectory $file) -Destination $images
        }
        foreach ($file in 'msvcp140.dll','vcomp140.dll','vcruntime140.dll','vcruntime140_1.dll') {
            $source = Join-Path $RawDirectory $file
            if (Test-Path -LiteralPath $source -PathType Leaf) {
                Copy-Item -LiteralPath $source -Destination $images
            }
        }
        $pins = Get-Content -LiteralPath 'resources\images\TRUSTED_SHA256.txt'
        foreach ($dll in Get-ChildItem -LiteralPath $images -Filter '*.dll' -File) {
            $hash = (Get-FileHash -LiteralPath $dll.FullName -Algorithm SHA256).Hash
            if ($pins -notcontains "$hash  $($dll.Name)") {
                throw "Unrecognised RAW component $($dll.Name). Verify its source and update TRUSTED_SHA256.txt before rebuilding."
            }
        }
    }
    if ($WithLibreOffice) {
        if (!(Test-Path -LiteralPath (Join-Path $LibreOfficePath 'program\soffice.com'))) {
            throw 'LibreOffice installation not found'
        }
        Copy-Item -LiteralPath $LibreOfficePath -Destination (Join-Path $folder 'LibreOffice') -Recurse
    }
    # Always zip a fresh tree so previous settings, documents and optional libraries stay out.
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $tempZip = "$stage.zip"
    [IO.Compression.ZipFile]::CreateFromDirectory($stage,$tempZip,[IO.Compression.CompressionLevel]::Optimal,$false)
    Copy-Item -LiteralPath $tempZip -Destination $archive -Force
    [IO.File]::Delete($tempZip)
    foreach ($item in Get-ChildItem -LiteralPath $folder -Recurse -File) {
        $dest = Join-Path $package $item.FullName.Substring($folder.Length+1)
        New-Item -ItemType Directory -Force -Path (Split-Path $dest -Parent) | Out-Null
        Copy-Item -LiteralPath $item.FullName -Destination $dest -Force
    }
    $full = (Resolve-Path -LiteralPath $stage).Path
    if ($full -eq $stage -and (Split-Path $full -Parent) -eq (Join-Path $PSScriptRoot 'target') -and
        (Split-Path $full -Leaf) -match '^package-[a-f0-9]{32}$') {
        Remove-Item -LiteralPath $full -Recurse -Force
    }
    Get-Item -LiteralPath $archive | Select-Object FullName,Length
    Get-FileHash -Algorithm SHA256 -LiteralPath $archive | Select-Object -ExpandProperty Hash
} finally {
    $env:CARGO_ENCODED_RUSTFLAGS = $oldRustFlags
    $env:CFLAGS_x86_64_pc_windows_msvc = $oldCFlags
    Pop-Location
}
