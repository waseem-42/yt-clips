//! The few things that need Windows itself.
use std::ffi::c_void;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::ptr::{null, null_mut};
use std::sync::Arc;

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{SetCurrentProcessExplicitAppUserModelID, ShellExecuteW};
use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, MessageBoxW, SW_SHOWNORMAL};

const NO_WINDOW: u32 = 0x0800_0000;

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// A program and everything it starts. It ends when this is dropped, even if the app crashes.
pub struct Group(HANDLE);
unsafe impl Send for Group {}
unsafe impl Sync for Group {}

impl Group {
    fn new() -> io::Result<Group> {
        unsafe {
            let handle = CreateJobObjectW(null(), null());
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let group = Group(handle);
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
            if SetInformationJobObject(handle, JobObjectExtendedLimitInformation, &raw const info as *const c_void, size) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(group)
        }
    }

    pub fn stop(&self) {
        unsafe { TerminateJobObject(self.0, 1) };
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// Start a program without a console window, together with the group that can stop it.
pub fn start(command: &mut Command) -> io::Result<(Child, Arc<Group>)> {
    let group = Group::new()?;
    let mut child = command.creation_flags(NO_WINDOW).spawn()?;
    if unsafe { AssignProcessToJobObject(group.0, child.as_raw_handle() as HANDLE) } == 0 {
        let error = io::Error::last_os_error();
        // it may simply have finished already
        if !matches!(child.try_wait(), Ok(Some(_))) {
            let _ = child.kill();
            return Err(error);
        }
    }
    Ok((child, Arc::new(group)))
}

/// Signalled whenever the app is opened while it is open already.
pub struct OpenedAgain(HANDLE);
unsafe impl Send for OpenedAgain {}

impl OpenedAgain {
    pub fn each_time(self, act: impl Fn()) {
        while unsafe { WaitForSingleObject(self.0, INFINITE) } == 0 {
            act();
        }
    }
}

/// None when the app is open already. That window is then asked to come to the front.
pub fn only_one(name: &str) -> Option<OpenedAgain> {
    let name = wide(&name.replace(['\\', '/'], "|"));
    unsafe {
        let event = CreateEventW(null(), 0, 0, name.as_ptr());
        if !event.is_null() && GetLastError() == ERROR_ALREADY_EXISTS {
            AllowSetForegroundWindow(ASFW_ANY);
            SetEvent(event);
            return None;
        }
        Some(OpenedAgain(event))
    }
}

pub fn set_app_id() {
    unsafe { SetCurrentProcessExplicitAppUserModelID(wide("YTClips.App").as_ptr()) };
}

/// Make the title bar the page's own dark colour (Windows 11; older versions ignore it).
pub fn dark_title_bar(window: isize, (r, g, b): (u8, u8, u8)) {
    let colour = r as u32 | (g as u32) << 8 | (b as u32) << 16;
    for (attribute, value) in [(20, 1u32), (35, colour)] {
        unsafe { DwmSetWindowAttribute(window as _, attribute, &raw const value as *const c_void, 4) };
    }
}

pub fn ask(window: isize, text: &str) -> bool {
    const YES_NO_QUESTION: u32 = 0x4 | 0x20;
    unsafe { MessageBoxW(window as _, wide(text).as_ptr(), wide("YT Clips").as_ptr(), YES_NO_QUESTION) == 6 }
}

pub fn say(text: &str) {
    unsafe { MessageBoxW(null_mut(), wide(text).as_ptr(), wide("YT Clips").as_ptr(), 0x30) };
}

/// Open a file or folder with whatever Windows uses for it.
pub fn open(path: &Path) -> bool {
    let (verb, file) = (wide("open"), wide(&path.to_string_lossy()));
    unsafe { ShellExecuteW(null_mut(), verb.as_ptr(), file.as_ptr(), null(), null(), SW_SHOWNORMAL) as isize > 32 }
}

pub fn show_in_folder(path: &Path) -> bool {
    Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn().is_ok()
}

pub fn clipboard_text() -> String {
    const UNICODE_TEXT: u32 = 13;
    for _ in 0..5 {
        // another program may be holding it for a moment
        unsafe {
            if OpenClipboard(null_mut()) != 0 {
                let mut text = String::new();
                let handle = GetClipboardData(UNICODE_TEXT);
                if !handle.is_null() {
                    let start = GlobalLock(handle) as *const u16;
                    if !start.is_null() {
                        let units = std::slice::from_raw_parts(start, (GlobalSize(handle) / 2).min(4000));
                        let end = units.iter().position(|u| *u == 0).unwrap_or(units.len());
                        text = String::from_utf16_lossy(&units[..end]);
                        GlobalUnlock(handle);
                    }
                }
                CloseClipboard();
                return text;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    String::new()
}
