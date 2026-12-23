//! Measurements. Uses Windows APIs directly plus the curl.exe that ships with Windows.
use std::ffi::c_void;
use std::net::{Ipv4Addr, ToSocketAddrs};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Default)]
pub struct Ping {
    pub sent: u32,
    pub received: u32,
    pub avg_ms: f64,
    pub max_ms: u32,
    pub jitter_ms: f64,
}

impl Ping {
    pub fn from_samples(samples: &[Option<u32>]) -> Ping {
        let ok: Vec<u32> = samples.iter().flatten().copied().collect();
        let mean = |sum: f64, n: usize| if n == 0 { 0.0 } else { sum / n as f64 };
        Ping {
            sent: samples.len() as u32,
            received: ok.len() as u32,
            avg_ms: mean(ok.iter().map(|&v| v as f64).sum(), ok.len()),
            max_ms: ok.iter().copied().max().unwrap_or(0),
            jitter_ms: mean(
                ok.windows(2).map(|w| w[0].abs_diff(w[1]) as f64).sum(),
                ok.len().saturating_sub(1),
            ),
        }
    }
    pub fn loss(&self) -> f64 {
        if self.sent == 0 {
            return 100.0;
        }
        100.0 * (self.sent - self.received) as f64 / self.sent as f64
    }
}

pub struct Adapter {
    pub name: String,
    pub kind: &'static str,
    pub mbps: u32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Portal {
    Open,
    LoginPage,
    Unreachable,
}

#[derive(Clone, Debug)]
pub struct Site {
    pub group: String,
    pub name: String,
    /// Ok(seconds until the site answered) or Err(plain-language reason)
    pub result: Result<f64, String>,
}

#[repr(C)]
struct IpOptions {
    ttl: u8,
    tos: u8,
    flags: u8,
    size: u8,
    data: *mut u8,
}
#[repr(C)]
struct EchoReply {
    address: u32,
    status: u32,
    rtt: u32,
    data_size: u16,
    reserved: u16,
    data: *mut c_void,
    options: IpOptions,
}
#[repr(C)]
struct IfRow {
    name: [u16; 256],
    index: u32,
    kind: u32,
    mtu: u32,
    speed: u32,
    phys_len: u32,
    phys: [u8; 8],
    admin: u32,
    oper: u32,
    counters: [u32; 13],
    descr_len: u32,
    descr: [u8; 256],
}

#[link(name = "iphlpapi")]
extern "system" {
    fn IcmpCreateFile() -> *mut c_void;
    fn IcmpCloseHandle(h: *mut c_void) -> i32;
    fn IcmpSendEcho(
        h: *mut c_void, dest: u32, data: *const c_void, size: u16, opts: *const c_void,
        reply: *mut c_void, reply_size: u32, timeout: u32,
    ) -> u32;
    fn GetBestRoute(dest: u32, src: u32, row: *mut u32) -> u32;
    fn GetIfEntry(row: *mut IfRow) -> u32;
}
#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(t: *mut u16);
}

/// (year, month, day, hour, minute)
pub fn local_time() -> (u16, u16, u16, u16, u16) {
    let mut t = [0u16; 8]; // SYSTEMTIME: year, month, weekday, day, hour, minute, second, ms
    unsafe { GetLocalTime(t.as_mut_ptr()) };
    (t[0], t[1], t[3], t[4], t[5])
}

/// Adapter carrying internet traffic, and the router address if there is one.
pub fn route() -> Option<(Adapter, Option<Ipv4Addr>)> {
    let mut row = [0u32; 14]; // MIB_IPFORWARDROW: [3] = next hop, [4] = interface index
    let dest = u32::from_ne_bytes([1, 1, 1, 1]);
    if unsafe { GetBestRoute(dest, 0, row.as_mut_ptr()) } != 0 {
        return None;
    }
    let hop = Ipv4Addr::from(row[3].to_ne_bytes());
    let mut e: IfRow = unsafe { std::mem::zeroed() };
    e.index = row[4];
    let adapter = if unsafe { GetIfEntry(&mut e) } == 0 {
        let len = (e.descr_len as usize).min(256);
        Adapter {
            name: String::from_utf8_lossy(&e.descr[..len]).trim_end_matches('\0').to_string(),
            kind: match e.kind {
                71 => "Wi-Fi",
                6 => "Ethernet",
                23 | 131 | 53 => "VPN",
                243 | 244 => "Mobile data",
                _ => "Other",
            },
            mbps: e.speed / 1_000_000,
        }
    } else {
        Adapter { name: "Unknown adapter".into(), kind: "Other", mbps: 0 }
    };
    let usable = !hop.is_unspecified() && !hop.is_loopback();
    Some((adapter, usable.then_some(hop)))
}

pub fn ping(addr: Ipv4Addr, count: u32) -> Ping {
    const TIMEOUT_MS: u32 = 1000;
    let samples: Vec<Option<u32>> = unsafe {
        let h = IcmpCreateFile();
        if h as isize == -1 {
            return Ping::from_samples(&vec![None; count as usize]);
        }
        let payload = [0u8; 32];
        let mut v = Vec::new();
        for _ in 0..count {
            // Nothing answers at all: no need to wait out every timeout.
            if v.len() == 10 && v.iter().all(Option::is_none) {
                break;
            }
            v.push({
                let start = Instant::now();
                let mut buf = [0u64; 32]; // 256 aligned bytes: reply + payload + ICMP error room
                let n = IcmpSendEcho(
                    h, u32::from_ne_bytes(addr.octets()), payload.as_ptr().cast(), 32,
                    std::ptr::null(), buf.as_mut_ptr().cast(), 256, TIMEOUT_MS,
                );
                let r = &*(buf.as_ptr() as *const EchoReply);
                let rtt = (n > 0 && r.status == 0).then_some(r.rtt);
                thread::sleep(Duration::from_millis(125).saturating_sub(start.elapsed()));
                rtt
            });
        }
        IcmpCloseHandle(h);
        v
    };
    Ping::from_samples(&samples)
}

/// Times one DNS lookup in ms. A random name is used so the Windows cache can't answer;
/// "no such name" still proves the DNS server replied.
pub fn dns_lookup(i: u32) -> Option<f64> {
    const HOST_NOT_FOUND: i32 = 11001;
    const NO_DATA: i32 = 11004;
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let domain = ["google.com", "microsoft.com", "cloudflare.com"][i as usize % 3];
    let name = format!("netcheck-{nanos}-{i}.{domain}.:80");
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let t = Instant::now();
        let answered = match name.to_socket_addrs() {
            Ok(_) => true,
            Err(e) => matches!(e.raw_os_error(), Some(HOST_NOT_FOUND | NO_DATA)),
        };
        let _ = tx.send(answered.then(|| t.elapsed().as_secs_f64() * 1000.0));
    });
    rx.recv_timeout(Duration::from_secs(5)).ok().flatten()
}

pub fn system32(exe: &str) -> Command {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let mut c = Command::new(format!(r"{root}\System32\{exe}"));
    c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    c
}

/// The manually configured Windows proxy, if switched on.
pub fn proxy() -> Option<String> {
    let query = |value: &str| {
        let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings";
        let out = system32("reg.exe").args(["query", key, "/v", value]).output().ok()?;
        String::from_utf8_lossy(&out.stdout).split_whitespace().last().map(str::to_string)
    };
    if query("ProxyEnable")? != "0x1" {
        return None;
    }
    pick_proxy(&query("ProxyServer")?)
}

/// ProxyServer is either "host:port" or "http=host:port;https=host:port".
pub fn pick_proxy(v: &str) -> Option<String> {
    if !v.contains('=') {
        return Some(v.to_string());
    }
    v.split(';').find_map(|p| p.strip_prefix("https=")).map(str::to_string)
}

fn curl(url: &str, max_secs: u32, proxy: Option<&str>, to_stdout: bool, max_bytes: Option<u32>, format: &str) -> Option<(i32, String)> {
    let mut c = system32("curl.exe");
    c.args(["-q", "-s", "-L", "--max-redirs", "10", "--connect-timeout", "8"])
        .args(["--ssl-revoke-best-effort", "--max-time", &max_secs.to_string()])
        .args(["-A", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) internet-check/0.1"])
        .args(["-w", format]);
    if !to_stdout {
        c.args(["-o", "NUL"]);
    }
    if let Some(bytes) = max_bytes {
        c.args(["--max-filesize", &bytes.to_string()]);
    }
    if let Some(p) = proxy {
        c.args(["--proxy", p]);
    }
    let out = c.args(["--url", url]).output().ok()?;
    Some((out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned()))
}

pub fn portal(proxy: Option<&str>) -> Portal {
    match curl("http://www.msftconnecttest.com/connecttest.txt", 10, proxy, true, None, "") {
        Some((0, body)) if body.trim() == "Microsoft Connect Test" => Portal::Open,
        Some((0, _)) => Portal::LoginPage,
        _ => Portal::Unreachable,
    }
}

/// Turns curl's exit code and HTTP status into a response time or a plain reason.
pub fn site_outcome(exit: i32, http: u32, secs: f64) -> Result<f64, String> {
    Err(match (exit, http) {
        (0, 407) => "Proxy asks for a sign-in".into(),
        (0, 500..=599) => format!("Website's own server error (HTTP {http})"),
        // 63: we stopped after the start of a large page, on purpose.
        (0 | 63, _) => return Ok(secs),
        (5, _) => "Proxy address not found".into(),
        (6, _) => "Name not found (DNS)".into(),
        (7, _) => "Connection refused or blocked".into(),
        (28, _) => "Timed out".into(),
        (35, _) => "Secure connection failed (possibly blocked by a firewall)".into(),
        (60, _) => "Security certificate not trusted".into(),
        (52 | 56, _) => "Connection was cut off".into(),
        (n, _) => format!("Failed (curl error {n})"),
    })
}

pub fn check_site(name: &str, proxy: Option<&str>) -> Result<f64, String> {
    let run = curl(&format!("https://{name}"), 12, proxy, false, Some(100_000), "%{http_code} %{time_starttransfer}");
    match run {
        Some((exit, out)) => {
            let mut f = out.split_whitespace();
            let http = f.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let secs = f.next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
            site_outcome(exit, http, secs)
        }
        None => Err("Could not run curl.exe".into()),
    }
}

/// A site slower than this to answer is reported.
pub const SLOW_SECS: f64 = 4.0;
const AT_ONCE: usize = 4;

/// Slow and failed sites, which deserve a second try on their own.
pub fn needs_recheck(results: &[Result<f64, String>]) -> Vec<usize> {
    (0..results.len()).filter(|&i| !matches!(results[i], Ok(secs) if secs <= SLOW_SECS)).collect()
}

/// Checks sites a few at a time, then rechecks slow or failed ones alone so that
/// sites competing with each other are not reported as problems. Keeps list order.
/// With `offline`, gives up after several failures.
pub fn check_sites(
    list: &[(String, String)], proxy: Option<&str>, offline: bool,
    on_result: &(dyn Fn(usize, &Result<f64, String>) + Sync),
) -> Vec<Site> {
    let results = Mutex::new(vec![None; list.len()]);
    let next = AtomicUsize::new(0);
    let failed = AtomicUsize::new(0);
    // Workers take the next site as soon as they are free, so one slow site holds up nobody.
    thread::scope(|s| {
        for _ in 0..AT_ONCE {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= list.len() || (offline && failed.load(Ordering::SeqCst) >= 2 * AT_ONCE) {
                    return;
                }
                let r = check_site(&list[i].1, proxy);
                if r.is_err() {
                    failed.fetch_add(1, Ordering::SeqCst);
                }
                on_result(i, &r);
                results.lock().expect("site results")[i] = Some(r);
            });
        }
    });
    let mut results: Vec<Result<f64, String>> = results
        .into_inner()
        .expect("site results")
        .into_iter()
        .map(|r| r.unwrap_or(Err("Not checked: no internet".into())))
        .collect();
    if !offline {
        const BUDGET: Duration = Duration::from_secs(25);
        let start = Instant::now();
        for i in needs_recheck(&results) {
            if start.elapsed() > BUDGET {
                break; // this many slow retries means the slowness is real
            }
            results[i] = check_site(&list[i].1, proxy);
            on_result(i, &results[i]);
        }
    }
    list.iter()
        .zip(results)
        .map(|((group, name), result)| Site { group: group.clone(), name: name.clone(), result })
        .collect()
}

/// Download speed in Mbps. Stops after 8 seconds; hitting that limit is expected.
pub fn download_mbps(proxy: Option<&str>) -> Option<f64> {
    let (exit, out) = curl(
        "https://speed.cloudflare.com/__down?bytes=50000000", 8, proxy, false, None,
        "%{http_code} %{size_download} %{time_starttransfer} %{time_total}",
    )?;
    let f: Vec<f64> = out.split_whitespace().filter_map(|v| v.parse().ok()).collect();
    if !(exit == 0 || exit == 28) || f.len() != 4 || f[0] != 200.0 || f[3] <= f[2] {
        return None;
    }
    Some(f[1] * 8.0 / (f[3] - f[2]) / 1e6)
}
