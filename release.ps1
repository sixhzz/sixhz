# Checks, builds and packs a release of sixhz for Windows x64:
#
#   powershell -ExecutionPolicy Bypass -File release.ps1
#
# Writes dist\sixhz-<version>-windows-x64.zip and its SHA-256. Stops at the first error.
# Needs Rust, the Visual Studio C++ tools and Node. Uses only what is already downloaded.

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3
$root = $PSScriptRoot
Set-Location $root

function Invoke-Native([string]$what, [scriptblock]$run) {
    Write-Host "== $what" -ForegroundColor Cyan
    & $run
    if ($LASTEXITCODE -ne 0) { throw "$what failed (exit code $LASTEXITCODE)" }
}

$target = $env:CARGO_TARGET_DIR
if (-not $target) { $target = Join-Path $root 'target' }
$cargoHome = $env:CARGO_HOME
if (-not $cargoHome) { $cargoHome = Join-Path $env:USERPROFILE '.cargo' }
$rustupHome = $env:RUSTUP_HOME
if (-not $rustupHome) { $rustupHome = Join-Path $env:USERPROFILE '.rustup' }

Invoke-Native 'format' { cargo fmt --check }
Invoke-Native 'clippy' { cargo clippy --offline --locked --all-targets -- -D warnings }
Invoke-Native 'tests' { cargo test --offline --locked }
Invoke-Native 'third-party notices' { node tools/notices.mjs --check }

# Build paths name the user's folder; in the executable they become neutral names. These flags
# replace those of .cargo/config.toml, so the static C runtime is asked for again. The encoded
# form keeps paths with spaces whole.
$flags = @('-C', 'target-feature=+crt-static')
$remaps = [ordered]@{ $cargoHome = '/cargo'; $rustupHome = '/rustup'; $root = '/sixhz'; $target = '/target' }
foreach ($from in $remaps.Keys) {
    $flags += "--remap-path-prefix=$([IO.Path]::GetFullPath($from))=$($remaps[$from])"
}
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
# The checks that LAME makes of itself, in C, would name the folder too.
$env:CFLAGS_x86_64_pc_windows_msvc = '/DNDEBUG'
try {
    Invoke-Native 'release build' { cargo build --release --offline --locked }
} finally {
    Remove-Item Env:CARGO_ENCODED_RUSTFLAGS, Env:CFLAGS_x86_64_pc_windows_msvc
}
$exe = Join-Path $target 'release\sixhz.exe'

Write-Host '== imports' -ForegroundColor Cyan
$imports = @(node tools/imports.mjs $exe)
if ($LASTEXITCODE -ne 0) { throw 'reading the imports failed' }
$imports | ForEach-Object { Write-Host "   $_" }
# None of these comes with a clean Windows.
$missing = $imports | Where-Object { $_ -match '^(vcruntime|msvcp|concrt|ucrtbased|api-ms-win-crt-)' }
if ($missing) { throw "the executable needs the Visual C++ runtime: $($missing -join ', ')" }

Write-Host '== user name' -ForegroundColor Cyan
$bytes = [IO.File]::ReadAllBytes($exe)
$text = [Text.Encoding]::GetEncoding(28591).GetString($bytes)
$wide = [Text.Encoding]::Unicode.GetString($bytes, 0, $bytes.Length - ($bytes.Length % 2))
$wideOdd = [Text.Encoding]::Unicode.GetString($bytes, 1, ($bytes.Length - 1) - (($bytes.Length - 1) % 2))
$names = @($env:USERNAME, (Split-Path $env:USERPROFILE -Leaf)) | Where-Object { $_ } | Select-Object -Unique
foreach ($name in $names) {
    # As a folder in a path: a name can also be part of an author's name in the notices.
    $pattern = '[\\/]' + [regex]::Escape($name) + '[\\/]'
    $hits = 0
    foreach ($haystack in @($text, $wide, $wideOdd)) {
        $hits += [regex]::Matches($haystack, $pattern, 'IgnoreCase').Count
    }
    if ($hits -gt 0) { throw "the executable names the user $hits times" }
}
Write-Host '   not found'

$version = (cargo metadata --no-deps --offline --format-version 1 | ConvertFrom-Json).packages[0].version
if ($LASTEXITCODE -ne 0) { throw 'reading the version failed' }
$name = "sixhz-$version-windows-x64"
$dist = Join-Path $root 'dist'
$stage = Join-Path $dist $name
$zip = Join-Path $dist "$name.zip"
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
if (Test-Path $zip) { Remove-Item -Force $zip }
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item $exe, 'README.md', 'CHANGELOG.md', 'LICENSE', 'THIRD-PARTY-NOTICES.txt' $stage
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip
Remove-Item -Recurse -Force $stage
$hash = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLowerInvariant()
[IO.File]::WriteAllText("$zip.sha256", "$hash  $name.zip`n")

$info = (Get-Item $exe).VersionInfo
Write-Host ''
Write-Host "sixhz $version" -ForegroundColor Green
Write-Host ("   executable  {0:N0} bytes ({1}, {2})" -f (Get-Item $exe).Length, $info.FileDescription, $info.Language)
Write-Host ("   {0}  {1:N0} bytes" -f "$name.zip", (Get-Item $zip).Length)
Write-Host "   SHA-256  $hash"
