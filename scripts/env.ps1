# Sets the Rust toolchain environment for this PowerShell session.
# Usage:  . .\scripts\env.ps1
# All toolchain data lives on drive D: (C: has limited free space).

$env:CARGO_HOME  = 'D:\Tools\rust\cargo'
$env:RUSTUP_HOME = 'D:\Tools\rust\rustup'

$mingw = 'D:\Tools\mingw64\mingw64\bin'
$cargoBin = 'D:\Tools\rust\cargo\bin'

$parts = ($env:PATH -split ';') | Where-Object { $_ }
foreach ($p in @($cargoBin, $mingw)) {
    if ($parts -notcontains $p) { $parts = @($p) + $parts }
}
$env:PATH = $parts -join ';'

Write-Host "Rust env ready: $(& "$cargoBin\cargo.exe" --version)" -ForegroundColor Green
