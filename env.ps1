$ErrorActionPreference = 'Stop'
$toolchain = Join-Path $PSScriptRoot '.tools\rust'
if (Test-Path -LiteralPath "$toolchain\bin\rustc.exe") {
    $env:Path = "$toolchain\bin;$env:Path"
    $env:CARGO_HOME = "$PSScriptRoot\.cargo-cache"
    if (-not (Test-Path -LiteralPath "$toolchain\bin\dlltool.exe")) {
        & "$toolchain\bin\rustc.exe" "$PSScriptRoot\dlltool.rs" --edition=2021 -o "$toolchain\bin\dlltool.exe"
        if ($LASTEXITCODE) { throw 'Preparing the import library tool failed' }
    }
    $env:CARGO_BUILD_TARGET="x86_64-pc-windows-gnu"
    $env:RUSTFLAGS = '-C linker=rust-lld.exe -C linker-flavor=ld.lld'
    if ($PSScriptRoot -notmatch '\s') {
        $env:RUSTFLAGS += " --remap-path-prefix=$PSScriptRoot=."
    }
    $env:LIBSQLITE3_SYS_USE_PKG_CONFIG='1'
    $env:SQLITE3_LIB_DIR = "$PSScriptRoot\.tools"
    if (-not (Test-Path -LiteralPath "$env:SQLITE3_LIB_DIR\libsqlite3.dll.a") -or (Get-Item -LiteralPath "$env:SQLITE3_LIB_DIR\libsqlite3.dll.a").Length -lt 5000) {
        $dll = Join-Path ([Environment]::SystemDirectory) 'winsqlite3.dll'
        $h = [System.Runtime.InteropServices.NativeLibrary]::Load($dll)
        try {
            $ascii = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($dll))
            $symbols = foreach($name in ([regex]::Matches($ascii,'sqlite3_[a-zA-Z0-9_]+(?=\x00)') | ForEach-Object Value | Sort-Object -Unique)) {
                $ptr=[IntPtr]::Zero
                if ([System.Runtime.InteropServices.NativeLibrary]::TryGetExport($h,$name,[ref]$ptr)) { $name }
            }
        } finally {
            [System.Runtime.InteropServices.NativeLibrary]::Free($h)
        }
        if ($symbols.Count -lt 100) { throw 'Windows SQLite API unavailable' }
        @("LIBRARY winsqlite3.dll","EXPORTS") + $symbols | Set-Content -LiteralPath "$env:SQLITE3_LIB_DIR\sqlite.def" -Encoding ascii
        & "$toolchain\lib\rustlib\x86_64-pc-windows-gnu\bin\rust-lld.exe" -flavor link /lib /machine:x64 "/def:$env:SQLITE3_LIB_DIR\sqlite.def" "/out:$env:SQLITE3_LIB_DIR\libsqlite3.dll.a"
        if ($LASTEXITCODE) {throw 'Generating SQLite import library failed'}
    }
}
