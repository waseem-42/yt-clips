//! What is behind the page: the link being watched, its preview, and the downloads.
use std::collections::VecDeque;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tao::event_loop::EventLoopProxy;

use crate::engine::{self, Control, Event, Media, Request, Stream};
use crate::tools::{self, Tools};
use crate::win::{self, Group};

/// What the window's own thread has to do.
pub enum Ask {
    ChooseFolder(PathBuf, Sender<Option<PathBuf>>),
    Show,
    Quit,
}

#[derive(Default)]
struct View {
    /// Which link the window is about right now.
    n: i64,
    newest: i64,
    media: Option<Arc<Media>>,
    /// Preview file, when the site has no stream to play directly.
    made: Option<PathBuf>,
    making: Option<(Arc<Control>, JoinHandle<()>)>,
    folder: Option<PathBuf>,
    helpers: Vec<Arc<Group>>,
}

#[derive(Default)]
struct Queue {
    records: Vec<Value>,
    requests: Vec<Request>,
    waiting: VecDeque<usize>,
    running: Option<(usize, Arc<Control>)>,
    updating: bool,
}

pub enum Source {
    File(PathBuf, &'static str),
    Stream(Stream),
}

pub struct App {
    pub secret: String,
    pub address: String,
    pub tools: Tools,
    pub web: ureq::Agent,
    data: PathBuf,
    window: Mutex<EventLoopProxy<Ask>>,
    settings: Mutex<Map<String, Value>>,
    version: Mutex<String>,
    listeners: Mutex<Vec<Sender<String>>>,
    view: Mutex<View>,
    queue: Mutex<Queue>,
    work: Condvar,
    shown: Mutex<Instant>,
}

/// One failed thread must not take the whole window with it.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn error(text: &str) -> Value {
    json!({ "error": text })
}

impl App {
    pub fn new(data: PathBuf, port: u16, window: EventLoopProxy<Ask>) -> Arc<App> {
        let secret = engine::random_name();
        let app = Arc::new(App {
            address: format!("http://127.0.0.1:{port}/{secret}/"),
            secret,
            tools: Tools::new(data.join("tools")),
            web: tools::web_client(),
            window: Mutex::new(window),
            settings: Mutex::new(load_settings(&data)),
            version: Mutex::default(),
            listeners: Mutex::default(),
            view: Mutex::default(),
            queue: Mutex::default(),
            work: Condvar::new(),
            shown: Mutex::new(Instant::now()),
            data,
        });
        app.spawn(|app| {
            app.clear_old_previews();
            app.tools.prepare(app);
        });
        app.spawn(|app| {
            if app.tools.wait(app).is_ok() {
                app.read_version();
            }
        });
        app.spawn(|app| app.download_loop());
        app
    }

    fn spawn(self: &Arc<Self>, work: impl FnOnce(&Arc<App>) + Send + 'static) -> JoinHandle<()> {
        let app = self.clone();
        thread::spawn(move || work(&app))
    }

    // ---- messages to and from the page
    pub fn listen(&self) -> Receiver<String> {
        let (sender, receiver) = channel();
        lock(&self.listeners).push(sender);
        receiver
    }

    pub fn tell(&self, kind: &str, mut data: Value) {
        data["type"] = kind.into();
        let text = data.to_string();
        lock(&self.listeners).retain(|l| l.send(text.clone()).is_ok());
    }

    pub fn act(self: &Arc<Self>, name: &str, d: &Value) -> Option<Value> {
        let id = d["id"].as_u64().unwrap_or(0) as usize;
        let n = d["n"].as_i64().unwrap_or(0);
        Some(match name {
            "state" => json!({"settings": *lock(&self.settings), "version": *lock(&self.version),
                              "setup": Tools::describe(&self.tools.status()), "jobs": lock(&self.queue).records}),
            "read" => self.read(n, d["url"].as_str().unwrap_or("").trim().to_string()),
            "preview_failed" => self.make_preview(n),
            "download" => self.download(n, d),
            "cancel" => self.cancel(id),
            "retry" => self.retry(id),
            "play" => self.with_file(id, |path| win::open(path)),
            "reveal" => self.with_file(id, |path| win::show_in_folder(path)),
            "open_folder" => self.open_folder(),
            "choose_folder" => self.choose_folder(),
            "settings" => self.store(d),
            "clipboard" => json!({ "text": win::clipboard_text() }),
            "update" => self.update(),
            _ => return None,
        })
    }

    fn setting(&self, name: &str) -> Value {
        lock(&self.settings).get(name).cloned().unwrap_or(Value::Null)
    }

    fn folder(&self) -> PathBuf {
        self.setting("folder").as_str().unwrap_or_default().into()
    }

    fn store(&self, changes: &Value) -> Value {
        // only the folder dialog changes the folder
        self.keep(changes.as_object().into_iter().flatten().filter(|(k, _)| *k != "folder"))
    }

    fn keep<'a>(&self, changes: impl Iterator<Item = (&'a String, &'a Value)>) -> Value {
        let mut settings = lock(&self.settings);
        for (key, value) in changes {
            if let Some(old) = settings.get_mut(key) {
                *old = value.clone();
            }
        }
        // remembering choices is a convenience, not a reason to stop
        let _ = fs::write(self.data.join("settings.json"), serde_json::to_string_pretty(&*settings).unwrap_or_default());
        json!({})
    }

    // ---- reading a link
    fn read(self: &Arc<Self>, n: i64, url: String) -> Value {
        let mut view = lock(&self.view);
        if n > view.newest {
            // two links pasted quickly can arrive in the wrong order
            self.drop_media(&mut view);
            (view.newest, view.n) = (n, n);
            self.spawn(move |app| {
                if let Err((title, text)) = app.read_link(n, &url)
                    && app.is_current(n)
                {
                    app.tell("unreadable", json!({"n": n, "title": title, "text": text}));
                }
            });
        }
        json!({})
    }

    fn is_current(&self, n: i64) -> bool {
        lock(&self.view).n == n
    }

    /// Forget the current link, and stop and remove everything that was made for it.
    fn drop_media(&self, view: &mut View) -> JoinHandle<()> {
        let old = std::mem::replace(view, View { n: -1, newest: view.newest, ..Default::default() });
        thread::spawn(move || {
            old.helpers.iter().for_each(|group| group.stop());
            if let Some((control, thread)) = old.making {
                control.cancel();
                let _ = thread.join();
            }
            if let Some(folder) = old.folder {
                engine::remove_folder(&folder);
            }
        })
    }

    /// Start a background program that is stopped as soon as the link changes.
    fn helper(&self, n: i64, command: &mut Command) -> Option<(Child, Arc<Group>)> {
        let command = command.env("PATH", self.tools.path()).stdin(Stdio::null()).stdout(Stdio::piped());
        let (child, group) = win::start(command).ok()?;
        let mut view = lock(&self.view);
        if view.n != n {
            group.stop();
            return None;
        }
        view.helpers.push(group.clone());
        Some((child, group))
    }

    fn read_link(self: &Arc<Self>, n: i64, url: &str) -> Result<(), (&'static str, String)> {
        let bad = |text: String| ("That link didn't work", text);
        if !engine::looks_like_url(url) {
            return Err(bad("That isn't a full link. It should start with https://".into()));
        }
        self.tools.wait(self).map_err(|text| ("Not ready yet", text))?;
        if !self.is_current(n) {
            return Ok(());
        }
        let mut command = Command::new(self.tools.ytdlp());
        command.args(["--ignore-config", "--encoding", "utf-8", "--color", "never", "--no-playlist", "--flat-playlist"]);
        command.args(["-J", "--", url]).stderr(Stdio::piped());
        let Some((child, _group)) = self.helper(n, &mut command) else {
            return Err(bad("The video tool didn't start. Click Update yt-dlp, then try again.".into()));
        };
        let output = child.wait_with_output().map_err(|e| bad(e.to_string()))?;
        let data: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
        let Some(media) = Media::from_json(url, &data) else {
            return Err(bad(engine::friendly_error(&String::from_utf8_lossy(&output.stderr))));
        };
        let media = Arc::new(media);
        {
            let mut view = lock(&self.view);
            if view.n != n {
                return Ok(());
            }
            view.media = Some(media.clone());
        }
        let playable = !media.is_playlist && !media.is_live;
        self.tell("media", json!({
            "n": n, "title": media.title, "channel": media.channel, "duration": media.duration,
            "thumbnail": media.thumbnail, "qualities": media.qualities(), "playlist": media.is_playlist,
            "count": media.count, "entries": media.entries.iter().take(500).collect::<Vec<_>>(),
            "live": media.is_live, "hasVideo": media.has_video, "stream": playable && media.watch.is_some(),
        }));
        if playable && media.watch.is_some() {
            self.draw_wave(n, &media, &format!("{}wave/{n}", self.address));
        } else if playable {
            self.make_preview(n);
        }
        Ok(())
    }

    // ---- preview
    /// What the player gets when it asks for the preview or the sound of link `n`.
    pub fn source(&self, kind: &str, n: i64) -> Option<Source> {
        let view = lock(&self.view);
        let media = view.media.as_ref().filter(|_| view.n == n)?;
        match (kind, &view.made) {
            ("preview", Some(path)) => {
                Some(Source::File(path.clone(), if media.has_video { "video/mp4" } else { "audio/mp4" }))
            }
            ("preview", None) => media.watch.clone().map(Source::Stream),
            ("wave", _) => media.wave.clone().map(Source::Stream),
            _ => None,
        }
    }

    /// The site has nothing the window can play directly: fetch a small copy to watch instead.
    fn make_preview(self: &Arc<Self>, n: i64) -> Value {
        let mut view = lock(&self.view);
        if view.n == n
            && view.making.is_none()
            && let Some(media) = view.media.clone()
        {
            let folder = self.data.join("preview").join(engine::random_name());
            let audio = if media.has_video { None } else { Some("m4a") };
            let request = Request { media, folder: folder.clone(), audio, resolution: Some(360), clip: None };
            let control = Arc::new(Control::default());
            let handle = control.clone();
            let thread = self.spawn(move |app| engine::run(&app.tools, &request, &handle, &|e| app.preview_event(n, e)));
            (view.folder, view.making) = (Some(folder), Some((control, thread)));
        }
        json!({})
    }

    fn preview_event(self: &Arc<Self>, n: i64, event: Event) {
        let mut view = lock(&self.view);
        if view.n != n {
            return;
        }
        match event {
            Event::Progress(fraction, _) => {
                self.tell("preview", json!({"n": n, "state": "making", "fraction": fraction}));
            }
            Event::Done { files, .. } => {
                view.made = Some(files[0].clone().into());
                self.tell("preview", json!({"n": n, "state": "ready"}));
                if let Some(media) = view.media.clone() {
                    self.spawn(move |app| app.draw_wave(n, &media, &files[0]));
                }
            }
            Event::Failed(_) => self.tell("preview", json!({"n": n, "state": "none"})),
            Event::Cancelled => {}
        }
    }

    /// Loudness along the video, so speech and silence can be seen on the timeline.
    fn draw_wave(&self, n: i64, media: &Media, source: &str) {
        for pause in [0, 2, 5] {
            // a site can refuse or drop the sound for a moment
            thread::sleep(Duration::from_secs(pause));
            if !self.is_current(n) || self.try_wave(n, media, source).is_some() {
                return;
            }
        }
    }

    /// None when it didn't get to the end.
    fn try_wave(&self, n: i64, media: &Media, source: &str) -> Option<()> {
        const BARS: usize = 1200;
        const RATE: f64 = 4000.0;
        let length = media.duration.or_else(|| self.measure(n, source))?;
        let mut command = Command::new(self.tools.program("ffmpeg"));
        command.args(["-v", "error", "-nostdin", "-i", source, "-vn", "-ac", "1", "-ar", "4000", "-f", "s16le", "-"]);
        let (mut child, _group) = self.helper(n, command.stderr(Stdio::null()))?;
        let mut sound = child.stdout.take()?;
        let mut piece = vec![0u8; ((length * RATE / BARS as f64) as usize).max(1) * 2];
        let (mut peaks, mut shown) = (Vec::<u16>::new(), Instant::now());
        let mut more = true;
        while more {
            let mut filled = 0;
            while filled < piece.len() && more {
                match sound.read(&mut piece[filled..]) {
                    Ok(0) | Err(_) => more = false,
                    Ok(got) => filled += got,
                }
            }
            let loudest = piece[..filled].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs()).max();
            peaks.extend(loudest);
            if shown.elapsed() > Duration::from_millis(600) {
                shown = Instant::now();
                self.tell("wave", json!({"n": n, "peaks": peaks, "bars": BARS}));
            }
        }
        let _ = child.wait();
        if !peaks.is_empty() && self.is_current(n) {
            peaks.truncate(BARS);
            self.tell("wave", json!({"n": n, "peaks": peaks, "bars": BARS}));
        }
        (peaks.len() > BARS * 9 / 10).then_some(())
    }

    /// The length in seconds, for sites that don't tell (Instagram).
    fn measure(&self, n: i64, source: &str) -> Option<f64> {
        let mut command = Command::new(self.tools.program("ffprobe"));
        command.args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", source]).stderr(Stdio::null());
        let (child, _group) = self.helper(n, &mut command)?;
        let output = child.wait_with_output().ok()?;
        String::from_utf8_lossy(&output.stdout).trim().parse().ok().filter(|t| *t > 0.0)
    }

    /// Previews left behind by a crash or a power cut.
    fn clear_old_previews(&self) {
        for entry in fs::read_dir(self.data.join("preview")).into_iter().flatten().flatten() {
            let _ = fs::remove_dir_all(entry.path());
        }
    }

    // ---- downloads, one after the other
    fn download(&self, n: i64, d: &Value) -> Value {
        let media = {
            let view = lock(&self.view);
            view.media.clone().filter(|_| view.n == n)
        };
        let Some(media) = media else { return error("Paste the link again, then download.") };
        let audio = (d["kind"] == "Audio only" || !media.has_video)
            .then(|| if d["audio"] == "M4A" { "m4a" } else { "mp3" });
        let resolution = d["resolution"].as_i64().filter(|r| *r > 0 && audio.is_none());
        let clip = d["end"].as_f64().map(|end| (d["start"].as_f64().unwrap_or(0.0), end));
        if clip.is_some_and(|(a, b)| a < 0.0 || a >= b) {
            return error("The end must be after the start.");
        }
        let what = match (audio, resolution) {
            (Some(format), _) => format.to_uppercase(),
            (None, Some(r)) => format!("{r}p"),
            _ => "best quality".into(),
        };
        let detail = if media.is_playlist {
            format!("{} {}, {what}", media.count, if audio.is_some() { "tracks" } else { "videos" })
        } else if let Some((a, b)) = clip {
            format!("{} to {}, {what}", engine::format_time(a), engine::format_time(b))
        } else {
            format!("Whole video, {what}")
        };
        let title = media.title.clone();
        let id = {
            let mut queue = lock(&self.queue);
            let id = queue.records.len() + 1;
            queue.requests.push(Request { media, folder: self.folder(), audio, resolution, clip });
            queue.records.push(json!({"id": id, "title": title, "detail": detail}));
            id
        };
        self.queue_up(id);
        json!({ "id": id })
    }

    fn queue_up(&self, id: usize) {
        let mut queue = lock(&self.queue);
        self.change(&mut queue, id, json!({"state": "waiting", "fraction": 0, "text": "Waiting for its turn", "files": []}));
        queue.waiting.push_back(id);
        self.work.notify_all();
    }

    fn change(&self, queue: &mut Queue, id: usize, changes: Value) {
        let Some(record) = queue.records.get_mut(id.wrapping_sub(1)) else { return };
        for (key, value) in changes.as_object().into_iter().flatten() {
            record[key] = value.clone();
        }
        self.tell("job", json!({ "job": record }));
    }

    fn download_loop(&self) {
        loop {
            let (id, request, control) = {
                let mut queue = lock(&self.queue);
                let id = loop {
                    // while yt-dlp is being replaced, downloads wait
                    let next = if queue.updating { None } else { queue.waiting.pop_front() };
                    match next {
                        Some(id) => break id,
                        None => queue = self.work.wait(queue).unwrap_or_else(|e| e.into_inner()),
                    }
                };
                let control = Arc::new(Control::default());
                queue.running = Some((id, control.clone()));
                self.change(&mut queue, id, json!({"state": "running", "text": "Starting"}));
                (id, queue.requests[id - 1].clone(), control)
            };
            engine::run(&self.tools, &request, &control, &|event| self.job_event(id, &request.media, event));
            lock(&self.queue).running = None;
            self.work.notify_all();
        }
    }

    fn job_event(&self, id: usize, media: &Media, event: Event) {
        let changes = match event {
            Event::Progress(fraction, text) => {
                let mut shown = lock(&self.shown);
                if fraction < 1.0 && shown.elapsed() < Duration::from_millis(100) {
                    return;
                }
                *shown = Instant::now();
                json!({"fraction": fraction, "text": text})
            }
            Event::Cancelled if media.is_playlist => {
                json!({"state": "cancelled", "text": "Cancelled. Finished videos are in the folder."})
            }
            Event::Cancelled => json!({"state": "cancelled", "text": "Cancelled. Nothing was saved."}),
            Event::Failed(text) => json!({"state": "failed", "text": text}),
            Event::Done { files, existed, some_failed } => {
                let text = if media.is_playlist {
                    let rest = if some_failed { ". The others couldn't be downloaded." } else { "" };
                    format!("Saved {} of {}{rest}", files.len(), media.count)
                } else if existed {
                    "You already have this one".into()
                } else {
                    "Saved".into()
                };
                json!({"state": "done", "fraction": 1, "text": text, "files": files})
            }
        };
        self.change(&mut lock(&self.queue), id, changes);
    }

    fn cancel(&self, id: usize) -> Value {
        let mut queue = lock(&self.queue);
        if let Some((_, control)) = queue.running.clone().filter(|(running, _)| *running == id) {
            self.change(&mut queue, id, json!({"text": "Stopping"}));
            drop(queue);
            control.cancel();
        } else if queue.waiting.contains(&id) {
            queue.waiting.retain(|waiting| *waiting != id);
            self.change(&mut queue, id, json!({"state": "cancelled", "text": "Cancelled. Nothing was saved."}));
        }
        json!({})
    }

    fn retry(&self, id: usize) -> Value {
        let again = lock(&self.queue)
            .records
            .get(id.wrapping_sub(1))
            .is_some_and(|r| r["state"] == "failed" || r["state"] == "cancelled");
        if again {
            self.queue_up(id);
        }
        json!({})
    }

    // ---- files and folders
    fn with_file(&self, id: usize, act: impl Fn(&Path) -> bool) -> Value {
        let file = lock(&self.queue).records.get(id.wrapping_sub(1)).and_then(|r| r["files"][0].as_str().map(PathBuf::from));
        match file.filter(|f| f.exists()) {
            None => error("That file has been moved or deleted."),
            Some(path) if act(&path) => json!({}),
            Some(_) => error("Windows couldn't open that file."),
        }
    }

    fn open_folder(&self) -> Value {
        let folder = self.folder();
        if fs::create_dir_all(&folder).is_ok() && win::open(&folder) {
            json!({})
        } else {
            error("Can't open that folder. Choose another one with Change.")
        }
    }

    fn choose_folder(&self) -> Value {
        let (sender, receiver) = channel();
        let start = Some(self.folder()).filter(|f| f.is_dir()).or_else(dirs::video_dir).unwrap_or_default();
        self.ask_window(Ask::ChooseFolder(start, sender));
        if let Ok(Some(picked)) = receiver.recv() {
            self.keep([(&"folder".to_string(), &json!(picked))].into_iter());
        }
        json!({"folder": self.setting("folder")})
    }

    pub fn ask_window(&self, ask: Ask) {
        let _ = lock(&self.window).send_event(ask);
    }

    // ---- yt-dlp itself
    fn tool_output(&self, argument: &str) -> (bool, String) {
        let mut command = Command::new(self.tools.ytdlp());
        command.args(["--ignore-config", "--color", "never", argument]).env("PATH", self.tools.path());
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        match win::start(&mut command).and_then(|(child, _group)| child.wait_with_output()) {
            Ok(output) => (output.status.success(), String::from_utf8_lossy(&output.stdout).trim().to_string()),
            Err(_) => (false, String::new()),
        }
    }

    fn read_version(&self) -> String {
        let version = self.tool_output("--version").1;
        *lock(&self.version) = version.clone();
        self.tell("tool", json!({ "version": version }));
        version
    }

    fn update(self: &Arc<Self>) -> Value {
        if self.tools.status() != tools::Status::Ready {
            return error("YT Clips is still getting ready. Try again in a moment.");
        }
        let mut queue = lock(&self.queue);
        if queue.running.is_some() || !queue.waiting.is_empty() {
            return error("Wait for the downloads to finish, then update.");
        }
        if !queue.updating {
            queue.updating = true;
            self.spawn(|app| {
                let before = lock(&app.version).clone();
                let (good, _) = app.tool_output("--update");
                let after = app.read_version();
                let _ = fs::remove_file(app.tools.ytdlp().with_extension("exe.old"));
                lock(&app.queue).updating = false;
                app.work.notify_all();
                let text = if !after.is_empty() && after != before {
                    format!("Updated yt-dlp to {after}.")
                } else if good {
                    "You already have the newest yt-dlp.".into()
                } else {
                    "The update didn't work. Check your internet connection, then try again.".into()
                };
                app.tell("tool", json!({"version": after, "text": text}));
            });
        }
        json!({})
    }

    // ---- closing
    pub fn busy(&self) -> bool {
        let queue = lock(&self.queue);
        queue.running.is_some() || !queue.waiting.is_empty()
    }

    /// Stop everything and remove unfinished files.
    pub fn shut_down(&self) {
        let cleaning = self.drop_media(&mut lock(&self.view));
        let mut queue = lock(&self.queue);
        queue.waiting.clear();
        if let Some((_, control)) = &queue.running {
            control.cancel();
        }
        let until = Instant::now() + Duration::from_secs(6);
        while queue.running.is_some() && Instant::now() < until {
            queue = self.work.wait_timeout(queue, Duration::from_millis(200)).unwrap_or_else(|e| e.into_inner()).0;
        }
        drop(queue);
        while !cleaning.is_finished() && Instant::now() < until {
            thread::sleep(Duration::from_millis(50));
        }
    }
}

fn load_settings(data: &Path) -> Map<String, Value> {
    let folder = dirs::video_dir().or_else(dirs::download_dir).or_else(dirs::home_dir).unwrap_or_default().join("YT Clips");
    let mut settings = Map::new();
    for (key, value) in [("folder", json!(folder)), ("resolution", json!(1080)), ("audio", json!("MP3")),
                         ("kind", json!("Video")), ("volume", json!(0.8))] {
        settings.insert(key.into(), value);
    }
    let stored = fs::read(data.join("settings.json")).unwrap_or_default();
    if let Ok(Value::Object(stored)) = serde_json::from_slice(&stored) {
        for (key, value) in stored {
            if let Some(old) = settings.get_mut(&key) {
                *old = value;
            }
        }
    }
    settings
}
