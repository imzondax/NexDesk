# NexDesk, ZNDX Software
# Builds target\installer\NexDesk-<version>-setup.exe. Needs Rust, Python and Inno Setup 6.
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Set-Location (Split-Path $PSScriptRoot)
$iscc = "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe", "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe" |
    Where-Object { Test-Path $_ } | Select-Object -First 1
if (!$iscc) { throw 'Inno Setup 6 was not found. Get it from https://jrsoftware.org' }
New-Item -ItemType Directory -Force target\installer | Out-Null
# Same as .cargo\config.toml, plus: keeps the builder's user name out of the paths inside the exe.
$cargo = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$HOME\.cargo" }
$env:CARGO_ENCODED_RUSTFLAGS = @('-C', 'target-feature=+crt-static',
    "--remap-path-prefix=$cargo=cargo", "--remap-path-prefix=$PWD=nexdesk", "--remap-path-prefix=$HOME=home") -join [char]0x1f
cargo build --release
python installer\licences.py target\installer\THIRD-PARTY-LICENCES.txt
& $iscc /Qp installer\nexdesk.iss
Get-Item target\installer\*.exe
