@echo off
setlocal enabledelayedexpansion
cd /d "%~dp0"

echo ============================================
echo  TexMod2 - build test bundle
echo ============================================
echo.

where cargo >nul 2>nul
if errorlevel 1 (
  echo ERROR: cargo was not found on PATH.
  echo Install Rust from https://rustup.rs and reopen this window.
  pause
  exit /b 1
)

if not exist "target\i686-pc-windows-msvc" (
  echo Adding the 32-bit Rust target...
  rustup target add i686-pc-windows-msvc
)
if not exist "target\x86_64-pc-windows-msvc" (
  echo Adding the 64-bit Rust target...
  rustup target add x86_64-pc-windows-msvc
)

echo [1/5] Building the DX9 proxy ^(32-bit^)...
cargo build -p texmod-dx9 --target i686-pc-windows-msvc --release
if errorlevel 1 goto :err

echo.
echo [2/5] Building the DX9 proxy ^(64-bit^)...
cargo build -p texmod-dx9 --target x86_64-pc-windows-msvc --release
if errorlevel 1 goto :err

echo.
echo [3/5] Building the injector helpers ^(32-bit and 64-bit^)...
cargo build --manifest-path tools\texmod-inject\Cargo.toml --target i686-pc-windows-msvc --release
if errorlevel 1 goto :err
cargo build --manifest-path tools\texmod-inject\Cargo.toml --target x86_64-pc-windows-msvc --release
if errorlevel 1 goto :err

echo.
echo [4/5] Building the CLI ^(64-bit^)...
cargo build -p texmod-cli --release
if errorlevel 1 goto :err

echo.
echo [5/5] Building the single-file GUI ^(64-bit^)...
set TEXMOD2_REQUIRE_BUNDLE=1
cargo build -p texmod-gui --features gui --release
if errorlevel 1 goto :err
set TEXMOD2_REQUIRE_BUNDLE=

echo.
echo ============================================
echo  Staging the "dist" folder...
echo ============================================
if not exist dist mkdir dist
copy /Y "target\release\texmod2-gui.exe" "dist\texmod2-gui.exe" >nul

(
echo TexMod2 - test bundle
echo.
echo Files:
echo   texmod2-gui.exe       - the whole desktop app ^(64-bit^); proxies and injectors
echo                           are embedded and extracted to %%LOCALAPPDATA%%\TexMod2\tools
echo.
echo Requirements:
echo   - 64-bit Windows, and the VC++ 2015-2022 Redistributable installed
echo     ^(x64 for the GUI, x86 and x64 for the proxies/helpers^). Most systems have both.
echo   - A DirectX 9 game. 32-bit and 64-bit games are both supported; the proxy,
echo     helper and game must all be the same architecture ^(the app picks them^).
echo   - Config/logs live in %%LOCALAPPDATA%%\TexMod2.
echo.
echo How to use:
echo   1. Run texmod2-gui.exe
echo   2. Game tab -^> Choose... -^> pick the game's .exe
echo   3. Delivery: leave on "Auto" ^(tries injection -^> ASI -^> drop-in proxy^)
echo   4. Press Play
) > "dist\README.txt"

echo.
echo ============================================
echo  Done.  Send the whole "dist" folder.
echo  Location: %cd%\dist
echo ============================================
pause
exit /b 0

:err
echo.
echo ============================================
echo  BUILD FAILED. Scroll up for the error.
echo ============================================
pause
exit /b 1
