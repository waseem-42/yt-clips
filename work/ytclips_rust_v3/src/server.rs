//! A tiny web server that only this PC and only this page can reach.
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::mpsc::RecvTimeoutError;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::app::{App, Source};
use crate::engine::Stream;

const PAGE: &str = include_str!("../ui/ytclips_ui_v3.html");
const CSP: &str = "default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'unsafe-inline'; \
                   img-src https: data:; media-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'";
/// Sites slow down long single requests, so ask in pieces.
const PIECE: u64 = 8 * 1024 * 1024;

pub fn serve(app: Arc<App>, listener: TcpListener) {
    for socket in listener.incoming().flatten() {
        let app = app.clone();
        thread::spawn(move || {
            // an error means that the page closed the connection: the player does that whenever it jumps
            let _ = Connection::new(socket).and_then(|mut c| c.answer_all(&app));
        });
    }
}

struct Asked {
    post: bool,
    path: String,
    range: Option<(u64, Option<u64>)>,
    body: Vec<u8>,
}

struct Connection {
    reader: BufReader<TcpStream>,
    out: TcpStream,
    close: bool,
}

/// "bytes=5-9" or "bytes=5-"
pub fn parse_range(text: &str) -> Option<(u64, Option<u64>)> {
    let (first, last) = text.trim().strip_prefix("bytes=")?.split_once('-')?;
    Some((first.parse().ok()?, last.parse().ok()))
}

impl Connection {
    fn new(out: TcpStream) -> io::Result<Connection> {
        out.set_nodelay(true)?;
        Ok(Connection { reader: BufReader::new(out.try_clone()?), out, close: false })
    }

    fn answer_all(&mut self, app: &Arc<App>) -> io::Result<()> {
        while !self.close {
            let Some(asked) = self.read_request()? else { break };
            self.answer(app, asked)?;
        }
        Ok(())
    }

    fn read_request(&mut self) -> io::Result<Option<Asked>> {
        let bad = || io::Error::from(io::ErrorKind::InvalidData);
        let mut head = (&mut self.reader).take(64 * 1024);
        let mut line = String::new();
        if head.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let mut words = line.split_whitespace();
        let (method, path) = (words.next().ok_or_else(bad)?.to_string(), words.next().ok_or_else(bad)?.to_string());
        let (mut range, mut length) = (None, 0);
        loop {
            line.clear();
            if head.read_line(&mut line)? == 0 {
                return Err(bad());
            }
            let Some((name, value)) = line.trim_end().split_once(':') else { break };
            match name.to_ascii_lowercase().as_str() {
                "range" => range = parse_range(value),
                "content-length" => length = value.trim().parse().map_err(|_| bad())?,
                _ => {}
            }
        }
        if length > 1024 * 1024 {
            return Err(bad());
        }
        let mut body = vec![0; length];
        self.reader.read_exact(&mut body)?;
        Ok(Some(Asked { post: method == "POST", path, range, body }))
    }

    fn head(&mut self, status: u16, headers: &[(&str, &str)]) -> io::Result<()> {
        let mut text = format!("HTTP/1.1 {status} OK\r\n");
        for (name, value) in headers {
            text += &format!("{name}: {value}\r\n");
        }
        if self.close {
            text += "Connection: close\r\n";
        }
        self.out.write_all((text + "\r\n").as_bytes())
    }

    fn reply(&mut self, status: u16, kind: &str, body: &[u8], more: &[(&str, &str)]) -> io::Result<()> {
        let length = body.len().to_string();
        let mut headers = vec![("Content-Type", kind), ("Content-Length", &length), ("Cache-Control", "no-store")];
        headers.extend(more);
        self.head(status, &headers)?;
        self.out.write_all(body)
    }

    fn answer(&mut self, app: &Arc<App>, asked: Asked) -> io::Result<()> {
        let path = asked.path.split('?').next().unwrap_or("");
        // everything needs the secret, so no other program or website can use this
        let route = path.strip_prefix('/').and_then(|p| p.strip_prefix(app.secret.as_str())).and_then(|p| p.strip_prefix('/'));
        let Some(route) = route else { return self.reply(404, "text/plain", b"", &[]) };
        if asked.post {
            let data: Value = serde_json::from_slice(&asked.body).unwrap_or(json!({}));
            return match route.strip_prefix("api/").and_then(|name| app.act(name, &data)) {
                Some(result) => self.reply(200, "application/json", result.to_string().as_bytes(), &[]),
                None => self.reply(404, "text/plain", b"", &[]),
            };
        }
        match route.split_once('/') {
            None if route.is_empty() => {
                self.reply(200, "text/html; charset=utf-8", PAGE.as_bytes(), &[("Content-Security-Policy", CSP)])
            }
            None if route == "events" => self.send_events(app),
            Some((kind, n)) => match app.source(kind, n.parse().unwrap_or(-1)) {
                Some(Source::File(path, kind)) => self.send_file(File::open(path)?, kind, asked.range),
                Some(Source::Stream(stream)) => self.send_stream(app, &stream, asked.range),
                None => self.reply(404, "text/plain", b"", &[]),
            },
            _ => self.reply(404, "text/plain", b"", &[]),
        }
    }

    fn send_events(&mut self, app: &App) -> io::Result<()> {
        let events = app.listen();
        self.close = true;
        self.head(200, &[("Content-Type", "text/event-stream"), ("Cache-Control", "no-store")])?;
        loop {
            let text = match events.recv_timeout(Duration::from_secs(15)) {
                Ok(event) => format!("data: {event}\n\n"),
                Err(RecvTimeoutError::Timeout) => ": still here\n\n".into(),
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            };
            self.out.write_all(text.as_bytes())?;
        }
    }

    fn start_media(&mut self, kind: &str, first: u64, last: u64, total: u64, partial: bool) -> io::Result<()> {
        let (length, range) = ((last + 1 - first).to_string(), format!("bytes {first}-{last}/{total}"));
        let mut headers = vec![("Content-Type", kind), ("Accept-Ranges", "bytes"), ("Content-Length", &length)];
        if partial {
            headers.push(("Content-Range", &range));
        }
        self.head(if partial { 206 } else { 200 }, &headers)
    }

    fn send_file(&mut self, mut file: File, kind: &str, range: Option<(u64, Option<u64>)>) -> io::Result<()> {
        let total = file.metadata()?.len();
        let (first, last) = range.unwrap_or((0, None));
        if first >= total {
            return self.reply(416, "text/plain", b"", &[("Content-Range", &format!("bytes */{total}"))]);
        }
        let last = last.unwrap_or(total - 1).clamp(first, total - 1);
        self.start_media(kind, first, last, total, range.is_some())?;
        file.seek(SeekFrom::Start(first))?;
        io::copy(&mut file.take(last + 1 - first), &mut self.out)?;
        Ok(())
    }

    /// Pass a site's stream on to the player, with the headers the site wants to see.
    fn send_stream(&mut self, app: &App, stream: &Stream, range: Option<(u64, Option<u64>)>) -> io::Result<()> {
        let (first, mut last) = range.unwrap_or((0, None));
        let (mut at, mut started, mut failures) = (first, false, 0u32);
        let mut buffer = vec![0; 64 * 1024];
        while last.is_none_or(|last| at <= last) {
            let (before, mut code) = (at, 0);
            let stop = last.unwrap_or(u64::MAX).min(at + PIECE - 1);
            let mut request = app.web.get(&stream.url).header("Range", format!("bytes={at}-{stop}"));
            for (name, value) in &stream.headers {
                if !name.eq_ignore_ascii_case("range") && !name.eq_ignore_ascii_case("accept-encoding") {
                    request = request.header(name, value);
                }
            }
            match request.header("Accept-Encoding", "identity").call() {
                Ok(reply) if reply.status().as_u16() >= 400 => code = reply.status().as_u16(),
                Ok(mut reply) => {
                    let header = |name: &str| reply.headers().get(name).and_then(|v| v.to_str().ok());
                    let total = header("content-range").and_then(|r| r.rsplit('/').next()?.parse::<u64>().ok());
                    match total.filter(|_| reply.status().as_u16() == 206) {
                        None if started => break, // this site only sends the whole thing
                        None => {
                            self.close = true;
                            let length = header("content-length").map(str::to_string);
                            let mut headers = vec![("Content-Type", stream.kind.as_str())];
                            headers.extend(length.as_deref().map(|l| ("Content-Length", l)));
                            self.head(200, &headers)?;
                            let mut body = reply.body_mut().as_reader();
                            while let Ok(got @ 1..) = body.read(&mut buffer) {
                                self.out.write_all(&buffer[..got])?;
                            }
                            return Ok(());
                        }
                        Some(size) => {
                            if !started {
                                let end = last.unwrap_or(u64::MAX).min(size.saturating_sub(1));
                                last = Some(end);
                                self.start_media(&stream.kind, first, end, size, range.is_some())?;
                                started = true;
                            }
                            let mut body = reply.body_mut().as_reader().take(stop + 1 - at);
                            while let Ok(got @ 1..) = body.read(&mut buffer) {
                                self.out.write_all(&buffer[..got])?;
                                at += got as u64;
                            }
                        }
                    }
                }
                Err(_) => {}
            }
            let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|t| t.as_secs_f64()).unwrap_or(0.0);
            if code == 403 && now < stream.ready_at + 10.0 {
                thread::sleep(Duration::from_millis(700)); // too early: ask again
                continue;
            }
            if (400..500).contains(&code) && !started {
                return self.reply(if code == 416 { 416 } else { 502 }, "text/plain", b"", &[]);
            }
            failures = if at > before { 0 } else { failures + 1 }; // a dropped line carries on where it stopped
            if failures > 3 {
                break;
            }
            thread::sleep(Duration::from_millis(400 * failures as u64));
        }
        if !started {
            return self.reply(502, "text/plain", b"", &[]);
        }
        if last.is_none_or(|last| at <= last) {
            self.close = true; // the player asks again from here
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::parse_range;

    #[test]
    fn ranges() {
        assert_eq!(parse_range(" bytes=5-9"), Some((5, Some(9))));
        assert_eq!(parse_range("bytes=5-"), Some((5, None)));
        assert_eq!(parse_range("bytes=-5"), None);
    }
}
