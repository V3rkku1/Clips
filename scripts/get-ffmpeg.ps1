# Fetches the pinned ffmpeg that ships inside the installer.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$bin = "$PSScriptRoot/../src-tauri/bin"
$zip = "$env:TEMP/clips-ffmpeg.zip"
Invoke-WebRequest 'https://github.com/GyanD/codexffmpeg/releases/download/8.1/ffmpeg-8.1-essentials_build.zip' -OutFile $zip
if ((Get-FileHash $zip).Hash -ne '8748283D821613D930B0E7BE685AAA9DF4CA6F0AD4D0C42FD02622B3623463C6') { throw 'ffmpeg checksum mismatch' }
Expand-Archive $zip "$env:TEMP/clips-ffmpeg" -Force
New-Item -ItemType Directory -Force $bin | Out-Null
Copy-Item "$env:TEMP/clips-ffmpeg/*/bin/ffmpeg.exe" "$bin/ffmpeg-x86_64-pc-windows-msvc.exe"
