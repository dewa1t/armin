//! Windows plumbing: single instance + commands over a named pipe, link registration, HTTPS, encryption, memory use.

use std::{cell::RefCell, collections::HashSet, fs::File, io::{Read, Write}, os::windows::io::FromRawHandle, time::Duration};
use serde_json::{json, Value};
use windows::{core::{w, HSTRING, PCWSTR}, Win32::{
    Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, LPARAM, LRESULT, LocalFree, WPARAM},
    Networking::WinHttp::*,
    Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB},
    Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND},
    System::{
        Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS},
        LibraryLoader::GetModuleHandleW,
        Pipes::{ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT},
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX2},
        Registry::{RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ},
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

fn set_text(key: &str, name: PCWSTR, value: &str) -> windows::core::Result<()> {
    let data: Vec<u16> = value.encode_utf16().chain([0]).collect();
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), name, REG_SZ.0, Some(data.as_ptr().cast()), (data.len() * 2) as u32).ok() }
}

// Programs in RUN start at sign-in. Task Manager keeps its own on/off switch for each in RUN_SWITCH.
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_SWITCH: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

fn startup_command(name: &str) -> Option<String> {
    let mut buf = [0u16; 2048];
    let mut size = size_of_val(&buf) as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN), &HSTRING::from(name), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size)) };
    r.is_ok().then(|| String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]))
}

fn this_program() -> windows::core::Result<String> { Ok(format!("\"{}\"", std::env::current_exe()?.display())) }

pub fn starts_with_windows(name: &str) -> bool {
    let mut switch = [0u8; 64];
    let mut size = switch.len() as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN_SWITCH), &HSTRING::from(name), RRF_RT_REG_BINARY, None, Some(switch.as_mut_ptr().cast()), Some(&mut size)) };
    let switched_off = r.is_ok() && switch[0] & 1 == 1;
    startup_command(name).is_some() && !switched_off
}

pub fn set_start_with_windows(name: &str, on: bool) -> windows::core::Result<()> {
    let delete = |key: &str| {
        let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name)) };
        if r == ERROR_FILE_NOT_FOUND { Ok(()) } else { r.ok() }
    };
    delete(RUN_SWITCH)?;
    if on { set_text(RUN, PCWSTR(HSTRING::from(name).as_ptr()), &this_program()?) } else { delete(RUN) }
}

/// Points an existing startup entry at this program, in case its folder was moved.
pub fn repair_startup(name: &str) {
    if let (Some(old), Ok(now)) = (startup_command(name), this_program()) && old != now { let _ = set_text(RUN, PCWSTR(HSTRING::from(name).as_ptr()), &now); }
}

/// Makes Windows open armin:// links with this program (current user only).
pub fn register_links() {
    let Ok(exe) = std::env::current_exe() else { return };
    let set = |key: &str, name: PCWSTR, value: &str| { let _ = set_text(key, name, value); };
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

/// Encrypts with a key that Windows keeps for this user, so a copied file is useless elsewhere.
pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
    crypt(data, |i, o| unsafe { CryptProtectData(i, PCWSTR::null(), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, o) })
}

pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
    crypt(data, |i, o| unsafe { CryptUnprotectData(i, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, o) })
}

fn crypt(data: &[u8], f: impl Fn(*const CRYPT_INTEGER_BLOB, *mut CRYPT_INTEGER_BLOB) -> windows::core::Result<()>) -> Option<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    f(&input, &mut out).ok()?;
    let result = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    unsafe { LocalFree(Some(HLOCAL(out.pbData.cast()))); }
    Some(result)
}

struct Http(*mut core::ffi::c_void);
impl Http {
    fn new(h: *mut core::ffi::c_void) -> windows::core::Result<Self> { if h.is_null() { Err(windows::core::Error::from_thread()) } else { Ok(Self(h)) } }
}
impl Drop for Http { fn drop(&mut self) { let _ = unsafe { WinHttpCloseHandle(self.0) }; } }

/// One request through Windows' own HTTPS client: POST when there is a body, else GET. Gives the status and reply.
pub fn https(agent: &str, host: &str, path: &str, authorization: &str, body: Option<&str>) -> windows::core::Result<(u32, String)> {
    request(agent, host, 443, WINHTTP_FLAG_SECURE, path, authorization, body)
}

fn request(agent: &str, host: &str, port: u16, flags: WINHTTP_OPEN_REQUEST_FLAGS, path: &str, authorization: &str, body: Option<&str>) -> windows::core::Result<(u32, String)> {
    let headers: Vec<u16> = format!("Authorization: {authorization}\r\nContent-Type: application/json\r\n").encode_utf16().collect();
    let verb = if body.is_some() { w!("POST") } else { w!("GET") };
    let body = body.unwrap_or("").as_bytes();
    unsafe {
        let session = Http::new(WinHttpOpen(&HSTRING::from(agent), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0))?;
        WinHttpSetTimeouts(session.0, 15_000, 15_000, 15_000, 30_000)?;
        let server = Http::new(WinHttpConnect(session.0, &HSTRING::from(host), port, 0))?;
        let r = Http::new(WinHttpOpenRequest(server.0, verb, &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags))?;
        // A redirect would hand the token to another address.
        WinHttpSetOption(Some(r.0), WINHTTP_OPTION_REDIRECT_POLICY, Some(&WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes()))?;
        WinHttpSendRequest(r.0, Some(&headers), Some(body.as_ptr().cast()), body.len() as u32, body.len() as u32, 0)?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut())?;
        let (mut status, mut size) = (0u32, 4u32);
        WinHttpQueryHeaders(r.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some((&raw mut status).cast()), &mut size, std::ptr::null_mut())?;
        let mut reply = Vec::new();
        while reply.len() < 65536 {
            let (mut part, mut got) = ([0u8; 4096], 0u32);
            WinHttpReadData(r.0, part.as_mut_ptr().cast(), part.len() as u32, &mut got)?;
            if got == 0 { break; }
            reply.extend(&part[..got as usize]);
        }
        Ok((status, String::from_utf8_lossy(&reply).into_owned()))
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_encrypted_and_come_back() {
        let hidden = protect(b"my token").unwrap();
        assert!(!hidden.windows(8).any(|w| w == b"my token"));
        assert_eq!(unprotect(&hidden).unwrap(), b"my token");
        assert!(unprotect(b"damaged").is_none());
    }

    /// Answers one request on this PC with `reply` and returns our result and what was received.
    fn one_request(reply: &'static str, body: Option<&str>) -> (windows::core::Result<(u32, String)>, String) {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let end = body.unwrap_or("\r\n\r\n").to_string();
        let seen = std::thread::spawn(move || {
            let (mut c, _) = server.accept().unwrap();
            let (mut all, mut part) = (Vec::new(), [0u8; 4096]);
            while !all.ends_with(end.as_bytes()) { let n = c.read(&mut part).unwrap(); if n == 0 { break; } all.extend(&part[..n]); }
            c.write_all(reply.as_bytes()).unwrap();
            String::from_utf8(all).unwrap()
        });
        let r = request("test-client/1.0", "127.0.0.1", port, WINHTTP_OPEN_REQUEST_FLAGS(0), "/1/x", "Token abc", body);
        (r, seen.join().unwrap())
    }

    #[test]
    fn requests_are_sent_whole_and_redirects_are_not_followed() {
        let body = "{\"track\":\"Zażółć 東京\"}";
        let (r, seen) = one_request("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok", Some(body));
        assert_eq!(r.unwrap(), (200, "ok".into()));
        assert!(seen.starts_with("POST /1/x HTTP/1.1\r\n") && seen.contains("Authorization: Token abc\r\n") && seen.contains("User-Agent: test-client/1.0\r\n") && seen.ends_with(body), "{seen}");

        let (r, seen) = one_request("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", None);
        assert_eq!(r.unwrap().0, 302);
        assert!(seen.starts_with("GET /1/x "));

        let (r, _) = one_request("HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", Some("{}"));
        assert_eq!(r.unwrap().0, 401);
    }

    /// Needs the internet: cargo test -- --ignored
    #[test]
    #[ignore]
    fn listenbrainz_answers() {
        let (status, body) = https("test-client/1.0", "api.listenbrainz.org", "/1/validate-token", "Token 00000000-0000-0000-0000-000000000000", None).unwrap();
        assert!(status == 200 && serde_json::from_str::<Value>(&body).unwrap()["valid"] == false, "{status} {body}");
    }

    #[test]
    fn start_with_windows_follows_task_manager() {
        let name = "Armin-unit-test"; // never the real entry
        set_start_with_windows(name, true).unwrap();
        assert!(starts_with_windows(name));
        assert_eq!(startup_command(name).unwrap(), this_program().unwrap());

        set_text(RUN, PCWSTR(HSTRING::from(name).as_ptr()), "\"C:\\old place\\armin.exe\"").unwrap();
        repair_startup(name);
        assert_eq!(startup_command(name).unwrap(), this_program().unwrap());

        // Switched off in Task Manager: shown as off, and turning it on here works again.
        let off = [3u8, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8];
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN_SWITCH), &HSTRING::from(name), windows::Win32::System::Registry::REG_BINARY.0, Some(off.as_ptr().cast()), 12).ok().unwrap(); }
        assert!(!starts_with_windows(name));
        set_start_with_windows(name, true).unwrap();
        assert!(starts_with_windows(name));

        set_start_with_windows(name, false).unwrap();
        assert!(!starts_with_windows(name) && startup_command(name).is_none());
        repair_startup(name); // must not switch it back on
        assert!(startup_command(name).is_none());
        set_start_with_windows(name, false).unwrap(); // already off is fine
    }
}
