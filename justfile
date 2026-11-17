run *args:
    RUSTFLAGS="-Z threads=22" cargo +nightly run --features "bevy/dynamic_linking bevy/debug" {{args}}

process *args:
    RUSTFLAGS="-Z threads=22" cargo +nightly run --features "bevy/dynamic_linking bevy/debug" -- process "{{args}}"

check:
    RUSTFLAGS="-Z threads=22" cargo +nightly check --all-targets --features "bevy/dynamic_linking bevy/debug"

test *TESTS:
    RUSTFLAGS="-Z threads=22" cargo +nightly test {{TESTS}} --features "bevy/dynamic_linking bevy/debug"

clippy:
    RUSTFLAGS="-Z threads=22" cargo +nightly clippy --all-targets --features "bevy/dynamic_linking bevy/debug"

package:
    RUSTFLAGS="-Z threads=22" cargo +nightly build --release --target x86_64-pc-windows-gnu -Zbuild-std
    mkdir -p dist/linux
    mkdir -p dist/windows/game
    cd dist/windows/game; if [ ! -f "base16_default_dark.toml" ]; then wget https://github.com/alacritty/alacritty-theme/raw/refs/heads/master/themes/base16_default_dark.toml; fi
    cd dist/windows/game; if [ ! -f "alacritty.exe" ]; then wget https://github.com/alacritty/alacritty/releases/download/v0.17.0/Alacritty-v0.17.0-portable.exe -O alacritty.exe; fi
    -llvm-objdump -p target/x86_64-pc-windows-gnu/release/i-cast-fireball-2.exe | grep "DLL Name:" | awk '{print $3}' | xargs -I "{}" cp "/usr/x86_64-w64-mingw32/bin/{}" dist/windows/game/
    printf '%s\r\n' \
        '@echo off' \
        'setlocal' \
        'cd /d "%~dp0" || exit /b 1' \
        'reg query "HKLM\SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64" /v Installed /reg:64 2>nul | findstr /r /c:"Installed .*REG_DWORD .*0x1$" >nul && goto launch' \
        'reg query "HKLM\SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64" /v Installed /reg:32 2>nul | findstr /r /c:"Installed .*REG_DWORD .*0x1$" >nul && goto launch' \
        'echo Downloading Microsoft Visual C++ v14 Redistributable (x64)...' \
        'set "VC_REDIST=%~dp0game\vc_redist.x64.exe"' \
        'powershell.exe -NoProfile -Command "Invoke-WebRequest -UseBasicParsing -Uri https://aka.ms/vc14/vc_redist.x64.exe -OutFile $env:VC_REDIST -ErrorAction Stop"' \
        'if errorlevel 1 goto runtime_error' \
        'echo Installing Microsoft Visual C++ v14 Redistributable (x64)...' \
        'start /wait "" "%VC_REDIST%" /install /passive /norestart' \
        'set "INSTALL_RESULT=%ERRORLEVEL%"' \
        'if "%INSTALL_RESULT%"=="3010" echo Windows must be restarted to finish installing the runtime.' \
        'if not "%INSTALL_RESULT%"=="0" if not "%INSTALL_RESULT%"=="3010" goto runtime_error' \
        ':launch' \
        '".\game\alacritty.exe" --config-file ".\game\base16_default_dark.toml" -e ".\game\i-cast-fireball-2.exe"' \
        'exit /b %ERRORLEVEL%' \
        ':runtime_error' \
        'echo Failed to download or install the Microsoft Visual C++ v14 runtime. Please try again.' \
        'pause' \
        'exit /b 1' \
        > dist/windows/run-game.bat
    docker build --output type=local,dest=dist/linux .
    ln -sf ../../../target/x86_64-pc-windows-gnu/release/i-cast-fireball-2.exe dist/windows/game/i-cast-fireball-2.exe
    ln -sf ../../../assets dist/windows/game/assets
    rm -rf dist/i-cast-fireball-2-linux.zip dist/i-cast-fireball-2-windows.zip
    cd dist; zip -r i-cast-fireball-2-windows windows
    cd dist; zip -r i-cast-fireball-2-linux linux
