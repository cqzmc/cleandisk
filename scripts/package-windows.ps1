param(
    [string]$OutputDirectory,
    [string]$Tag
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$project = Split-Path -Parent $PSScriptRoot
$previousRustFlags = $env:CARGO_ENCODED_RUSTFLAGS
Push-Location $project
try {
    $packageVersion = (Get-Content -Raw -LiteralPath 'package.json' | ConvertFrom-Json).version
    $appVersion = (Get-Content -Raw -LiteralPath 'src-tauri/tauri.conf.json' | ConvertFrom-Json).version
    $workspace = Get-Content -Raw -LiteralPath 'Cargo.toml'
    $cargoVersion = [regex]::Match($workspace, '(?m)^version = "([^"]+)"').Groups[1].Value
    if ($packageVersion -ne $appVersion -or $cargoVersion -ne $appVersion -or
        ($Tag -and $Tag -ne "v$appVersion")) {
        throw "Package versions and release tag must all agree with v$appVersion."
    }
    if ((rustc -vV | Select-String '^host:\s+x86_64-pc-windows-msvc$').Count -ne 1) {
        throw 'The Windows x64 release requires the x86_64-pc-windows-msvc host toolchain.'
    }
    if (!$OutputDirectory) { $OutputDirectory = "target/distribution/v$appVersion" }
    $destination = [IO.Path]::GetFullPath($OutputDirectory, $project)

    $cargoDir = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $sysroot = (rustc --print sysroot).Trim()
    $prefixes = [ordered]@{}
    $prefixes[$project] = '/cleandisk'
    $prefixes[$cargoDir] = '/cargo'
    $prefixes[$sysroot] = '/rust'
    if ($env:USERPROFILE) { $prefixes[$env:USERPROFILE] = '/user' }
    $separator = [string][char]0x1f
    $flags = if ($previousRustFlags) { $previousRustFlags -split $separator }
        elseif ($env:RUSTFLAGS) { $env:RUSTFLAGS -split '\s+' }
    $flags = @($flags | Where-Object { $_ })
    foreach ($prefix in $prefixes.GetEnumerator()) {
        foreach ($pathForm in @($prefix.Key, $prefix.Key.Replace('\', '/')) | Select-Object -Unique) {
            $flags += "--remap-path-prefix=$pathForm=$($prefix.Value)"
        }
    }
    $env:CARGO_ENCODED_RUSTFLAGS = $flags -join $separator

    cargo build --locked --release -p cleandisk-cli
    node scripts/collect-notices.cjs
    node node_modules/@tauri-apps/cli/tauri.js build --ci --config src-tauri/tauri.release.conf.json -- --locked

    foreach ($binary in @('target/release/cleandisk.exe', 'target/release/cleandisk-gui.exe')) {
        $bytes = [IO.File]::ReadAllBytes((Join-Path $project $binary))
        $strings = @(
            [Text.Encoding]::Latin1.GetString($bytes)
            [Text.Encoding]::Unicode.GetString($bytes)
            [Text.Encoding]::Unicode.GetString($bytes, 1, $bytes.Length - 1)
        )
        foreach ($prefix in $prefixes.Keys) {
            foreach ($text in $strings) {
                if ($text.Contains($prefix, [StringComparison]::OrdinalIgnoreCase) -or
                    $text.Contains($prefix.Replace('\', '/'), [StringComparison]::OrdinalIgnoreCase)) {
                    throw "Build path remapping failed in $binary."
                }
            }
        }
    }

    $installerName = "CleanDisk_$($appVersion)_x64-setup.exe"
    $installer = Join-Path $project "target/release/bundle/nsis/$installerName"
    if (!(Test-Path -LiteralPath $installer -PathType Leaf)) {
        throw "Expected Windows x64 installer is missing: $installer"
    }

    $null = New-Item -ItemType Directory -Path $destination -Force
    # Release assets keep version-independent names so that the README download
    # links (releases/latest/download/...) always resolve to the newest build.
    $installerOut = Join-Path $destination 'CleanDisk-windows-x64-setup.exe'
    Copy-Item -LiteralPath $installer -Destination $installerOut -Force

    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $portableName = 'CleanDisk-windows-x64-portable.zip'
    $portableOut = Join-Path $destination $portableName
    $temporaryArchive = Join-Path $destination "$portableName.$([Guid]::NewGuid()).tmp"
    $archive = [IO.Compression.ZipFile]::Open($temporaryArchive, [IO.Compression.ZipArchiveMode]::Create)
    try {
        $entries = [ordered]@{
            'CleanDisk.exe' = 'target/release/cleandisk-gui.exe'
            'cleandisk-cli.exe' = 'target/release/cleandisk.exe'
            'THIRD_PARTY_NOTICES.txt' = 'target/release/THIRD_PARTY_NOTICES.txt'
        }
        foreach ($file in @('LICENSE', 'README.md', 'README.en.md', 'SECURITY.md',
                'CONTRIBUTING.md', 'CODE_OF_CONDUCT.md', 'docs/PRIVACY.md',
                'docs/assets/cleandisk-release.webp', 'docs/assets/cleandisk-logo.png',
                'docs/assets/cleandisk-logo-dark.png',
                'docs/assets/cleandisk-hero-en.png')) {
            $entries[$file] = $file
        }
        foreach ($entry in $entries.GetEnumerator()) {
            $null = [IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                $archive, (Join-Path $project $entry.Value), $entry.Key,
                [IO.Compression.CompressionLevel]::Optimal)
        }
        $null = $archive.CreateEntry('portable.flag')
    }
    finally {
        $archive.Dispose()
    }
    Move-Item -LiteralPath $temporaryArchive -Destination $portableOut -Force

    Get-FileHash -LiteralPath $installerOut, $portableOut -Algorithm SHA256 |
        ForEach-Object { "$($_.Hash.ToLowerInvariant())  $(Split-Path $_.Path -Leaf)" } |
        Set-Content -LiteralPath (Join-Path $destination 'SHA256SUMS.txt') -Encoding ascii
    Write-Output "Release artifacts: $destination"
}
finally {
    $env:CARGO_ENCODED_RUSTFLAGS = $previousRustFlags
    Pop-Location
}
