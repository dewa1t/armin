//! Windows plumbing: single instance + commands over a named pipe, link registration, memory use.

use std::{cell::RefCell, collections::HashSet, fs::File, io::{Read, Write}, os::windows::io::FromRawHandle, time::Duration};
use serde_json::{json, Value};
use windows::{core::{w, HSTRING, PCWSTR}, Win32::{
    Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, HANDLE, LPARAM, LRESULT, WPARAM},
    Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND},
    System::{
        Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS},
        LibraryLoader::GetModuleHandleW,
        Pipes::{ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT},
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX2},
        Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ},
        Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    },
    UI::Shell::{Shell_NotifyIconW, NIF_INFO, NIIF_NOSOUND, NIIF_RESPECT_QUIET_TIME, NIM_MODIFY, NOTIFYICONDATAW},
    UI::WindowsAndMessaging::{CallNextHookEx, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, MSLLHOOKSTRUCT, WH_MOUSE_LL, WM_MOUSEWHEEL},
}};

/// Left, top, right, bottom in screen pixels.
pub type Area = (i32, i32, i32, i32);

struct Wheel { hook: HHOOK, area: Area, carry: i32, on_steps: Box<dyn Fn(i32)> }
thread_local! { static WHEEL: RefCell<Option<Wheel>> = const { RefCell::new(None) }; }

/// Reports wheel notches over `area`. Tray icons get no wheel messages, so this listens to the mouse,
/// but only between watch_wheel and stop_wheel, i.e. while the pointer is on the icon.
pub fn watch_wheel(area: Area, on_steps: impl Fn(i32) + 'static) -> windows::core::Result<()> {
    stop_wheel();
    // Windows refuses a global hook without a module handle.
    let hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(wheel_hook), Some(GetModuleHandleW(None)?.into()), 0)? };
    WHEEL.with(|s| *s.borrow_mut() = Some(Wheel { hook, area, carry: 0, on_steps: Box::new(on_steps) }));
    Ok(())
}

pub fn stop_wheel() {
    if let Some(s) = WHEEL.with(|s| s.borrow_mut().take()) { let _ = unsafe { UnhookWindowsHookEx(s.hook) }; }
}

unsafe extern "system" fn wheel_hook(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 && w.0 as u32 == WM_MOUSEWHEEL {
        let info = unsafe { &*(l.0 as *const MSLLHOOKSTRUCT) };
        let handled = WHEEL.with(|s| {
            let mut s = s.borrow_mut();
            let Some(s) = s.as_mut() else { return false };
            let (p, a) = (info.pt, s.area);
            if p.x < a.0 || p.x >= a.2 || p.y < a.1 || p.y >= a.3 { return false; }
            s.carry += (info.mouseData >> 16) as i16 as i32; // touchpads send fractions of a notch
            let steps = s.carry / 120;
            s.carry %= 120;
            if steps != 0 { (s.on_steps)(steps); }
            true
        });
        if handled { return LRESULT(1); }
    }
    unsafe { CallNextHookEx(None, code, w, l) }
}

/// Becomes the running instance and calls `on_msg` for each message; false if another instance has the name.
pub fn listen(name: &str, on_msg: impl Fn(String) + Send + 'static) -> bool {
    let h = unsafe {
        CreateNamedPipeW(&HSTRING::from(name), PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, 1, 0, 4096, 0, None)
    };
    if h.is_invalid() { return false; }
    let raw = h.0 as isize;
    std::thread::spawn(move || {
        let h = HANDLE(raw as *mut _);
        let mut pipe = unsafe { File::from_raw_handle(raw as *mut _) };
        loop {
            let connected = unsafe { ConnectNamedPipe(h, None) };
            if connected.is_ok() || connected.is_err_and(|e| e.code() == ERROR_PIPE_CONNECTED.to_hresult()) {
                let mut buf = Vec::new();
                let _ = Read::by_ref(&mut pipe).take(4096).read_to_end(&mut buf);
                if let Ok(s) = String::from_utf8(buf) && !s.is_empty() { on_msg(s); }
            } else {
                std::thread::sleep(Duration::from_millis(200));
            }
            let _ = unsafe { DisconnectNamedPipe(h) };
        }
    });
    true
}

/// Hands a message to the running instance.
pub fn send(name: &str, msg: &str) -> bool {
    for _ in 0..20 {
        if let Ok(mut f) = File::options().write(true).open(name) { return f.write_all(msg.as_bytes()).is_ok(); }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Makes Windows open armin:// links with this program (current user only).
pub fn register_links() {
    let Ok(exe) = std::env::current_exe() else { return };
    let set = |key: &str, name: PCWSTR, value: &str| {
        let data: Vec<u16> = value.encode_utf16().chain([0]).collect();
        unsafe { let _ = RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), name, REG_SZ.0, Some(data.as_ptr().cast()), (data.len() * 2) as u32); }
    };
    set(r"Software\Classes\armin", PCWSTR::null(), "URL:Armin link");
    set(r"Software\Classes\armin", w!("URL Protocol"), "");
    set(r"Software\Classes\armin\shell\open\command", PCWSTR::null(), &format!("\"{}\" \"%1\"", exe.display()));
}

/// Shows a small silent notification from the tray icon.
pub fn notify(tray_window: *mut core::ffi::c_void, text: &str) -> bool {
    let mut d = NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: windows::Win32::Foundation::HWND(tray_window), uFlags: NIF_INFO, ..Default::default() };
    let fill = |to: &mut [u16], s: &str| { let end = to.len() - 1; for (a, b) in to[..end].iter_mut().zip(s.encode_utf16()) { *a = b; } };
    fill(&mut d.szInfo, text);
    fill(&mut d.szInfoTitle, "Armin");
    d.dwInfoFlags = NIIF_NOSOUND | NIIF_RESPECT_QUIET_TIME;
    // The tray library picks a small number for its icon and does not expose it.
    (1..=8).any(|id| { d.uID = id; unsafe { Shell_NotifyIconW(NIM_MODIFY, &d).as_bool() } })
}

/// Memory of this process and everything it started, in MB. `taskmgr` matches Task Manager's column.
pub fn memory() -> Value {
    let (mut taskmgr, mut private, mut procs) = (0usize, 0usize, 0u32);
    unsafe {
        let mut list = Vec::new();
        if let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
            let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut ok = Process32FirstW(snap, &mut e).is_ok();
            while ok { list.push((e.th32ProcessID, e.th32ParentProcessID)); ok = Process32NextW(snap, &mut e).is_ok(); }
            let _ = CloseHandle(snap);
        }
        let mut seen = HashSet::new();
        let mut todo = vec![std::process::id()];
        while let Some(pid) = todo.pop() {
            if !seen.insert(pid) { continue; }
            todo.extend(list.iter().filter(|p| p.1 == pid).map(|p| p.0));
            let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { continue };
            let mut c = PROCESS_MEMORY_COUNTERS_EX2::default();
            if GetProcessMemoryInfo(h, &mut c as *mut _ as *mut _, size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32).is_ok() {
                taskmgr += c.PrivateWorkingSetSize; private += c.PrivateUsage; procs += 1;
            }
            let _ = CloseHandle(h);
        }
    }
    json!({ "taskmgr": taskmgr >> 20, "private": private >> 20, "procs": procs })
}
