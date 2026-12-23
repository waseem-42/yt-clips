//! YT Clips: watch a video, choose the part to keep, download it.
//!
//! The window shows a web page (ui/ytclips_ui_v3.html) in Windows' own WebView2.
//! `app` is what is behind it, `server` connects the two, `engine` talks to yt-dlp,
//! and `tools` fetches yt-dlp, ffmpeg and Deno the first time.
#![windows_subsystem = "windows"]

mod app;
mod engine;
mod server;
mod tools;
mod win;

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use tao::dpi::{LogicalSize, PhysicalPosition};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::windows::{IconExtWindows, WindowBuilderExtWindows, WindowExtWindows};
use tao::window::{Icon, Theme, WindowBuilder};
use wry::{NewWindowResponse, WebContext, WebViewBuilder, WebViewBuilderExtWindows};

use app::{App, Ask};

/// The page's background, also used for the title bar.
const SHADOW: (u8, u8, u8) = (0x13, 0x25, 0x2B);

fn main() {
    if let Err(problem) = open_window() {
        win::say(&format!("YT Clips couldn't open.\n\n{problem}"));
    }
}

fn open_window() -> Result<(), Box<dyn std::error::Error>> {
    win::set_app_id();
    // YTCLIPS_HOME is for testing with an empty set of settings and tools
    let data = std::env::var_os("YTCLIPS_HOME").map(PathBuf::from);
    let data = data.or_else(|| dirs::data_local_dir().map(|d| d.join("YT Clips"))).ok_or("No folder for its settings.")?;
    fs::create_dir_all(&data)?;
    let Some(opened_again) = win::only_one(&format!("YT Clips {}", data.display())) else {
        return Ok(()); // it is open already, and has been asked to come to the front
    };
    if wry::webview_version().is_err() && !get_webview(&data)? {
        return Ok(());
    }

    let events = EventLoopBuilder::<Ask>::with_user_event().build();
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let app = App::new(data.clone(), listener.local_addr()?.port(), events.create_proxy());
    let server = app.clone();
    thread::spawn(move || server::serve(server, listener));

    let (width, height) = (1164.0, 762.0);
    let window = WindowBuilder::new()
        .with_title("YT Clips")
        .with_inner_size(LogicalSize::new(width, height))
        .with_min_inner_size(LogicalSize::new(924.0, 600.0))
        .with_background_color((SHADOW.0, SHADOW.1, SHADOW.2, 255))
        .with_theme(Some(Theme::Dark))
        .with_window_icon(Icon::from_resource(1, None).ok())
        .with_taskbar_icon(Icon::from_resource(1, Some((256, 256).into())).ok())
        .with_visible(false)
        .build(&events)?;
    win::dark_title_bar(window.hwnd(), SHADOW);
    if let Some(monitor) = window.current_monitor() {
        let (screen, place, mine) = (monitor.size(), monitor.position(), window.outer_size());
        let taskbar = (48.0 * monitor.scale_factor()) as u32;
        if mine.width > screen.width || mine.height + taskbar > screen.height {
            window.set_maximized(true); // a small laptop screen
        } else {
            let x = place.x + (screen.width - mine.width) as i32 / 2;
            let y = place.y + (screen.height - taskbar - mine.height) as i32 / 2;
            window.set_outer_position(PhysicalPosition::new(x, y));
        }
    }

    // the web view uses this for as long as the app is open
    let context = Box::leak(Box::new(WebContext::new(Some(data.join("web")))));
    let home = app.address.clone();
    let page = WebViewBuilder::new_with_web_context(context)
        .with_url(&app.address)
        .with_background_color((SHADOW.0, SHADOW.1, SHADOW.2, 255))
        .with_browser_accelerator_keys(false)
        .with_navigation_handler(move |url| url.starts_with(&home))
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .build(&window)?;
    window.set_visible(true);
    window.set_focus();

    let again = app.clone();
    thread::spawn(move || opened_again.each_time(|| again.ask_window(Ask::Show)));

    let asking = Arc::new(AtomicBool::new(false));
    events.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        let _keep = &page;
        match event {
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                if !app.busy() {
                    app.ask_window(Ask::Quit);
                } else if !asking.swap(true, Ordering::SeqCst) {
                    let (app, asking, handle) = (app.clone(), asking.clone(), window.hwnd());
                    thread::spawn(move || {
                        if win::ask(handle, "A download is running. Stop it and close?") {
                            app.ask_window(Ask::Quit);
                        }
                        asking.store(false, Ordering::SeqCst);
                    });
                }
            }
            Event::UserEvent(Ask::Quit) => {
                window.set_visible(false);
                app.shut_down();
                *flow = ControlFlow::Exit;
            }
            Event::UserEvent(Ask::Show) => {
                window.set_minimized(false);
                window.set_focus();
            }
            Event::UserEvent(Ask::ChooseFolder(start, answer)) => {
                let dialog = rfd::FileDialog::new().set_title("Save to").set_directory(start).set_parent(&window);
                thread::spawn(move || answer.send(dialog.pick_folder()));
            }
            _ => {}
        }
    })
}

/// Windows 11 always has WebView2. On an older PC without it, Microsoft's own installer adds it.
fn get_webview(data: &Path) -> Result<bool, Box<dyn std::error::Error>> {
    let question = "This PC is missing Microsoft WebView2, which YT Clips needs to show its window.\n\n\
                    Get it from Microsoft now? It's free and takes a minute or two.";
    if !win::ask(0, question) {
        return Ok(false);
    }
    let setup = data.join("MicrosoftEdgeWebview2Setup.exe");
    let mut reply = tools::web_client().get("https://go.microsoft.com/fwlink/p/?LinkId=2124703").call()?;
    if reply.status() != 200 {
        return Err("Microsoft's download page didn't answer. Try again later.".into());
    }
    std::io::copy(&mut reply.body_mut().as_reader(), &mut fs::File::create(&setup)?)?;
    Command::new(&setup).arg("/install").status()?;
    let _ = fs::remove_file(&setup);
    wry::webview_version().map(|_| true).map_err(|_| "WebView2 wasn't installed. Open YT Clips again to retry.".into())
}
