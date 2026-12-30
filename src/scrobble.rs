//! ListenBrainz: counts how long each song really played and sends the finished ones.
//! Counting happens on the main thread. One worker thread, started only when an account is connected,
//! owns the token and the listens that could not be sent yet.

use std::{path::{Path, PathBuf}, sync::mpsc::{self, RecvTimeoutError}, time::{Duration, Instant}};
use serde_json::{json, Value};
use crate::win;

const HOST: &str = "api.listenbrainz.org";
const AGENT: &str = concat!("Armin/", env!("CARGO_PKG_VERSION"));
const ACCOUNT_FILE: &str = "listenbrainz.dat"; // encrypted by Windows
const WAITING_FILE: &str = "listens.json";
const MOST_WAITING: usize = 1000;
const BATCH: usize = 50;
const CALL_GAP: Duration = Duration::from_secs(1); // ListenBrainz allows one call per second
const FIRST_RETRY: Duration = Duration::from_secs(60);
const LAST_RETRY: Duration = Duration::from_secs(1800);

pub enum Job { Connect(String), Off, Now(Value), Listen(Value) }

/// What the worker reports back: something to show the user, or a line for the log.
pub enum News { Tell(String), Log(Value) }

/// Tokens go into a request header, so nothing but plain characters may pass.
pub fn is_token(s: &str) -> bool { (8..=100).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') }

pub fn is_connected(data: &Path) -> bool { data.join(ACCOUNT_FILE).exists() }

/// A stretch of uninterrupted playing: when and where it began, and how much of it was heard.
struct Run { at: Instant, from: f64, heard: f64 }

/// Follows the player's reports and says when a song starts and when it counts as listened to.
#[derive(Default)]
pub struct Counter { song: String, started: u64, pos: f64, played: f64, run: Option<Run>, announced: bool, counted: bool }

impl Counter {
    pub fn observe(&mut self, s: &Value, now: Instant, unix: u64) -> Option<Job> {
        let text = |k: &str| s[k].as_str().unwrap_or("").trim();
        let (title, artist, pos) = (text("title"), text("artist"), s["pos"].as_f64().unwrap_or(0.0));
        if title.is_empty() || artist.is_empty() || s["kind"] != "full" { self.pause(); return None; }

        // Going back to the start is a new listen, which also covers a song on repeat.
        let song = format!("{title}\n{artist}");
        if song != self.song || (pos <= 5.0 && self.pos > pos + 5.0) { *self = Self { song, ..Default::default() }; }
        self.pos = pos;

        // Only time that passed both on the clock and in the song counts, so seeking and sleep add nothing.
        if let Some(r) = &mut self.run {
            let (clock, moved) = (now.duration_since(r.at).as_secs_f64(), pos - r.from);
            if (clock - moved).abs() <= 3.0 { r.heard = r.heard.max(clock.min(moved)); } else { self.pause(); }
        }
        if s["state"] != "playing" { self.pause(); }
        else if self.run.is_none() {
            if self.played == 0.0 { self.started = unix; }
            self.run = Some(Run { at: now, from: pos, heard: 0.0 });
        }

        let played = self.played + self.run.as_ref().map_or(0.0, |r| r.heard);
        let length = s["ms"].as_f64().unwrap_or(0.0) / 1000.0;
        let enough = if length > 0.0 { (length / 2.0).min(240.0) } else { 240.0 };
        if !self.counted && played >= enough {
            (self.counted, self.announced) = (true, true);
            let mut listen = describe(s);
            listen["listened_at"] = json!(self.started);
            return Some(Job::Listen(listen));
        }
        // A few seconds in, so skipping through songs does not announce each one.
        if !self.announced && played >= 3.0 { self.announced = true; return Some(Job::Now(describe(s))); }
        None
    }

    fn pause(&mut self) { if let Some(r) = self.run.take() { self.played += r.heard; } }
}

fn describe(s: &Value) -> Value {
    let version = env!("CARGO_PKG_VERSION");
    let mut info = json!({ "music_service": "music.apple.com", "media_player": "Armin", "media_player_version": version, "submission_client": "Armin", "submission_client_version": version });
    if let Some(ms) = s["ms"].as_u64().filter(|n| *n > 0) { info["duration_ms"] = json!(ms); }
    if let Some(isrc) = s["isrc"].as_str().filter(|t| !t.is_empty()) { info["isrc"] = json!(isrc); }
    let mut track = json!({ "artist_name": s["artist"], "track_name": s["title"], "additional_info": info });
    if let Some(album) = s["album"].as_str().filter(|t| !t.is_empty()) { track["release_name"] = json!(album); }
    json!({ "track_metadata": track })
}

#[derive(Debug, PartialEq)]
enum Step { Sent(usize), Split, Dropped, Refused, Later }

/// Listens on their way out. They are on disk until ListenBrainz has them.
struct Outbox { file: PathBuf, waiting: Vec<Value>, one_by_one: bool }

impl Outbox {
    fn open(file: PathBuf) -> Self {
        let waiting = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self { file, waiting, one_by_one: false }
    }

    fn save(&self) {
        if self.waiting.is_empty() { let _ = std::fs::remove_file(&self.file); return; }
        // Written aside first, so a crash cannot leave half a file.
        let new = self.file.with_extension("new");
        if std::fs::write(&new, json!(self.waiting).to_string()).is_ok() { let _ = std::fs::rename(&new, &self.file); }
    }

    fn add(&mut self, listen: Value) {
        self.waiting.push(listen);
        let extra = self.waiting.len().saturating_sub(MOST_WAITING);
        self.waiting.drain(..extra);
        self.save();
    }

    fn clear(&mut self) { self.waiting.clear(); self.save(); }

    /// Sends one batch. `post` gives the reply's status, or None when there was no reply.
    fn send(&mut self, post: impl FnOnce(&Value) -> Option<u32>) -> Step {
        let n = if self.one_by_one { 1 } else { self.waiting.len().min(BATCH) };
        let step = match post(&json!({ "listen_type": if n == 1 { "single" } else { "import" }, "payload": self.waiting[..n] })) {
            Some(200) => Step::Sent(n),
            // One bad listen makes ListenBrainz reject the whole batch, so find it by sending them singly.
            Some(400 | 413) if n > 1 => { self.one_by_one = true; return Step::Split; }
            Some(400 | 413) => Step::Dropped,
            Some(401) => return Step::Refused,
            _ => return Step::Later,
        };
        self.waiting.drain(..n);
        if self.waiting.is_empty() { self.one_by_one = false; }
        self.save();
        step
    }
}

/// Makes one call: path, token, and the body to post if any. Gives the status and reply, or why there was none.
type Call = fn(&str, &str, Option<&str>) -> Result<(u32, String), String>;

struct Worker<F: Fn(News)> { data: PathBuf, token: String, user: String, refused: bool, outbox: Outbox, call: Call, news: F }

fn call_listenbrainz(path: &str, token: &str, body: Option<&str>) -> Result<(u32, String), String> {
    let reply = win::https(AGENT, HOST, path, &format!("Token {token}"), body);
    std::thread::sleep(CALL_GAP);
    reply.map_err(|e| e.to_string())
}

/// Starts the worker thread. It ends when the returned sender is dropped.
pub fn start(data: &Path, news: impl Fn(News) + Send + 'static) -> mpsc::Sender<Job> { start_with(data, call_listenbrainz, news) }

fn start_with(data: &Path, call: Call, news: impl Fn(News) + Send + 'static) -> mpsc::Sender<Job> {
    let (jobs, inbox) = mpsc::channel();
    let data = data.to_path_buf();
    std::thread::spawn(move || {
        let account = std::fs::read(data.join(ACCOUNT_FILE)).ok().and_then(|b| win::unprotect(&b)).and_then(|b| serde_json::from_slice::<Value>(&b).ok()).unwrap_or_default();
        let text = |k: &str| account[k].as_str().unwrap_or("").to_string();
        let outbox = Outbox::open(data.join(WAITING_FILE));
        let mut w = Worker { token: text("token"), user: text("user"), refused: false, outbox, data, call, news };
        if w.token.is_empty() && is_connected(&w.data) { w.refuse("Armin could not read your ListenBrainz token. Connect again."); }
        w.run(inbox);
    });
    jobs
}

impl<F: Fn(News)> Worker<F> {
    fn tell(&self, text: &str) { (self.news)(News::Tell(text.into())); }

    fn log(&self, what: &str, extra: Value) { (self.news)(News::Log(json!({ "event": "listenbrainz", "what": what, "detail": extra, "waiting": self.outbox.waiting.len() }))); }

    fn call(&self, path: &str, token: &str, body: Option<&Value>) -> Option<(u32, String)> {
        (self.call)(path, token, body.map(|b| b.to_string()).as_deref()).map_err(|e| self.log("no reply", json!(e))).ok()
    }

    fn submit(&self, body: &Value) -> Option<u32> { self.call("/1/submit-listens", &self.token, Some(body)).map(|r| r.0) }

    /// Songs are still kept while the token is refused, and go out once a new one is set.
    fn refuse(&mut self, text: &str) { self.refused = true; self.tell(text); }

    fn active(&self) -> bool { !self.token.is_empty() && !self.refused }

    fn connect(&mut self, token: String) {
        let Some((status, body)) = self.call("/1/validate-token", &token, None) else { return self.tell("Could not reach ListenBrainz. Check your internet connection and try again.") };
        let reply: Value = serde_json::from_str(&body).unwrap_or_default();
        if status != 200 || !reply["valid"].is_boolean() { self.log("token not checked", json!(status)); return self.tell("ListenBrainz is having problems right now. Try again later."); }
        let Some(user) = reply["user_name"].as_str().filter(|_| reply["valid"] == true) else { return self.tell("ListenBrainz did not accept that token. Copy it again from listenbrainz.org/settings") };
        let kept = win::protect(json!({ "token": token, "user": user }).to_string().as_bytes()).is_some_and(|b| std::fs::write(self.data.join(ACCOUNT_FILE), b).is_ok());
        if !kept { return self.tell("Could not save the ListenBrainz token."); }
        if !self.user.is_empty() && self.user != user { self.outbox.clear(); } // those belong to the other account
        (self.token, self.user, self.refused) = (token, user.into(), false);
        self.log("connected", Value::Null);
        self.tell(&format!("Connected to ListenBrainz as {user}. Songs you listen to will appear on your public profile there."));
    }

    fn off(&mut self) {
        let file = self.data.join(ACCOUNT_FILE);
        let _ = std::fs::remove_file(&file);
        if file.exists() { return self.tell("Could not remove the ListenBrainz token. Try again."); }
        self.token.clear();
        self.user.clear();
        self.refused = false;
        self.outbox.clear();
        self.tell("ListenBrainz is off. Armin removed your token and any unsent songs.");
    }

    fn run(&mut self, inbox: mpsc::Receiver<Job>) {
        const REFUSED: &str = "ListenBrainz no longer accepts your token. Copy a new one from listenbrainz.org/settings and connect again.";
        let (mut next, mut delay) = (Instant::now(), FIRST_RETRY);
        loop {
            let job = if self.active() && !self.outbox.waiting.is_empty() { inbox.recv_timeout(next.saturating_duration_since(Instant::now())) }
                else { inbox.recv().map_err(|_| RecvTimeoutError::Disconnected) };
            match job {
                Ok(Job::Connect(token)) => { self.connect(token); (next, delay) = (Instant::now(), FIRST_RETRY); }
                Ok(Job::Off) => self.off(),
                // Only shown for a moment, so there is no point in retrying it.
                Ok(Job::Now(song)) => if self.active() && Instant::now() >= next && self.submit(&json!({ "listen_type": "playing_now", "payload": [song] })) == Some(401) { self.refuse(REFUSED); },
                Ok(Job::Listen(listen)) => if !self.token.is_empty() || self.refused { self.outbox.add(listen); },
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if !self.active() || self.outbox.waiting.is_empty() || Instant::now() < next { continue; }
            let mut status = None;
            let mut outbox = std::mem::replace(&mut self.outbox, Outbox { file: PathBuf::new(), waiting: Vec::new(), one_by_one: false });
            let step = outbox.send(|body| { status = self.submit(body); status });
            self.outbox = outbox;
            match step {
                Step::Sent(n) => { delay = FIRST_RETRY; if n > 1 { self.log("sent", json!(n)); } }
                Step::Split => {}
                Step::Dropped => self.log("listen rejected", json!(status)),
                Step::Refused => self.refuse(REFUSED),
                Step::Later => {
                    self.log("will retry", json!({ "status": status, "seconds": delay.as_secs() }));
                    next = Instant::now() + delay;
                    delay = (delay * 2).min(LAST_RETRY);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays a script of (seconds on the clock, position, state) and returns what came out, as "now" or the start time.
    fn play(c: &mut Counter, base: Instant, extra: Value, script: impl IntoIterator<Item = (u64, u64, &'static str)>) -> Vec<String> {
        script.into_iter().filter_map(|(clock, pos, state)| {
            let mut s = json!({ "title": "Song", "artist": "Band", "kind": "full", "ms": 200_000, "pos": pos, "state": state });
            for (k, v) in extra.as_object().unwrap() { s[k] = v.clone(); }
            match c.observe(&s, base + Duration::from_secs(clock), 1000 + clock)? {
                Job::Now(v) => { assert!(v.get("listened_at").is_none()); Some("now".into()) }
                Job::Listen(v) => Some(v["listened_at"].to_string()),
                _ => unreachable!(),
            }
        }).collect()
    }

    fn steady(clock: u64, pos: u64, seconds: u64) -> impl Iterator<Item = (u64, u64, &'static str)> { (0..=seconds).step_by(2).map(move |t| (clock + t, pos + t, "playing")) }

    #[test]
    fn a_song_counts_once_at_half() {
        let (mut c, t) = (Counter::default(), Instant::now());
        assert_eq!(play(&mut c, t, json!({}), steady(0, 0, 98)), ["now"]);
        assert_eq!(play(&mut c, t, json!({}), steady(100, 100, 98)), ["1000"]);
    }

    #[test]
    fn long_songs_count_after_four_minutes() {
        let (mut c, t, long) = (Counter::default(), Instant::now(), json!({ "ms": 3_600_000 }));
        assert_eq!(play(&mut c, t, long.clone(), steady(0, 0, 238)), ["now"]);
        assert_eq!(play(&mut c, t, long, steady(240, 240, 10)), ["1000"]);
    }

    #[test]
    fn pauses_seeking_and_sleep_do_not_count() {
        let (mut c, t) = (Counter::default(), Instant::now());
        assert_eq!(play(&mut c, t, json!({}), steady(0, 0, 40)), ["now"]);
        assert!(play(&mut c, t, json!({}), [(41, 41, "paused"), (500, 41, "paused")]).is_empty());
        assert!(play(&mut c, t, json!({}), steady(500, 41, 20)).is_empty()); // 61 heard
        assert!(play(&mut c, t, json!({}), steady(522, 150, 20)).is_empty()); // skipped ahead: 81 heard
        assert!(play(&mut c, t, json!({}), steady(9000, 171, 10)).is_empty()); // PC slept: 91 heard
        assert_eq!(play(&mut c, t, json!({}), steady(9012, 100, 20)), ["1000"]); // jumped back, then enough
    }

    #[test]
    fn repeat_is_a_new_listen_and_skipping_is_none() {
        let (mut c, t) = (Counter::default(), Instant::now());
        assert_eq!(play(&mut c, t, json!({}), steady(0, 0, 198)), ["now", "1000"]);
        assert_eq!(play(&mut c, t, json!({}), steady(200, 0, 198)), ["now", "1200"]);
        for n in 0..5 { assert!(play(&mut c, t, json!({ "title": format!("Skipped {n}") }), [(400 + n, 0, "playing"), (401 + n, 1, "playing")]).is_empty()); }
    }

    #[test]
    fn a_new_title_with_the_old_position_starts_clean() {
        let (mut c, t) = (Counter::default(), Instant::now());
        play(&mut c, t, json!({}), steady(0, 0, 198));
        let next = json!({ "title": "Next" });
        assert!(play(&mut c, t, next.clone(), [(199, 199, "playing")]).is_empty());
        assert_eq!(play(&mut c, t, next, steady(201, 0, 104)), ["now", "1201"]);
    }

    #[test]
    fn previews_radio_and_unnamed_songs_are_skipped() {
        for extra in [json!({ "kind": "preview" }), json!({ "kind": "live" }), json!({ "artist": "" }), json!({ "title": "" })] {
            assert!(play(&mut Counter::default(), Instant::now(), extra, steady(0, 0, 198)).is_empty());
        }
    }

    #[test]
    fn listens_carry_only_what_is_known() {
        let full = describe(&json!({ "title": "T", "artist": "A", "album": "L", "isrc": "X1", "ms": 5000, "source": "My private playlist" }));
        assert_eq!(full["track_metadata"]["release_name"], "L");
        assert_eq!(full["track_metadata"]["additional_info"]["isrc"], "X1");
        assert_eq!(full["track_metadata"]["additional_info"]["duration_ms"], 5000);
        assert!(!full.to_string().contains("private"));
        let bare = describe(&json!({ "title": "T", "artist": "A", "album": "", "isrc": "", "ms": 0 }));
        assert!(bare["track_metadata"].get("release_name").is_none());
        assert!(bare["track_metadata"]["additional_info"].get("isrc").is_none() && bare["track_metadata"]["additional_info"].get("duration_ms").is_none());
    }

    #[test]
    fn unsent_listens_survive_and_bad_ones_are_dropped() {
        let file = std::env::temp_dir().join(format!("armin-outbox-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let mut o = Outbox::open(file.clone());
        for n in 0..3 { o.add(json!({ "n": n })); }
        for reply in [None, Some(429), Some(503)] { assert_eq!(o.send(|_| reply), Step::Later); }
        assert_eq!(o.send(|_| Some(401)), Step::Refused);

        let mut o = Outbox::open(file.clone()); // as after a restart
        assert_eq!(o.waiting.len(), 3);
        let post = |b: &Value| { let p = b["payload"].as_array().unwrap(); assert_eq!(b["listen_type"], if p.len() == 1 { "single" } else { "import" }); Some(if p.iter().any(|l| l["n"] == 1) { 400 } else { 200 }) };
        assert_eq!([o.send(post), o.send(post), o.send(post), o.send(post)], [Step::Split, Step::Sent(1), Step::Dropped, Step::Sent(1)]);
        assert!(o.waiting.is_empty() && !o.one_by_one && !file.exists());

        for n in 0..MOST_WAITING + 5 { o.waiting.push(json!({ "n": n })); }
        o.add(json!({ "n": "newest" }));
        assert!(o.waiting.len() == MOST_WAITING && o.waiting.last().unwrap()["n"] == "newest");
        assert_eq!(o.send(|b| { assert_eq!(b["payload"].as_array().unwrap().len(), BATCH); Some(200) }), Step::Sent(BATCH));
        o.clear();
        assert!(!file.exists());
    }

    /// Stands in for ListenBrainz: the token decides how it answers.
    fn fake(path: &str, token: &str, body: Option<&str>) -> Result<(u32, String), String> {
        let valid = |user: &str| Ok((200, json!({ "valid": true, "user_name": user }).to_string()));
        match (path, token, body) {
            ("/1/validate-token", "good-token" | "revoked-token", None) => valid("me"),
            ("/1/validate-token", "offline-token", None) => valid("me"),
            ("/1/validate-token", "someone-else", None) => valid("other"),
            ("/1/validate-token", "no-internet", None) => Err("offline".into()),
            ("/1/validate-token", _, None) => Ok((200, json!({ "valid": false }).to_string())),
            ("/1/submit-listens", "revoked-token", Some(_)) => Ok((401, String::new())),
            ("/1/submit-listens", "offline-token", Some(_)) => Err("offline".into()),
            ("/1/submit-listens", "good-token" | "someone-else", Some(_)) => Ok((200, String::new())),
            _ => panic!("unexpected call: {path} {token}"),
        }
    }

    #[test]
    fn the_worker_connects_sends_keeps_and_forgets() {
        let data = std::env::temp_dir().join(format!("armin-worker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let (tell, told) = mpsc::channel();
        let launch = || { let tell = tell.clone(); start_with(&data, fake, move |n| if let News::Tell(t) = n { let _ = tell.send(t); }) };
        let hear = |part: &str| { let t = told.recv_timeout(Duration::from_secs(5)).unwrap(); assert!(t.contains(part), "{t}"); };
        let connect = |jobs: &mpsc::Sender<Job>, token: &str, part: &str| { jobs.send(Job::Connect(token.into())).unwrap(); hear(part); };
        let listen = |jobs: &mpsc::Sender<Job>| jobs.send(Job::Listen(json!({ "listened_at": 1 }))).unwrap();
        // Jobs run in order, so an answer to this one means that everything before it is done.
        let settle = |jobs: &mpsc::Sender<Job>| connect(jobs, "bad-token", "did not accept");
        let waiting = || Outbox::open(data.join(WAITING_FILE)).waiting.len();

        let jobs = launch();
        listen(&jobs); // not connected: not kept
        connect(&jobs, "no-internet", "Could not reach");
        settle(&jobs);
        assert!(!is_connected(&data) && waiting() == 0);

        connect(&jobs, "good-token", "Connected to ListenBrainz as me");
        assert!(is_connected(&data) && !std::fs::read(data.join(ACCOUNT_FILE)).unwrap().windows(10).any(|w| w == b"good-token"));
        listen(&jobs);
        settle(&jobs);
        assert_eq!(waiting(), 0);

        connect(&jobs, "revoked-token", "Connected");
        listen(&jobs);
        hear("no longer accepts");
        listen(&jobs); // still kept, without telling the user again
        settle(&jobs);
        assert_eq!(waiting(), 2);

        connect(&jobs, "offline-token", "Connected");
        settle(&jobs);
        assert_eq!(waiting(), 2);
        drop(jobs);

        let jobs = launch(); // as after a restart: the account and the songs are still there
        listen(&jobs);
        settle(&jobs);
        assert_eq!(waiting(), 3);
        connect(&jobs, "good-token", "Connected");
        settle(&jobs);
        assert_eq!(waiting(), 0);

        connect(&jobs, "offline-token", "Connected");
        listen(&jobs);
        connect(&jobs, "someone-else", "as other"); // never sent to a different account
        settle(&jobs);
        assert_eq!(waiting(), 0);

        jobs.send(Job::Off).unwrap();
        hear("ListenBrainz is off");
        listen(&jobs);
        settle(&jobs);
        assert!(!is_connected(&data) && waiting() == 0);
        assert!(told.try_recv().is_err());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn only_plain_tokens_are_sent() {
        assert!(is_token("01234567-89ab-cdef-0123-456789abcdef"));
        for bad in ["", "off", "a b c d e f g h", "12345678\r\nX-Other: 1", "żółćżółć"] { assert!(!is_token(bad), "{bad}"); }
    }
}
