"""YT Clips: a small desktop window for yt-dlp.

Paste a link, choose video or audio, optionally drag out just a part, download.
Needs yt-dlp, ffmpeg and deno (all installed by winget) and customtkinter + pillow.
"""
from __future__ import annotations

import ctypes
import glob
import io
import json
import os
import queue
import re
import shutil
import subprocess
import tempfile
import threading
import time
import tkinter as tk
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path
from tkinter import filedialog, messagebox

import customtkinter as ctk
from PIL import Image, ImageOps

APP_NAME = "YT Clips"
HERE = Path(__file__).resolve().parent
SETTINGS_FILE = HERE / "ytclips_settings.json"
ICON_FILE = HERE / "ytclips_icon_v1.ico"
DEFAULT_FOLDER = HERE.parent / "output"
NO_WINDOW = subprocess.CREATE_NO_WINDOW

LADDER = [2160, 1440, 1080, 720, 480, 360]
AUDIO_FORMATS = {"MP3": "mp3", "M4A": "m4a"}


# ---------------------------------------------------------------- yt-dlp side

def find_tool(name: str) -> str | None:
    """Find an exe on PATH, or in winget's folders if PATH is out of date."""
    found = shutil.which(name)
    if found:
        return found
    base = os.path.join(os.environ.get("LOCALAPPDATA", ""), "Microsoft", "WinGet")
    for pattern in (f"Links/{name}.exe", f"Packages/*/{name}.exe", f"Packages/*/*/bin/{name}.exe"):
        hits = sorted(glob.glob(os.path.join(base, pattern)))
        if hits:
            return hits[-1]
    return None


def tool_env() -> dict[str, str]:
    env = os.environ.copy()
    folders = [os.path.dirname(p) for p in map(find_tool, ("ffmpeg", "deno")) if p]
    env["PATH"] = os.pathsep.join(folders + [env.get("PATH", "")])
    return env


def kill_tree(proc: subprocess.Popen | None) -> None:
    """Stop yt-dlp together with the ffmpeg it started."""
    if proc and proc.poll() is None:
        subprocess.run(["taskkill", "/T", "/F", "/PID", str(proc.pid)],
                       capture_output=True, creationflags=NO_WINDOW)


def looks_like_url(text: str) -> bool:
    return bool(re.match(r"https?://[^\s/]+\.[^\s]+$", text.strip(), re.I))


def parse_time(text: str) -> float | None:
    """'90', '1:30', '1:02:03' or '1:30.5' to seconds. None if it isn't a time."""
    parts = text.strip().split(":")
    if not 1 <= len(parts) <= 3 or not all(re.fullmatch(r"\d+(\.\d+)?", p) for p in parts):
        return None
    if any("." in p for p in parts[:-1]) or any(float(p) >= 60 for p in parts[1:]):
        return None
    total = 0.0
    for part in parts:
        total = total * 60 + float(part)
    return total


def format_time(seconds: float) -> str:
    tenths = round(seconds * 10)
    whole, tenth = divmod(tenths, 10)
    h, rest = divmod(whole, 3600)
    m, s = divmod(rest, 60)
    text = f"{h}:{m:02}:{s:02}" if h else f"{m}:{s:02}"
    return f"{text}.{tenth}" if tenth else text


def spoken_length(seconds: float) -> str:
    if seconds < 60:
        return f"{seconds:g} second" + ("" if seconds == 1 else "s")
    return format_time(seconds)


@dataclass
class Media:
    url: str
    title: str
    channel: str = ""
    duration: float | None = None
    thumbnail: str | None = None
    resolutions: list[int] = field(default_factory=list)
    count: int = 1
    is_playlist: bool = False
    is_live: bool = False

    @classmethod
    def from_json(cls, url: str, d: dict) -> "Media":
        if d.get("_type") == "playlist":
            thumbs = [t.get("url") for t in d.get("thumbnails") or [] if t.get("url")]
            return cls(url, d.get("title") or "Playlist", d.get("uploader") or d.get("channel") or "",
                       thumbnail=thumbs[-1] if thumbs else None, count=count_entries(d), is_playlist=True)
        # yt-dlp measures "resolution" by the shorter side, so vertical videos match too.
        sizes = {min(f["width"], f["height"]) for f in d.get("formats") or []
                 if f.get("width") and f.get("height") and f.get("vcodec") != "none"}
        return cls(url, d.get("title") or "Untitled", d.get("uploader") or d.get("channel") or "",
                   d.get("duration"), d.get("thumbnail"), sorted(sizes, reverse=True),
                   is_live=bool(d.get("is_live")))


def count_entries(d: dict) -> int:
    """Videos in a playlist. A channel is a playlist of playlists."""
    entries = d.get("entries") or []
    return sum(count_entries(e) if e and e.get("entries") else 1 for e in entries)


def quality_choices(media: Media | None) -> dict[str, int | None]:
    """Menu text to maximum resolution (None means no limit)."""
    if media is None or media.is_playlist:
        return {"Best available": None, **{f"{r}p": r for r in LADDER}}
    if not media.resolutions:
        return {"Best available": None}
    top = media.resolutions[0]
    best = f"Best available ({top}p)" if top in LADDER else "Best available"
    return {best: None, **{f"{r}p": r for r in LADDER if r < top}}


@dataclass
class Request:
    media: Media
    folder: str
    audio: str | None = None            # "mp3" / "m4a", or None for video
    resolution: int | None = None
    clip: tuple[float, float] | None = None


def build_args(exe: str, req: Request, temp: str) -> list[str]:
    name = "%(title).120B [%(id)s]"
    if req.clip:
        name += " " + "-".join(format_time(t).replace(":", ".") for t in req.clip)
    if not req.audio:
        name += " %(resolution)s"
    if req.media.is_playlist:
        name = "%(playlist_title,playlist_id|Playlist).80B/%(playlist_index)03d " + name

    args = [exe, "--ignore-config", "--encoding", "utf-8", "--color", "never",
            "--windows-filenames", "--no-playlist", "--newline", "--progress", "--no-quiet",
            "-P", f"home:{req.folder}", "-P", f"temp:{temp}", "-o", name + ".%(ext)s",
            "--progress-template",
            "download:PROG|%(progress.status)s|%(progress.downloaded_bytes)s|%(progress.total_bytes)s"
            "|%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s",
            "--print", "after_move:FILE|%(filepath)s"]
    if req.audio:
        first = "ba[ext=m4a]/ba/b" if req.audio == "m4a" else "ba/b"
        args += ["-f", first, "-x", "--audio-format", req.audio, "--audio-quality", "0", "--embed-metadata"]
    else:
        # H.264 + AAC in MP4 opens in every player and editor; other codecs only when needed.
        res = f"res:{req.resolution}" if req.resolution else "res"
        args += ["-S", f"{res},fps,vcodec:h264,acodec:m4a", "--merge-output-format", "mp4"]
    if req.clip:
        args += ["--download-sections", f"*{req.clip[0]:g}-{req.clip[1]:g}"]
        if not req.audio:
            args.append("--force-keyframes-at-cuts")
    return args + ["--", req.media.url]


ERRORS = [
    (r"confirm your age|age.restricted", "This video is age-restricted, so it only plays for signed-in accounts."),
    (r"not a bot|HTTP Error 429", "The site is limiting this connection for now. Wait a while, then try again."),
    (r"private video|video is private", "This video is private."),
    (r"members.only|join this channel", "This video is for channel members only."),
    (r"premieres? in|live event will begin", "This video hasn't started yet. Try again once it's out."),
    (r"available in your country|geo.?restrict", "This video isn't available in your country."),
    (r"video (is )?(unavailable|not available)|has been removed|no longer available|does not exist|HTTP Error 404",
     "This video isn't available. Check the link, or it may have been removed."),
    (r"unsupported url|no video formats|is not a valid url|truncated",
     "There's no video to download at this link. Paste the link of the video's own page."),
    (r"getaddrinfo|failed to resolve|timed out|connection (refused|reset|aborted)|unreachable",
     "Can't reach the site. Check your internet connection, then try again."),
    (r"no space left|errno 28", "The drive is full. Free some space or choose another folder."),
    (r"permission denied|errno 13", "Can't write to that folder. Choose another one with Change."),
    (r"HTTP Error 403|unable to extract|signature|nsig|challenge",
     "The site has changed something. Click Update yt-dlp, then try again."),
]


def friendly_error(output: str) -> str:
    lines = [ln.strip() for ln in output.splitlines() if ln.strip()]
    errors = [ln for ln in lines if ln.startswith("ERROR:")] or lines[-1:]
    if not errors:
        return "yt-dlp stopped without saying why. Click Update yt-dlp, then try again."
    text = errors[-1]
    for pattern, message in ERRORS:
        if re.search(pattern, text, re.I):
            return message
    text = re.sub(r"^ERROR:\s*(\[[^\]]+\]\s*)?([\w-]+:\s*)?", "", text)
    return text[:220]


class Job(threading.Thread):
    """Runs one yt-dlp download and reports to the window through `emit`."""

    def __init__(self, exe: str, req: Request, emit):
        super().__init__(daemon=True)
        self.exe, self.req, self.emit = exe, req, emit
        self.proc: subprocess.Popen | None = None
        self.cancelled = False
        self.parts, self.part, self.best = 1, 0, 0.0
        self.item = ""

    def cancel(self) -> None:
        self.cancelled = True
        kill_tree(self.proc)

    def run(self) -> None:
        temp = None
        files: list[str] = []
        tail: list[str] = []
        existed = False
        try:
            os.makedirs(self.req.folder, exist_ok=True)
            # Same drive as the result, so finishing a big file is instant.
            temp = tempfile.mkdtemp(prefix=".ytclips-", dir=self.req.folder)
            self.proc = subprocess.Popen(
                build_args(self.exe, self.req, temp), env=tool_env(), stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8",
                errors="replace", creationflags=NO_WINDOW)
            if self.cancelled:
                kill_tree(self.proc)
            for line in self.proc.stdout:
                line = line.rstrip()
                if line.startswith("FILE|"):
                    files.append(line[5:])
                elif not self.read_progress(line):
                    existed = existed or "has already been downloaded" in line
                    tail = (tail + [line])[-60:]
            code = self.proc.wait()
            if self.cancelled:
                self.emit("cancelled", None)
            elif files:
                self.emit("done", (files, existed and not self.req.media.is_playlist, code != 0))
            else:
                self.emit("failed", friendly_error("\n".join(tail)))
        except OSError as exc:
            self.emit("failed", friendly_error(f"ERROR: {exc}"))
        finally:
            if temp:
                self.clean(temp)

    @staticmethod
    def clean(temp: str) -> None:
        for _ in range(10):         # Windows frees a killed process's files a moment later
            shutil.rmtree(temp, ignore_errors=True)
            if not os.path.exists(temp):
                return
            time.sleep(0.3)

    def read_progress(self, line: str) -> bool:
        if line.startswith("PROG|"):
            _, status, got, total, estimate, speed, eta = (line.split("|") + [""] * 7)[:7]
            got, total, speed, eta = (to_float(v) for v in (got, total if to_float(total) else estimate, speed, eta))
            if status == "finished":
                self.part += 1
                self.report(self.share(0), "Finishing")
            elif got is not None and total:
                bits = [f"{speed / 1e6:.1f} MB/s"] if speed else []
                bits += [f"{format_time(round(eta))} left"] if eta else []
                self.report(self.share(got / total), "Downloading" + (", " + ", ".join(bits) if bits else ""))
            return True
        if match := re.search(r"\btime=(\d+):(\d+):(\d+\.\d+)", line):
            if self.req.clip:       # ffmpeg does the work for clips
                h, m, s = map(float, match.groups())
                length = self.req.clip[1] - self.req.clip[0]
                self.report((h * 3600 + m * 60 + s) / length, "Cutting your clip")
            return True
        if match := re.search(r"Downloading item (\d+) of (\d+)", line):
            self.item = f"Video {match[1]} of {match[2]}. "
            self.best = 0.0
        elif match := re.search(r"Downloading \d+ format\(s\): (\S+)", line):
            self.parts, self.part = match[1].count("+") + 1, 0
            self.report(0, "Starting the cut" if self.req.clip else "Starting")
        elif line.startswith("[Merger]"):
            self.report(1, "Joining picture and sound")
        elif line.startswith("[ExtractAudio]"):
            self.report(1, f"Converting to {self.req.audio.upper()}" if self.req.audio else "Converting")
        return False

    def share(self, fraction: float) -> float:
        """Video and sound download one after the other; sound is about a tenth of it."""
        if self.parts < 2:
            return min(1.0, self.part + fraction)
        return min(1.0, fraction * 0.9 if self.part == 0 else 0.9 + 0.1 * (self.part - 1 + fraction))

    def report(self, fraction: float, text: str) -> None:
        self.best = max(self.best, min(1.0, fraction))
        self.emit("progress", (self.best, self.item + text))


def to_float(text: str) -> float | None:
    try:
        return float(text)
    except ValueError:
        return None


# ---------------------------------------------------------------- window side

BENCH = "#E8EDF1"      # window
PAPER = "#FFFFFF"      # fields
INK = "#1B2A41"        # text, main button, trim handles
SLATE = "#53657A"      # secondary text
TRACK = "#C3CED8"      # unselected timeline, borders
AMBER = "#F2B441"      # the selected part, and nothing else
AMBER_DONE = "#C97F0A" # downloaded so far
BRICK = "#A8321F"
FERN = "#1C6B48"

UI_FONT = "Bahnschrift"
TEXT_FONT = "Segoe UI"     # titles: covers Arabic and most other scripts


class TrimStrip(tk.Canvas):
    """The video as a timeline. Drag the ends to pick a part; it fills up as the download runs."""

    def __init__(self, parent, scale: float, on_change):
        self.k = scale
        super().__init__(parent, height=round(72 * scale), bg=BENCH, highlightthickness=0, bd=0)
        self.on_change = on_change
        self.duration: float | None = None
        self.start, self.end = 0.0, 0.0
        self.progress: float | None = None
        self.locked = False
        self.grab: tuple[str, float] | None = None
        self.bind("<Configure>", lambda _e: self.draw())
        self.bind("<Button-1>", self.press)
        self.bind("<B1-Motion>", self.drag)
        self.bind("<ButtonRelease-1>", lambda _e: setattr(self, "grab", None))
        self.bind("<Motion>", self.hover)

    def load(self, duration: float | None) -> None:
        self.duration, self.progress = duration, None
        self.start, self.end = 0.0, duration or 0.0
        self.draw()

    def select(self, start: float, end: float) -> None:
        self.start, self.end = start, end
        self.draw()

    def show_progress(self, fraction: float | None) -> None:
        self.progress = fraction
        self.draw()

    @property
    def edge(self) -> float:
        return 5 * self.k

    def x_of(self, t: float) -> float:
        return self.edge + (self.winfo_width() - 2 * self.edge) * t / (self.duration or 1)

    def t_of(self, x: float) -> float:
        t = (x - self.edge) / max(1, self.winfo_width() - 2 * self.edge) * (self.duration or 0)
        return min(max(t, 0.0), self.duration or 0.0)

    def draw(self) -> None:
        self.delete("all")
        k, width = self.k, self.winfo_width()
        top, bottom = 4 * k, 46 * k
        left, right = self.edge, width - self.edge
        self.create_rectangle(left, top, right, bottom, fill=TRACK, width=0)
        if self.duration:
            a, b = self.x_of(self.start), self.x_of(self.end)
            self.create_rectangle(a, top, b, bottom, fill=AMBER, width=0)
        else:
            a, b = left, right
        if self.progress is not None:
            if not self.duration:
                self.create_rectangle(a, top, b, bottom, fill=AMBER, width=0)
            self.create_rectangle(a, top, a + (b - a) * self.progress, bottom, fill=AMBER_DONE, width=0)
        if not self.duration:
            return
        if not self.locked:
            for x in (a, b):
                self.create_rectangle(x - 5 * k, top - 4 * k, x + 5 * k, bottom + 4 * k, fill=INK, width=0)
                self.create_line(x, top + 13 * k, x, bottom - 13 * k, fill=BENCH, width=max(1, round(2 * k)))
        self.draw_ruler(bottom)

    def draw_ruler(self, bottom: float) -> None:
        k = self.k
        room = (self.winfo_width() - 2 * self.edge) / (90 * k)
        steps = (1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 14400, 36000)
        step = next((s for s in steps if self.duration / s <= room), steps[-1])
        t = 0
        while t <= self.duration:
            x = self.x_of(t)
            self.create_line(x, bottom + 5 * k, x, bottom + 9 * k, fill=SLATE)
            anchor = "nw" if t == 0 else "n"
            if x < self.winfo_width() - 22 * k:
                self.create_text(self.edge if t == 0 else x, bottom + 10 * k, text=format_time(t), anchor=anchor,
                                 fill=SLATE, font=(UI_FONT, -round(12 * k)))
            t += step

    def target(self, x: float) -> str | None:
        if not self.duration or self.locked:
            return None
        a, b, reach = self.x_of(self.start), self.x_of(self.end), 12 * self.k
        near_a, near_b = abs(x - a), abs(x - b)
        if max(near_a, near_b) <= reach:
            return "either"             # handles touch: the drag direction decides
        if min(near_a, near_b) <= reach:
            return "start" if near_a < near_b else "end"
        whole = self.start == 0 and self.end == self.duration
        return "move" if a < x < b and not whole else None

    def hover(self, event) -> None:
        kind = self.target(event.x)
        self.configure(cursor={"start": "sb_h_double_arrow", "end": "sb_h_double_arrow", "either": "sb_h_double_arrow",
                               "move": "fleur"}.get(kind, ""))

    def press(self, event) -> None:
        kind = self.target(event.x)
        self.grab = (kind, self.t_of(event.x) - self.start) if kind else None

    def drag(self, event) -> None:
        if not self.grab or self.locked:
            return
        kind, offset = self.grab
        t = self.t_of(event.x)
        if kind == "either":
            moved = t - self.start - offset
            if not moved:
                return
            kind = "end" if moved > 0 else "start"
            self.grab = (kind, offset)
        gap = min(1.0, self.duration)
        if kind == "start":
            self.start = max(0.0, min(round(t), self.end - gap))
        elif kind == "end":
            snapped = self.duration if t >= self.duration - 0.5 else round(t)
            self.end = min(self.duration, max(snapped, self.start + gap))
        else:
            length = self.end - self.start
            self.start = max(0.0, min(round(t - offset), self.duration - length))
            self.end = self.start + length
        self.draw()
        self.on_change(self.start, self.end)


class App(ctk.CTk):
    WHOLE, PART = "Whole video", "Just a part"
    VIDEO, AUDIO = "Video", "Audio only"

    def __init__(self):
        super().__init__(fg_color=BENCH)
        self.settings = self.load_settings()
        self.events: queue.Queue = queue.Queue()
        self.exe = find_tool("yt-dlp")
        self.media: Media | None = None
        self.job: Job | None = None
        self.info_proc: subprocess.Popen | None = None
        self.token = 0                  # which link the window is about right now
        self.seen_link = ""
        self.pending = None
        self.updating = False
        self.saved: list[str] = []

        self.title(APP_NAME)
        self.geometry("780x590")
        self.minsize(700, 590)
        if ICON_FILE.exists():
            self.iconbitmap(str(ICON_FILE))
        self.build()
        self.protocol("WM_DELETE_WINDOW", self.close)
        self.bind_all("<Control-KeyPress>", self.any_layout_shortcuts)
        self.show_media(None)
        self.after(80, self.pump)
        self.after(200, self.link.focus_set)
        if self.exe:
            self.read_version()
        else:
            self.say("yt-dlp isn't installed. Open a terminal and run: winget install yt-dlp.yt-dlp", BRICK)

    # ---- settings
    @staticmethod
    def load_settings() -> dict:
        settings = {"folder": str(DEFAULT_FOLDER), "resolution": 1080, "audio": "MP3", "kind": App.VIDEO}
        try:
            stored = json.loads(SETTINGS_FILE.read_text("utf-8"))
            settings.update({k: v for k, v in stored.items() if k in settings})
        except (OSError, ValueError, AttributeError):
            pass
        return settings

    def store(self, **changes) -> None:
        self.settings.update(changes)
        try:
            SETTINGS_FILE.write_text(json.dumps(self.settings, ensure_ascii=False, indent=2), "utf-8")
        except OSError:
            pass                        # remembering choices is a convenience, not a reason to stop

    # ---- layout
    def build(self) -> None:
        ui, bold = ctk.CTkFont(UI_FONT, 15), ctk.CTkFont(UI_FONT, 16, "bold")
        small = ctk.CTkFont(UI_FONT, 13)
        quiet = dict(font=ui, fg_color="transparent", text_color=INK, hover_color="#D6DFE7",
                     border_width=1, border_color="#9FB0C0", corner_radius=6, height=36)
        segment = dict(font=ui, height=36, corner_radius=6, fg_color=TRACK, unselected_color=TRACK,
                       unselected_hover_color="#B3C0CC", selected_color=INK, selected_hover_color=INK,
                       text_color=PAPER, text_color_disabled="#8A99A8", dynamic_resizing=False)
        field_style = dict(font=ui, fg_color=PAPER, text_color=INK, border_color="#9FB0C0",
                           border_width=1, corner_radius=6)

        body = ctk.CTkFrame(self, fg_color="transparent")
        body.pack(fill="both", expand=True, padx=28, pady=(24, 16))
        body.grid_columnconfigure(0, weight=1)

        row = ctk.CTkFrame(body, fg_color="transparent")
        row.grid(row=0, sticky="ew")
        row.grid_columnconfigure(0, weight=1)
        self.link = ctk.CTkEntry(row, placeholder_text="Paste a video link here", height=44,
                                 placeholder_text_color=SLATE, **field_style)
        self.link.grid(row=0, column=0, sticky="ew", padx=(0, 10))
        ctk.CTkButton(row, text="Paste", width=84, command=self.paste, **{**quiet, "height": 44}).grid(row=0, column=1)
        self.link.bind("<KeyRelease>", lambda _e: self.link_changed())
        self.link.bind("<<Paste>>", lambda _e: self.after(20, self.link_changed))
        self.link.bind("<Return>", lambda _e: self.link_changed(now=True))

        row = ctk.CTkFrame(body, fg_color="transparent")
        row.grid(row=1, sticky="ew", pady=(18, 18))
        row.grid_columnconfigure(1, weight=1)
        self.blank = ctk.CTkImage(Image.new("RGB", (448, 252), TRACK), size=(208, 117))
        self.thumb = ctk.CTkLabel(row, text="", image=self.blank, width=208, height=117)
        self.thumb.grid(row=0, column=0, rowspan=2, padx=(0, 18))
        self.name = ctk.CTkLabel(row, font=ctk.CTkFont(TEXT_FONT, 18, "bold"), text_color=INK, justify="left",
                                 anchor="sw", wraplength=480)
        self.name.grid(row=0, column=1, sticky="sew")
        self.about = ctk.CTkLabel(row, font=ctk.CTkFont(TEXT_FONT, 14), text_color=SLATE, anchor="nw")
        self.about.grid(row=1, column=1, sticky="new", pady=(4, 0))
        row.grid_rowconfigure((0, 1), weight=1)
        row.bind("<Configure>", lambda e: self.name.configure(
            wraplength=max(200, e.width / self.name._get_widget_scaling() - 240)))

        row = ctk.CTkFrame(body, fg_color="transparent")
        row.grid(row=2, sticky="ew")
        row.grid_columnconfigure(2, weight=1)
        self.kind = ctk.CTkSegmentedButton(row, values=[self.VIDEO, self.AUDIO], width=200,
                                           command=self.kind_changed, **segment)
        self.kind.set(self.settings["kind"] if self.settings["kind"] in (self.VIDEO, self.AUDIO) else self.VIDEO)
        self.kind.grid(row=0, column=0)
        self.quality = ctk.CTkOptionMenu(row, values=["-"], width=210, height=36, font=ui, dropdown_font=ui,
                                         corner_radius=6, fg_color=PAPER, button_color=PAPER,
                                         button_hover_color="#D6DFE7", text_color=INK, dropdown_fg_color=PAPER,
                                         dropdown_text_color=INK, dropdown_hover_color="#D6DFE7",
                                         command=self.quality_changed)
        self.quality.grid(row=0, column=1, padx=(12, 0))
        self.extent = ctk.CTkSegmentedButton(row, values=[self.WHOLE, self.PART], width=236,
                                             command=self.extent_changed, **segment)
        self.extent.set(self.WHOLE)
        self.extent.grid(row=0, column=3)
        self.fix_segment_text()

        self.strip = TrimStrip(body, self._get_window_scaling(), self.strip_dragged)
        self.strip.grid(row=3, sticky="ew", pady=(16, 0))

        self.times = ctk.CTkFrame(body, fg_color="transparent", height=36)
        self.times.grid(row=4, sticky="ew", pady=(4, 0))
        self.time_widgets = []
        self.start_box, self.end_box = (ctk.CTkEntry(self.times, width=92, height=34, justify="center", **field_style)
                                        for _ in range(2))
        for label, box in (("From", self.start_box), ("to", self.end_box)):
            self.time_widgets += [ctk.CTkLabel(self.times, text=label, font=ui, text_color=INK), box]
            box.bind("<KeyRelease>", lambda _e: self.times_typed())
        self.picked = ctk.CTkLabel(self.times, text="", font=ui, text_color=SLATE, height=36)

        row = ctk.CTkFrame(body, fg_color="transparent")
        row.grid(row=5, sticky="ew", pady=(16, 0))
        row.grid_columnconfigure(1, weight=1)
        ctk.CTkLabel(row, text="Save to", font=ui, text_color=INK).grid(row=0, column=0, padx=(0, 10))
        self.folder = ctk.CTkLabel(row, text="", font=ctk.CTkFont(TEXT_FONT, 14), text_color=SLATE, anchor="w")
        self.folder.grid(row=0, column=1, sticky="ew")
        self.change = ctk.CTkButton(row, text="Change", width=84, command=self.choose_folder, **quiet)
        self.change.grid(row=0, column=2, padx=(10, 8))
        ctk.CTkButton(row, text="Open folder", width=108, command=self.open_folder, **quiet).grid(row=0, column=3)
        self.show_folder()

        row = ctk.CTkFrame(body, fg_color="transparent")
        row.grid(row=6, sticky="ew", pady=(18, 0))
        row.grid_columnconfigure(1, weight=1)
        self.go = ctk.CTkButton(row, text="Download", font=bold, width=190, height=48, corner_radius=6, fg_color=INK,
                                hover_color="#2C4263", text_color=PAPER, text_color_disabled="#E8EDF1",
                                command=self.go_clicked)
        self.go.grid(row=0, column=0, padx=(0, 16))
        self.status = ctk.CTkLabel(row, text="", font=ctk.CTkFont(TEXT_FONT, 14), justify="left", anchor="w",
                                   wraplength=330)
        self.status.grid(row=0, column=1, sticky="ew")
        self.play = ctk.CTkButton(row, text="Play", width=72, command=self.play_saved, **quiet)
        self.reveal = ctk.CTkButton(row, text="Show file", width=92, command=self.reveal_saved, **quiet)

        row = ctk.CTkFrame(body, fg_color="transparent")
        row.grid(row=7, sticky="sew", pady=(14, 0))
        body.grid_rowconfigure(7, weight=1)
        self.version = ctk.CTkLabel(row, text="", font=small, text_color=SLATE)
        self.version.pack(side="left")
        self.update_button = ctk.CTkButton(row, text="Update yt-dlp", width=100, height=28, font=small,
                                           fg_color="transparent", text_color=INK, hover_color="#D6DFE7",
                                           corner_radius=6, command=self.update_ytdlp)
        self.update_button.pack(side="right")

    def fix_segment_text(self) -> None:
        """White on the chosen side, dark on the other (the widget only has one text colour)."""
        for group in (self.kind, self.extent):
            for value, button in group._buttons_dict.items():
                button.configure(text_color=PAPER if value == group.get() else INK)

    # ---- small helpers
    def say(self, text: str, color: str = SLATE) -> None:
        self.status.configure(text=text, text_color=color)

    def any_layout_shortcuts(self, event) -> str | None:
        """Tk only knows Ctrl+V on Latin keyboards. Make it work while typing Arabic too."""
        action = {86: "<<Paste>>", 67: "<<Copy>>", 88: "<<Cut>>", 65: "<<SelectAll>>"}.get(event.keycode)
        if action and event.keysym.lower() not in ("v", "c", "x", "a") and isinstance(event.widget, tk.Entry):
            event.widget.event_generate(action)
            return "break"
        return None

    def show_folder(self) -> None:
        path = self.settings["folder"]
        self.folder.configure(text=path if len(path) <= 52 else path[:20] + "…" + path[-31:])

    def show_result_buttons(self, show: bool) -> None:
        if show:
            if len(self.saved) == 1:
                self.play.grid(row=0, column=2, padx=(10, 8))
            self.reveal.grid(row=0, column=3)
        else:
            self.play.grid_remove()
            self.reveal.grid_remove()

    # ---- the link
    def paste(self) -> None:
        try:
            text = self.clipboard_get().strip()
        except tk.TclError:
            text = ""
        if not looks_like_url(text):
            self.say("The clipboard has no link. Copy the video's address first.", BRICK)
            return
        self.link.delete(0, "end")
        self.link.insert(0, text)
        self.link_changed(now=True, again=True)

    def link_changed(self, now: bool = False, again: bool = False) -> None:
        text = self.link.get().strip()
        if text == self.seen_link and not (again or (now and self.media is None)):
            return
        if self.job:
            return                      # looked at again when the download ends
        self.seen_link = text
        self.stop_reading()
        self.show_media(None)
        if self.pending:
            self.after_cancel(self.pending)
            self.pending = None
        if looks_like_url(text):
            self.pending = self.after(1 if now else 500, lambda: self.read_link(text))
        elif text:
            self.say("That isn't a full link yet. It should start with https://" if now else "")

    def stop_reading(self) -> None:
        self.token += 1
        if self.info_proc:
            threading.Thread(target=kill_tree, args=(self.info_proc,), daemon=True).start()
            self.info_proc = None

    def read_link(self, url: str) -> None:
        self.pending = None
        if not self.exe:
            return
        self.name.configure(text="Reading the link…")
        token = self.token
        args = [self.exe, "--ignore-config", "--encoding", "utf-8", "--color", "never", "--no-playlist",
                "--flat-playlist", "-J", "--", url]
        try:
            proc = subprocess.Popen(args, env=tool_env(), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                    stderr=subprocess.PIPE, creationflags=NO_WINDOW)
        except OSError as exc:
            self.events.put(("unreadable", token, str(exc)))
            return
        self.info_proc = proc

        def work():
            out, err = proc.communicate()
            try:
                data = json.loads(out.decode("utf-8", "replace"))
                media = Media.from_json(url, data)
            except (ValueError, AttributeError, TypeError, KeyError):
                self.events.put(("unreadable", token, friendly_error(err.decode("utf-8", "replace"))))
                return
            self.events.put(("media", token, media))
            if media.thumbnail and media.thumbnail.startswith("https://"):
                try:
                    with urllib.request.urlopen(media.thumbnail, timeout=15) as reply:
                        picture = Image.open(io.BytesIO(reply.read(8_000_000))).convert("RGB")
                    self.events.put(("thumb", token, ImageOps.fit(picture, (448, 252))))
                except Exception:       # a missing picture shouldn't block a download
                    pass

        threading.Thread(target=work, daemon=True).start()

    def show_media(self, media: Media | None) -> None:
        self.media = media
        self.saved = []
        self.show_result_buttons(False)
        self.say("")
        self.extent.set(self.WHOLE)
        self.fill_quality()
        if media is None:
            self.thumb.configure(image=self.blank)
            self.name.configure(text="Copy a link from YouTube or another site, then click Paste.")
            self.about.configure(text="")
            self.strip.load(None)
        else:
            title = media.title if len(media.title) <= 110 else media.title[:108] + "…"
            self.name.configure(text=title)
            facts = [media.channel] if media.channel else []
            if media.is_playlist:
                facts.append(f"playlist with {media.count} video" + ("" if media.count == 1 else "s"))
            elif media.duration:
                facts.append(format_time(round(media.duration)))
            self.about.configure(text=", ".join(facts))
            self.strip.load(media.duration)
            if media.is_live:
                self.say("This is live right now. You can download it after the stream ends.", BRICK)
            elif media.is_playlist and not media.count:
                self.say("This playlist is empty.", BRICK)
        self.refresh()

    # ---- choices
    def fill_quality(self) -> None:
        if self.kind.get() == self.AUDIO:
            self.choices = dict(AUDIO_FORMATS)
            chosen = self.settings["audio"] if self.settings["audio"] in AUDIO_FORMATS else "MP3"
        else:
            self.choices = quality_choices(self.media)
            wanted = self.settings["resolution"]
            chosen = next((k for k, v in self.choices.items() if v == wanted), next(iter(self.choices)))
        self.quality.configure(values=list(self.choices))
        self.quality.set(chosen)

    def kind_changed(self, value: str) -> None:
        self.store(kind=value)
        self.fill_quality()
        self.refresh()

    def quality_changed(self, value: str) -> None:
        if self.kind.get() == self.AUDIO:
            self.store(audio=value)
        else:
            self.store(resolution=self.choices[value])

    def can_trim(self) -> bool:
        return bool(self.media and self.media.duration and self.media.duration > 1 and not self.media.is_live)

    def extent_changed(self, value: str) -> None:
        if value == self.PART:
            length = self.media.duration
            self.strip.select(0.0, 30.0 if length > 60 else float(max(1, round(length / 2))))
            self.fill_times()
        elif self.media:
            self.strip.select(0.0, self.media.duration or 0.0)
        self.refresh()

    def strip_dragged(self, _start: float, _end: float) -> None:
        if self.extent.get() != self.PART:
            self.extent.set(self.PART)
        self.fill_times()
        self.refresh()

    def fill_times(self) -> None:
        for box, value in ((self.start_box, self.strip.start), (self.end_box, self.strip.end)):
            box.configure(state="normal")
            box.delete(0, "end")
            box.insert(0, format_time(value))

    def typed_part(self) -> tuple[float, float] | str:
        """The part in the two boxes, or what is wrong with it."""
        start, end = parse_time(self.start_box.get()), parse_time(self.end_box.get())
        if start is None or end is None:
            return "Write times like 1:30"
        limit = self.media.duration
        if end > limit + 0.95:
            return f"The video ends at {format_time(limit)}"
        end = min(end, limit)
        if end <= start:
            return "The end must be after the start"
        return start, end

    def times_typed(self) -> None:
        part = self.typed_part()
        if not isinstance(part, str):
            self.strip.select(*part)
        self.refresh()

    def refresh(self) -> None:
        """Make every control match the current state."""
        busy, media = self.job is not None, self.media
        ready = bool(media and self.exe and media.count and not media.is_live and not self.updating)
        trimming = self.extent.get() == self.PART
        part = self.typed_part() if trimming and media else None

        for widget in self.time_widgets + [self.picked]:
            widget.pack_forget()
        if trimming:
            for widget in self.time_widgets:
                widget.pack(side="left", padx=(0, 10))
            bad = isinstance(part, str)
            self.picked.configure(text=part if bad else f"{spoken_length(round(part[1] - part[0], 1))} selected",
                                  text_color=BRICK if bad else SLATE)
            self.picked.pack(side="left", padx=(6, 0))
            ready = ready and not bad
        else:
            hint = "Drag either end of the bar to keep just a part." if self.can_trim() and not busy else ""
            self.picked.configure(text=hint, text_color=SLATE)
            self.picked.pack(side="left")

        off = "disabled" if busy else "normal"
        for widget in (self.link, self.kind, self.quality, self.change, self.start_box, self.end_box):
            widget.configure(state=off)
        self.extent.configure(state="normal" if self.can_trim() and not busy else "disabled")
        self.fix_segment_text()
        self.strip.locked = busy or not self.can_trim()
        self.strip.draw()
        self.update_button.configure(state="disabled" if busy or self.updating or not self.exe else "normal")

        if busy:
            self.go.configure(text="Cancel", state="normal", fg_color=SLATE)
        else:
            what = "Download"
            if media and media.is_playlist and media.count > 1:
                what = f"Download {media.count} videos" if self.kind.get() == self.VIDEO else f"Download {media.count} tracks"
            elif trimming:
                what = "Download this part"
            self.go.configure(text=what, state="normal" if ready else "disabled", fg_color=INK if ready else "#8FA0B1")

    # ---- downloading
    def go_clicked(self) -> None:
        if self.job:
            self.say("Stopping…")
            self.go.configure(state="disabled")
            threading.Thread(target=self.job.cancel, daemon=True).start()
            return
        part = self.typed_part() if self.extent.get() == self.PART else None
        if isinstance(part, str):
            return
        choice = self.choices[self.quality.get()]
        audio = choice if self.kind.get() == self.AUDIO else None
        request = Request(self.media, self.settings["folder"], audio, None if audio else choice, part)
        token = self.token
        self.saved = []
        self.show_result_buttons(False)
        self.job = Job(self.exe, request, lambda kind, data: self.events.put((kind, token, data)))
        self.strip.show_progress(0.0)
        self.say("Starting…")
        self.refresh()
        self.job.start()

    def job_ended(self, text: str, color: str, progress: float | None = None) -> None:
        self.job = None
        self.strip.show_progress(progress)
        self.refresh()
        self.say(text, color)

    def handle(self, kind: str, token: int, data) -> None:
        if kind == "version":
            self.version.configure(text=f"yt-dlp {data}" if data else "")
        elif kind == "updated":
            self.updating = False
            self.read_version()
            self.refresh()
            self.say(*data)
        elif token != self.token:
            return                      # about a link that has since been replaced
        elif kind == "media":
            self.info_proc = None
            self.show_media(data)
        elif kind == "unreadable":
            self.info_proc = None
            self.show_media(None)
            self.name.configure(text="That link didn't work")
            self.say(data, BRICK)
        elif kind == "thumb":
            self.thumb.configure(image=ctk.CTkImage(data, size=(208, 117)))
        elif kind == "progress" and self.job and not self.job.cancelled:
            self.strip.show_progress(data[0])
            self.say(f"{data[0]:.0%}  {data[1]}")
        elif kind == "cancelled":
            self.job_ended("Cancelled. Nothing was saved." if not self.media.is_playlist
                           else "Cancelled. Videos that had finished are in the folder.", SLATE)
        elif kind == "failed":
            self.job_ended(data, BRICK)
        elif kind == "done":
            self.saved, existed, some_failed = data
            if self.media.is_playlist:
                text = f"Saved {len(self.saved)} of {self.media.count}"
                text += ". The others couldn't be downloaded." if some_failed else "."
            else:
                text = "You already have this one." if existed else "Saved."
            self.job_ended(text, FERN, 1.0)
            self.show_result_buttons(True)

    def pump(self) -> None:
        try:
            while True:
                self.handle(*self.events.get_nowait())
        except queue.Empty:
            pass
        self.after(80, self.pump)

    # ---- files
    def choose_folder(self) -> None:
        start = self.settings["folder"]
        folder = filedialog.askdirectory(initialdir=start if os.path.isdir(start) else str(HERE.parent),
                                         title="Choose where to save")
        if folder:
            self.store(folder=os.path.normpath(folder))
            self.show_folder()

    def open_folder(self) -> None:
        try:
            os.makedirs(self.settings["folder"], exist_ok=True)
            os.startfile(self.settings["folder"])
        except OSError:
            self.say("Can't open that folder. Choose another one with Change.", BRICK)

    def play_saved(self) -> None:
        try:
            os.startfile(self.saved[0])
        except OSError:
            self.say("That file has been moved or deleted.", BRICK)

    def reveal_saved(self) -> None:
        if os.path.exists(self.saved[0]):
            subprocess.Popen(f'explorer /select,"{self.saved[0]}"')
        else:
            self.say("That file has been moved or deleted.", BRICK)

    # ---- yt-dlp itself
    def ytdlp_version(self) -> str:
        try:
            return subprocess.run([self.exe, "--version"], capture_output=True, text=True, timeout=60,
                                  creationflags=NO_WINDOW).stdout.strip()
        except (OSError, subprocess.SubprocessError):
            return ""

    def read_version(self) -> None:
        threading.Thread(target=lambda: self.events.put(("version", 0, self.ytdlp_version())), daemon=True).start()

    def update_ytdlp(self) -> None:
        self.updating = True
        self.refresh()
        self.say("Looking for a newer yt-dlp…")

        def work():
            before = self.ytdlp_version()
            try:
                code = subprocess.run(
                    ["winget", "upgrade", "--id", "yt-dlp.yt-dlp", "--exact", "--silent", "--disable-interactivity",
                     "--accept-source-agreements", "--accept-package-agreements"],
                    capture_output=True, timeout=600, creationflags=NO_WINDOW).returncode & 0xFFFFFFFF
            except (OSError, subprocess.SubprocessError):
                code = -1
            self.exe = find_tool("yt-dlp") or self.exe
            after = self.ytdlp_version()
            if after and after != before:
                result = (f"Updated yt-dlp to {after}.", FERN)
            elif code in (0, 0x8A15002B):   # 0x8A15002B: winget found nothing newer
                result = ("You already have the newest yt-dlp.", FERN)
            else:
                result = ("The update didn't work. In a terminal, run: winget upgrade yt-dlp.yt-dlp", BRICK)
            self.events.put(("updated", 0, result))

        threading.Thread(target=work, daemon=True).start()

    def close(self) -> None:
        if self.job:
            if not messagebox.askyesno(APP_NAME, "A download is running. Stop it and close?", parent=self):
                return
            if self.job:
                self.job.cancel()
                self.job.join(6)
        kill_tree(self.info_proc)
        self.destroy()


def main() -> None:
    ctypes.windll.shell32.SetCurrentProcessExplicitAppUserModelID("YTClips.App")
    ctk.set_appearance_mode("light")
    App().mainloop()


if __name__ == "__main__":
    main()
