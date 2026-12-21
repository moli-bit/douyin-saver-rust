param(
    [string]$Engine = (Join-Path $PSScriptRoot '..\douyin-saver\.build\engine'),
    [string]$OutputDir = (Join-Path $PSScriptRoot 'dist')
)
$ErrorActionPreference='Stop'
Push-Location $PSScriptRoot
try {
    . .\env.ps1
    foreach ($rel in @('ffmpeg.exe','vlc\libvlc.dll','vlc\libvlccore.dll','vlc\plugins')) {
        if (-not (Test-Path -LiteralPath (Join-Path $Engine $rel))) {throw "Missing runtime component $rel. Pass -Engine with the FFmpeg and LibVLC directory."}
    }
    & cargo.exe build --release --locked --bin douyin-saver-rust --example stamp
    if ($LASTEXITCODE) {throw 'Rust build failed'}
    $target=if ($env:CARGO_TARGET_DIR) {$env:CARGO_TARGET_DIR} else {'target'}
    if ($env:CARGO_BUILD_TARGET) {$target=Join-Path $target $env:CARGO_BUILD_TARGET}
    $compiled=Join-Path $target 'release'
    $dist=[IO.Directory]::CreateDirectory($OutputDir).FullName
    $staged=Join-Path $dist ('dy-'+[guid]::NewGuid().ToString('N')+'.exe')
    Copy-Item -LiteralPath (Join-Path $compiled 'douyin-saver-rust.exe') -Destination $staged
    & (Join-Path $compiled 'examples\stamp.exe') $staged
    if ($LASTEXITCODE) {throw 'Icon embedding failed'}
    Copy-Item -LiteralPath (Join-Path $Engine 'ffmpeg.exe') -Destination $dist -Force
    Copy-Item -LiteralPath (Join-Path $Engine 'vlc') -Destination $dist -Force -Recurse
    if (Test-Path -LiteralPath '.\README.md') {
        Copy-Item -LiteralPath '.\README.md' -Destination (Join-Path $dist '使用说明.txt') -Force
    }
    foreach ($file in @('LICENSE','THIRD-PARTY.md','FFmpeg-GPLv3.txt')) {
        Copy-Item -LiteralPath $file -Destination $dist -Force
    }
    $app=Join-Path $dist '抖音视频下载器.exe'
    Move-Item -LiteralPath $staged -Destination $app -Force
    Get-FileHash -LiteralPath $app | Format-List
} finally {
    Pop-Location
}
