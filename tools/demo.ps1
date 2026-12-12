# Makes the demo music that the interface tests in src\ui_tests.rs play:
#
#   powershell -ExecutionPolicy Bypass -File tools\demo.ps1 -Out <folder>
#   $env:SIXHZ_DEMO = '<folder>'
#
# Six invented albums of plain tones, 24 tracks: FLAC at 44.1, 48, 88.2, 96 and 192 kHz, one album
# in MP3, covers beside five of them and none for the last. Needs ffmpeg.
param([Parameter(Mandatory = $true)][string]$Out)
$ErrorActionPreference = 'Stop'
if (-not (Get-Command ffmpeg -ErrorAction SilentlyContinue)) { throw 'ffmpeg is not installed' }

function Invoke-Ffmpeg([string[]]$arguments) {
    & ffmpeg -y -loglevel error @arguments
    if ($LASTEXITCODE -ne 0) { throw "ffmpeg failed: $($arguments -join ' ')" }
}

# The tests look for some of these names, such as Neblina, Goiabeira and Nara.
$albums = @(
    @{ a = 'Lia Monteverde'; t = 'Salas Vazias'; y = 2023; g = 'Classica'; r = 96000; f = 's32'; e = 'flac'; c0 = '0x2B4C5E'; c1 = '0xE9B872'; k = @('Primeira Luz', 'Corredor', 'Janela Norte', 'Piso de Madeira', 'Ultima Cadeira') },
    @{ a = 'Lia Monteverde'; t = 'Cadernos de Inverno'; y = 2019; g = 'Classica'; r = 44100; f = 's16'; e = 'flac'; c0 = '0xC9D6DF'; c1 = '0x52616B'; k = @('Neblina', 'Folha em Branco', 'Casaco') },
    @{ a = 'Trio Beira-Cais'; t = 'Maresia Eletrica'; y = 2021; g = 'Jazz'; r = 192000; f = 's32'; e = 'flac'; c0 = '0x0F4C5C'; c1 = '0xFB8B24'; k = @('Guindaste', 'Sal na Corda', 'Cais 14', 'Retorno') },
    @{ a = 'Oto Verli'; t = 'Circuito Aberto'; y = 2024; g = 'Eletronica'; r = 48000; f = 's32'; e = 'flac'; c0 = '0x5F0F40'; c1 = '0x9A031E'; k = @('Pulso', 'Resistor', 'Fase', 'Terra', 'Faisca', 'Standby') },
    @{ a = 'Os Quintais'; t = 'Fruta no Muro'; y = 2017; g = 'MPB'; r = 44100; f = ''; e = 'mp3'; c0 = '0x606C38'; c1 = '0xDDA15E'; k = @('Portao Azul', 'Goiabeira', 'Varal') },
    @{ a = 'Nara Seixal'; t = 'Um nome de disco comprido o bastante para nao caber em uma linha so'; y = 2022; g = 'Folk'; r = 88200; f = 's32'; e = 'flac'; c0 = ''; c1 = ''; k = @('Estrada', 'Pedra', 'Farol') }
)
New-Item -ItemType Directory -Force $Out | Out-Null
$n = 0
foreach ($al in $albums) {
    $dir = Join-Path $Out ('{0} - {1}' -f $al.a, $al.t)
    New-Item -ItemType Directory -Force $dir | Out-Null
    if ($al.c0) {
        $gradient = "gradients=s=600x600:c0=$($al.c0):c1=$($al.c1):x0=0:y0=0:x1=600:y1=600:d=1"
        Invoke-Ffmpeg @('-f', 'lavfi', '-i', $gradient, '-frames:v', '1', '-update', '1', (Join-Path $dir 'cover.jpg'))
    }
    for ($i = 0; $i -lt $al.k.Count; $i++) {
        $n++
        # Each track its own pitch, so that "Mesma vibe" has something to compare. The first track
        # of an album is 20 seconds long and each next one 7 seconds longer.
        $hz = 196 + 22 * $n
        $file = Join-Path $dir ('{0:00} {1}.{2}' -f ($i + 1), $al.k[$i], $al.e)
        $left = "0.1*sin(2*PI*$hz*t)+0.06*sin(2*PI*$($hz * 1.5)*t)"
        $right = "0.1*sin(2*PI*$hz*t)+0.06*sin(2*PI*$($hz * 1.25)*t)"
        $ff = @('-f', 'lavfi', '-i', "aevalsrc=$left|$($right):s=$($al.r):d=$(20 + 7 * $i)")
        if ($al.f) { $ff += @('-sample_fmt', $al.f) } else { $ff += @('-b:a', '320k') }
        $ff += @('-metadata', "title=$($al.k[$i])", '-metadata', "artist=$($al.a)", '-metadata', "album_artist=$($al.a)",
            '-metadata', "album=$($al.t)", '-metadata', "track=$($i + 1)", '-metadata', "date=$($al.y)",
            '-metadata', "genre=$($al.g)", $file)
        Invoke-Ffmpeg $ff
    }
}
"$n tracks in $Out"
