//! yt-dlp, ffmpeg and Deno: fetched once from their official pages, and checked.
//!
//! The app always uses its own copies, so it works the same on every PC.
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use serde_json::json;
use sha2::{Digest, Sha256};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

use crate::app::App;

struct Source {
    name: &'static str,
    file: &'static str,
    url: &'static str,
    sums: &'static str,
}

const YTDLP: Source = Source {
    name: "yt-dlp",
    file: "yt-dlp.exe",
    url: "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe",
    sums: "https://github.com/yt-dlp/yt-dlp/releases/latest/download/SHA2-256SUMS",
};
const FFMPEG: Source = Source {
    name: "ffmpeg",
    file: "ffmpeg-master-latest-win64-gpl-shared.zip",
    url: "https://github.com/yt-dlp/FFmpeg-Builds/releases/latest/download/ffmpeg-master-latest-win64-gpl-shared.zip",
    sums: "https://github.com/yt-dlp/FFmpeg-Builds/releases/latest/download/checksums.sha256",
};
const DENO: Source = Source {
    name: "deno",
    file: "deno-x86_64-pc-windows-msvc.zip",
    url: "https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip",
    sums: "https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip.sha256sum",
};

#[derive(Clone, PartialEq)]
pub enum Status {
    Checking,
    Getting(f64),
    Ready,
    Failed(String),
}

pub struct Tools {
    pub dir: PathBuf,
    status: Mutex<Status>,
    changed: Condvar,
}

pub fn web_client() -> ureq::Agent {
    let tls = TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(20)))
        .timeout_per_read(Some(Duration::from_secs(15)))
        .build()
        .into()
}

impl Tools {
    pub fn new(dir: PathBuf) -> Tools {
        Tools { dir, status: Mutex::new(Status::Checking), changed: Condvar::new() }
    }

    pub fn ytdlp(&self) -> PathBuf {
        self.dir.join("yt-dlp.exe")
    }

    /// ffmpeg or ffprobe.
    pub fn program(&self, name: &str) -> PathBuf {
        self.dir.join("ffmpeg").join(format!("{name}.exe"))
    }

    /// PATH with the tools first, so yt-dlp finds ffmpeg and Deno.
    pub fn path(&self) -> OsString {
        let others = std::env::var_os("PATH").unwrap_or_default();
        let dirs = [self.dir.join("ffmpeg"), self.dir.clone()].into_iter().chain(std::env::split_paths(&others));
        std::env::join_paths(dirs).unwrap_or(others.clone())
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn describe(status: &Status) -> serde_json::Value {
        match status {
            Status::Checking => json!({"state": "checking", "fraction": 0}),
            Status::Getting(f) => json!({"state": "getting", "fraction": f}),
            Status::Ready => json!({"state": "ready", "fraction": 1}),
            Status::Failed(text) => json!({"state": "failed", "fraction": 0, "text": text}),
        }
    }

    fn set(&self, app: &App, status: Status) {
        *self.status.lock().unwrap() = status.clone();
        self.changed.notify_all();
        app.tell("setup", Self::describe(&status));
    }

    /// Wait until everything is there. After a failure this tries again.
    pub fn wait(&self, app: &App) -> Result<(), String> {
        if matches!(self.status(), Status::Failed(_)) {
            self.prepare(app);
        }
        let mut status = self.status.lock().unwrap();
        loop {
            match &*status {
                Status::Ready => return Ok(()),
                Status::Failed(text) => return Err(text.clone()),
                _ => status = self.changed.wait(status).unwrap(),
            }
        }
    }

    pub fn prepare(&self, app: &App) {
        {
            let mut status = self.status.lock().unwrap();
            if matches!(*status, Status::Getting(_) | Status::Ready) {
                return;
            }
            *status = Status::Getting(0.0);
        }
        let mut missing = vec![];
        if !self.ytdlp().is_file() {
            missing.push(&YTDLP);
        }
        if !self.program("ffmpeg").is_file() || !self.program("ffprobe").is_file() {
            missing.push(&FFMPEG);
        }
        if !self.dir.join("deno.exe").is_file() {
            missing.push(&DENO);
        }
        if missing.is_empty() {
            return self.set(app, Status::Ready);
        }
        self.set(app, Status::Getting(0.0));
        let progress: Mutex<HashMap<&str, (u64, u64)>> = Mutex::new(HashMap::new());
        let count = missing.len();
        let shown = Mutex::new(0.0f64);
        let report = |name: &'static str, got: u64, total: u64| {
            let mut all = progress.lock().unwrap();
            all.insert(name, (got, total));
            if all.len() == count {
                let (got, total) = all.values().fold((0, 0), |sum, p| (sum.0 + p.0, sum.1 + p.1));
                let fraction = got as f64 / total.max(1) as f64 * 0.97; // the rest is unpacking
                let mut shown = shown.lock().unwrap();
                if fraction - *shown >= 0.01 {
                    *shown = fraction;
                    self.set(app, Status::Getting(fraction));
                }
            }
        };
        let results: Vec<Result<(), String>> = std::thread::scope(|scope| {
            let threads: Vec<_> =
                missing.iter().map(|source| scope.spawn(|| self.install(app, source, &report))).collect();
            threads.into_iter().map(|t| t.join().unwrap_or(Err("Something went wrong while getting ready.".into()))).collect()
        });
        self.set(app, match results.into_iter().find_map(Result::err) {
            Some(text) => Status::Failed(text),
            None => Status::Ready,
        });
    }

    fn install(&self, app: &App, source: &Source, report: &(dyn Fn(&'static str, u64, u64) + Sync)) -> Result<(), String> {
        let offline = || "Can't get the video tools. Check your internet connection, then paste the link again.".to_string();
        let disk = |e: io::Error| match e.raw_os_error() {
            Some(112) => "The drive is full. YT Clips needs about 400 MB for its video tools.".to_string(),
            _ => format!("Can't save the video tools: {e}"),
        };
        fs::create_dir_all(&self.dir).map_err(disk)?;
        let part = self.dir.join(format!("{}.part", source.file));
        for attempt in 0.. {
            let sums = fetch_text(app, source.sums).ok_or_else(offline)?;
            let wanted = checksum(&sums, source.file).ok_or_else(offline)?;
            download(app, source, &part, report)?;
            if sha256(&part).map_err(disk)? == wanted {
                break;
            }
            let _ = fs::remove_file(&part); // a new version may have come out in between: once more
            if attempt == 1 {
                return Err(format!("The {} download was damaged. Paste the link again to retry.", source.name));
            }
        }
        match source.name {
            "yt-dlp" => fs::rename(&part, self.ytdlp()).map_err(disk),
            "deno" => unpack(&part, &self.dir, &["deno.exe"]).map_err(disk),
            _ => {
                let (fresh, place) = (self.dir.join("ffmpeg.new"), self.dir.join("ffmpeg"));
                let _ = fs::remove_dir_all(&fresh);
                fs::create_dir_all(&fresh).map_err(disk)?;
                unpack(&part, &fresh, &["ffmpeg.exe", "ffprobe.exe", ".dll"]).map_err(disk)?;
                let _ = fs::remove_dir_all(&place);
                fs::rename(&fresh, &place).map_err(disk)
            }
        }
    }
}

fn fetch_text(app: &App, url: &str) -> Option<String> {
    for wait in [0, 1, 3] {
        std::thread::sleep(Duration::from_secs(wait));
        if let Ok(mut reply) = app.web.get(url).call()
            && reply.status() == 200
            && let Ok(text) = reply.body_mut().read_to_string()
        {
            return Some(text);
        }
    }
    None
}

/// The SHA-256 of `file` in a checksum list, or the only one there is.
pub fn checksum(text: &str, file: &str) -> Option<String> {
    let hash = |line: &str| {
        line.split_whitespace().find(|w| w.len() == 64 && w.bytes().all(|b| b.is_ascii_hexdigit())).map(str::to_lowercase)
    };
    text.lines()
        .filter(|l| l.split_whitespace().any(|w| w.trim_start_matches('*') == file))
        .find_map(hash)
        .or_else(|| {
            let all: Vec<_> = text.lines().filter_map(hash).collect();
            if let [only] = &all[..] { Some(only.clone()) } else { None }
        })
}

fn sha256(path: &Path) -> io::Result<String> {
    let (mut file, mut sum, mut buffer) = (File::open(path)?, Sha256::new(), vec![0; 1 << 20]);
    loop {
        match file.read(&mut buffer)? {
            0 => break,
            n => sum.update(&buffer[..n]),
        }
    }
    Ok(sum.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Download to a file. After a dropped connection it carries on where it stopped.
fn download(app: &App, source: &Source, to: &Path, report: &(dyn Fn(&'static str, u64, u64) + Sync)) -> Result<(), String> {
    let disk = |e: io::Error| match e.raw_os_error() {
        Some(112) => "The drive is full. YT Clips needs about 400 MB for its video tools.".to_string(),
        _ => format!("Can't save the video tools: {e}"),
    };
    let mut file = File::create(to).map_err(disk)?;
    let (mut got, mut total, mut failures) = (0u64, 0u64, 0);
    let mut buffer = vec![0; 256 * 1024];
    while failures < 6 {
        let before = got;
        let request = app.web.get(source.url).header("Range", format!("bytes={got}-"));
        if let Ok(mut reply) = request.call()
            && (reply.status() == 206 || (reply.status() == 200 && got == 0))
        {
            total = got + reply.body().content_length().unwrap_or(0);
            let mut body = reply.body_mut().as_reader();
            while let Ok(n) = body.read(&mut buffer) {
                if n == 0 {
                    break;
                }
                file.write_all(&buffer[..n]).map_err(disk)?;
                got += n as u64;
                report(source.name, got, total);
            }
        }
        if total > 0 && got >= total {
            return file.flush().map_err(disk);
        }
        failures = if got > before { 0 } else { failures + 1 };
        std::thread::sleep(Duration::from_millis(700 * (failures + 1)));
    }
    Err("Can't get the video tools. Check your internet connection, then paste the link again.".into())
}

/// Take only the wanted files out of a zip, by their plain names, and remove the zip.
fn unpack(archive: &Path, to: &Path, wanted: &[&str]) -> io::Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(archive)?).map_err(io::Error::other)?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(io::Error::other)?;
        let name = entry.name().map_err(io::Error::other)?.rsplit(['/', '\\']).next().unwrap_or("").to_string();
        if !name.is_empty() && wanted.iter().any(|w| if w.starts_with('.') { name.ends_with(w) } else { name == *w }) {
            let part = to.join(format!("{name}.part"));
            io::copy(&mut entry, &mut File::create(&part)?)?;
            fs::rename(&part, to.join(&name))?;
        }
    }
    drop(zip);
    fs::remove_file(archive)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_checksums() {
        let (a, b) = ("a".repeat(64), "B".repeat(64));
        let list = format!("{a}  yt-dlp.exe\n{b}  yt-dlp_x86.exe\n");
        assert_eq!(checksum(&list, "yt-dlp.exe"), Some(a.clone()));
        assert_eq!(checksum(&list, "other.zip"), None);
        assert_eq!(checksum(&format!("Algorithm : SHA256\nHash      : {b}\nPath : C:\\x.zip"), "x.zip"), Some("b".repeat(64)));
    }
}
