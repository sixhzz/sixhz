# Builds sixhz for Android, arm64-v8a, without Gradle:
#
#   powershell -ExecutionPolicy Bypass -File android\build.ps1
#
# Writes dist\sixhz-<version>-android-arm64.apk, signed with the release key. Stops at the first
# error. Needs Rust with the aarch64-linux-android target, Node, and in %USERPROFILE%\android-tools:
# the JDK 17 (jdk), the SDK (sdk, with build-tools 35.0.0, platforms\android-35 and the NDK
# 27.2.12479018), and the key sixhz.keystore with its password in sixhz-keystore.txt. Every update
# must be signed with that same key, or Android refuses to install it over the app.
#
# Uses only what is already downloaded. CARGO_TARGET_DIR is followed, as by cargo.

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3
$here = $PSScriptRoot
$root = Split-Path $here

# Goes up by one with every APK given to anyone: Android installs only a higher one over another.
$versionCode = 11
$minSdk = 26
$targetSdk = 35

$tools = Join-Path $env:USERPROFILE 'android-tools'
$sdk = Join-Path $tools 'sdk'
$buildTools = Join-Path $sdk 'build-tools\35.0.0'
$androidJar = Join-Path $sdk "platforms\android-$targetSdk\android.jar"
$ndk = Join-Path $sdk 'ndk\27.2.12479018\toolchains\llvm\prebuilt\windows-x86_64\bin'
$jdk = Join-Path $tools 'jdk'
$keystore = Join-Path $tools 'sixhz.keystore'
$password = Join-Path $tools 'sixhz-keystore.txt'
foreach ($needed in @($buildTools, $androidJar, $ndk, (Join-Path $jdk 'bin\javac.exe'), $keystore, $password)) {
    if (-not (Test-Path $needed)) { throw "not found: $needed" }
}
# d8 and apksigner run on this JDK.
$env:JAVA_HOME = $jdk
$env:Path = "$(Join-Path $jdk 'bin');$env:Path"

function Invoke-Native([string]$what, [scriptblock]$run) {
    Write-Host "== $what" -ForegroundColor Cyan
    & $run
    if ($LASTEXITCODE -ne 0) { throw "$what failed (exit code $LASTEXITCODE)" }
}

$manifest = Join-Path $here 'Cargo.toml'
$version = (cargo metadata --no-deps --offline --format-version 1 --manifest-path $manifest | ConvertFrom-Json).packages[0].version
if ($LASTEXITCODE -ne 0) { throw 'reading the version failed' }

# The app shows them, so they go in before the Rust part is built.
Invoke-Native 'third-party notices' { node (Join-Path $root 'tools\notices.mjs') --android }

$target = $env:CARGO_TARGET_DIR
if (-not $target) { $target = Join-Path $here 'target' }
$cargoHome = $env:CARGO_HOME
if (-not $cargoHome) { $cargoHome = Join-Path $env:USERPROFILE '.cargo' }
$rustupHome = $env:RUSTUP_HOME
if (-not $rustupHome) { $rustupHome = Join-Path $env:USERPROFILE '.rustup' }
$env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = Join-Path $ndk "aarch64-linux-android$minSdk-clang.cmd"
$env:CC_aarch64_linux_android = $env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER
$env:AR_aarch64_linux_android = Join-Path $ndk 'llvm-ar.exe'
# Pages of 16 KB, which phones from Android 15 may have; and neutral names for the build paths,
# which would otherwise name the user's folder inside the library.
$flags = @('-C', 'link-arg=-Wl,-z,max-page-size=16384')
$remaps = [ordered]@{ $cargoHome = '/cargo'; $rustupHome = '/rustup'; $root = '/sixhz'; $target = '/target' }
foreach ($from in $remaps.Keys) {
    $flags += "--remap-path-prefix=$([IO.Path]::GetFullPath($from))=$($remaps[$from])"
}
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
# Without the checks that LAME makes of itself, which would end the app.
$env:CFLAGS_aarch64_linux_android = '-DNDEBUG'
try {
    Invoke-Native 'rust' { cargo build --release --offline --locked --target aarch64-linux-android --manifest-path $manifest }
} finally {
    Remove-Item Env:CARGO_ENCODED_RUSTFLAGS, Env:CFLAGS_aarch64_linux_android
}
$library = Join-Path $target 'aarch64-linux-android\release\libsixhz.so'

Write-Host '== user name' -ForegroundColor Cyan
$text = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($library))
foreach ($name in (@($env:USERNAME, (Split-Path $env:USERPROFILE -Leaf)) | Where-Object { $_ } | Select-Object -Unique)) {
    $pattern = '[\\/]' + [regex]::Escape($name) + '[\\/]'
    if ([regex]::IsMatch($text, $pattern, 'IgnoreCase')) { throw "the library names the user $name" }
}
Write-Host '   not found'

$build = Join-Path $here 'build'
if (Test-Path $build) { Remove-Item -Recurse -Force $build }
New-Item -ItemType Directory -Force (Join-Path $build 'gen'), (Join-Path $build 'classes'), (Join-Path $build 'dex') | Out-Null
$aapt2 = Join-Path $buildTools 'aapt2.exe'
$resources = Join-Path $build 'resources.zip'
$base = Join-Path $build 'base.apk'
Invoke-Native 'resources' { & $aapt2 compile --dir (Join-Path $here 'res') -o $resources }
Invoke-Native 'manifest' {
    & $aapt2 link -o $base -I $androidJar --manifest (Join-Path $here 'AndroidManifest.xml') `
        --java (Join-Path $build 'gen') --min-sdk-version $minSdk --target-sdk-version $targetSdk `
        --version-code $versionCode --version-name $version $resources
}

$sources = @(Get-ChildItem (Join-Path $here 'java'), (Join-Path $build 'gen') -Recurse -Filter *.java | ForEach-Object FullName)
Invoke-Native 'java' {
    javac --release 11 -Xlint:all -Xlint:-options -Werror -encoding UTF-8 -classpath $androidJar -d (Join-Path $build 'classes') @sources
}
$classes = @(Get-ChildItem (Join-Path $build 'classes') -Recurse -Filter *.class | ForEach-Object FullName)
Invoke-Native 'dex' {
    & (Join-Path $buildTools 'd8.bat') --release --min-api $minSdk --lib $androidJar --output (Join-Path $build 'dex') @classes
}

Write-Host '== package' -ForegroundColor Cyan
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
$unsigned = Join-Path $build 'unsigned.apk'
Copy-Item $base $unsigned
$zip = [IO.Compression.ZipFile]::Open($unsigned, [IO.Compression.ZipArchiveMode]::Update)
try {
    # Compressed: the manifest asks Android to unpack the library when installing, so the APK
    # downloads smaller.
    $best = [IO.Compression.CompressionLevel]::Optimal
    [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, (Join-Path $build 'dex\classes.dex'), 'classes.dex', $best)
    [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $library, 'lib/arm64-v8a/libsixhz.so', $best)
} finally {
    $zip.Dispose()
}
$aligned = Join-Path $build 'aligned.apk'
Invoke-Native 'align' { & (Join-Path $buildTools 'zipalign.exe') -p -f 4 $unsigned $aligned }

$dist = Join-Path $root 'dist'
New-Item -ItemType Directory -Force $dist | Out-Null
$apk = Join-Path $dist "sixhz-$version-android-arm64.apk"
$apksigner = Join-Path $buildTools 'apksigner.bat'
# The password is read from its file, so it never shows on a command line.
Invoke-Native 'sign' {
    & $apksigner sign --ks $keystore --ks-key-alias sixhz --ks-pass "file:$password" --out $apk $aligned
}
Invoke-Native 'verify' { & $apksigner verify $apk }
Remove-Item "$apk.idsig" -ErrorAction SilentlyContinue

Write-Host ''
Write-Host "sixhz $version for Android" -ForegroundColor Green
Write-Host ("   library  {0:N0} bytes" -f (Get-Item $library).Length)
Write-Host ("   {0}  {1:N0} bytes" -f (Split-Path $apk -Leaf), (Get-Item $apk).Length)
Write-Host "   SHA-256  $((Get-FileHash -Algorithm SHA256 $apk).Hash.ToLowerInvariant())"
