"""YT Clips: watch a video, choose the part to keep, download it.

The window is a web page (ytclips_ui_v2.html) shown by Windows' own WebView2. This file is what is
behind it: a tiny server that only this PC and only this page can reach, the preview and the downloads.
"""
from __future__ import annotations

import array
import ctypes
import json
import os
import queue
import re
import secrets
import shutil
import subprocess
import tempfile
import threading
import time
import urllib.request
from http.client import HTTPException
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import webview

import ytclips_engine_v2 as engine
from ytclips_engine_v2 import NO_WINDOW, Job, Media, Request, Stream, find_tool, format_time, kill_tree

APP_NAME = "YT Clips"
HERE = Path(__file__).resolve().parent
SETTINGS_FILE = HERE / "ytclips_settings.json"
PAGE_FILE = HERE / "ytclips_ui_v2.html"
ICON_FILE = HERE / "ytclips_icon_v3.ico"
DEFAULT_FOLDER = HERE.parent / "output"
SHADOW = "#13252B"                      # the page's background, also used for the title bar

VIDEO, AUDIO = "Video", "Audio only"
PIECE = 8 * 1024 * 1024                 # sites slow down long single requests, so ask in pieces
CSP = ("default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'unsafe-inline'; img-src https: data:; "
       "media-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'")


class App:
    def __init__(self):
        self.secret = secrets.token_urlsafe(24)
        self.settings = self.load_settings()
        self.exe = find_tool("yt-dlp")
        self.version = ""
        self.updating = False
        self.window: webview.Window | None = None
        self.listeners: list[queue.Queue] = []
        self.lock = threading.RLock()

        self.n = 0                      # which link the window is about right now
        self.newest = 0
        self.media: Media | None = None
        self.made: str | None = None    # preview file, when the site has no stream to play directly
        self.making: Job | None = None
        self.preview_dir: str | None = None
        self.helpers: list[subprocess.Popen] = []

        self.records: dict[int, dict] = {}
        self.requests: dict[int, Request] = {}
        self.running: tuple[int, Job] | None = None
        self.waiting: queue.Queue[int] = queue.Queue()

        self.server = Server(("127.0.0.1", 0), Handler)
        self.server.app = self
        self.address = f"http://127.0.0.1:{self.server.server_port}/{self.secret}/"
        for work in (self.server.serve_forever, self.download_loop, self.read_version):
            threading.Thread(target=work, daemon=True).start()

    # ---- settings and messages to the page
    @staticmethod
    def load_settings() -> dict:
        settings = {"folder": str(DEFAULT_FOLDER), "resolution": 1080, "audio": "MP3", "kind": VIDEO, "volume": 0.8}
        try:
            stored = json.loads(SETTINGS_FILE.read_text("utf-8"))
            settings.update({k: v for k, v in stored.items() if k in settings})
        except (OSError, ValueError, AttributeError):
            pass
        return settings

    def store(self, changes: dict) -> None:
        self.settings.update({k: v for k, v in changes.items() if k in self.settings})
        try:
            SETTINGS_FILE.write_text(json.dumps(self.settings, ensure_ascii=False, indent=2), "utf-8")
        except OSError:
            pass                        # remembering choices is a convenience, not a reason to stop

    def tell(self, type_: str, **data) -> None:
        for listener in list(self.listeners):
            listener.put({"type": type_, **data})

    # ---- reading a link
    def api_state(self, _d) -> dict:
        return {"settings": self.settings, "version": self.version, "ready": bool(self.exe),
                "jobs": list(self.records.values())}

    def api_read(self, d) -> None:
        n = int(d["n"])
        with self.lock:
            if n <= self.newest:        # two links pasted quickly can arrive in the wrong order
                return
            self.newest = n
            self.drop_media()
            self.n = n
        threading.Thread(target=self.read_link, args=(n, str(d["url"]).strip()), daemon=True).start()

    def drop_media(self) -> None:
        with self.lock:
            self.n = -1
            helpers, self.helpers = self.helpers, []
            making, self.making = self.making, None
            folder, self.preview_dir = self.preview_dir, None
            self.media = self.made = None

        def clear():
            for proc in helpers:
                kill_tree(proc)
            if making:
                making.cancel()
                making.join(6)
            if folder:
                Job.clean(folder)
        # not a daemon: closing the window waits for the preview files to be removed
        threading.Thread(target=clear).start()

    def helper(self, n: int, args: list[str], **options) -> subprocess.Popen | None:
        """Start a background program that is stopped as soon as the link changes."""
        proc = subprocess.Popen(args, env=engine.tool_env(), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                creationflags=NO_WINDOW, **options)
        with self.lock:
            if n == self.n:
                self.helpers.append(proc)
                return proc
        kill_tree(proc)
        return None

    def read_link(self, n: int, url: str) -> None:
        def fail(text):
            if n == self.n:
                self.tell("unreadable", n=n, text=text)

        if not self.exe:
            return fail("yt-dlp isn't installed. Open a terminal and run: winget install yt-dlp.yt-dlp")
        if not engine.looks_like_url(url):
            return fail("That isn't a full link. It should start with https://")
        try:
            proc = self.helper(n, [self.exe, "--ignore-config", "--encoding", "utf-8", "--color", "never",
                                   "--no-playlist", "--flat-playlist", "-J", "--", url], stderr=subprocess.PIPE)
        except OSError as exc:
            return fail(str(exc))
        if not proc:
            return
        out, err = proc.communicate()
        try:
            media = Media.from_json(url, json.loads(out.decode("utf-8", "replace")))
        except (ValueError, AttributeError, TypeError, KeyError):
            return fail(engine.friendly_error(err.decode("utf-8", "replace")))
        with self.lock:
            if n != self.n:
                return
            self.media = media
        playable = not media.is_playlist and not media.is_live
        self.tell("media", n=n, title=media.title, channel=media.channel, duration=media.duration,
                  thumbnail=media.thumbnail if (media.thumbnail or "").startswith("https://") else None,
                  qualities=[{"label": k, "value": v} for k, v in engine.quality_choices(media).items()],
                  playlist=media.is_playlist, count=media.count, entries=media.entries[:500], live=media.is_live,
                  hasVideo=media.has_video, stream=bool(playable and media.watch))
        if not playable:
            return
        if media.watch:
            self.draw_wave(n, f"{self.address}wave/{n}")
        else:
            self.make_preview(n)

    # ---- preview
    def api_preview_failed(self, d) -> None:
        self.make_preview(int(d["n"]))

    def make_preview(self, n: int) -> None:
        """The site has nothing the window can play directly: fetch a small copy to watch instead."""
        with self.lock:
            if n != self.n or self.making or self.made or not self.media:
                return
            media, folder = self.media, tempfile.mkdtemp(prefix="ytclips-preview-")
            self.preview_dir = folder
            request = Request(media, folder, None if media.has_video else "m4a", 360)
            self.making = Job(self.exe, request, lambda kind, data: self.preview_event(n, kind, data))
            self.making.start()

    def preview_event(self, n: int, kind: str, data) -> None:
        if n != self.n:
            return
        if kind == "progress":
            self.tell("preview", n=n, state="making", fraction=data[0])
        elif kind == "done":
            self.made = data[0][0]
            self.tell("preview", n=n, state="ready")
            threading.Thread(target=self.draw_wave, args=(n, self.made), daemon=True).start()
        elif kind == "failed":
            self.tell("preview", n=n, state="none")

    def draw_wave(self, n: int, source: str) -> None:
        """Loudness along the video, so speech and silence can be seen on the timeline."""
        ffmpeg, media = find_tool("ffmpeg"), self.media
        length = media and (media.duration or self.measure(source))
        if not ffmpeg or not length:
            return
        bars, rate = 1200, 4000
        size = max(1, int(length * rate / bars)) * 2
        try:
            proc = self.helper(n, [ffmpeg, "-v", "error", "-nostdin", "-i", source, "-vn", "-ac", "1", "-ar", str(rate),
                                   "-f", "s16le", "-"], stderr=subprocess.DEVNULL)
        except OSError:
            return
        peaks, shown = [], time.monotonic()
        while proc and (piece := proc.stdout.read(size)):
            samples = array.array("h", piece[:len(piece) // 2 * 2])
            if samples:
                peaks.append(max(max(samples), -min(samples)))
            if time.monotonic() - shown > 0.6:
                shown = time.monotonic()
                self.tell("wave", n=n, peaks=peaks, bars=bars)
        if peaks and n == self.n:
            self.tell("wave", n=n, peaks=peaks[:bars], bars=bars)

    @staticmethod
    def measure(source: str) -> float:
        """The length in seconds, for sites that don't tell (Instagram)."""
        try:
            return float(subprocess.run(
                [find_tool("ffprobe") or "ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0",
                 source], capture_output=True, text=True, timeout=40, creationflags=NO_WINDOW).stdout)
        except (OSError, ValueError, subprocess.SubprocessError):
            return 0

    # ---- downloads, one after the other
    def api_download(self, d) -> dict:
        media = self.media
        if not media or int(d["n"]) != self.n:
            return {"error": "Paste the link again, then download."}
        audio = engine.AUDIO_FORMATS.get(d.get("audio")) if d.get("kind") == AUDIO or not media.has_video else None
        if d.get("kind") == AUDIO or not media.has_video:
            audio = audio or "mp3"
        resolution = int(d["resolution"]) if d.get("resolution") and not audio else None
        clip = (float(d["start"]), float(d["end"])) if d.get("end") is not None else None
        if clip and not 0 <= clip[0] < clip[1]:
            return {"error": "The end must be after the start."}
        what = audio.upper() if audio else (f"{resolution}p" if resolution else "best quality")
        if media.is_playlist:
            detail = f"{media.count} {'tracks' if audio else 'videos'}, {what}"
        else:
            detail = (f"{format_time(clip[0])} to {format_time(clip[1])}" if clip else "Whole video") + f", {what}"
        with self.lock:
            id_ = len(self.records) + 1
            self.requests[id_] = Request(media, self.settings["folder"], audio, resolution, clip)
            self.records[id_] = {"id": id_, "title": media.title, "detail": detail}
        self.queue_up(id_)
        return {"id": id_}

    def queue_up(self, id_: int) -> None:
        self.update_record(id_, state="waiting", fraction=0, text="Waiting for its turn", files=[])
        self.waiting.put(id_)

    def update_record(self, id_: int, **changes) -> None:
        self.records[id_].update(changes)
        self.tell("job", job=dict(self.records[id_]))

    def download_loop(self) -> None:
        while True:
            id_ = self.waiting.get()
            with self.lock:
                if self.records[id_]["state"] != "waiting" or self.updating:
                    if self.updating:           # yt-dlp is being replaced: try again in a moment
                        threading.Timer(1, self.waiting.put, (id_,)).start()
                    continue
                job = Job(self.exe, self.requests[id_], lambda kind, data, i=id_: self.job_event(i, kind, data))
                self.running = (id_, job)
                self.records[id_]["state"] = "running"
            self.update_record(id_, text="Starting")
            job.start()
            job.join()
            self.running = None

    def job_event(self, id_: int, kind: str, data) -> None:
        playlist = self.requests[id_].media.is_playlist
        if kind == "progress":
            now = time.monotonic()
            if now - getattr(self, "last_shown", 0) > 0.1 or data[0] >= 1:
                self.last_shown = now
                self.update_record(id_, fraction=data[0], text=data[1])
        elif kind == "cancelled":
            self.update_record(id_, state="cancelled", text="Cancelled. Finished videos are in the folder." if playlist
                               else "Cancelled. Nothing was saved.")
        elif kind == "failed":
            self.update_record(id_, state="failed", text=data)
        elif kind == "done":
            files, existed, some_failed = data
            text = "You already have this one" if existed else "Saved"
            if playlist:
                text = f"Saved {len(files)} of {self.requests[id_].media.count}"
                text += ". The others couldn't be downloaded." if some_failed else ""
            self.update_record(id_, state="done", fraction=1, text=text, files=files)

    def api_cancel(self, d) -> None:
        id_ = int(d["id"])
        with self.lock:
            running = self.running if self.running and self.running[0] == id_ else None
            if not running and self.records[id_]["state"] == "waiting":
                self.update_record(id_, state="cancelled", text="Cancelled. Nothing was saved.")
        if running:
            self.update_record(id_, text="Stopping")
            running[1].cancel()

    def api_retry(self, d) -> None:
        if self.records[int(d["id"])]["state"] in ("failed", "cancelled"):
            self.queue_up(int(d["id"]))

    # ---- files and folders
    def saved_file(self, d) -> str | None:
        files = self.records[int(d["id"])].get("files") or [""]
        return files[0] if os.path.exists(files[0]) else None

    def api_play(self, d) -> dict:
        path = self.saved_file(d)
        if not path:
            return {"error": "That file has been moved or deleted."}
        os.startfile(path)
        return {}

    def api_reveal(self, d) -> dict:
        path = self.saved_file(d)
        if not path:
            return {"error": "That file has been moved or deleted."}
        subprocess.Popen(f'explorer /select,"{path}"')
        return {}

    def api_open_folder(self, _d) -> dict:
        try:
            os.makedirs(self.settings["folder"], exist_ok=True)
            os.startfile(self.settings["folder"])
            return {}
        except OSError:
            return {"error": "Can't open that folder. Choose another one with Change."}

    def api_choose_folder(self, _d) -> dict:
        now = self.settings["folder"]
        picked = self.window.create_file_dialog(webview.FileDialog.FOLDER,
                                                directory=now if os.path.isdir(now) else str(HERE.parent))
        if picked:
            self.store({"folder": os.path.normpath(picked[0])})
        return {"folder": self.settings["folder"]}

    def api_settings(self, d) -> None:
        d.pop("folder", None)           # only the folder dialog changes the folder
        self.store(d)

    def api_clipboard(self, _d) -> dict:
        return {"text": clipboard_text()}

    # ---- yt-dlp itself
    def tool_version(self) -> str:
        try:
            return subprocess.run([self.exe, "--version"], capture_output=True, text=True, timeout=60,
                                  creationflags=NO_WINDOW).stdout.strip()
        except (OSError, TypeError, subprocess.SubprocessError):
            return ""

    def read_version(self) -> None:
        self.version = self.tool_version()
        self.tell("tool", version=self.version)

    def api_update(self, _d) -> dict:
        with self.lock:
            if self.running or not self.waiting.empty():
                return {"error": "Wait for the downloads to finish, then update."}
            if self.updating:
                return {}
            self.updating = True
        threading.Thread(target=self.update_tool, daemon=True).start()
        return {}

    def update_tool(self) -> None:
        before = self.tool_version()
        try:
            code = subprocess.run(
                ["winget", "upgrade", "--id", "yt-dlp.yt-dlp", "--exact", "--silent", "--disable-interactivity",
                 "--accept-source-agreements", "--accept-package-agreements"],
                capture_output=True, timeout=600, creationflags=NO_WINDOW).returncode & 0xFFFFFFFF
        except (OSError, subprocess.SubprocessError):
            code = -1
        self.exe = find_tool("yt-dlp") or self.exe
        self.version = after = self.tool_version()
        good = True
        if after and after != before:
            text = f"Updated yt-dlp to {after}."
        elif code in (0, 0x8A15002B):   # 0x8A15002B: winget found nothing newer
            text = "You already have the newest yt-dlp."
        else:
            good, text = False, "The update didn't work. In a terminal, run: winget upgrade yt-dlp.yt-dlp"
        self.updating = False
        self.tell("tool", version=after, text=text, good=good)

    # ---- window
    def style_window(self) -> None:
        """Make the title bar the same dark colour as the page (Windows 11)."""
        try:
            handle = self.window.native.Handle.ToInt64()
            r, g, b = (int(SHADOW[i:i + 2], 16) for i in (1, 3, 5))
            for attribute, value in ((20, 1), (35, r | g << 8 | b << 16)):
                ctypes.windll.dwmapi.DwmSetWindowAttribute(ctypes.c_void_p(handle), attribute,
                                                           ctypes.byref(ctypes.c_int(value)), 4)
        except Exception:               # older Windows: keep the normal title bar
            pass

    def busy(self) -> bool:
        return any(r["state"] in ("running", "waiting") for r in self.records.values())

    def on_closing(self) -> bool:
        if self.busy():
            yes_no_question = 0x4 | 0x20 | 0x40000      # yes/no, question mark, on top
            if ctypes.windll.user32.MessageBoxW(0, "A download is running. Stop it and close?", APP_NAME,
                                                yes_no_question) != 6:
                return False
        return True

    def shut_down(self) -> None:
        for record in self.records.values():
            if record["state"] == "waiting":
                record["state"] = "cancelled"
        if running := self.running:
            running[1].cancel()
            running[1].join(6)
        self.drop_media()


def clipboard_text() -> str:
    user, kernel = ctypes.windll.user32, ctypes.windll.kernel32
    user.GetClipboardData.restype = kernel.GlobalLock.restype = ctypes.c_void_p
    kernel.GlobalLock.argtypes = kernel.GlobalUnlock.argtypes = [ctypes.c_void_p]
    for _ in range(5):                  # another program may be holding it for a moment
        if user.OpenClipboard(None):
            try:
                handle = user.GetClipboardData(13)      # 13: Unicode text
                if not handle or not (pointer := kernel.GlobalLock(handle)):
                    return ""
                try:
                    return ctypes.wstring_at(pointer)[:4000]
                finally:
                    kernel.GlobalUnlock(handle)
            finally:
                user.CloseClipboard()
        time.sleep(0.05)
    return ""


# ---------------------------------------------------------------- the page's server

class PlayerGone(Exception):
    """The player closed the connection, usually because it jumped to another moment."""


class Server(ThreadingHTTPServer):
    daemon_threads = True
    app: App

    def handle_error(self, request, client_address):
        pass                            # the player drops connections whenever it seeks


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server: Server

    def log_message(self, *_args):
        pass

    def route(self) -> str | None:
        """The path after the secret, or None for anyone who doesn't know it."""
        parts = self.path.split("?")[0].split("/", 2)
        if len(parts) == 3 and secrets.compare_digest(parts[1].encode(), self.server.app.secret.encode()):
            return parts[2]
        self.reply(404, b"", "text/plain")
        return None

    def reply(self, status: int, body: bytes, type_: str, **headers) -> None:
        self.send_response(status)
        self.send_header("Content-Type", type_)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        for name, value in headers.items():
            self.send_header(name.replace("_", "-"), value)
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self) -> None:
        route = self.route()
        if route is None:
            return
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        action = getattr(self.server.app, "api_" + route.removeprefix("api/"), None)
        if not action:
            return self.reply(404, b"", "text/plain")
        try:
            result = action(json.loads(body or b"{}")) or {}
        except (KeyError, ValueError, TypeError, OSError) as exc:
            result = {"error": f"That didn't work: {exc}"}
        self.reply(200, json.dumps(result).encode(), "application/json")

    def do_GET(self) -> None:
        route, app = self.route(), self.server.app
        if route is None:
            return
        if route == "":
            return self.reply(200, PAGE_FILE.read_bytes(), "text/html; charset=utf-8", Content_Security_Policy=CSP)
        if route == "events":
            return self.send_events()
        kind, _, n = route.partition("/")
        media = app.media
        if kind in ("preview", "wave") and media and n == str(app.n):
            if kind == "preview" and app.made:
                return self.send_file(app.made, "video/mp4" if media.has_video else "audio/mp4")
            stream = media.watch if kind == "preview" else media.wave
            if stream:
                return self.send_stream(stream)
        self.reply(404, b"", "text/plain")

    def send_events(self) -> None:
        mine: queue.Queue = queue.Queue()
        self.server.app.listeners.append(mine)
        self.close_connection = True
        try:
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Connection", "close")
            self.end_headers()
            while True:
                try:
                    text = "data: " + json.dumps(mine.get(timeout=15))
                except queue.Empty:
                    text = ": still here"
                self.wfile.write((text + "\n\n").encode())
                self.wfile.flush()
        finally:
            self.server.app.listeners.remove(mine)

    def wanted_range(self) -> tuple[int, int | None, bool]:
        match = re.match(r"bytes=(\d+)-(\d*)", self.headers.get("Range") or "")
        return (int(match[1]), int(match[2]) if match[2] else None, True) if match else (0, None, False)

    def start_media(self, type_: str, first: int, last: int, total: int, partial: bool) -> None:
        self.send_response(206 if partial else 200)
        self.send_header("Content-Type", type_)
        self.send_header("Accept-Ranges", "bytes")
        self.send_header("Content-Length", str(last - first + 1))
        if partial:
            self.send_header("Content-Range", f"bytes {first}-{last}/{total}")
        self.end_headers()

    def send_file(self, path: str, type_: str) -> None:
        first, last, partial = self.wanted_range()
        total = os.path.getsize(path)
        last = total - 1 if last is None else min(last, total - 1)
        if first > last:
            return self.reply(416, b"", "text/plain", Content_Range=f"bytes */{total}")
        self.start_media(type_, first, last, total, partial)
        with open(path, "rb") as file:
            file.seek(first)
            left = last - first + 1
            while left > 0 and (data := file.read(min(left, 256 * 1024))):
                self.wfile.write(data)
                left -= len(data)

    def pass_on(self, data: bytes) -> None:
        try:
            self.wfile.write(data)
        except OSError as exc:
            raise PlayerGone from exc

    def send_stream(self, stream: Stream) -> None:
        """Pass a site's stream on to the player, with the headers the site wants to see."""
        first, last, partial = self.wanted_range()
        at, started, failures = first, False, 0
        while last is None or at <= last:
            before, whole, code = at, False, 0
            stop = at + PIECE - 1 if last is None else min(at + PIECE - 1, last)
            request = urllib.request.Request(stream.url, headers={
                **stream.headers, "Accept-Encoding": "identity", "Range": f"bytes={at}-{stop}"})
            try:
                with urllib.request.urlopen(request, timeout=10) as source:
                    total = re.search(r"/(\d+)$", source.headers.get("Content-Range") or "")
                    whole = source.status != 206 or not total       # this site only sends the whole thing
                    if whole and started:
                        break
                    if whole:
                        self.close_connection = started = True
                        self.send_response(200)
                        self.send_header("Content-Type", stream.type)
                        if size := source.headers.get("Content-Length"):
                            self.send_header("Content-Length", size)
                        self.send_header("Connection", "close")
                        self.end_headers()
                    elif not started:
                        size = int(total[1])
                        last = size - 1 if last is None else min(last, size - 1)
                        self.start_media(stream.type, first, last, size, partial)
                        started = True
                    while data := source.read(64 * 1024):
                        self.pass_on(data)
                        at += len(data)
            except (OSError, HTTPException) as exc:
                code = getattr(exc, "code", 0)
            if whole:
                return
            if code == 403 and time.time() < stream.ready_at + 3:
                time.sleep(0.7)                                     # too early: ask again
                continue
            if code and not started:
                return self.reply(416 if code == 416 else 502, b"", "text/plain")
            failures = 0 if at > before else failures + 1           # a dropped line carries on where it stopped
            if failures > 3:
                break
            if failures:
                time.sleep(0.4 * failures)
        if not started:
            return self.reply(502, b"", "text/plain")
        if last is None or at <= last:
            self.close_connection = True                            # the player asks again from here


def main(test=None) -> None:
    ctypes.windll.shell32.SetCurrentProcessExplicitAppUserModelID("YTClips.App")
    app = App()
    app.window = webview.create_window(APP_NAME, app.address, width=1180, height=800, min_size=(940, 680),
                                       background_color=SHADOW)
    app.window.events.closing += app.on_closing
    app.window.events.shown += app.style_window
    webview.start(test, (app,) if test else None, icon=str(ICON_FILE) if ICON_FILE.exists() else None)
    app.shut_down()


if __name__ == "__main__":
    main()
