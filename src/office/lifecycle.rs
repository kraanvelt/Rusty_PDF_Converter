//! Office's local COM server may be started by Windows, outside the worker's
//! process tree. Record only servers started after our worker. During shutdown
//! recheck their creation timestamp, executable, and lack of visible windows.
use super::{Options, PROTECTED};
use anyhow::{Result, bail};
use std::{
    fs,
    io::Write,
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread::sleep,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, FILETIME, HANDLE, HWND, LPARAM},
        System::Threading::{
            CREATE_NO_WINDOW, GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW,
            TerminateProcess,
        },
        UI::WindowsAndMessaging::{
            EnumWindows, FindWindowW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
        },
    },
    core::{BOOL, PWSTR, w},
};

fn pid(window: HWND) -> u32 {
    let mut id = 0;
    if !window.0.is_null() {
        unsafe {
            GetWindowThreadProcessId(window, Some(&mut id));
        }
    }
    id
}

struct Search<'a> {
    caption: &'a str,
    window: HWND,
}
pub(super) fn caption_window(caption: &str) -> HWND {
    unsafe extern "system" fn find(hwnd: HWND, param: LPARAM) -> BOOL {
        // EnumWindows invokes this synchronously while the caller's search lives.
        let search = unsafe { &mut *(param.0 as *mut Search<'_>) };
        let mut text = [0u16; 256];
        let len = unsafe { GetWindowTextW(hwnd, &mut text) };
        if len > 0 && String::from_utf16_lossy(&text[..len as usize]).contains(search.caption) {
            search.window = hwnd;
        }
        BOOL(1)
    }
    let mut search = Search {
        caption,
        window: HWND::default(),
    };
    let _ = unsafe { EnumWindows(Some(find), LPARAM((&mut search as *mut Search) as isize)) };
    search.window
}
pub(super) fn ppt_window() -> HWND {
    unsafe { FindWindowW(w!("PPTFrameClass"), None).unwrap_or_default() }
}

fn hidden(id: u32) -> bool {
    unsafe extern "system" fn visible(hwnd: HWND, param: LPARAM) -> BOOL {
        BOOL::from(!(unsafe { IsWindowVisible(hwnd) }.as_bool() && pid(hwnd) == param.0 as u32))
    }
    // Any matching window stops enumeration. Fail closed on enumeration errors.
    unsafe { EnumWindows(Some(visible), LPARAM(id as isize)).is_ok() }
}

fn created(process: HANDLE) -> Option<u64> {
    let [mut born, mut ended, mut kernel, mut user] = [FILETIME::default(); 4];
    unsafe { GetProcessTimes(process, &mut born, &mut ended, &mut kernel, &mut user).ok()? }
    Some((u64::from(born.dwHighDateTime) << 32) | u64::from(born.dwLowDateTime))
}

pub(super) fn marker(work: &Path, name: &str, value: &str) {
    if let Ok(mut file) = fs::File::create_new(work.join(name)) {
        let _ = file.write_all(value.as_bytes());
    }
}

pub(super) fn record(hwnd: HWND, work: &Path) {
    let id = pid(hwnd);
    if let Ok(handle) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id) } {
        let born = created(handle);
        let worker = created(unsafe { GetCurrentProcess() });
        let _ = unsafe { CloseHandle(handle) };
        if let (Some(start), Some(ours)) = (born, worker)
            && start >= ours
        {
            marker(work, "office.pid", &format!("{id} {start}"));
            return;
        }
    }
    let _ = fs::write(work.join("office.pid"), "untracked");
}

fn stop_if_owned(work: &Path, kind: &str) {
    let Ok(pair) = fs::read_to_string(work.join("office.pid")) else {
        return;
    };
    let Some((id, when)) = pair.split_once(' ') else {
        return;
    };
    let (Ok(id), Ok(born)) = (id.parse::<u32>(), when.parse::<u64>()) else {
        return;
    };
    let expected = match kind {
        "word" => "WINWORD.EXE",
        "excel" => "EXCEL.EXE",
        "powerpoint" => "POWERPNT.EXE",
        _ => return,
    };
    if let Ok(handle) = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
            false,
            id,
        )
    } {
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let name = unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        };
        if name.is_ok()
            && created(handle) == Some(born)
            && Path::new(&String::from_utf16_lossy(&buf[..len as usize]))
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case(expected))
            && hidden(id)
        {
            let _ = unsafe { TerminateProcess(handle, 1) };
        }
        let _ = unsafe { CloseHandle(handle) };
    }
}

pub(super) fn microsoft(
    kind: &str,
    src: &Path,
    out: &Path,
    work: &Path,
    opts: &Options,
    cancel: &AtomicBool,
) -> Result<()> {
    crate::check(cancel)?;
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--office-worker")
        .arg(kind)
        .arg(src)
        .arg(out)
        .arg(if opts.fit_sheets { "1" } else { "0" })
        .arg(&opts.quality)
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .current_dir(work)
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(240);
    let mut done = None;
    let mut stopping = None;
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() && done.is_none() {
                let detail = fs::read_to_string(work.join("office.err")).unwrap_or_default();
                if detail.to_lowercase().contains("password") {
                    bail!(PROTECTED);
                }
                bail!("Microsoft Office could not open this document.");
            }
            break;
        }
        let now = Instant::now();
        if work.join("office.done").is_file() {
            done.get_or_insert(now);
        }
        let finished = done.is_some_and(|t| now.duration_since(t) > Duration::from_secs(5));
        if cancel.load(Ordering::Relaxed) || now > deadline || finished {
            // Wait briefly for CreateInstance to finish and hand over the server PID.
            let since = *stopping.get_or_insert(now);
            if work.join("office.pid").is_file()
                || now.duration_since(since) > Duration::from_secs(8)
            {
                let _ = child.kill();
                let _ = child.wait();
                stop_if_owned(work, kind);
                crate::check(cancel)?;
                if !finished {
                    bail!("Microsoft Office took too long and was stopped.");
                }
                break;
            }
        }
        sleep(Duration::from_millis(40));
    }
    crate::check(cancel)?;
    if !out.metadata().is_ok_and(|m| m.len() > 0) {
        bail!("Microsoft Office could not open this document.");
    }
    Ok(())
}
