@echo off
REM Wrapper so tools without the D: toolchain in PATH can still run cargo.
REM Usage: scripts\cargo.cmd build --release
set "CARGO_HOME=D:\Tools\rust\cargo"
set "RUSTUP_HOME=D:\Tools\rust\rustup"
set "PATH=D:\Tools\rust\cargo\bin;D:\Tools\mingw64\mingw64\bin;%PATH%"
"D:\Tools\rust\cargo\bin\cargo.exe" %*
