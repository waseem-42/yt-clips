# Folder structure

> **Any AI agent or subagent working on this project: read this file first.**
> 1. If the sections below are empty, this is a new project. Wait for the project idea, then fill in every section you can from it. Ask at most 3 short questions about anything important that's missing.
> 2. If the sections are filled, this is an ongoing project. This file is the source of truth. Don't ask for anything already written here.
> 3. Keep all work organized by the **Structure** section. Put new files in the right folder and follow the naming rule.
> 4. Open other files (images, PDFs, large files) only when the task really needs them. Prefer what's written here.
> 5. Follow these rules in every session automatically, without being reminded.
> 6. Whenever something important changes (a decision, progress, the next step), update this file. If you can edit it directly, do so. Otherwise, return the full updated file.
> 7. When handing work to a subagent, tell it to read this file first and give it only the sections it needs.
> 8. Subagents: do your task inside the structure below, don't reorganize folders, and report back what you created or changed so the main agent can update this file.
> 9. Claude Code: if the project root has no `CLAUDE.md`, create one containing the line `@Folder structure.md`. If one exists, add that line to it. Then this file loads automatically every session.

---

## 1. Project
- **Name:** YT Clips
- **Type:** app (Windows desktop)
- **One-line idea:** A simple window for yt-dlp, so no commands are needed. One exe file that can be sent to anyone.
- **Goal (what "done" looks like):** Open the exe on any Windows PC without installing anything, paste a link, download the video, its audio, or just a part of it.
- **For whom:** The owner, and the people they send it to
- **Deadline:** none

## 2. Details
- **Scope / deliverables:** One exe (`output/ytclips_app_v3.exe`), also on GitHub under Releases. Preview with picture and sound, timeline with real frames and sound wave, trimming, video (MP4) or audio (MP3 / M4A), quality choice, download list, playlists, yt-dlp update button.
- **Tools / tech:** Rust with wry and tao (they show the page in Windows' WebView2). yt-dlp, ffmpeg and Deno are not inside the exe: the app fetches them the first time it opens.
- **Language:** English interface; Arabic titles and folder names work
- **Constraints:** Windows only. No sign-in, so private and age-restricted videos don't download.

## 3. Style & Rules
- **Logo:** "Between the handles": a play button between the two amber timeline handles.
- **Colors / fonts / brand:** Dark mode. Shadow teal #13252B (window), well #0C1A1F, raised #1F383F, text #E6EEED, quiet text #9DB4B6. Amber #F2B441 only for the part being kept. Bahnschrift for controls and times, Segoe UI for titles.
- **Tone:** Plain and short. Errors say what to do next.
- **Do:** Keep it to one window; the timeline is the main element.
- **Don't:** Show raw yt-dlp output or technical options.
- **Preferred way of working:** (e.g. step by step, short answers, show options first)

## 4. Structure
```
YT-clips/
├── Folder structure.md   ← this file
├── CLAUDE.md             ← loads this file in Claude Code
├── README.md             ← what GitHub shows: what it is, how to install it
├── .gitignore            ← what stays off GitHub (downloads, settings, packages)
├── input/                ← received files (briefs, references, data)
├── work/                 ← current drafts / code
│   ├── ytclips_build_v3.ps1   ← run this to make the exe (tests it first)
│   ├── ytclips_rust_v3/       ← the app
│   │   ├── ui/ytclips_ui_v3.html  ← everything you see (layout, colours, timeline)
│   │   ├── src/main.rs            ← start here: the window
│   │   ├── src/app.rs             ← link, preview, download list, settings
│   │   ├── src/engine.rs          ← everything that talks to yt-dlp
│   │   ├── src/server.rs          ← connects the page to the app, passes the preview on
│   │   ├── src/tools.rs           ← fetches yt-dlp, ffmpeg and Deno
│   │   ├── src/win.rs             ← Windows-only parts
│   │   └── target/                ← compiled files (ignore, can be deleted)
│   ├── ytclips_logo_v1.svg    ← the logo (edit this one)
│   └── ytclips_icon_v3.ico    ← the logo as a Windows icon
├── output/               ← ytclips_app_v3.exe (send this one), and the owner's downloads
└── _archive/             ← old versions (ignore unless asked)
```
- **File naming:** `project_item_v1.ext` (e.g. `shop_post-03_v2.png`). Downloads keep their video title instead.

## 5. Status
- **Stage:** reviewing (v3 works)
- **Last session:** 2026-12-23: v3, the same app rewritten in Rust as one exe of 1.9 MB. The Python versions are in `_archive/`
- **GitHub:** https://github.com/waseem-42/yt-clips (public). Download link for people: https://github.com/waseem-42/yt-clips/releases/latest/download/ytclips_app_v3.exe
- **Next step:** Owner tries it on another person's PC

## 6. Plan
- [x] Build the app
- [x] Test real downloads, clips, audio, playlists, cancel
- [x] Desktop shortcut
- [x] v2: dark mode, new layout, preview of the part being cut
- [x] Put it on GitHub
- [x] Logo chosen and used for the app, the Desktop and GitHub
- [x] Rust version: one exe, no installing
- [ ] Try YouTube once with the final exe (earlier v3 builds worked; then YouTube limited this connection because of heavy testing)
- [ ] Try it on a real second PC
- [ ] Owner feedback

## 7. Decisions
- 2026-12-23: Python, because it was already installed and needs no build step. (Replaced by Rust in v3.)
- 2026-12-23: v2 replaced customtkinter with a web page in WebView2, because the old toolkit can't play video.
- 2026-12-23: The preview plays the site's own small stream (about 360p). If a site has none, the app fetches a temporary small copy and deletes it afterwards. Downloads always use the chosen quality.
- 2026-12-23: Downloads run one after the other, so the next part can be picked while one is saving.
- 2026-12-23: Prefer H.264 + AAC in MP4, because it opens in every player and editor.
- 2026-12-23: Clips are re-encoded so they start and end exactly at the chosen times. Slower for long clips.
- 2026-12-23: `CLAUDE.md` writes the import as `@Folder\ structure.md`, because the space in the name has to be escaped.
- 2026-12-23: The GitHub repository is public (the owner's choice), so nothing private goes in these files. Downloads, `input/` files and personal settings are never uploaded.
- 2026-12-23: On TikTok, sound is always taken from the video itself, because TikTok's separate audio is only the background song.
- 2026-12-23: Logo option C was chosen from six.
- 2026-12-23: v3 is in Rust, so people get one small exe and need no Python.
- 2026-12-23: The app always uses its own copies of yt-dlp, ffmpeg and Deno, even if the PC has them, so it works the same everywhere. Each download is checked against its published checksum.
- 2026-12-23: Only one window at a time. Opening the app again brings that window to the front.
- 2026-12-23: The exe is not signed (a certificate costs money), so Windows shows a warning the first time.
- 2026-12-23: Always make the exe with `ytclips_build_v3.ps1`. A plain `cargo build` leaves the Windows user name inside it.

## 8. Notes
- Tested and working: YouTube, TikTok, Instagram, Pinterest, X, SoundCloud. Posts that need a signed-in account don't work.
- If downloads start failing, click **Update yt-dlp** first. Sites change often.
- Settings, video tools (about 310 MB) and temporary previews are in `%LOCALAPPDATA%\YT Clips`. Deleting that folder resets the app. New users' downloads go to `Videos\YT Clips`.
- For testing: `YTCLIPS_HOME` points the app to another settings folder. Don't open many YouTube links quickly, because YouTube then blocks this connection for a while.
- A folder named `.ytclips-…` next to the downloads is left over from a crash or power cut and can be deleted when nothing is downloading.
