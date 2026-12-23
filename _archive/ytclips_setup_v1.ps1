# Sets up YT Clips on this PC: Python packages, icon and Desktop shortcut.
# Safe to run again, for example after moving the project folder.
$ErrorActionPreference = 'Stop'
$work = $PSScriptRoot
$py   = "$work\.venv\Scripts\python.exe"
$app  = "$work\ytclips_app_v1.py"
$icon = "$work\ytclips_icon_v1.ico"

if (-not (Test-Path $py)) { python -m venv "$work\.venv" }
& $py -m pip install --disable-pip-version-check -q customtkinter==6.0.0 pillow==13.0.0
if ($LASTEXITCODE -ne 0) { throw 'Could not install the Python packages.' }

# Icon: the app's timeline, with the chosen part in amber between two handles.
$draw = @'
import sys
from PIL import Image, ImageDraw
im = Image.new('RGBA', (512, 512), (0, 0, 0, 0))
d = ImageDraw.Draw(im)
d.rounded_rectangle((16, 16, 496, 496), 84, fill='#1B2A41')
d.rectangle((64, 188, 448, 324), fill='#53657A')
d.rectangle((160, 188, 352, 324), fill='#F2B441')
for x in (160, 352):
    d.rounded_rectangle((x - 22, 140, x + 22, 372), 12, fill='#FFFFFF')
im.save(sys.argv[1], sizes=[(s, s) for s in (16, 24, 32, 48, 64, 128, 256)])
'@
$draw | & $py - $icon
if ($LASTEXITCODE -ne 0) { throw 'Could not make the icon.' }

$link = (New-Object -ComObject WScript.Shell).CreateShortcut("$([Environment]::GetFolderPath('Desktop'))\YT Clips.lnk")
$link.TargetPath       = "$work\.venv\Scripts\pythonw.exe"
$link.Arguments        = "`"$app`""
$link.WorkingDirectory = $work
$link.IconLocation     = $icon
$link.Description      = 'Download videos, audio and clips'
$link.Save()
'Ready. Open "YT Clips" from your Desktop.'
