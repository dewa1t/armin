#![windows_subsystem = "windows"]
//! Armin: plays Apple Music links from the tray.
//! The tray part is always on and tiny. The "engine" (WebView2 running Apple's own embed player)
//! exists only while music is needed and is closed after a long pause.

mod scrobble;
mod win;

use std::{fs::OpenOptions, io::Write, path::PathBuf, sync::mpsc, time::{Duration, Instant, SystemTime}};
use scrobble::{Job, News};
use serde_json::{json, Value};
use tao::{
    dpi::LogicalSize,
    event::{Event, StartCause, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
    window::{Window, WindowBuilder},
};
use tray_icon::{menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu}, Icon, Rect, TrayIcon, TrayIconBuilder, TrayIconEvent};
use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
use windows::core::HSTRING;
use wry::{NewWindowResponse, WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows};

const START_PATH: &str = "playlist/todays-hits/pl.f4d106fed2bd41149aaacabb233eb5eb";
// Never add --disable-component-update: WebView2 registers its Widevine DRM module through it,
// and without DRM Apple silently serves 90-second previews.
const BROWSER_ARGS: &str = "--autoplay-policy=no-user-gesture-required --disable-gpu --in-process-gpu --renderer-process-limit=1 \
--disable-background-networking --disable-features=SitePerProcess,IsolateOrigins,Translate,MediaRouter,AudioServiceOutOfProcess \
--enable-features=NetworkServiceInProcess2 --js-flags=--optimize-for-size";
// Never block *.mp4: full songs are delivered as encrypted .mp4 files (previews are not).
const BLOCKED: [&str; 9] = ["*mzstatic.com/image/*", "*.jpg*", "*.jpeg*", "*.png*", "*.webp*", "*.avif*", "*.svg*", "*.woff*", "*.css*"];
const VOLUMES: [u32; 6] = [100, 80, 60, 40, 20, 10];
const START_LIMIT: Duration = Duration::from_secs(40);
const SILENCE_LIMIT: Duration = Duration::from_secs(150);
const LOG_EVERY: Duration = Duration::from_secs(300);

/// Why music can't play, as (tray line, notification). player.js decides which one it is.
fn trouble_text(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "changed" => ("Apple changed its player. Armin needs an update", "Apple seems to have changed its web player, so Armin can't play music until it is updated. Look for a new version at github.com/dewa1t/armin/releases"),
        "down" => ("Apple Music has a problem. Try again later", "Apple Music is having problems right now. Try again later."),
        "preview" => ("Only previews are playing", "Only previews are playing. Check that your Apple Music subscription is active. If it is, Apple may have changed its player and Armin needs an update."),
        "drm" => ("Only previews are playing", "Only previews are playing, because the copy protection part of WebView2 is not working. Quit Armin, start it again and try once more."),
        _ => ("Could not reach Apple Music. Press Play to retry", "Could not reach Apple Music. Check your internet connection, then press Play to retry."),
    }
}

enum Msg { Page(String), Menu(String), Command(String), Hover(Option<win::Area>), Listens(News) }

fn area(r: &Rect) -> win::Area {
    let (x, y) = (r.position.x as i32, r.position.y as i32);
    (x, y, x + r.size.width as i32, y + r.size.height as i32)
}

struct Args { command: Option<String>, data: Option<PathBuf>, test: bool, idle: Duration }

fn parse_args() -> Args {
    let mut a = Args { command: None, data: None, test: false, idle: Duration::from_secs(600) };
    let argv: Vec<String> = std::env::args().skip(1).collect();
    // Links come from the browser, so when there is one, nothing else on the command line counts.
    if let Some(link) = argv.first().filter(|s| s.starts_with("armin:")) {
        a.command = Some(format!("play {link}"));
        return a;
    }
    let mut it = argv.into_iter();
    while let Some(s) = it.next() {
        match s.as_str() {
            "--play" => a.command = it.next().map(|l| format!("play {l}")),
            "--volume" => a.command = it.next().map(|v| format!("volume {v}")),       // 40, +1 or -1
            "--listenbrainz" => a.command = it.next().map(|t| format!("listenbrainz {t}")), // a token, or off
            "--toggle" | "--next" | "--previous" | "--show" | "--startup" | "--quit" => a.command = Some(s[2..].into()),
            "--data" => a.data = it.next().map(PathBuf::from),                 // separate profile, for testing
            "--test" => a.test = true,                                       // muted, previews allowed, detailed log
            "--idle" => if let Some(n) = it.next().and_then(|v| v.parse().ok()) { a.idle = Duration::from_secs(n) },
            _ => {}
        }
    }
    a
}

/// Accepts only links to Apple Music, as armin://music.apple.com/... or https://music.apple.com/...
fn clean_link(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let rest = raw.strip_prefix("armin://").or_else(|| raw.strip_prefix("https://"))?;
    let safe = raw.len() < 2000 && rest.bytes().all(|b| b.is_ascii_graphic() && !b"\"<>\\`".contains(&b));
    (safe && (rest.starts_with("music.apple.com/") || rest.starts_with("embed.music.apple.com/"))).then(|| format!("https://{rest}"))
}

/// Only Apple's own pages may load, in the player or in the sign-in window.
fn is_apple(url: &str) -> bool {
    if url == "about:blank" { return true; }
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.contains(['@', ':', '\\']) && (host == "apple.com" || host.ends_with(".apple.com"))
}

/// Menus treat a single & as a shortcut marker.
fn menu_text(s: &str) -> String { s.replace('&', "&&") }

fn is_country(s: &str) -> bool { s.len() == 2 && s.bytes().all(|b| b.is_ascii_lowercase()) }

/// A round play badge: red while playing, grey otherwise.
fn icon(playing: bool) -> Icon {
    let (n, color) = (32i32, if playing { [250, 45, 72] } else { [130, 130, 136] });
    let mut px = Vec::with_capacity((n * n * 4) as usize);
    for y in 0..n { for x in 0..n {
        let (dx, dy) = (x as f32 - 15.5, y as f32 - 15.5);
        let edge = (15.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
        let triangle = dx > -5.0 && dx < 8.0 && dy.abs() < (8.0 - dx) * 0.6;
        px.extend(if triangle { [255, 255, 255] } else { color });
        px.push((edge * 255.0) as u8);
    } }
    Icon::from_rgba(px, n as u32, n as u32).expect("icon size is fixed")
}

struct Tray { tray: TrayIcon, now: MenuItem, from: MenuItem, add: Submenu, toggle: MenuItem, startup: CheckMenuItem, volume: Submenu, volumes: Vec<(u32, CheckMenuItem)> }

struct Engine { view: WebView, deadline: Instant, pinged: bool, ready: bool, last_playing: Instant, state: Value }

struct App {
    args: Args,
    data: PathBuf,
    proxy: EventLoopProxy<Msg>,
    window: Window,
    ctx: WebContext,
    engine: Option<Engine>,
    tray: Option<Tray>,
    saved: Value, // link, index, pos, volume
    signing_in: bool,
    last_log: Instant,
    label: String,
    text: String,
    source: String,
    playlists: Vec<(String, String)>,
    counter: scrobble::Counter,
    listens: Option<mpsc::Sender<Job>>, // only when ListenBrainz is connected
}

fn unix_time() -> u64 { SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) }

impl App {
    fn log(&self, mut v: Value) {
        v["time"] = json!(unix_time());
        v["mem"] = win::memory();
        let path = self.data.join("player-log.jsonl");
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1_000_000) { let _ = std::fs::rename(&path, self.data.join("player-log.old.jsonl")); }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) { let _ = writeln!(f, "{v}"); }
    }

    fn save(&self) { let _ = std::fs::write(self.data.join("state.json"), self.saved.to_string()); }

    fn js(&self, script: String) { if let Some(e) = &self.engine { let _ = e.view.evaluate_script(&script); } }

    fn status(&mut self, text: &str, playing: bool) {
        let text = if text.is_empty() { "Nothing playing" } else { text };
        let key = format!("{playing}{text}\n{}", self.source);
        if key == self.label { return; }
        self.label = key;
        let Some(t) = &self.tray else { return };
        self.text = text.chars().take(55).collect();
        let from = self.short_source();
        t.from.set_text(if from.is_empty() { "-".into() } else { format!("From: {}", menu_text(&from)) });
        t.now.set_text(menu_text(&self.text));
        t.toggle.set_text(if playing { "Pause" } else { "Play" });
        let _ = t.tray.set_icon(Some(icon(playing)));
        self.show_volume();
    }

    fn short_source(&self) -> String { self.source.chars().take(40).collect() }

    fn volume(&self) -> i64 { self.saved["volume"].as_i64().unwrap_or(100).clamp(0, 100) }

    fn show_volume(&self) {
        let (Some(t), v) = (&self.tray, self.volume()) else { return };
        let from = self.short_source();
        let from = if from.is_empty() { from } else { format!("\n{from}") };
        let _ = t.tray.set_tooltip(Some(format!("{}{from}\nVolume {v}%", self.text)));
        t.volume.set_text(format!("Volume: {v}%"));
        for (n, item) in &t.volumes { item.set_checked(*n as i64 == v); }
    }

    /// Under --data (testing) the setting has its own name, so the real one is left alone.
    fn startup_name(&self) -> &'static str { if self.args.data.is_none() { "Armin" } else { "Armin-test" } }

    fn show_startup(&self) { if let Some(t) = &self.tray { t.startup.set_checked(win::starts_with_windows(self.startup_name())); } }

    fn notify(&self, text: &str) -> bool { self.tray.as_ref().is_some_and(|t| win::notify(t.tray.window_handle() as _, text)) }

    /// Hands something to the ListenBrainz worker, starting it if needed.
    fn listenbrainz(&mut self, job: Option<Job>) {
        let jobs = self.listens.get_or_insert_with(|| {
            let p = self.proxy.clone();
            scrobble::start(&self.data, move |n| { let _ = p.send_event(Msg::Listens(n)); })
        });
        if let Some(job) = job { let _ = jobs.send(job); }
    }

    /// Explains why music can't play, in the tray and as a notification.
    fn trouble(&mut self, kind: &str, detail: &str, fatal: bool) {
        let (line, text) = trouble_text(kind);
        if fatal { self.stop(kind, line); } else if !matches!(kind, "preview" | "drm") { self.status(line, false); }
        let shown = self.notify(text);
        self.log(json!({ "event": "trouble", "kind": kind, "detail": detail, "fatal": fatal, "shown": shown }));
    }

    fn show_playlists(&self) {
        let Some(t) = &self.tray else { return };
        while t.add.remove_at(0).is_some() {}
        for (id, name) in &self.playlists {
            let _ = t.add.append(&MenuItem::with_id(format!("add {id}"), menu_text(name), true, None));
        }
    }

    /// Adding needs a running engine with a track in it.
    fn update_add(&self) {
        let track = self.engine.as_ref().is_some_and(|e| e.state["title"].as_str().is_some_and(|t| !t.is_empty()) && e.state["kind"] != "live");
        if let Some(t) = &self.tray { t.add.set_enabled(track && !self.playlists.is_empty()); }
    }

    /// Watches the wheel only while the pointer is on the tray icon.
    fn hover(&mut self, over: Option<win::Area>) {
        match over {
            Some(a) => {
                self.show_startup(); // it can also be changed in Task Manager
                let p = self.proxy.clone();
                let watching = win::watch_wheel(a, move |n| { let _ = p.send_event(Msg::Command(format!("volume {n:+}"))); });
                if let Err(e) = &watching { self.log(json!({ "event": "error", "where": "scroll", "error": e.to_string() })); }
                if self.args.test { self.log(json!({ "event": "hover", "area": a })); }
            }
            None => { win::stop_wheel(); self.save(); }
        }
    }

    /// Starts Apple's player, optionally with something to play.
    fn start(&mut self, play: Option<Value>) {
        if self.engine.is_some() { return; }
        self.status("Starting...", false);
        let config = json!({ "test": self.args.test, "volume": self.saved["volume"], "play": play });
        let country = std::fs::read_to_string(self.data.join("country.txt")).ok().map(|s| s.trim().to_string()).filter(|s| is_country(s)).unwrap_or_else(|| "us".into());
        let proxy = self.proxy.clone();
        let built = WebViewBuilder::new_with_web_context(&mut self.ctx)
            .with_additional_browser_args(BROWSER_ARGS)
            .with_initialization_script(include_str!("player.js").replace("__CONFIG__", &config.to_string()))
            .with_ipc_handler(move |r| if r.uri().host() == Some("embed.music.apple.com") { let _ = proxy.send_event(Msg::Page(r.into_body())); })
            .with_navigation_handler(|u| is_apple(&u))
            .with_new_window_req_handler(|u, _| if is_apple(&u) { NewWindowResponse::Allow } else { NewWindowResponse::Deny })
            .with_url("about:blank")
            .build(&self.window);
        let view = match built {
            Ok(v) => v,
            Err(e) => { self.log(json!({ "event": "error", "where": "engine", "error": e.to_string() })); self.status("Could not start the player", false); return; }
        };
        let core = view.webview();
        // Zero-sized buffers: otherwise the engine keeps copies of downloaded data for dev tools.
        for (method, params) in [
            ("Network.enable", json!({ "maxTotalBufferSize": 0, "maxResourceBufferSize": 0 })),
            ("Network.setBlockedURLs", json!({ "urls": BLOCKED })),
        ] {
            let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
            unsafe { let _ = core.CallDevToolsProtocolMethod(&HSTRING::from(method), &HSTRING::from(params.to_string()), &done); }
        }
        let _ = view.load_url(&format!("https://embed.music.apple.com/{country}/{START_PATH}"));
        let now = Instant::now();
        self.engine = Some(Engine { view, deadline: now + START_LIMIT, pinged: false, ready: false, last_playing: now, state: Value::Null });
    }

    /// Closes the browser engine; what was playing stays in `saved`.
    fn stop(&mut self, why: &str, label: &str) {
        if self.engine.take().is_none() { return; }
        self.save();
        self.window.set_visible(false);
        self.log(json!({ "event": "engine closed", "why": why }));
        self.update_add();
        self.status(label, false);
    }

    fn resume_point(&self) -> Option<Value> {
        self.saved["link"].as_str().map(|l| json!({ "link": l, "index": self.saved["index"], "pos": self.saved["pos"] }))
    }

    fn play(&mut self, request: Value) {
        if self.saved["link"] != request["link"] { self.source.clear(); }
        self.saved["link"] = request["link"].clone();
        self.saved["index"] = request["index"].clone();
        self.saved["pos"] = request["pos"].clone();
        self.save();
        if let Some(e) = &mut self.engine {
            e.last_playing = Instant::now();
            self.js(format!("window.__armin?.play({request})"));
        } else {
            self.start(Some(request));
        }
    }

    fn show(&mut self) {
        self.start(None);
        self.window.set_visible(true);
        self.window.set_focus();
    }

    /// Returns true when the app should quit.
    fn command(&mut self, cmd: &str) -> bool {
        if let Some(raw) = cmd.strip_prefix("play ") {
            match clean_link(raw) {
                Some(link) => self.play(json!({ "link": link, "index": 0, "pos": 0 })),
                None => { self.log(json!({ "event": "link rejected" })); self.status("That is not an Apple Music link", false) }
            }
        } else if let Some(id) = cmd.strip_prefix("add ") {
            // Only playlists Apple listed for this account.
            if let Some((id, name)) = self.playlists.iter().find(|p| p.0 == id) {
                self.js(format!("window.__armin?.cmd('add',{})", json!({ "id": id, "name": name })));
            }
        } else if let Some(arg) = cmd.strip_prefix("listenbrainz ").map(str::trim) {
            if arg == "off" { self.listenbrainz(Some(Job::Off)); }
            else if scrobble::is_token(arg) { self.listenbrainz(Some(Job::Connect(arg.into()))); }
            else { self.notify("That is not a ListenBrainz token. Copy it from listenbrainz.org/settings"); }
        } else if let Some(arg) = cmd.strip_prefix("volume ") {
            let Ok(n) = arg.parse::<i64>() else { return false };
            let relative = arg.starts_with(['+', '-']);
            let v = if relative { self.volume() + n.clamp(-100, 100) } else { n }.clamp(0, 100);
            self.saved["volume"] = json!(v);
            if !relative { self.save(); } // scrolling saves once, when the pointer leaves
            self.js(format!("window.__armin?.cmd('volume',{v})"));
            self.show_volume();
            if self.args.test { self.log(json!({ "event": "volume", "volume": v, "area": self.tray.as_ref().and_then(|t| t.tray.rect()).map(|r| area(&r)) })); }
        } else {
            match cmd {
                "toggle" => {
                    let state = self.engine.as_ref().map(|e| &e.state);
                    let loaded = state.is_some_and(|s| s["title"].as_str().is_some_and(|t| !t.is_empty()));
                    let finished = state.is_some_and(|s| s["finished"] == true);
                    if loaded && !finished {
                        if let Some(e) = &mut self.engine { e.last_playing = Instant::now(); }
                        self.js("window.__armin?.cmd('toggle')".into());
                    } else if let Some(r) = self.resume_point() { self.play(r) } else { self.show() }
                }
                "next" | "previous" => self.js(format!("window.__armin?.cmd('{cmd}')")),
                "show" => self.show(),
                "startup" => {
                    let name = self.startup_name();
                    if let Err(e) = win::set_start_with_windows(name, !win::starts_with_windows(name)) {
                        self.log(json!({ "event": "error", "where": "startup setting", "error": e.to_string() }));
                        self.notify("Could not change the Start with Windows setting.");
                    }
                    self.show_startup();
                }
                "quit" => { self.save(); self.log(json!({ "event": "quit" })); return true; }
                _ => {}
            }
        }
        false
    }

    fn page(&mut self, msg: &str) {
        let Ok(m) = serde_json::from_str::<Value>(msg) else { return };
        let Some(e) = &mut self.engine else { return };
        e.deadline = Instant::now() + if e.ready { SILENCE_LIMIT } else { START_LIMIT };
        e.pinged = false;
        match m["t"].as_str() {
            Some("country") => if let Some(c) = m["country"].as_str().filter(|c| is_country(c)) { let _ = std::fs::write(self.data.join("country.txt"), c); },
            Some("link") => { let c = format!("play {}", m["link"].as_str().unwrap_or("")); self.command(&c); }
            Some("playlists") => {
                self.playlists = m["items"].as_array().into_iter().flatten().filter_map(|x| Some((x[0].as_str()?.to_string(), x[1].as_str()?.to_string()))).collect();
                self.show_playlists();
                self.update_add();
                self.log(json!({ "event": "playlists", "count": self.playlists.len() }));
            }
            Some("added") => {
                let shown = self.notify(m["text"].as_str().unwrap_or(""));
                self.log(json!({ "event": "add to playlist", "ok": m["ok"], "shown": shown, "text": if self.args.test { m["text"].clone() } else { Value::Null } }));
            }
            Some("signin") => { self.signing_in = true; self.status("Sign in to Apple Music", false); self.window.set_visible(true); self.window.set_focus(); }
            Some("trouble") => self.trouble(m["kind"].as_str().unwrap_or(""), m["detail"].as_str().unwrap_or(""), m["fatal"] == true),
            Some("log") => {
                if m["event"] == "ready" { e.ready = true; e.deadline = Instant::now() + SILENCE_LIMIT; }
                if m["event"] == "error" {
                    let text = if m["where"] == "play" { "Could not play that. Press Play to retry".into() } else { format!("Error: {}", m["error"].as_str().unwrap_or("unknown")) };
                    self.status(&text, false);
                }
                self.log(m);
            }
            Some("state") => {
                let playing = m["state"] == "playing";
                if playing { e.last_playing = Instant::now(); }
                let paused_for = e.last_playing.elapsed();
                let changed = e.state["state"] != m["state"] || e.state["title"] != m["title"] || e.state["source"] != m["source"];
                e.state = m.clone();
                if self.listens.is_some() && let Some(job) = self.counter.observe(&m, Instant::now(), unix_time()) { self.listenbrainz(Some(job)); }
                self.update_add();
                let title = m["title"].as_str().unwrap_or("");
                if !title.is_empty() {
                    self.source = m["source"].as_str().unwrap_or("").to_string();
                    let track_changed = self.saved["index"] != m["index"];
                    self.saved["index"] = m["index"].clone();
                    self.saved["pos"] = m["pos"].clone();
                    if track_changed || (changed && !playing) { self.save(); }
                    let artist = m["artist"].as_str().unwrap_or("");
                    let mut text = if artist.is_empty() { title.to_string() } else { format!("{title} - {artist}") };
                    if m["kind"] == "preview" { text.push_str(" (preview)"); }
                    if playing || changed { self.status(&text, playing); }
                } else if self.label.contains("Starting") && self.saved["link"].is_null() {
                    self.status("", false);
                } else if changed && !playing && self.label.starts_with("true") {
                    let text = self.text.clone();
                    self.status(&text, false);
                }
                if m["finished"] == true {
                    // Everything has played, so Play starts it again from the top.
                    self.saved["index"] = json!(0);
                    self.saved["pos"] = json!(0);
                    if changed { self.save(); }
                }
                // Signed in from the pop-up window: nothing left to see, so tuck it away.
                if self.signing_in && m["signedIn"] == true && m["previewOnly"] == false { self.signing_in = false; self.window.set_visible(false); }
                if self.args.test && changed { self.log(m); }
                else if self.last_log.elapsed() > LOG_EVERY {
                    self.last_log = Instant::now();
                    self.log(json!({ "event": "memory", "state": m["state"], "kind": m["kind"] }));
                }
                if paused_for > self.args.idle && !self.window.is_visible() {
                    let title = self.text.clone();
                    self.stop("idle", &title);
                }
            }
            _ => {}
        }
    }

    /// Notices an engine that never started or went silent (offline, crashed), after one nudge.
    fn check_engine(&mut self) {
        let Some(e) = &mut self.engine else { return };
        if Instant::now() < e.deadline { return; }
        if e.ready && !e.pinged {
            e.pinged = true;
            e.deadline = Instant::now() + Duration::from_secs(30);
            self.js("window.__armin?.cmd('ping')".into());
        } else if e.ready { self.stop("no response", "The player stopped. Press Play to restart") }
        else {
            // Our script never got to run: either nothing loaded, or Apple sent us to another page.
            let moved = e.view.url().is_ok_and(|u| u.starts_with("https://") && !u.starts_with("https://embed.music.apple.com/"));
            self.trouble(if moved { "changed" } else { "offline" }, "the player page did not start", true);
        }
    }

    fn build_tray(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let item = |id: &str, text: &str| MenuItem::with_id(id, text, true, None);
        let now = MenuItem::with_id("now", "Nothing playing", false, None);
        let from = MenuItem::with_id("from", "-", false, None);
        let add = Submenu::new("Add to playlist", false);
        let toggle = item("toggle", "Play");
        let startup = CheckMenuItem::with_id("startup", "Start with Windows", true, win::starts_with_windows(self.startup_name()), None);
        let level = self.saved["volume"].as_u64().unwrap_or(100) as u32;
        let volume = Submenu::new("Volume", true);
        let volumes: Vec<_> = VOLUMES.iter().map(|v| (*v, CheckMenuItem::with_id(format!("volume {v}"), format!("{v}%"), true, *v == level, None))).collect();
        for (_, i) in &volumes { volume.append(i)?; }
        let menu = Menu::new();
        menu.append_items(&[&now, &from, &add, &PredefinedMenuItem::separator(), &toggle, &item("next", "Next"), &item("previous", "Previous"), &volume,
            &PredefinedMenuItem::separator(), &item("show", "Open player window"), &startup, &item("quit", "Quit")])?;
        let tray = TrayIconBuilder::new().with_menu(Box::new(menu)).with_tooltip("Armin").with_icon(icon(false)).build()?;
        if self.args.test { self.log(json!({ "event": "tray", "area": tray.rect().map(|r| area(&r)) })); }
        self.tray = Some(Tray { tray, now, from, add, toggle, startup, volume, volumes });
        Ok(())
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = parse_args();
    let data = args.data.clone().unwrap_or_else(|| PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_default()).join("armin"));
    std::fs::create_dir_all(&data)?;

    let tag: String = data.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let pipe = format!(r"\\.\pipe\armin-{tag}");
    let event_loop = EventLoopBuilder::<Msg>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let p = proxy.clone();
    if !win::listen(&pipe, move |s| { let _ = p.send_event(Msg::Command(s)); }) {
        win::send(&pipe, args.command.as_deref().unwrap_or("show"));
        return Ok(());
    }
    if args.command.as_deref() == Some("quit") { return Ok(()); }
    if args.data.is_none() { win::register_links(); win::repair_startup("Armin"); }

    let p = proxy.clone();
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| { let _ = p.send_event(Msg::Menu(e.id.0.to_string())); })));

    let p = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
        let over = match e { TrayIconEvent::Enter { rect, .. } => Some(area(&rect)), TrayIconEvent::Leave { .. } => None, _ => return };
        let _ = p.send_event(Msg::Hover(over));
    }));

    let window = WindowBuilder::new().with_title("Armin").with_inner_size(LogicalSize::new(520.0, 300.0)).with_visible(false).build(&event_loop)?;
    let mut saved = std::fs::read_to_string(data.join("state.json")).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).filter(Value::is_object).unwrap_or_else(|| json!({}));
    if !saved["volume"].is_u64() { saved["volume"] = json!(100); }
    if saved["link"].as_str().and_then(clean_link).is_none() { saved["link"] = Value::Null; }
    let first_run = !data.join("profile").exists();
    let ctx = WebContext::new(Some(data.join("profile")));
    let mut app = App { args, data, proxy, window, ctx, engine: None, tray: None, saved, signing_in: false, last_log: Instant::now(), label: String::new(), text: String::new(), source: String::new(), playlists: Vec::new(), counter: Default::default(), listens: None };

    event_loop.run(move |event, _, flow| {
        let mut quit = false;
        match event {
            Event::NewEvents(StartCause::Init) => {
                if let Err(e) = app.build_tray() { app.log(json!({ "event": "error", "where": "tray", "error": e.to_string() })); }
                app.log(json!({ "event": "started" }));
                if scrobble::is_connected(&app.data) { app.listenbrainz(None); }
                match app.args.command.take() {
                    Some(c) => quit = app.command(&c),
                    None if first_run && !app.args.test => { app.signing_in = true; app.show(); }
                    None => app.status(if app.saved["link"].is_null() { "" } else { "Ready. Press Play to resume" }, false),
                }
            }
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => app.check_engine(),
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => app.window.set_visible(false),
            Event::UserEvent(Msg::Page(m)) => app.page(&m),
            Event::UserEvent(Msg::Hover(over)) => app.hover(over),
            Event::UserEvent(Msg::Listens(News::Tell(text))) => { app.notify(&text); }
            Event::UserEvent(Msg::Listens(News::Log(v))) => app.log(v),
            Event::UserEvent(Msg::Menu(m)) | Event::UserEvent(Msg::Command(m)) => quit = app.command(&m),
            _ => {}
        }
        *flow = if quit { ControlFlow::Exit } else { app.engine.as_ref().map_or(ControlFlow::Wait, |e| ControlFlow::WaitUntil(e.deadline)) };
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_apple_music_links_are_played() {
        assert_eq!(clean_link("armin://music.apple.com/pl/album/x/1?i=2").as_deref(), Some("https://music.apple.com/pl/album/x/1?i=2"));
        assert_eq!(clean_link(" https://music.apple.com/library/playlist/p.abc ").as_deref(), Some("https://music.apple.com/library/playlist/p.abc"));
        for bad in ["", "armin://", "https://evil.example/", "armin://music.apple.com@evil.example/", "armin://music.apple.com.evil.example/",
            "http://music.apple.com/x", "file:///c:/x", "javascript:alert(1)", "armin://music.apple.com/\"--data", "armin://music.apple.com/a b"] {
            assert_eq!(clean_link(bad), None, "{bad}");
        }
        assert_eq!(clean_link(&format!("https://music.apple.com/{}", "a".repeat(2000))), None);
    }

    #[test]
    fn only_apple_pages_may_load() {
        for ok in ["about:blank", "https://embed.music.apple.com/us/x", "https://authorize.music.apple.com/?a=b", "https://apple.com"] { assert!(is_apple(ok), "{ok}"); }
        for bad in ["http://music.apple.com/", "https://apple.com.evil.example/", "https://notapple.com/", "https://apple.com@evil.example/",
            "https://evil.example/?x=.apple.com", "https://evil.example\\.apple.com/", "javascript:1", "data:text/html,x"] { assert!(!is_apple(bad), "{bad}"); }
    }

    #[test]
    fn country_codes_and_menu_text() {
        assert!(is_country("pl") && !is_country("PL") && !is_country("../") && !is_country("usa"));
        assert_eq!(menu_text("Rock & Roll"), "Rock && Roll");
    }
}
