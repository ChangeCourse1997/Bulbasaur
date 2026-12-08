@echo off
rem Rebuild Bulbasaur (release) and restart it. Double-click to run.
setlocal
cd /d "%~dp0"
set "EXE=target\release\bulbasaur.exe"

rem 1. Stop the running copy: it locks the exe, so the build could not replace it.
call :is_running
if not errorlevel 1 (
    echo Stopping Bulbasaur...
    if exist "%EXE%" "%EXE%" --quit
    call :wait_exit
)

rem 2. Build.
echo Building...
cargo build --release
if errorlevel 1 (
    echo.
    echo Build failed - see the errors above. Restarting the previous version.
    if exist "%EXE%" start "" "%EXE%"
    pause
    exit /b 1
)

rem 3. Start it. With --install done, this hands over to the admin sign-in task (no UAC prompt).
echo Starting Bulbasaur...
start "" "%EXE%"
exit /b 0

:is_running
tasklist /fi "imagename eq bulbasaur.exe" /nh | find /i "bulbasaur.exe" >nul
exit /b %errorlevel%

:wait_exit
for /l %%i in (1,1,10) do (
    call :is_running
    if errorlevel 1 exit /b 0
    ping -n 2 127.0.0.1 >nul
)
echo.
echo Bulbasaur is still running. Exit it from the tray icon (right-click, Exit),
echo then press any key to continue.
pause >nul
goto :wait_exit
