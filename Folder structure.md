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
- **One-line idea:** A simple window for yt-dlp, so no commands are needed.
- **Goal (what "done" looks like):** Open it from the Desktop, paste a link, download the video, its audio, or just a part of it.
- **For whom:** The owner, on their own PC
- **Deadline:** none

## 2. Details
- **Scope / deliverables:** Desktop app + Desktop shortcut. Preview with picture and sound, timeline with real frames and sound wave, trimming, video (MP4) or audio (MP3 / M4A), quality choice, download list, playlists, yt-dlp update button.
- **Tools / tech:** yt-dlp, ffmpeg and Deno (installed with winget); Python 3.12 with pywebview 6.2.1 (shows the page in Windows' WebView2) in `work/.venv`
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
│   ├── ytclips_app_v2.py      ← start here: window, preview server, download list
│   ├── ytclips_ui_v2.html     ← everything you see (layout, colours, timeline)
│   ├── ytclips_engine_v2.py   ← everything that talks to yt-dlp
│   ├── ytclips_setup_v2.ps1   ← packages, Desktop shortcut (safe to rerun)
│   ├── ytclips_logo_v1.svg    ← the logo (edit this one)
│   ├── ytclips_icon_v3.ico    ← the logo as a Windows icon
│   ├── ytclips_settings.json  ← remembered choices (made by the app)
│   └── .venv/                 ← Python packages (ignore)
├── output/               ← finished results (downloads go here by default)
└── _archive/             ← old versions (ignore unless asked)
```
- **File naming:** `project_item_v1.ext` (e.g. `shop_post-03_v2.png`). Downloads keep their video title instead.

## 5. Status
- **Stage:** reviewing (v2 works)
- **Last session:** 2026-12-23: v2, a dark redesign with a preview (picture and sound). v1 is in `_archive/`
- **GitHub:** https://github.com/waseem-42/yt-clips (public)
- **Next step:** Owner decides whether to rebuild the app in Rust (Rust and the C++ build tools are already on this PC)

## 6. Plan
- [x] Build the app
- [x] Test real downloads, clips, audio, playlists, cancel
- [x] Desktop shortcut
- [x] v2: dark mode, new layout, preview of the part being cut
- [x] Put it on GitHub
- [x] Logo chosen and used for the app, the Desktop and GitHub
- [ ] Rust version (not decided)
- [ ] Owner feedback

## 7. Decisions
- 2026-12-23: Python, because it was already installed and needs no build step.
- 2026-12-23: v2 replaced customtkinter with a web page in WebView2, because the old toolkit can't play video.
- 2026-12-23: The preview plays the site's own small stream (about 360p). If a site has none, the app fetches a temporary small copy and deletes it afterwards. Downloads always use the chosen quality.
- 2026-12-23: Downloads run one after the other, so the next part can be picked while one is saving.
- 2026-12-23: Prefer H.264 + AAC in MP4, because it opens in every player and editor.
- 2026-12-23: Clips are re-encoded so they start and end exactly at the chosen times. Slower for long clips.
- 2026-12-23: `CLAUDE.md` writes the import as `@Folder\ structure.md`, because the space in the name has to be escaped.
- 2026-12-23: The GitHub repository is public (the owner's choice), so nothing private goes in these files. Downloads, `input/` files and personal settings are never uploaded.
- 2026-12-23: On TikTok, sound is always taken from the video itself, because TikTok's separate audio is only the background song.
- 2026-12-23: Logo option C was chosen from six.

## 8. Notes
- Tested and working: YouTube, TikTok, Instagram, Pinterest, X, SoundCloud. Posts that need a signed-in account don't work.
- If downloads start failing, click **Update yt-dlp** first. Sites change often.
- Moved the project folder? Delete `work/.venv`, then run `ytclips_setup_v2.ps1` again.
- A folder named `.ytclips-…` next to the downloads is left over from a crash or power cut and can be deleted when nothing is downloading.
