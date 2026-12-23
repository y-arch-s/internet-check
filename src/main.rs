#![windows_subsystem = "windows"]
//! Double-click: opens the app window. `--text`: checks once and prints the summary.
mod net;
mod report;
mod ui;

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::{env, fs, io, thread};

const CATALOG: &str = include_str!("../assets/catalog.txt");
const PINGS: u32 = 100;

pub fn app_folder() -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The websites this user chose, or None for a new user.
pub fn chosen_sites(folder: &Path) -> Option<Vec<(String, String)>> {
    let sites = report::parse_sites(&fs::read_to_string(folder.join("sites.txt")).ok()?);
    (!sites.is_empty()).then_some(sites)
}

/// Every website offered in the chooser: (group, site, ticked for a new user).
pub fn catalog() -> Vec<(String, String, bool)> {
    let starters: Vec<&str> = CATALOG.lines().filter_map(|l| l.strip_suffix(" *")).collect();
    report::parse_sites(&CATALOG.replace(" *\n", "\n").replace(" *\r\n", "\r\n"))
        .into_iter()
        .map(|(g, s)| {
            let starter = starters.contains(&s.as_str());
            (g, s, starter)
        })
        .collect()
}

/// The user's websites, or a short popular list until they choose.
pub fn sites_to_check(folder: &Path) -> Vec<(String, String)> {
    chosen_sites(folder)
        .unwrap_or_else(|| catalog().into_iter().filter(|c| c.2).map(|(g, s, _)| (g, s)).collect())
}

pub fn now() -> (String, String) {
    let (y, mo, d, h, mi) = net::local_time();
    (format!("{y}-{mo:02}-{d:02} {h:02}:{mi:02}"), format!("{y}-{mo:02}-{d:02}-{h:02}{mi:02}"))
}

/// Runs every check. `step` gets the step's name and how far along we are in percent.
pub fn run_checks(
    sites: &[(String, String)],
    step: &dyn Fn(&str, u32),
    on_site: &(dyn Fn(usize, &Result<f64, String>) + Sync),
) -> report::Results {
    let mut r = report::Results::default();
    step("Finding your network and router", 2);
    let Some((adapter, gateway)) = net::route() else { return r };
    r.adapter = Some(adapter);
    r.proxy = net::proxy();
    let proxy = r.proxy.as_deref();

    step("Measuring connection quality", 5);
    thread::scope(|s| {
        let router = gateway.map(|ip| (ip, s.spawn(move || net::ping(ip, PINGS))));
        let a = s.spawn(|| net::ping(Ipv4Addr::new(1, 1, 1, 1), PINGS));
        let b = s.spawn(|| net::ping(Ipv4Addr::new(8, 8, 8, 8), PINGS));
        r.router = router.map(|(ip, h)| (ip, h.join().expect("ping")));
        r.internet = vec![("Cloudflare", a.join().expect("ping")), ("Google", b.join().expect("ping"))];
    });
    step("Testing website lookup (DNS)", 30);
    r.dns = thread::scope(|s| {
        let jobs: Vec<_> = (0..3).map(|j| s.spawn(move || [0, 1, 2].map(|k| net::dns_lookup(j * 3 + k)))).collect();
        jobs.into_iter().flat_map(|j| j.join().expect("dns")).collect()
    });
    r.portal = Some(net::portal(proxy));
    step("Opening your websites", 35);
    r.sites = net::check_sites(sites, proxy, r.looks_offline(), on_site);
    step("Measuring download speed", 85);
    r.mbps = net::download_mbps(proxy);
    r
}

pub fn save_report(folder: &Path, r: &report::Results, when: &str, stamp: &str) -> io::Result<PathBuf> {
    let file = folder.join(format!("internet-report-{stamp}.html"));
    fs::write(&file, report::html_file(&report::html(r, when), when))?;
    Ok(file)
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "--text") {
        let folder = app_folder();
        let sites = sites_to_check(&folder);
        let r = run_checks(&sites, &|_, _| {}, &|_, _| {});
        let (when, stamp) = now();
        println!("{}", report::summary(&r, &when));
        match save_report(&folder, &r, &when, &stamp) {
            Ok(f) => println!("Report saved: {}", f.display()),
            Err(e) => println!("Could not save the report: {e}"),
        }
        return;
    }
    if let Err(e) = ui::run(args.iter().any(|a| a == "--no-open")) {
        let _ = fs::write(app_folder().join("internet-check-error.txt"), format!("Could not start: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_is_valid() {
        let c = catalog();
        let lines = CATALOG.lines().filter(|l| !l.trim().is_empty() && !l.starts_with(['#', '['])).count();
        assert_eq!(c.len(), lines, "a website is invalid or repeated");
        assert_eq!(c.iter().filter(|c| c.2).count(), CATALOG.lines().filter(|l| l.ends_with(" *")).count());
        assert!(c.iter().any(|c| c.1 == "google.com" && c.2));
    }
    #[test]
    fn new_user_gets_starters_until_they_choose() {
        let dir = env::temp_dir().join(format!("internet-check-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert!(chosen_sites(&dir).is_none());
        assert!(sites_to_check(&dir).len() >= 5);
        fs::write(dir.join("sites.txt"), "[Mine]\nexample.com\n").unwrap();
        assert_eq!(sites_to_check(&dir), [("Mine".to_string(), "example.com".to_string())]);
        fs::remove_dir_all(&dir).unwrap();
    }
}
