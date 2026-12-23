//! The app window: a page served on 127.0.0.1 only, shown in an Edge app window.
//! Every request needs a random token, so other websites and programs can't use it.
use crate::{app_folder, catalog, chosen_sites, net, now, report, run_checks, save_report, sites_to_check};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

const PAGE: &str = include_str!("../assets/ui.html");
const MAX_BODY: usize = 64 * 1024;

#[derive(Default)]
struct State {
    running: bool,
    step: String,
    percent: u32,
    /// (group, site, status): "wait", "ok", "slow" or "fail"
    sites: Vec<(String, String, &'static str)>,
    html: String,
    summary: String,
    file: Option<PathBuf>,
    save_error: String,
    last_seen: Option<Instant>,
    closed: Option<Instant>,
    /// Seconds without a request, counted only while the PC is awake.
    silent: u32,
}

type Shared = Arc<Mutex<State>>;

fn lock(s: &Shared) -> MutexGuard<'_, State> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o += "\\\"",
            '\\' => o += "\\\\",
            '\n' => o += "\\n",
            c if (c as u32) < 0x20 => o += &format!("\\u{:04x}", c as u32),
            c => o.push(c),
        }
    }
    o + "\""
}

fn state_json(s: &State) -> String {
    let sites: Vec<String> = s
        .sites
        .iter()
        .map(|(g, n, st)| format!("[{},{},\"{st}\"]", json_str(g), json_str(n)))
        .collect();
    let file = s.file.as_ref().and_then(|f| f.file_name()).map_or(String::new(), |f| f.to_string_lossy().into());
    format!(
        "{{\"running\":{},\"step\":{},\"percent\":{},\"sites\":[{}],\"html\":{},\"summary\":{},\"file\":{},\"saveError\":{}}}",
        s.running, json_str(&s.step), s.percent, sites.join(","), json_str(&s.html),
        json_str(&s.summary), json_str(&file), json_str(&s.save_error)
    )
}

/// Everything the chooser shows: [group, site, ticked], the user's own sites first.
fn choices_json() -> String {
    let chosen = chosen_sites(&app_folder());
    let offered = catalog();
    let mut rows: Vec<(String, String, bool)> = Vec::new();
    for (g, s) in chosen.iter().flatten() {
        if !offered.iter().any(|o| o.1 == *s) {
            rows.push((g.clone(), s.clone(), true));
        }
    }
    for (g, s, starter) in offered {
        let ticked = chosen.as_ref().map_or(starter, |c| c.iter().any(|x| x.1 == s));
        rows.push((g, s, ticked));
    }
    let rows: Vec<String> =
        rows.iter().map(|(g, s, t)| format!("[{},{},{t}]", json_str(g), json_str(s))).collect();
    format!("{{\"isNew\":{},\"sites\":[{}]}}", chosen.is_none(), rows.join(","))
}

fn waiting_sites() -> Vec<(String, String, &'static str)> {
    sites_to_check(&app_folder()).into_iter().map(|(g, n)| (g, n, "wait")).collect()
}

fn start(shared: &Shared) {
    let sites = waiting_sites();
    {
        let mut s = lock(shared);
        if s.running {
            return;
        }
        *s = State { running: true, sites: sites.clone(), last_seen: s.last_seen, ..State::default() };
    }
    let shared = shared.clone();
    thread::spawn(move || {
        let list: Vec<_> = sites.into_iter().map(|(g, n, _)| (g, n)).collect();
        let r = run_checks(
            &list,
            &|step, percent| {
                let mut s = lock(&shared);
                s.step = step.to_string();
                s.percent = percent;
            },
            &|i, result| {
                let mut s = lock(&shared);
                s.sites[i].2 = match result {
                    Ok(t) if *t > net::SLOW_SECS => "slow",
                    Ok(_) => "ok",
                    Err(_) => "fail",
                };
                let done = s.sites.iter().filter(|x| x.2 != "wait").count();
                s.percent = 35 + (50 * done / s.sites.len().max(1)) as u32;
            },
        );
        let (when, stamp) = now();
        let saved = save_report(&app_folder(), &r, &when, &stamp);
        let mut s = lock(&shared);
        s.html = report::html(&r, &when);
        s.summary = report::summary(&r, &when);
        match saved {
            Ok(f) => s.file = Some(f),
            Err(e) => s.save_error = e.to_string(),
        }
        s.percent = 100;
        s.running = false;
    });
}

struct Request {
    method: String,
    path: String,
    query: String,
    host: String,
    body: String,
}

fn read_request(stream: &TcpStream) -> Option<Request> {
    let mut r = BufReader::new(stream).take(16 * 1024 + MAX_BODY as u64);
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next()?.to_string(), parts.next()?.to_string());
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let (mut host, mut length) = (String::new(), 0usize);
    loop {
        let mut h = String::new();
        if r.read_line(&mut h).ok()? == 0 || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            match k.to_ascii_lowercase().as_str() {
                "host" => host = v.trim().to_string(),
                "content-length" => length = v.trim().parse().ok()?,
                _ => {}
            }
        }
    }
    if length > MAX_BODY {
        return None;
    }
    let mut body = vec![0; length];
    r.read_exact(&mut body).ok()?;
    Some(Request { method, path: path.into(), query: query.into(), host, body: String::from_utf8(body).ok()? })
}

fn reply(mut stream: &TcpStream, status: &str, kind: &str, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; img-src data:; frame-ancestors 'none'\r\n\r\n{body}",
        body.len()
    );
}

fn handle(stream: TcpStream, shared: &Shared, host: &str, token: &str) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let Some(q) = read_request(&stream) else { return };
    if q.host != host || q.query != format!("t={token}") {
        return reply(&stream, "403 Forbidden", "text/plain", "Not allowed");
    }
    if q.path != "/bye" {
        let mut s = lock(shared);
        s.last_seen = Some(Instant::now());
        s.silent = 0;
    }
    const TEXT: &str = "text/plain";
    match (q.method.as_str(), q.path.as_str()) {
        ("GET", "/") => reply(&stream, "200 OK", "text/html", &PAGE.replace("/*REPORT_CSS*/", report::CSS)),
        ("GET", "/state") => {
            let json = state_json(&lock(shared));
            reply(&stream, "200 OK", "application/json", &json)
        }
        ("GET", "/choices") => reply(&stream, "200 OK", "application/json", &choices_json()),
        ("POST", "/sites") => {
            let count = report::parse_sites(&q.body).len();
            if count == 0 {
                return reply(&stream, "400 Bad Request", TEXT, "Choose at least one website.");
            }
            if let Err(e) = std::fs::write(app_folder().join("sites.txt"), &q.body) {
                return reply(&stream, "500 Error", TEXT, &format!("Could not save the list: {e}"));
            }
            let mut s = lock(shared);
            if !s.running {
                // Back to the start screen, so the new list is visible. The saved report stays.
                *s = State { sites: waiting_sites(), last_seen: s.last_seen, ..State::default() };
            }
            reply(&stream, "200 OK", TEXT, &count.to_string())
        }
        ("POST", "/start") => {
            start(shared);
            reply(&stream, "200 OK", TEXT, "")
        }
        ("POST", "/show-file") => {
            if let Some(f) = lock(shared).file.clone() {
                let _ = Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", f.display())).spawn();
            }
            reply(&stream, "200 OK", TEXT, "")
        }
        ("POST", "/bye") => {
            lock(shared).closed = Some(Instant::now());
            reply(&stream, "200 OK", TEXT, "")
        }
        _ => reply(&stream, "404 Not Found", TEXT, "Not found"),
    }
}

fn random_token() -> String {
    // RandomState is seeded from the operating system's random source.
    (0..2).map(|_| format!("{:016x}", RandomState::new().build_hasher().finish())).collect()
}

fn open_window(url: &str) -> io::Result<()> {
    for var in ["ProgramFiles(x86)", "ProgramFiles"] {
        let Ok(base) = std::env::var(var) else { continue };
        let edge = PathBuf::from(base).join(r"Microsoft\Edge\Application\msedge.exe");
        if edge.exists() {
            let args = [format!("--app={url}"), "--window-size=980,900".into()];
            if Command::new(edge).args(args).spawn().is_ok() {
                return Ok(());
            }
        }
    }
    net::system32("rundll32.exe").args(["url.dll,FileProtocolHandler", url]).spawn().map(|_| ())
}

/// The window said it closed (a reload comes back within seconds), or went silent.
/// An open window asks for the state every 5 seconds, or once a minute when hidden.
fn should_exit(s: &State) -> bool {
    const MAX_SILENT: u32 = 150;
    let closed = s.closed.is_some_and(|c| s.last_seen.is_none_or(|seen| c > seen) && c.elapsed() > Duration::from_secs(4));
    closed || s.silent > MAX_SILENT
}

pub fn run(no_open: bool) -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let host = listener.local_addr()?.to_string();
    let token = random_token();
    let url = format!("http://{host}/?t={token}");
    let shared: Shared = Arc::new(Mutex::new(State { sites: waiting_sites(), ..State::default() }));
    if no_open {
        println!("{url}");
    } else {
        open_window(&url)?;
    }
    let watched = shared.clone();
    thread::spawn(move || loop {
        thread::sleep(Duration::from_secs(1));
        let mut s = lock(&watched);
        s.silent += 1;
        if should_exit(&s) {
            std::process::exit(0);
        }
    });
    for stream in listener.incoming().flatten() {
        let (shared, host, token) = (shared.clone(), host.clone(), token.clone());
        thread::spawn(move || handle(stream, &shared, &host, &token));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(raw: &str) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        c.write_all(raw.as_bytes()).unwrap();
        handle(l.accept().unwrap().0, &Shared::default(), "127.0.0.1:1", "secret");
        let mut out = String::new();
        c.read_to_string(&mut out).unwrap();
        out
    }
    #[test]
    fn json_is_escaped() {
        assert_eq!(json_str("a\"b\\c\n\u{1}"), r#""a\"b\\c\n\u0001""#);
    }
    #[test]
    fn requests_need_the_token_and_the_right_host() {
        assert!(ask("GET /state?t=secret HTTP/1.1\r\nHost: 127.0.0.1:1\r\n\r\n").starts_with("HTTP/1.1 200"));
        assert!(ask("GET /state?t=wrong HTTP/1.1\r\nHost: 127.0.0.1:1\r\n\r\n").starts_with("HTTP/1.1 403"));
        assert!(ask("GET /state HTTP/1.1\r\nHost: 127.0.0.1:1\r\n\r\n").starts_with("HTTP/1.1 403"));
        assert!(ask("GET /state?t=secret HTTP/1.1\r\nHost: evil.com\r\n\r\n").starts_with("HTTP/1.1 403"));
    }
    #[test]
    fn empty_site_list_is_refused() {
        let r = ask("POST /sites?t=secret HTTP/1.1\r\nHost: 127.0.0.1:1\r\nContent-Length: 4\r\n\r\nnope");
        assert!(r.starts_with("HTTP/1.1 400"));
    }
    #[test]
    fn exits_when_closed_or_silent_but_not_on_reload() {
        let now = Instant::now();
        let ago = |secs| now.checked_sub(Duration::from_secs(secs));
        let state = |seen, closed, silent| State { last_seen: seen, closed, silent, ..State::default() };
        assert!(should_exit(&state(ago(10), ago(6), 6)));
        assert!(!should_exit(&state(ago(5), ago(6), 5))); // reloaded
        assert!(!should_exit(&state(ago(60), None, 60))); // hidden window
        assert!(should_exit(&state(ago(200), None, 151)));
    }
    #[test]
    fn tokens_differ() {
        assert_ne!(random_token(), random_token());
        assert_eq!(random_token().len(), 32);
    }
}
