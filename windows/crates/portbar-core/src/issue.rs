//! Bounded, deterministic health rules and UI search helpers.
use crate::Service;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream},
    time::Duration,
};
pub type Key = (u32, u64);
pub fn key(s: &Service) -> Key {
    (s.root.pid, s.root.start_100ns.unwrap_or(0))
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Issue {
    pub detached: bool,
    pub high_cpu: bool,
    pub not_responding: bool,
}
impl Issue {
    pub fn any(self) -> bool {
        self.detached || self.high_cpu || self.not_responding
    }
    pub fn label(self) -> String {
        let mut v = vec![];
        if self.detached {
            v.push("Detached")
        }
        if self.high_cpu {
            v.push("High CPU")
        }
        if self.not_responding {
            v.push("Not responding")
        }
        v.join(" · ")
    }
}
#[derive(Default)]
pub struct CpuTracker {
    streak: BTreeMap<Key, u8>,
}
impl CpuTracker {
    pub fn step(&mut self, s: &[Service]) -> BTreeSet<Key> {
        let ids = s.iter().map(key).collect::<BTreeSet<_>>();
        self.streak.retain(|k, _| ids.contains(k));
        let mut high = BTreeSet::new();
        for service in s {
            let k = key(service);
            let n = self.streak.entry(k).or_default();
            *n = if service.cpu_percent > 80.0 {
                n.saturating_add(1)
            } else {
                0
            };
            if *n >= 3 {
                high.insert(k);
            }
        }
        high
    }
}
pub fn matches_search(s: &Service, query: &str) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    let mut haystack = format!("{} {} {} ", s.kind.name, s.root.name, s.root.command);
    for e in &s.endpoints {
        haystack.push_str(&format!("{}:{} ", e.address, e.port));
    }
    if let Some(p) = &s.root.cwd {
        haystack.push_str(&p.to_string_lossy());
    }
    if let Some(l) = &s.location {
        haystack.push_str(&format!(
            " {} {} {}",
            l.repo.display(),
            l.worktree.display(),
            l.branch
        ));
    }
    let haystack = haystack.to_lowercase();
    query
        .split_whitespace()
        .all(|q| haystack.contains(&q.to_lowercase()))
}
/// Only probe loopback; never send a health request to an external host.
pub fn probe_targets(s: &Service) -> Vec<SocketAddr> {
    if !s.kind.http {
        return vec![];
    }
    s.endpoints
        .iter()
        .filter_map(|e| {
            if e.protocol != "TCP" || e.port == 443 || e.port == 8443 {
                return None;
            }
            let ip: IpAddr = e.address.parse().ok()?;
            let loopback = match ip {
                IpAddr::V4(p) if p.is_unspecified() || p.is_loopback() => {
                    IpAddr::V4(Ipv4Addr::LOCALHOST)
                }
                IpAddr::V6(p) if p.is_unspecified() || p.is_loopback() => {
                    IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
                }
                _ => return None,
            };
            Some(SocketAddr::new(loopback, e.port))
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}
/// A valid HTTP status (including 4xx/5xx) means the HTTP server is responding.
pub fn responds(addr: SocketAddr) -> bool {
    if !addr.ip().is_loopback() {
        return false;
    }
    let timeout = Duration::from_millis(350);
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, timeout) else {
        return false;
    };
    if stream.set_read_timeout(Some(timeout)).is_err()
        || stream.set_write_timeout(Some(timeout)).is_err()
    {
        return false;
    }
    // HEAD is safe and sends no credentials or other user information.
    let req=format!("HEAD / HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nUser-Agent: Portbar-Local-Health\r\n\r\n",addr);
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 64];
    let mut n = 0;
    while n < buf.len() {
        match stream.read(&mut buf[n..]) {
            Ok(0) | Err(_) => break,
            Ok(k) => {
                n += k;
                if n >= 12 {
                    break;
                }
            }
        }
    }
    let sample = &buf[..n];
    sample.starts_with(b"HTTP/")
        && sample.iter().position(|&b| b == b' ').is_some_and(|i| {
            sample
                .get(i + 1..i + 4)
                .is_some_and(|s| s.iter().all(u8::is_ascii_digit))
        })
}
/// Select LAN-accessible URLs only for wildcard or explicit local IPv4 listeners.
pub fn lan_urls(s: &Service, local: &[Ipv4Addr]) -> Vec<String> {
    let mut urls = Vec::new();
    let mut seen = BTreeSet::new();
    let mut add = |url: String| {
        if seen.insert(url.clone()) {
            urls.push(url);
        }
    };
    for ep in &s.endpoints {
        if ep.protocol != "TCP" {
            continue;
        }
        if let Ok(ip) = ep.address.parse::<IpAddr>() {
            match ip {
                IpAddr::V4(v) if v.is_unspecified() => {
                    for ip in local {
                        if !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() {
                            add(format!("http://{ip}:{}", ep.port));
                        }
                    }
                }
                IpAddr::V4(v) if !v.is_loopback() && local.contains(&v) => {
                    add(format!("http://{v}:{}", ep.port));
                }
                _ => {}
            }
        }
    }
    urls
}
/// Return Win32 MOD bits and virtual key; support explicit Ctrl/Alt/Shift/Win plus A-Z, 0-9 or F1-F12.
pub fn parse_hotkey(text: &str) -> Option<(u32, u32)> {
    let mut mods = 0;
    let mut vk = None;
    for token in text.split('+').map(|s| s.trim().to_ascii_uppercase()) {
        let m = match token.as_str() {
            "CTRL" | "CONTROL" => 2,
            "ALT" => 1,
            "SHIFT" => 4,
            "WIN" => 8,
            _ => 0,
        };
        if m != 0 {
            if mods & m != 0 {
                return None;
            }
            mods |= m;
            continue;
        }
        if vk.is_some() {
            return None;
        }
        vk = if token.len() == 1 && token.as_bytes()[0].is_ascii_alphanumeric() {
            Some(token.as_bytes()[0] as u32)
        } else if let Some(n) = token
            .strip_prefix('F')
            .and_then(|n| n.parse::<u32>().ok())
            .filter(|n| (1..=12).contains(n))
        {
            Some(0x70 + n - 1)
        } else {
            return None;
        };
    }
    if mods == 0 {
        return None;
    }
    Some((mods | 0x4000, vk?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{fold, Endpoint, Process};
    fn fixture() -> Service {
        fold(
            vec![Process {
                pid: 1,
                name: "node.exe".into(),
                executable: "node.exe".into(),
                command: "node dev".into(),
                accessible: true,
                start_100ns: Some(10),
                endpoints: vec![Endpoint {
                    protocol: "TCP".into(),
                    address: "0.0.0.0".into(),
                    port: 3000,
                }],
                ..Default::default()
            }],
            &BTreeMap::new(),
            2.,
        )
        .remove(0)
    }
    #[test]
    fn cpu_requires_three_samples_and_recovers() {
        let mut s = fixture();
        s.cpu_percent = 81.;
        let mut c = CpuTracker::default();
        assert!(c.step(&[s.clone()]).is_empty());
        assert!(c.step(&[s.clone()]).is_empty());
        assert!(c.step(&[s.clone()]).contains(&key(&s)));
        s.cpu_percent = 80.;
        assert!(c.step(&[s]).is_empty());
    }
    #[test]
    fn search_and_lan() {
        let mut s = fixture();
        assert!(matches_search(&s, "node 3000"));
        assert!(!matches_search(&s, "3001"));
        let ip = Ipv4Addr::new(192, 168, 1, 6);
        assert_eq!(lan_urls(&s, &[ip]), vec!["http://192.168.1.6:3000"]);
        let vpn = Ipv4Addr::new(100, 64, 1, 2);
        assert_eq!(
            lan_urls(&s, &[ip, vpn, ip]),
            vec!["http://192.168.1.6:3000", "http://100.64.1.2:3000"]
        );
        s.endpoints[0].address = "127.0.0.1".into();
        assert!(lan_urls(&s, &[ip]).is_empty());
        assert!(probe_targets(&s)[0].ip().is_loopback());
    }
    #[test]
    fn hotkey_validates() {
        assert_eq!(parse_hotkey("Ctrl+Alt+P"), Some((0x4003, 80)));
        assert!(parse_hotkey("P").is_none());
        assert!(parse_hotkey("ctrl+ctrl+p").is_none());
        assert!(parse_hotkey("ctrl+alt+f13").is_none());
    }
    #[test]
    fn http_status_and_timeout() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut buf = [0; 256];
            let _ = s.read(&mut buf);
            s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
        });
        assert!(responds(addr));
        t.join().unwrap();
        assert!(!responds(addr));
    }
}
