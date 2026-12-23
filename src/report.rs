//! Turns measurements into issues and a clear report. No network access here.
use crate::net::{Adapter, Ping, Portal, Site, SLOW_SECS};
use std::fmt::Write;
use std::net::Ipv4Addr;

pub const CSS: &str = include_str!("../assets/report.css");

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Level {
    High,
    Medium,
    Low,
}

impl Level {
    fn label(self) -> (&'static str, &'static str) {
        match self {
            Level::High => ("Serious", "bad"),
            Level::Medium => ("Noticeable", "fair"),
            Level::Low => ("Minor", "none"),
        }
    }
}

#[derive(Debug)]
pub struct Issue {
    pub level: Level,
    pub title: String,
    pub means: String,
    pub fix: &'static str,
}

#[derive(Default)]
pub struct Results {
    pub adapter: Option<Adapter>,
    pub router: Option<(Ipv4Addr, Ping)>,
    pub internet: Vec<(&'static str, Ping)>,
    pub dns: Vec<Option<f64>>,
    pub portal: Option<Portal>,
    pub sites: Vec<Site>,
    pub mbps: Option<f64>,
    pub proxy: Option<String>,
}

impl Results {
    fn online(&self) -> bool {
        self.portal == Some(Portal::Open) || self.sites.iter().any(|s| s.result.is_ok())
    }
    /// True when nothing at all answered, so checking every website is pointless.
    pub fn looks_offline(&self) -> bool {
        !self.online() && self.best_ping().is_none() && self.dns.iter().all(|d| d.is_none())
    }
    fn best_ping(&self) -> Option<&Ping> {
        self.internet
            .iter()
            .map(|(_, p)| p)
            .filter(|p| p.received > 0)
            .min_by(|a, b| a.loss().total_cmp(&b.loss()).then(a.avg_ms.total_cmp(&b.avg_ms)))
    }
    fn dns_median(&self) -> Option<f64> {
        let mut v: Vec<f64> = self.dns.iter().flatten().copied().collect();
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).copied()
    }
    fn sites_ok(&self) -> usize {
        self.sites.iter().filter(|s| s.result.is_ok()).count()
    }
}

/// One or two lost packets are normal, above all on Wi-Fi, so they are never an issue.
fn loss_level(p: &Ping) -> Option<Level> {
    match p.loss() {
        _ if p.sent - p.received < 3 => None,
        l if l >= 10.0 => Some(Level::High),
        l if l > 2.0 => Some(Level::Medium),
        _ => None,
    }
}

fn plural(n: usize, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") }
}

/// "a, b, c and 4 more"
fn names(sites: &[&Site]) -> String {
    const SHOWN: usize = 6;
    let mut s = sites.iter().take(SHOWN).map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ");
    if sites.len() > SHOWN {
        let _ = write!(s, " and {} more", sites.len() - SHOWN);
    }
    s
}

/// Returns the issues, worst first, and the most likely cause.
pub fn diagnose(r: &Results) -> (Vec<Issue>, String) {
    use Level::*;
    let mut issues = Vec::new();
    let mut add = |level, title: String, means: &str, fix: &'static str| {
        issues.push(Issue { level, title, means: means.to_string(), fix })
    };

    if r.adapter.is_none() {
        add(High, "This PC is not connected to any network".into(),
            "There is no working Wi-Fi, cable or mobile connection, so nothing online can open.",
            "Turn Wi-Fi on and join your network, or plug the network cable in.");
        return (issues, "This PC: Wi-Fi is off or the cable is unplugged".into());
    }
    let online = r.online();
    let mut local_fault = false;

    // A router that ignores pings while the internet works is normal.
    if let Some((_, p)) = &r.router {
        const FIX: &str = "Move closer to the router or use a network cable, then check again.";
        if p.received == 0 {
            if !online && r.best_ping().is_none() {
                local_fault = true;
                add(High, "The router is not responding".into(),
                    "This PC is connected, but the router does not answer.",
                    "Restart the router, wait two minutes, then check again.");
            }
        } else {
            if let Some(level) = loss_level(p) {
                local_fault = true;
                add(level, format!("{:.0}% of data is lost between this PC and the router", p.loss()),
                    "The Wi-Fi or cable link is weak. Calls, video and pages may stall.", FIX);
            }
            if p.avg_ms > 30.0 {
                local_fault = true;
                add(Medium, format!("The link to the router is slow ({:.0} ms)", p.avg_ms),
                    "It should be under 10 ms. The Wi-Fi may be weak or crowded.", FIX);
            }
        }
    }

    if r.portal == Some(Portal::LoginPage) {
        add(High, "The network is asking for a sign-in".into(),
            "The network shows its own page instead of the internet: a sign-in page or a block page.",
            "Open any website in your browser and complete the sign-in, or ask whoever runs the network.");
        return (issues, "The network needs a sign-in, or its filter is blocking access".into());
    }

    let mut line_fault = false;
    match r.best_ping() {
        None if !online => {
            line_fault = true;
            add(High, "There is no internet".into(),
                "This PC is on the network, but nothing beyond it answers.",
                "Restart the router. If that does not help, call the internet provider.");
        }
        None => {}
        Some(p) => {
            const FIX: &str = "Run the check again. If it repeats, send this report to the internet provider.";
            // Loss on the way to the router shows up here too; report it once.
            let local = r.router.as_ref().map(|(_, l)| l).filter(|l| l.received > 0 && loss_level(l).is_some());
            let explained = local.is_some_and(|l| p.loss() <= l.loss() + 5.0);
            if let Some(level) = loss_level(p).filter(|_| !explained) {
                line_fault = true;
                add(level, format!("{:.0}% of data is lost on the way to the internet", p.loss()),
                    "Calls and video may freeze or drop.", FIX);
            }
            if p.avg_ms > 150.0 {
                line_fault = true;
                add(Medium, format!("The internet responds slowly ({:.0} ms)", p.avg_ms),
                    "Pages, calls and remote work feel delayed.", FIX);
            }
            if p.jitter_ms > 30.0 {
                line_fault = true;
                add(Medium, format!("The connection is unsteady (varies by {:.0} ms)", p.jitter_ms),
                    "Calls may sound choppy.", FIX);
            }
        }
    }

    let mut dns_fault = false;
    const DNS_FIX: &str = "Restart the router. If it repeats, ask whoever runs the network to check its DNS server.";
    let failed = r.dns.iter().filter(|d| d.is_none()).count();
    // A single slow lookup happens on healthy networks.
    if failed >= 2 && (online || r.best_ping().is_some()) {
        dns_fault = true;
        let level = if failed < r.dns.len() { Medium } else if online { Low } else { High };
        add(level, format!("Website address lookups failed ({failed} of {})", r.dns.len()),
            "DNS, the service that finds websites by name, is not answering reliably.", DNS_FIX);
    }
    if let Some(ms) = r.dns_median().filter(|&ms| ms > 200.0) {
        dns_fault = true;
        add(Medium, format!("Website address lookups are slow ({ms:.0} ms)"),
            "Pages wait before they start to load.", DNS_FIX);
    }

    let bad: Vec<&Site> = r.sites.iter().filter(|s| s.result.is_err()).collect();
    let all_bad = !bad.is_empty() && bad.len() == r.sites.len();
    if !bad.is_empty() && (online || r.best_ping().is_some()) {
        let (level, title) = if all_bad {
            (High, format!("None of your {} opened", plural(bad.len(), "website")))
        } else {
            (Medium, format!("{} did not open", plural(bad.len(), "website")))
        };
        add(level, title, &format!("{}. The reason is next to each one in the website list.", names(&bad)),
            "Try them on your phone using mobile data. If they open there, this network is blocking them.");
    }
    let slow_sites: Vec<&Site> =
        r.sites.iter().filter(|s| matches!(s.result, Ok(secs) if secs > SLOW_SECS)).collect();
    if !slow_sites.is_empty() {
        let verb = if slow_sites.len() == 1 { "is" } else { "are" };
        add(Low, format!("{} {verb} slow to answer", plural(slow_sites.len(), "website")),
            &format!("{} took more than {SLOW_SECS:.0} seconds.", names(&slow_sites)),
            "If your other websites are fast, the delay is on those websites and there is nothing to fix here.");
    }

    let mut slow = false;
    match r.mbps {
        Some(m) if m < 10.0 => {
            slow = true;
            add(if m < 3.0 { High } else { Medium }, format!("Download speed is low ({m:.1} Mbps)"),
                "Video, large files and shared connections will be slow.",
                "Pause other downloads and check again. If it stays low, ask the provider about your plan's speed.");
        }
        None if online => add(Low, "Download speed could not be measured".into(),
            "The speed test server did not answer. The other results still count.", "Run the check again."),
        _ => {}
    }

    let cause = if local_fault {
        "Wi-Fi, cable or router, not the internet provider"
    } else if line_fault {
        "Internet provider, or the router's connection to it"
    } else if all_bad {
        "DNS, firewall or proxy settings: the line itself works"
    } else if dns_fault {
        "The DNS server this network uses"
    } else if slow {
        "A slow line, or something else using the connection"
    } else if !bad.is_empty() {
        "Those websites, or a filter blocking them: the internet itself works"
    } else if !slow_sites.is_empty() {
        "Those websites: the internet itself works"
    } else if issues.is_empty() {
        "Nothing wrong found during this check"
    } else {
        "No clear single cause: the connection works"
    };
    issues.sort_by_key(|i| i.level);
    (issues, cause.into())
}

/// Headline and colour class for the whole check.
fn verdict(r: &Results, issues: &[Issue]) -> (&'static str, &'static str) {
    if r.adapter.is_none() {
        return ("Not connected", "bad");
    }
    if r.portal == Some(Portal::LoginPage) {
        return ("Sign-in needed", "bad");
    }
    if !r.online() && r.best_ping().is_none() {
        return ("No internet", "bad");
    }
    let connection_fine = !issues.iter().any(|i| i.level <= Level::Medium && !i.title.ends_with("did not open"));
    match issues.first().map(|i| i.level) {
        None => ("Your internet is working well", "good"),
        Some(Level::Low) => ("Your internet works, with minor issues", "good"),
        Some(Level::Medium) if connection_fine => ("Your internet works, but not every website opened", "fair"),
        Some(Level::Medium) => ("Your internet works, but has problems", "fair"),
        Some(Level::High) => ("Your internet has a serious problem", "bad"),
    }
}

/// Good up to `good`, OK up to `ok`, otherwise a problem.
fn rate(v: f64, good: f64, ok: f64) -> (&'static str, &'static str) {
    if v <= good { ("Good", "good") } else if v <= ok { ("OK", "fair") } else { ("Problem", "bad") }
}

struct Row {
    what: &'static str,
    value: String,
    rating: (&'static str, &'static str),
    target: &'static str,
}

fn rows(r: &Results) -> Vec<Row> {
    const UNKNOWN: (&str, &str) = ("Not measured", "none");
    let mut v = Vec::new();
    let mut row = |what, value: Option<(String, (&'static str, &'static str))>, target| {
        let (value, rating) = value.unwrap_or(("-".into(), UNKNOWN));
        v.push(Row { what, value, rating, target });
    };
    let speed = r.mbps.map(|m| {
        let rating = if m >= 25.0 { ("Good", "good") } else if m >= 10.0 { ("OK", "fair") } else { ("Problem", "bad") };
        (format!("{m:.0} Mbps"), rating)
    });
    row("Download speed", speed, "25 Mbps or more");
    let loss = |p: &Ping| (format!("{:.0}%", p.loss()), if loss_level(p).is_some() { ("Problem", "bad") } else { ("Good", "good") });
    let p = r.best_ping();
    row("Lost data, internet", p.map(loss), "2% or less");
    row("Response time, internet", p.map(|p| (format!("{:.0} ms", p.avg_ms), rate(p.avg_ms, 80.0, 150.0))), "80 ms or less");
    row("Steadiness (variation)", p.map(|p| (format!("{:.0} ms", p.jitter_ms), rate(p.jitter_ms, 15.0, 30.0))), "15 ms or less");
    let p = r.router.as_ref().map(|(_, p)| p).filter(|p| p.received > 0);
    row("Lost data, router", p.map(loss), "2% or less");
    row("Response time, router", p.map(|p| (format!("{:.0} ms", p.avg_ms), rate(p.avg_ms, 10.0, 30.0))), "10 ms or less");
    row("Website lookup (DNS)", r.dns_median().map(|ms| (format!("{ms:.0} ms"), rate(ms, 100.0, 200.0))), "100 ms or less");
    v
}

/// The four steps from this PC to the websites: name, detail, status.
fn path(r: &Results) -> [(&'static str, String, (&'static str, &'static str)); 4] {
    const WORKS: (&str, &str) = ("Works", "good");
    const DOWN: (&str, &str) = ("Down", "bad");
    const PROBLEM: (&str, &str) = ("Problem", "fair");
    const SKIPPED: (&str, &str) = ("Not checked", "none");
    let Some(a) = &r.adapter else {
        let s = || String::from("-");
        return [("This PC", "No connection".into(), DOWN), ("Router", s(), SKIPPED), ("Internet", s(), SKIPPED), ("Websites", s(), SKIPPED)];
    };
    let up = r.online() || r.best_ping().is_some();
    let router = match &r.router {
        None => ("No address found".into(), if up { WORKS } else { SKIPPED }),
        Some((ip, p)) if p.received == 0 => (ip.to_string(), if up { WORKS } else { DOWN }),
        Some((ip, p)) => {
            (ip.to_string(), if loss_level(p).is_some() || p.avg_ms > 30.0 { PROBLEM } else { WORKS })
        }
    };
    let rough = r.best_ping().is_some_and(|p| loss_level(p).is_some() || p.avg_ms > 150.0 || p.jitter_ms > 30.0)
        || r.mbps.is_some_and(|m| m < 10.0);
    let speed = r.mbps.map_or("Speed not measured".into(), |m| format!("{m:.0} Mbps download"));
    let internet = if r.portal == Some(Portal::LoginPage) { ("Sign-in needed", "bad") } else if !up { DOWN } else if rough { PROBLEM } else { WORKS };
    let (ok, all) = (r.sites_ok(), r.sites.len());
    let sites = if all == 0 { SKIPPED } else if ok == all { WORKS } else if ok == 0 { DOWN } else { PROBLEM };
    [
        ("This PC", format!("{}, link {} Mbps", a.kind, a.mbps), WORKS),
        ("Router", router.0, router.1),
        ("Internet", speed, internet),
        ("Websites", format!("{ok} of {all} opened"), sites),
    ]
}

/// Short plain text for WhatsApp or email.
pub fn summary(r: &Results, when: &str) -> String {
    let (issues, cause) = diagnose(r);
    let mut o = format!("Internet check, {when}\nResult: {}\n", verdict(r, &issues).0);
    if !issues.is_empty() {
        let _ = writeln!(o, "Likely cause: {cause}\n");
        for (n, i) in issues.iter().enumerate() {
            let _ = writeln!(o, "{}. {} ({})\n   {}", n + 1, i.title, i.level.label().0.to_lowercase(), i.means);
        }
    }
    let _ = writeln!(o);
    if r.adapter.is_some() {
        for x in rows(r) {
            let _ = writeln!(o, "{}: {} ({})", x.what, x.value, x.rating.0.to_lowercase());
        }
        let _ = writeln!(o, "Websites opened: {} of {}", r.sites_ok(), r.sites.len());
        for s in &r.sites {
            if let Err(why) = &s.result {
                let _ = writeln!(o, "- {}: {why}", s.name);
            }
        }
    }
    o
}

pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn tag((text, class): (&str, &str)) -> String {
    format!("<span class=\"tag {class}\">{text}</span>")
}

/// The report body, shown in the app window and saved in the report file.
pub fn html(r: &Results, when: &str) -> String {
    let (issues, cause) = diagnose(r);
    let (headline, class) = verdict(r, &issues);
    let mut o = String::new();
    let lead = if issues.is_empty() { cause } else { format!("Likely cause: {cause}") };
    let _ = write!(o, "<section class=\"verdict {class}\"><h1>{headline}</h1><p>{}</p><small>Checked {when}</small></section>", escape(&lead));
    o += "<ol class=\"path\">";
    for (name, detail, status) in path(r) {
        let _ = write!(o, "<li><b>{name}</b><span>{}</span>{}</li>", escape(&detail), tag(status));
    }
    o += "</ol>";
    if !issues.is_empty() {
        let _ = write!(o, "<h2>What is wrong ({})</h2>", issues.len());
        for i in &issues {
            let _ = write!(o, "<article class=\"issue\">{}<h3>{}</h3><p>{}</p><p><b>What to do:</b> {}</p></article>",
                tag(i.level.label()), escape(&i.title), escape(&i.means), i.fix);
        }
    }
    let Some(a) = &r.adapter else { return o };
    o += "<h2>Connection</h2><table><thead><tr><th>Measured</th><th>Result</th><th>Rating</th><th>Good is</th></tr></thead><tbody>";
    for x in rows(r) {
        let _ = write!(o, "<tr><th scope=\"row\">{}</th><td>{}</td><td>{}</td><td>{}</td></tr>", x.what, x.value, tag(x.rating), x.target);
    }
    o += "</tbody></table>";
    if !r.sites.is_empty() {
        let _ = write!(o, "<h2>Websites ({} of {} opened)</h2><div class=\"groups\">", r.sites_ok(), r.sites.len());
        let mut groups: Vec<&str> = Vec::new();
        for s in &r.sites {
            if !groups.contains(&s.group.as_str()) {
                groups.push(&s.group);
            }
        }
        for g in groups {
            let mut sites: Vec<&Site> = r.sites.iter().filter(|s| s.group == g).collect();
            let ok = sites.iter().filter(|s| s.result.is_ok()).count();
            sites.sort_by_key(|s| s.result.is_ok()); // failures first, otherwise list order
            let _ = write!(o, "<section class=\"group\"><h3>{} <span>{ok} of {}</span></h3><ul>", escape(g), sites.len());
            for s in sites {
                let _ = match &s.result {
                    Ok(t) if *t > SLOW_SECS => write!(o, "<li><span>{}</span><span class=\"tag fair\">Slow, {t:.1} s</span></li>", escape(&s.name)),
                    Ok(t) => write!(o, "<li><span>{}</span><span>{t:.1} s</span></li>", escape(&s.name)),
                    Err(why) => write!(o, "<li><span>{}<small>{}</small></span><span class=\"tag bad\">Failed</span></li>", escape(&s.name), escape(why)),
                };
            }
            o += "</ul></section>";
        }
        o += "</div>";
    }
    let _ = write!(o, "<p class=\"note\">Times show how long each website took to answer. \"Opened\" means the website answered; signing in was not tested. Adapter: {}.{}</p>",
        escape(&a.name), if r.proxy.is_some() { " A proxy is in use." } else { "" });
    o
}

/// A complete, self-contained report file.
pub fn html_file(body: &str, when: &str) -> String {
    format!("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Internet report {when}</title><style>{CSS}</style></head><body><main class=\"wrap\">{body}</main></body></html>")
}

/// Reads sites.txt into (group, site). Skips blanks and # comments, accepts pasted full links.
pub fn parse_sites(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut group = String::from("My websites");
    for line in text.trim_start_matches('\u{feff}').lines() {
        let l = line.trim();
        if let Some(g) = l.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = g.trim().to_string();
            continue;
        }
        let l = l.strip_prefix("https://").or(l.strip_prefix("http://")).unwrap_or(l);
        // Host only, so private links and tokens never reach the report.
        let host = l.split(['/', '?', '#']).next().unwrap_or("").to_lowercase();
        let valid = host.contains('.')
            && host.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | ':'));
        if valid && !out.iter().any(|(_, h)| *h == host) {
            out.push((group.clone(), host));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::{needs_recheck, pick_proxy, site_outcome};

    fn ping(sent: u32, received: u32, avg_ms: f64) -> Ping {
        Ping { sent, received, avg_ms, max_ms: avg_ms as u32, jitter_ms: 2.0 }
    }
    fn site(name: &str, result: Result<f64, &str>) -> Site {
        Site { group: "G".into(), name: name.into(), result: result.map_err(String::from) }
    }
    fn healthy() -> Results {
        Results {
            adapter: Some(Adapter { name: "Test".into(), kind: "Wi-Fi", mbps: 300 }),
            router: Some((Ipv4Addr::new(192, 168, 1, 1), ping(40, 40, 3.0))),
            internet: vec![("Cloudflare", ping(40, 40, 20.0)), ("Google", ping(40, 40, 25.0))],
            dns: vec![Some(20.0); 6],
            portal: Some(Portal::Open),
            sites: vec![site("a.com", Ok(0.5)), site("b.com", Ok(0.7))],
            mbps: Some(90.0),
            proxy: None,
        }
    }

    #[test]
    fn healthy_has_no_issues() {
        assert!(diagnose(&healthy()).0.is_empty());
        assert!(html(&healthy(), "now").contains("Your internet is working well"));
        assert!(!summary(&healthy(), "now").contains("Likely cause"));
    }
    #[test]
    fn no_adapter() {
        let (i, _) = diagnose(&Results::default());
        assert_eq!((i.len(), i[0].level), (1, Level::High));
    }
    #[test]
    fn router_loss_blames_local_network() {
        let mut r = healthy();
        r.router.as_mut().unwrap().1 = ping(40, 34, 5.0);
        r.internet = vec![("Cloudflare", ping(40, 34, 25.0))];
        let (i, cause) = diagnose(&r);
        assert_eq!(i[0].level, Level::High);
        assert!(cause.starts_with("Wi-Fi"));
    }
    #[test]
    fn a_stray_lost_packet_is_not_an_issue() {
        let mut r = healthy();
        r.router.as_mut().unwrap().1 = ping(50, 49, 3.0);
        r.internet = vec![("Cloudflare", ping(50, 48, 20.0))];
        assert!(diagnose(&r).0.is_empty());
    }
    #[test]
    fn one_failed_lookup_is_not_an_issue() {
        let mut r = healthy();
        r.dns[0] = None;
        assert!(diagnose(&r).0.is_empty());
        r.dns[1] = None;
        assert_eq!(diagnose(&r).0.len(), 1);
    }
    #[test]
    fn router_loss_is_reported_once_unless_the_line_is_worse() {
        let mut r = healthy();
        r.router.as_mut().unwrap().1 = ping(100, 94, 3.0);
        r.internet = vec![("Cloudflare", ping(100, 93, 20.0))];
        assert_eq!(diagnose(&r).0.len(), 1);
        r.internet = vec![("Cloudflare", ping(100, 70, 20.0))];
        assert_eq!(diagnose(&r).0.len(), 2);
    }
    #[test]
    fn internet_loss_with_good_router_blames_provider() {
        let mut r = healthy();
        r.internet = vec![("Cloudflare", ping(40, 30, 25.0)), ("Google", ping(40, 31, 25.0))];
        assert!(diagnose(&r).1.starts_with("Internet provider"));
    }
    #[test]
    fn one_ping_target_losing_is_not_an_issue() {
        let mut r = healthy();
        r.internet[0].1 = ping(40, 0, 0.0);
        assert!(diagnose(&r).0.is_empty());
    }
    #[test]
    fn blocked_pings_are_not_an_outage() {
        let mut r = healthy();
        r.router.as_mut().unwrap().1 = ping(40, 0, 0.0);
        r.internet.iter_mut().for_each(|t| t.1 = ping(40, 0, 0.0));
        assert!(diagnose(&r).0.is_empty());
    }
    #[test]
    fn full_outage() {
        let mut r = healthy();
        r.internet.iter_mut().for_each(|t| t.1 = ping(40, 0, 0.0));
        r.dns = vec![None; 6];
        r.portal = Some(Portal::Unreachable);
        r.sites = vec![site("a.com", Err("Name not found (DNS)"))];
        r.mbps = None;
        let (i, cause) = diagnose(&r);
        assert_eq!(i.len(), 1, "{i:?}");
        assert_eq!(i[0].title, "There is no internet");
        assert_eq!(verdict(&r, &i).0, "No internet");
        assert!(cause.starts_with("Internet provider"));
    }
    #[test]
    fn dns_down_while_line_works() {
        let mut r = healthy();
        r.dns = vec![None; 6];
        r.portal = Some(Portal::Unreachable);
        r.sites = vec![site("a.com", Err("Name not found (DNS)"))];
        r.mbps = None;
        let (i, cause) = diagnose(&r);
        assert!(i.iter().any(|i| i.level == Level::High && i.title.contains("lookups failed")));
        assert!(cause.starts_with("DNS"));
    }
    #[test]
    fn login_page() {
        let mut r = healthy();
        r.portal = Some(Portal::LoginPage);
        assert!(diagnose(&r).1.contains("sign-in"));
    }
    #[test]
    fn one_site_down_is_named() {
        let mut r = healthy();
        r.sites[1] = site("b.com", Err("Timed out"));
        let (i, cause) = diagnose(&r);
        assert_eq!(i[0].title, "1 website did not open");
        assert!(i[0].means.starts_with("b.com."));
        assert!(verdict(&r, &i).0.contains("not every website"));
        assert!(summary(&r, "now").contains("- b.com: Timed out"));
        assert!(cause.starts_with("Those websites"));
    }
    #[test]
    fn issues_are_worst_first() {
        let mut r = healthy();
        r.sites[0] = site("a.com", Ok(9.0));
        r.mbps = Some(1.0);
        let levels: Vec<_> = diagnose(&r).0.iter().map(|i| i.level).collect();
        assert_eq!(levels, [Level::High, Level::Low]);
        r.sites[1] = site("b.com", Err("Timed out"));
        r.mbps = Some(5.0);
        assert!(verdict(&r, &diagnose(&r).0).0.contains("has problems"));
    }
    #[test]
    fn ping_statistics() {
        let p = Ping::from_samples(&[Some(10), None, Some(20), Some(30)]);
        assert_eq!((p.avg_ms, p.max_ms, p.jitter_ms, p.loss()), (20.0, 30, 10.0, 25.0));
        assert_eq!(Ping::from_samples(&[None, None]).loss(), 100.0);
    }
    #[test]
    fn site_results() {
        assert!(site_outcome(0, 200, 1.0).is_ok());
        assert!(site_outcome(0, 403, 1.0).is_ok()); // reachable, just refuses scripts
        assert!(site_outcome(0, 503, 1.0).is_err());
        assert!(site_outcome(6, 0, 0.0).unwrap_err().contains("DNS"));
    }
    #[test]
    fn slow_and_failed_sites_are_rechecked() {
        let v = vec![Ok(0.5), Ok(6.0), Err("Timed out".to_string())];
        assert_eq!(needs_recheck(&v), [1, 2]);
    }
    #[test]
    fn sites_file() {
        let t = "\u{feff}# list\nGoogle.com\r\n\nhttps://salla.sa/path?token=x\ngoogle.com\n--output=x\nnonsense\n";
        let hosts: Vec<_> = parse_sites(t).into_iter().map(|s| s.1).collect();
        assert_eq!(hosts, ["google.com", "salla.sa"]);
    }
    #[test]
    fn site_groups() {
        let s = parse_sites("a.com\n[Work]\nb.com\n");
        assert_eq!((s[0].0.as_str(), s[1].0.as_str()), ("My websites", "Work"));
    }
    #[test]
    fn report_escapes_text_from_outside() {
        let mut r = healthy();
        r.sites[0].group = "<script>".into();
        r.adapter.as_mut().unwrap().name = "<img>".into();
        let h = html(&r, "now");
        assert!(!h.contains("<script>") && !h.contains("<img>"));
    }
    #[test]
    fn many_failures_become_one_issue() {
        let mut r = healthy();
        r.sites.extend((0..9).map(|n| site(&format!("s{n}.com"), Err("Timed out"))));
        let (i, _) = diagnose(&r);
        assert_eq!(i.len(), 1);
        assert_eq!(i[0].title, "9 websites did not open");
        assert!(i[0].means.contains("and 3 more"));
    }
    #[test]
    fn proxy_formats() {
        assert_eq!(pick_proxy("p:80").unwrap(), "p:80");
        assert_eq!(pick_proxy("http=a:1;https=b:2").unwrap(), "b:2");
        assert!(pick_proxy("socks=a:1").is_none());
    }
}
