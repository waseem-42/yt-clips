//! Everything that talks to yt-dlp. No window code here.
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use regex_lite::Regex;
use serde_json::{Value, json};

use crate::tools::Tools;
use crate::win::{self, Group};

const LADDER: [i64; 6] = [2160, 1440, 1080, 720, 480, 360];

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("pattern")
}

pub fn looks_like_url(text: &str) -> bool {
    static URL: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)^https?://[^\s/]+\.[^\s]+$"));
    URL.is_match(text.trim())
}

pub fn format_time(seconds: f64) -> String {
    let tenths = (seconds * 10.0).round() as i64;
    let (whole, tenth) = (tenths / 10, tenths % 10);
    let (h, m, s) = (whole / 3600, whole / 60 % 60, whole % 60);
    let text = if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") };
    if tenth > 0 { format!("{text}.{tenth}") } else { text }
}

/// A time that is allowed in a file name: 1m30s, 1h02m03.5s.
pub fn name_time(seconds: f64) -> String {
    let time = format_time(seconds);
    let parts: Vec<&str> = time.split(':').collect();
    match parts[..] {
        [h, m, s] => format!("{h}h{m}m{s}s"),
        _ => format!("{}m{}s", parts[0], parts[1]),
    }
}

/// An address the preview can play directly, with the headers the site expects.
#[derive(Clone, Debug)]
pub struct Stream {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub kind: String,
    /// YouTube refuses some streams for the first few seconds.
    pub ready_at: f64,
}

impl Stream {
    fn of(f: &Value, kind: &str) -> Stream {
        static COOKIE: LazyLock<Regex> = LazyLock::new(|| regex(r#"(?:^|;\s*)([^=;\s]+)=("[^"]*"|[^;]*)"#));
        let mut headers: Vec<(String, String)> = f["http_headers"]
            .as_object()
            .map(|h| h.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
            .unwrap_or_default();
        if let Some(cookies) = f["cookies"].as_str() {
            // yt-dlp writes these as a Set-Cookie style list
            let pairs: Vec<String> = COOKIE
                .captures_iter(cookies)
                .filter(|c| !["domain", "path", "expires", "secure", "version"].contains(&c[1].to_lowercase().as_str()))
                .map(|c| format!("{}={}", &c[1], c[2].trim_matches('"')))
                .collect();
            headers.push(("Cookie".into(), pairs.join("; ")));
        }
        let ext = f["ext"].as_str().unwrap_or("mp4");
        let ext = match ext {
            "m4v" | "mov" | "m4a" => "mp4",
            "mp3" => "mpeg",
            "opus" => "ogg",
            other => other,
        };
        Stream {
            url: f["url"].as_str().unwrap_or("").into(),
            headers,
            kind: format!("{kind}/{ext}"),
            ready_at: f["available_at"].as_f64().unwrap_or(0.0),
        }
    }
}

/// A number, or None when it is missing or zero.
fn number(v: &Value, key: &str) -> Option<f64> {
    v[key].as_f64().filter(|n| *n != 0.0)
}

fn lowest<'a>(items: &[&'a Value], key: impl Fn(&Value) -> f64) -> Option<&'a Value> {
    let mut best: Option<(&Value, f64)> = None;
    for item in items {
        let score = key(item);
        if best.is_none_or(|(_, b)| score < b) {
            best = Some((item, score));
        }
    }
    best.map(|(item, _)| item)
}

/// A small picture-with-sound stream to watch, and a small sound stream to draw the wave from.
fn pick_streams(formats: &[&Value], has_video: bool) -> (Option<Stream>, Option<Stream>) {
    static UNPLAYABLE: LazyLock<Regex> = LazyLock::new(|| regex(r"^(hev|hvc|h265|bytevc|dv)"));
    let ext = |f: &Value, allowed: &[&str]| f["ext"].as_str().is_some_and(|e| allowed.contains(&e));
    let direct: Vec<&Value> = formats
        .iter()
        .copied()
        .filter(|f| (f["protocol"] == "http" || f["protocol"] == "https") && f["url"].is_string())
        .filter(|f| f["has_drm"].is_null() || f["has_drm"] == false)
        .collect();
    let sound: Vec<&Value> = direct
        .iter()
        .copied()
        .filter(|f| f["vcodec"] == "none" && f["acodec"] != "none" && ext(f, &["m4a", "mp3", "webm", "ogg", "opus"]))
        .filter(|f| !f["format_id"].as_str().unwrap_or("").contains("drc"))
        .collect();
    let rate = |f: &Value| number(f, "abr").or(number(f, "tbr"));
    let language = |f: &Value| number(f, "language_preference").unwrap_or(-1.0) * 100_000.0;
    let wave = lowest(&sound, |f| rate(f).unwrap_or(999.0) - language(f)).map(|f| Stream::of(f, "audio"));
    if !has_video {
        return (lowest(&sound, |f| -language(f) - rate(f).unwrap_or(0.0)).map(|f| Stream::of(f, "audio")), wave);
    }
    let side = |f: &Value| match (number(f, "width"), number(f, "height")) {
        (None, None) => 360.0,
        (w, h) => w.unwrap_or(9999.0).min(h.unwrap_or(9999.0)),
    };
    let both: Vec<&Value> = direct
        .iter()
        .copied()
        .filter(|f| f["vcodec"] != "none" && f["acodec"] != "none" && ext(f, &["mp4", "webm", "m4v", "mov"]))
        .filter(|f| !UNPLAYABLE.is_match(f["vcodec"].as_str().unwrap_or("")))
        .collect();
    let small: Vec<&Value> = both.iter().copied().filter(|f| side(f) <= 480.0).collect();
    let pick = if small.is_empty() { lowest(&both, side) } else { lowest(&small, |f| -side(f)) };
    let watch = pick.map(|f| Stream::of(f, "video"));
    let wave = wave.or_else(|| watch.clone());
    (watch, wave)
}

#[derive(Clone, Debug, Default)]
pub struct Media {
    pub url: String,
    pub title: String,
    pub channel: String,
    pub duration: Option<f64>,
    pub thumbnail: Option<String>,
    pub resolutions: Vec<i64>,
    pub count: usize,
    pub is_playlist: bool,
    pub is_live: bool,
    pub has_video: bool,
    /// TikTok's separate "audio" is the song, not what you hear in the video.
    pub sound_in_video: bool,
    pub entries: Vec<Value>,
    pub watch: Option<Stream>,
    pub wave: Option<Stream>,
}

impl Media {
    pub fn from_json(url: &str, d: &Value) -> Option<Media> {
        d.as_object()?;
        let text = |key: &str| d[key].as_str().filter(|t| !t.is_empty()).map(str::to_string);
        let mut media = Media {
            url: url.into(),
            channel: text("uploader").or(text("channel")).unwrap_or_default(),
            count: 1,
            has_video: true,
            sound_in_video: text("extractor_key").unwrap_or_default().to_lowercase().starts_with("tiktok"),
            ..Default::default()
        };
        if d["_type"] == "playlist" {
            media.title = text("title").unwrap_or("Playlist".into());
            media.entries = list_entries(d);
            media.count = media.entries.len();
            media.is_playlist = true;
            return Some(media);
        }
        let mut formats: Vec<&Value> = d["formats"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
        media.has_video = formats.is_empty() || formats.iter().any(|f| f["vcodec"] != "none" && f["protocol"] != "mhtml");
        if media.sound_in_video && media.has_video {
            formats.retain(|f| f["vcodec"] != "none");
        }
        (media.watch, media.wave) = pick_streams(&formats, media.has_video);
        // yt-dlp measures "resolution" by the shorter side, so vertical videos match too.
        let sizes: BTreeSet<i64> = formats
            .iter()
            .filter(|f| f["vcodec"] != "none")
            .filter_map(|f| Some(number(f, "width")?.min(number(f, "height")?) as i64))
            .collect();
        media.resolutions = sizes.into_iter().rev().collect();
        media.title = text("title").unwrap_or("Untitled".into());
        media.duration = number(d, "duration");
        media.thumbnail = text("thumbnail").filter(|t| t.starts_with("https://"));
        media.is_live = d["is_live"] == true;
        Some(media)
    }

    /// Menu text and maximum resolution (null means no limit).
    pub fn qualities(&self) -> Vec<Value> {
        let choice = |label: String, value: Option<i64>| json!({"label": label, "value": value});
        let best = "Best available".to_string();
        let top = if self.is_playlist { i64::MAX } else { self.resolutions.first().copied().unwrap_or(0) };
        let first = if LADDER.contains(&top) { format!("{best} ({top}p)") } else { best };
        let rest = LADDER.iter().filter(|r| **r < top).map(|r| choice(format!("{r}p"), Some(*r)));
        [choice(first, None)].into_iter().chain(rest).collect()
    }
}

/// The videos of a playlist. A channel is a playlist of playlists.
fn list_entries(d: &Value) -> Vec<Value> {
    let mut found = vec![];
    for e in d["entries"].as_array().into_iter().flatten().filter(|e| e.is_object()) {
        if e["entries"].is_array() {
            found.extend(list_entries(e));
        } else {
            let url = e["url"].as_str().or(e["webpage_url"].as_str()).unwrap_or("");
            found.push(json!({"title": e["title"].as_str().unwrap_or("Untitled"), "duration": e["duration"], "url": url}));
        }
    }
    found
}

#[derive(Clone)]
pub struct Request {
    pub media: Arc<Media>,
    pub folder: PathBuf,
    /// "mp3" or "m4a", or None for video.
    pub audio: Option<&'static str>,
    pub resolution: Option<i64>,
    pub clip: Option<(f64, f64)>,
}

fn build_args(req: &Request, temp: &Path) -> Vec<String> {
    let mut name = "%(title).120B [%(id)s]".to_string();
    if let Some((a, b)) = req.clip {
        name += &format!(" {}-{}", name_time(a), name_time(b));
    }
    if req.audio.is_none() {
        name += "%(resolution& {}|)s"; // nothing when the site does not say
    }
    if req.media.is_playlist {
        name = format!("%(playlist_title,playlist_id|Playlist).80B/%(playlist_index)03d {name}");
    }
    let mut args: Vec<String> = [
        "--ignore-config", "--encoding", "utf-8", "--color", "never", "--windows-filenames", "--no-playlist",
        "--newline", "--progress", "--no-quiet", "--progress-template",
        "download:PROG|%(progress.status)s|%(progress.downloaded_bytes)s|%(progress.total_bytes)s\
         |%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s",
        "--print", "after_move:FILE|%(filepath)s",
    ]
    .map(String::from)
    .to_vec();
    let mut add = |more: &[&str]| args.extend(more.iter().map(|s| s.to_string()));
    add(&["-P", &format!("home:{}", req.folder.display()), "-P", &format!("temp:{}", temp.display())]);
    add(&["-o", &format!("{name}.%(ext)s")]);
    if let Some(audio) = req.audio {
        let first = if req.media.sound_in_video {
            "b/ba"
        } else if audio == "m4a" || req.clip.is_some() {
            "ba[ext=m4a]/ba/b"
        } else {
            "ba/b"
        };
        add(&["-f", first, "-x", "--audio-format", audio, "--audio-quality", "0", "--embed-metadata"]);
    } else {
        // H.264 + AAC in MP4 opens in every player and editor; other codecs only when needed.
        let res = req.resolution.map(|r| format!("res:{r}")).unwrap_or("res".into());
        add(&["-S", &format!("{res},fps,vcodec:h264,acodec:m4a"), "--merge-output-format", "mp4"]);
    }
    if let Some((a, b)) = req.clip {
        // Without the second one, cuts snap to the nearest block of the file: up to 10 seconds off for WebM sound.
        add(&["--download-sections", &format!("*{a}-{b}"), "--force-keyframes-at-cuts"]);
        if req.audio.is_some() {
            add(&["--downloader-args", "ffmpeg_o:-b:a 256k"]);
        }
    }
    add(&["--", &req.media.url]);
    args
}

const ERRORS: [(&str, &str); 14] = [
    (r"confirm your age|age.restricted", "This video is age-restricted, so it only plays for signed-in accounts."),
    (r"not a bot|HTTP Error 429", "The site is limiting this connection for now. Wait a while, then try again."),
    (r"private video|video is private", "This video is private."),
    (r"members.only|join this channel", "This video is for channel members only."),
    (r"premieres? in|live event will begin", "This video hasn't started yet. Try again once it's out."),
    (r"available in your country|geo.?restrict", "This video isn't available in your country."),
    (r"video (is )?(unavailable|not available)|has been removed|no longer available|does not exist|HTTP Error 404",
     "This video isn't available. Check the link, or it may have been removed."),
    (r"ip address is blocked", "The site refused this link. The video may be removed, or blocked where you are."),
    (r"--cookies|log.?in required|logged.?in",
     "This post has no video, or it only opens for signed-in accounts. YT Clips doesn't sign in."),
    (r"unsupported url|no video formats|is not a valid url|truncated",
     "There's no video to download at this link. Paste the link of the video's own page."),
    (r"getaddrinfo|failed to resolve|timed out|connection (refused|reset|aborted)|unreachable",
     "Can't reach the site. Check your internet connection, then try again."),
    (r"no space left|errno 28|os error 112", "The drive is full. Free some space or choose another folder."),
    (r"permission denied|errno 13|os error 5\b", "Can't write to that folder. Choose another one with Change."),
    (r"HTTP Error 403|unable to extract|signature|nsig|challenge",
     "The site has changed something. Click Update yt-dlp, then try again."),
];

pub fn friendly_error(output: &str) -> String {
    static RULES: LazyLock<Vec<(Regex, &str)>> =
        LazyLock::new(|| ERRORS.iter().map(|(p, m)| (regex(&format!("(?i){p}")), *m)).collect());
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| regex(r"^ERROR:\s*(\[[^\]]+\]\s*)?([\w-]+:\s*)?"));
    let lines: Vec<&str> = output.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let Some(text) = lines.iter().rev().find(|l| l.starts_with("ERROR:")).or(lines.last()) else {
        return "yt-dlp stopped without saying why. Click Update yt-dlp, then try again.".into();
    };
    match RULES.iter().find(|(rule, _)| rule.is_match(text)) {
        Some((_, message)) => message.to_string(),
        None => PREFIX.replace(text, "").chars().take(220).collect(),
    }
}

pub enum Event {
    Progress(f64, String),
    Done { files: Vec<String>, existed: bool, some_failed: bool },
    Failed(String),
    Cancelled,
}

/// The handle to stop a running download.
#[derive(Default)]
pub struct Control {
    cancelled: AtomicBool,
    group: Mutex<Option<Arc<Group>>>,
}

impl Control {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(group) = &*self.group.lock().unwrap() {
            group.stop();
        }
    }
    fn stopped(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

pub fn random_name() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("Windows has no random numbers");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn remove_folder(folder: &Path) {
    for _ in 0..12 {
        // Windows frees a stopped program's files a moment later
        let _ = fs::remove_dir_all(folder);
        if !folder.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Run one yt-dlp download to its end, reporting through `emit`.
pub fn run(tools: &Tools, req: &Request, control: &Control, emit: &dyn Fn(Event)) {
    // Same drive as the result, so finishing a big file is instant.
    let temp = req.folder.join(format!(".ytclips-{}", &random_name()[..8]));
    let result = fs::create_dir_all(&temp).and_then(|_| run_in(tools, req, control, emit, &temp));
    remove_folder(&temp);
    emit(result.unwrap_or_else(|e| Event::Failed(friendly_error(&format!("ERROR: {e}")))));
}

fn run_in(tools: &Tools, req: &Request, control: &Control, emit: &dyn Fn(Event), temp: &Path) -> io::Result<Event> {
    let (output, input) = io::pipe()?;
    let mut command = Command::new(tools.ytdlp());
    command.args(build_args(req, temp)).env("PATH", tools.path());
    command.stdin(Stdio::null()).stdout(input.try_clone()?).stderr(input);
    let (mut child, group) = win::start(&mut command)?;
    drop(command); // it still holds the writing end of the pipe
    *control.group.lock().unwrap() = Some(group.clone());
    if control.stopped() {
        group.stop();
    }
    let (mut files, mut tail, mut existed) = (vec![], vec![], false);
    let mut progress = Progress::new(req);
    each_line(output, |line| {
        if let Some(path) = line.strip_prefix("FILE|") {
            files.push(path.to_string());
        } else if !progress.read(line, emit) {
            existed |= line.contains("has already been downloaded");
            tail.push(line.to_string());
            if tail.len() > 60 {
                tail.remove(0);
            }
        }
    });
    let good = child.wait()?.success();
    Ok(if control.stopped() {
        Event::Cancelled
    } else if !files.is_empty() {
        Event::Done { files, existed: existed && !req.media.is_playlist, some_failed: !good }
    } else {
        Event::Failed(friendly_error(&tail.join("\n")))
    })
}

/// Lines ending in \n or \r: ffmpeg rewrites its progress on one line.
fn each_line(source: impl Read, mut use_line: impl FnMut(&str)) {
    let (mut reader, mut line) = (BufReader::new(source), Vec::new());
    loop {
        let (used, end) = match reader.fill_buf() {
            Ok([]) | Err(_) => break,
            Ok(data) => match data.iter().position(|b| *b == b'\n' || *b == b'\r') {
                Some(i) => {
                    line.extend_from_slice(&data[..i]);
                    (i + 1, true)
                }
                None => {
                    line.extend_from_slice(data);
                    (data.len(), false)
                }
            },
        };
        reader.consume(used);
        if end && !line.is_empty() {
            use_line(String::from_utf8_lossy(&line).trim_end());
            line.clear();
        }
    }
    if !line.is_empty() {
        use_line(String::from_utf8_lossy(&line).trim_end());
    }
}

struct Progress {
    parts: usize,
    part: usize,
    best: f64,
    item: String,
    audio: Option<&'static str>,
    clip: Option<f64>,
}

impl Progress {
    fn new(req: &Request) -> Progress {
        Progress { parts: 1, part: 0, best: 0.0, item: String::new(), audio: req.audio, clip: req.clip.map(|c| c.1 - c.0) }
    }

    /// True when the line was only about progress.
    fn read(&mut self, line: &str, emit: &dyn Fn(Event)) -> bool {
        static TIME: LazyLock<Regex> = LazyLock::new(|| regex(r"\btime=(\d+):(\d+):(\d+\.\d+)"));
        static ITEM: LazyLock<Regex> = LazyLock::new(|| regex(r"Downloading item (\d+) of (\d+)"));
        static FORMATS: LazyLock<Regex> = LazyLock::new(|| regex(r"Downloading \d+ format\(s\): (\S+)"));
        if let Some(rest) = line.strip_prefix("PROG|") {
            let field: Vec<&str> = rest.split('|').collect();
            let value = |i: usize| field.get(i).and_then(|t| t.parse::<f64>().ok());
            if field[0] == "finished" {
                self.part += 1;
                self.report(self.share(0.0), "Finishing", emit);
            } else if let (Some(got), Some(total)) = (value(1), value(2).or(value(3)).filter(|t| *t > 0.0)) {
                let mut text = "Downloading".to_string();
                if let Some(speed) = value(4).filter(|s| *s > 0.0) {
                    text += &format!(", {:.1} MB/s", speed / 1e6);
                }
                if let Some(left) = value(5).filter(|s| *s > 0.0) {
                    text += &format!(", {} left", format_time(left.round()));
                }
                self.report(self.share(got / total), &text, emit);
            }
            return true;
        }
        if let Some(c) = TIME.captures(line) {
            if let Some(length) = self.clip {
                // ffmpeg does the work for clips
                let at = |i: usize| c[i].parse::<f64>().unwrap_or(0.0);
                self.report((at(1) * 3600.0 + at(2) * 60.0 + at(3)) / length, "Cutting your clip", emit);
            }
            return true;
        }
        if let Some(c) = ITEM.captures(line) {
            self.item = format!("Video {} of {}. ", &c[1], &c[2]);
            self.best = 0.0;
        } else if let Some(c) = FORMATS.captures(line) {
            (self.parts, self.part) = (c[1].matches('+').count() + 1, 0);
            self.report(0.0, if self.clip.is_some() { "Starting the cut" } else { "Starting" }, emit);
        } else if line.starts_with("[Merger]") {
            self.report(1.0, "Joining picture and sound", emit);
        } else if line.starts_with("[ExtractAudio]") {
            let text = self.audio.map(|a| format!("Converting to {}", a.to_uppercase())).unwrap_or("Converting".into());
            self.report(1.0, &text, emit);
        }
        false
    }

    /// Video and sound download one after the other; sound is about a tenth of it.
    fn share(&self, fraction: f64) -> f64 {
        if self.parts < 2 {
            self.part as f64 + fraction
        } else if self.part == 0 {
            fraction * 0.9
        } else {
            0.9 + 0.1 * (self.part as f64 - 1.0 + fraction)
        }
    }

    fn report(&mut self, fraction: f64, text: &str, emit: &dyn Fn(Event)) {
        self.best = self.best.max(fraction.min(1.0));
        emit(Event::Progress(self.best, format!("{}{text}", self.item)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn video() -> Value {
        json!({"title": "T", "duration": 27, "extractor_key": "Youtube", "formats": [
            {"format_id": "140", "protocol": "https", "url": "a", "vcodec": "none", "acodec": "mp4a", "ext": "m4a", "abr": 128},
            {"format_id": "139-drc", "protocol": "https", "url": "drc", "vcodec": "none", "acodec": "mp4a", "ext": "m4a", "abr": 10},
            {"format_id": "139", "protocol": "https", "url": "small", "vcodec": "none", "acodec": "mp4a", "ext": "m4a", "abr": 48},
            {"format_id": "18", "protocol": "https", "url": "v360", "vcodec": "avc1", "acodec": "mp4a", "ext": "mp4", "width": 640, "height": 360, "available_at": 5},
            {"format_id": "22", "protocol": "https", "url": "v720", "vcodec": "avc1", "acodec": "mp4a", "ext": "mp4", "width": 1280, "height": 720},
            {"format_id": "h", "protocol": "https", "url": "hevc", "vcodec": "hev1", "acodec": "mp4a", "ext": "mp4", "width": 640, "height": 480},
            {"format_id": "137", "protocol": "https", "url": "v", "vcodec": "avc1", "acodec": "none", "ext": "mp4", "width": 1080, "height": 1920}]})
    }

    #[test]
    fn times() {
        assert_eq!([0.0, 59.96, 90.0, 3723.0, 90.5].map(format_time), ["0:00", "1:00", "1:30", "1:02:03", "1:30.5"]);
        assert_eq!([10.5, 3723.5].map(name_time), ["0m10.5s", "1h02m03.5s"]);
    }

    #[test]
    fn links() {
        assert!(looks_like_url(" https://youtu.be/abc "));
        assert!(["youtu.be/abc", "--exec calc", "https://a.b c", "file:///c:/x"].iter().all(|u| !looks_like_url(u)));
    }

    #[test]
    fn picks_preview_and_sizes() {
        let m = Media::from_json("u", &video()).unwrap();
        assert_eq!((m.watch.as_ref().unwrap().url.as_str(), m.wave.unwrap().url.as_str()), ("v360", "small"));
        assert_eq!((m.watch.unwrap().ready_at, m.resolutions.first()), (5.0, Some(&1080)));
        let m = Media::from_json("u", &video()).unwrap();
        assert_eq!(m.qualities()[0]["label"], "Best available (1080p)");
        assert_eq!(m.qualities().len(), 4);
        assert!(Media::from_json("u", &Value::Null).is_none());
    }

    #[test]
    fn tiktok_uses_the_videos_own_sound() {
        let mut d = video();
        d["extractor_key"] = "TikTok".into();
        d["formats"][3]["cookies"] = r#"a=1; Domain=.t.com; Path=/; Secure; b="x=="; Expires=9"#.into();
        let m = Media::from_json("u", &d).unwrap();
        assert_eq!(m.wave.as_ref().unwrap().url, "v360");
        assert_eq!(m.watch.as_ref().unwrap().headers, [("Cookie".to_string(), "a=1; b=x==".to_string())]);
        let req = Request { media: m.into(), folder: "D:\\x".into(), audio: Some("mp3"), resolution: None, clip: Some((5.0, 10.5)) };
        let args = build_args(&req, Path::new("T"));
        assert!(args.contains(&"b/ba".into()) && args.contains(&"*5-10.5".into()) && args.contains(&"--force-keyframes-at-cuts".into()));
        assert_eq!(args[args.len() - 2..], ["--", "u"]);
    }

    #[test]
    fn channels_are_counted() {
        let d = json!({"_type": "playlist", "title": "c", "entries": [{"_type": "playlist", "entries": [{"id": 1}, {"id": 2}]}, {"id": 3}, null]});
        let m = Media::from_json("u", &d).unwrap();
        assert_eq!((m.count, m.qualities().len()), (3, 7));
    }

    #[test]
    fn errors_are_plain() {
        assert!(friendly_error("x\nERROR: [youtube] a: Sign in to confirm your age").contains("age-restricted"));
        assert!(friendly_error("ERROR: [facebook] 1: Use --cookies-from-browser").contains("doesn't sign in"));
        assert_eq!(friendly_error("ERROR: [x] abc: Odd thing"), "Odd thing");
        assert!(friendly_error("").contains("Update yt-dlp"));
    }

    #[test]
    fn progress_counts_both_parts() {
        let req = Request { media: Media::default().into(), folder: "x".into(), audio: None, resolution: None, clip: None };
        let (mut p, seen) = (Progress::new(&req), RefCell::new(vec![]));
        let emit = |e: Event| if let Event::Progress(f, t) = e { seen.borrow_mut().push((f, t)) };
        for line in ["[info] a: Downloading 1 format(s): 137+140", "PROG|downloading|50|100|NA|NA|NA", "PROG|finished|1|1|NA|NA|NA",
                     "PROG|downloading|50|NA|100|1000000|5"] {
            p.read(line, &emit);
        }
        let seen = seen.into_inner();
        assert!((seen[1].0 - 0.45).abs() < 1e-9 && (seen[2].0 - 0.9).abs() < 1e-9 && (seen[3].0 - 0.95).abs() < 1e-9);
        assert_eq!(seen[3].1, "Downloading, 1.0 MB/s, 0:05 left");
    }

    #[test]
    fn splits_lines_like_ffmpeg() {
        let mut lines = vec![];
        each_line(&b"a\r\nb\rc"[..], |l| lines.push(l.to_string()));
        assert_eq!(lines, ["a", "b", "c"]);
    }
}
