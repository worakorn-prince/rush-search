@echo off
setlocal
cd /d "%~dp0"
chcp 65001 >nul
set "EXITCODE=1"

where python >nul 2>&1
if not errorlevel 1 goto RUN_PYTHON

where py >nul 2>&1
if not errorlevel 1 goto RUN_PY

echo Python 3 was not found. Please install Python from https://www.python.org/downloads/ and run this file again.
goto FINISH

:RUN_PYTHON
python scripts\bootstrap.py %*
set "EXITCODE=%ERRORLEVEL%"
goto SHOW_RESULT

:RUN_PY
py -3 scripts\bootstrap.py %*
set "EXITCODE=%ERRORLEVEL%"
goto SHOW_RESULT

:SHOW_RESULT
if "%EXITCODE%"=="0" (
    echo rush-search installed successfully.
) else (
    echo rush-search installation failed with exit code %EXITCODE%. See the messages above.
)

:FINISH
pause
exit /b %EXITCODE%
