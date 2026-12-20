@echo off
chcp 65001 >nul
setlocal
cd /d "%~dp0"
set "PROFILE=%~1"
if "%PROFILE%"=="" set "PROFILE=standard"
set "PORT=%~2"
if "%PORT%"=="" set "PORT=9000"
echo.
echo [Xikan] One-click deploy: profile=%PROFILE% port=%PORT%
echo [Xikan] Requesting administrator permission...
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0deploy.ps1" -Profile "%PROFILE%" -Port %PORT%
set "RC=%ERRORLEVEL%"
echo.
if not "%RC%"=="0" (
  echo [Xikan] Deploy failed, exit code %RC%.
  pause
  exit /b %RC%
)
echo [Xikan] Done. Press any key to close...
pause >nul
exit /b 0