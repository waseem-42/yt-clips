# Sets up YT Clips on this PC: Python packages and Desktop shortcut.
# Safe to run again, for example after moving the project folder.
$ErrorActionPreference = 'Stop'
$work = $PSScriptRoot
$py   = "$work\.venv\Scripts\python.exe"
$app  = "$work\ytclips_app_v2.py"
$icon = "$work\ytclips_icon_v3.ico"

if (-not (Test-Path $py)) { python -m venv "$work\.venv" }
& $py -m pip install --disable-pip-version-check -q pywebview==6.2.1
if ($LASTEXITCODE -ne 0) { throw 'Could not install the Python packages.' }

$link = (New-Object -ComObject WScript.Shell).CreateShortcut("$([Environment]::GetFolderPath('Desktop'))\YT Clips.lnk")
$link.TargetPath       = "$work\.venv\Scripts\pythonw.exe"
$link.Arguments        = "`"$app`""
$link.WorkingDirectory = $work
$link.IconLocation     = $icon
$link.Description      = 'Watch, cut and download videos'
$link.Save()
'Ready. Open "YT Clips" from your Desktop.'
