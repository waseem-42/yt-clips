<img src="work/ytclips_logo_v1.svg" width="96" height="96" alt="YT Clips logo: a play button between two amber handles">

# YT Clips

A simple Windows app for saving videos, or just a part of them. Paste a link, watch it, choose the part you want, and download only that. It uses [yt-dlp](https://github.com/yt-dlp/yt-dlp), so no commands are needed.

- Preview with picture and sound
- Timeline with real frames and the sound wave; drag the ends to choose a part
- Video (MP4) or audio only (MP3, M4A), with a choice of quality
- Several downloads in a row, and whole playlists

## Install

You need Windows 11 or 10 with the WebView2 runtime, which Windows 11 already has.

1. Install the tools. In a terminal, run:

   ```powershell
   winget install Python.Python.3.12 yt-dlp.yt-dlp Gyan.FFmpeg DenoLand.Deno
   ```

2. Download this repository. Then open a new terminal in its folder and run:

   ```powershell
   powershell -ExecutionPolicy Bypass -File work\ytclips_setup_v2.ps1
   ```

3. Open **YT Clips** from your Desktop.

## Keys

| Key | What it does |
|---|---|
| Space | Play or pause |
| I / O | Start the part here / end it here |
| P | Play this part |
| Left / Right | Move 1 second (with Shift, 0.1 second) |

## If something goes wrong

- **Downloads stop working:** click **Update yt-dlp**. Sites change often.
- **Private or age-restricted videos** don't download, because the app doesn't sign in.
- **You moved the folder:** delete `work\.venv`, then run the setup again.

Only download videos you have the right to save.
