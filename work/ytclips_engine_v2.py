"""YT Clips engine: everything that talks to yt-dlp. No window code here."""
from __future__ import annotations

import glob
import os
import re
import shutil
import subprocess
import tempfile
import threading
import time
from dataclasses import dataclass, field

NO_WINDOW = subprocess.CREATE_NO_WINDOW

LADDER = [2160, 1440, 1080, 720, 480, 360]
AUDIO_FORMATS = {"MP3": "mp3", "M4A": "m4a"}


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


def format_time(seconds: float) -> str:
    tenths = round(seconds * 10)
    whole, tenth = divmod(tenths, 10)
    h, rest = divmod(whole, 3600)
    m, s = divmod(rest, 60)
    text = f"{h}:{m:02}:{s:02}" if h else f"{m}:{s:02}"
    return f"{text}.{tenth}" if tenth else text


def name_time(seconds: float) -> str:
    """A time that is allowed in a file name: 1m30s, 1h02m03.5s."""
    *hours, m, s = format_time(seconds).split(":")
    return "".join(f"{h}h" for h in hours) + f"{m}m{s}s"


@dataclass
class Stream:
    """An address the preview can play directly, with the headers the site expects."""
    url: str
    headers: dict[str, str]
    type: str
    ready_at: float = 0         # YouTube refuses some streams for the first few seconds

    @classmethod
    def of(cls, f: dict, kind: str) -> "Stream":
        headers = dict(f.get("http_headers") or {})
        if f.get("cookies"):            # yt-dlp writes these as a Set-Cookie style list
            pairs = re.findall(r"(?:^|;\s*)([^=;\s]+)=(\"[^\"]*\"|[^;]*)", f["cookies"])
            headers["Cookie"] = "; ".join(f"{k}={v.strip(chr(34))}" for k, v in pairs
                                          if k.lower() not in ("domain", "path", "expires", "secure", "version"))
        ext = {"m4v": "mp4", "mov": "mp4", "m4a": "mp4", "mp3": "mpeg", "opus": "ogg"}.get(f.get("ext"), f.get("ext"))
        return cls(f["url"], headers, f"{kind}/{ext}", f.get("available_at") or 0)


def pick_streams(formats: list[dict], has_video: bool) -> tuple[Stream | None, Stream | None]:
    """A small picture-with-sound stream to watch, and a small sound stream to draw the wave from."""
    direct = [f for f in formats if f.get("protocol") in ("http", "https") and f.get("url") and not f.get("has_drm")]
    language = lambda f: f.get("language_preference") or -1
    sound = [f for f in direct if f.get("vcodec") == "none" and f.get("acodec") != "none"
             and f.get("ext") in ("m4a", "mp3", "webm", "ogg", "opus") and "drc" not in str(f.get("format_id"))]
    smallest = min(sound, key=lambda f: (-language(f), f.get("abr") or f.get("tbr") or 999), default=None)
    wave = Stream.of(smallest, "audio") if smallest else None
    if not has_video:
        best = max(sound, key=lambda f: (language(f), f.get("abr") or f.get("tbr") or 0), default=None)
        return (Stream.of(best, "audio") if best else None), wave

    side = lambda f: min(f.get("width") or 9999, f.get("height") or 9999) % 9999 or 360
    both = [f for f in direct if f.get("vcodec") != "none" and f.get("acodec") != "none"
            and f.get("ext") in ("mp4", "webm", "m4v", "mov")
            and not re.match(r"hev|hvc|h265|bytevc|dv", f.get("vcodec") or "")]
    small = [f for f in both if side(f) <= 480]
    pick = max(small, key=side) if small else min(both, key=side, default=None)
    watch = Stream.of(pick, "video") if pick else None
    return watch, wave or watch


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
    has_video: bool = True
    sound_in_video: bool = False    # TikTok's separate "audio" is the song, not what you hear in the video
    entries: list[dict] = field(default_factory=list)       # a playlist's videos
    watch: Stream | None = None
    wave: Stream | None = None

    @classmethod
    def from_json(cls, url: str, d: dict) -> "Media":
        sound_in_video = (d.get("extractor_key") or "").lower().startswith("tiktok")
        if d.get("_type") == "playlist":
            thumbs = [t.get("url") for t in d.get("thumbnails") or [] if t.get("url")]
            return cls(url, d.get("title") or "Playlist", d.get("uploader") or d.get("channel") or "",
                       thumbnail=thumbs[-1] if thumbs else None, count=count_entries(d), is_playlist=True,
                       entries=list_entries(d), sound_in_video=sound_in_video)
        # yt-dlp measures "resolution" by the shorter side, so vertical videos match too.
        formats = d.get("formats") or []
        has_video = not formats or any(f.get("vcodec") != "none" and f.get("protocol") != "mhtml" for f in formats)
        if sound_in_video and has_video:
            formats = [f for f in formats if f.get("vcodec") != "none"]
        watch, wave = pick_streams(formats, has_video)
        sizes = {min(f["width"], f["height"]) for f in formats
                 if f.get("width") and f.get("height") and f.get("vcodec") != "none"}
        return cls(url, d.get("title") or "Untitled", d.get("uploader") or d.get("channel") or "",
                   d.get("duration"), d.get("thumbnail"), sorted(sizes, reverse=True),
                   is_live=bool(d.get("is_live")), has_video=has_video, sound_in_video=sound_in_video,
                   watch=watch, wave=wave)


def count_entries(d: dict) -> int:
    """Videos in a playlist. A channel is a playlist of playlists."""
    entries = d.get("entries") or []
    return sum(count_entries(e) if e and e.get("entries") else 1 for e in entries)


def list_entries(d: dict) -> list[dict]:
    found = []
    for e in d.get("entries") or []:
        if e and e.get("entries"):
            found += list_entries(e)
        elif e:
            found.append({"title": e.get("title") or "Untitled", "duration": e.get("duration"),
                          "url": e.get("url") or e.get("webpage_url") or ""})
    return found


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
        name += " " + "-".join(name_time(t) for t in req.clip)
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
        first = "ba[ext=m4a]/ba/b" if req.audio == "m4a" or req.clip else "ba/b"
        if req.media.sound_in_video:
            first = "b/ba"
        args += ["-f", first, "-x", "--audio-format", req.audio, "--audio-quality", "0", "--embed-metadata"]
    else:
        # H.264 + AAC in MP4 opens in every player and editor; other codecs only when needed.
        res = f"res:{req.resolution}" if req.resolution else "res"
        args += ["-S", f"{res},fps,vcodec:h264,acodec:m4a", "--merge-output-format", "mp4"]
    if req.clip:
        args += ["--download-sections", f"*{req.clip[0]:g}-{req.clip[1]:g}"]
        # Without this, cuts snap to the nearest block of the file: up to 10 seconds off for WebM sound.
        args.append("--force-keyframes-at-cuts")
        if req.audio:
            args += ["--downloader-args", "ffmpeg_o:-b:a 256k"]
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
    (r"ip address is blocked", "The site refused this link. The video may be removed, or blocked where you are."),
    (r"--cookies|log.?in required|logged.?in", "This post has no video, or it only opens for signed-in accounts. "
                                               "YT Clips doesn't sign in."),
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
