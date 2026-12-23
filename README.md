<img src="work/ytclips_logo_v1.svg" width="96" height="96" alt="YT Clips logo: a play button between two amber handles">

# YT Clips

A simple Windows app for saving videos, or just a part of them. Paste a link, watch it, choose the part you want, and download only that.

**[Download YT Clips](https://github.com/waseem-42/yt-clips/releases/latest/download/ytclips_app_v3.exe)** (one small file, nothing to install)

- Preview with picture and sound
- Timeline with real frames and the sound wave; drag the ends to choose a part
- Video (MP4) or audio only (MP3, M4A), with a choice of quality
- Several downloads in a row, and whole playlists
- Works with YouTube, TikTok, Instagram, Pinterest, X, SoundCloud and many other sites

## The first time

1. Open the file you downloaded. Windows may say **Windows protected your PC**, because the app isn't signed with a paid certificate. Click **More info**, then **Run anyway**.
2. The app gets its video tools by itself: [yt-dlp](https://github.com/yt-dlp/yt-dlp), [ffmpeg](https://github.com/yt-dlp/FFmpeg-Builds) and [Deno](https://github.com/denoland/deno), about 155 MB from their official pages. This happens once. You can paste a link while it works.

You need 64-bit Windows 11 or 10. Videos are saved in **Videos\YT Clips** until you choose another folder.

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
- **To remove the app:** delete the file, and the folder `%LOCALAPPDATA%\YT Clips` with its tools and settings.

Only download videos you have the right to save.

## Build it yourself

The app is written in Rust and shows its page in Windows' own WebView2. With [Rust](https://rustup.rs) and the Visual Studio C++ build tools installed, run:

```powershell
powershell -ExecutionPolicy Bypass -File work\ytclips_build_v3.ps1
```

The finished file is `output\ytclips_app_v3.exe`.
