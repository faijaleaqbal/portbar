#![cfg_attr(windows, windows_subsystem = "windows")]
#[cfg(windows)]
mod brands_data;
#[cfg(windows)]
mod control;
#[cfg(windows)]
mod forms;
#[cfg(windows)]
mod lan;
#[cfg(windows)]
mod prefs;
#[cfg(windows)]
mod project_icons;
#[cfg(windows)]
mod runs;
#[cfg(windows)]
mod startup;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod tray_icon;
#[cfg(windows)]
mod updater;
#[cfg(not(windows))]
fn main() {
    eprintln!("Portbar scanner runs on Windows x64.");
    std::process::exit(1)
}
#[cfg(windows)]
fn main() {
    use std::{
        collections::BTreeMap,
        time::{Duration, Instant},
    };
    let args: Vec<_> = std::env::args().collect();
    if args.get(1).is_some_and(|a| a == "--apply-update") {
        if args.len() != 6 {
            std::process::exit(2);
        }
        let result = args[4]
            .parse::<u32>()
            .map_err(|e| e.to_string())
            .and_then(|pid| {
                args[5]
                    .parse::<u64>()
                    .map_err(|e| e.to_string())
                    .and_then(|start| updater::apply(&args[2], &args[3], pid, start))
            });
        if let Err(e) = result {
            tray::error_box(&e);
            std::process::exit(2);
        }
        return;
    }
    if args.iter().any(|a| a == "--update-check") {
        tray::attach_if_needed();
        match updater::check() {
            Ok(Some(update)) => println!(
                "Update {} available ({} bytes, SHA-256 {})",
                update.label(),
                update.size,
                update.digest
            ),
            Ok(None) => println!("No newer stable Windows release"),
            Err(e) => {
                eprintln!("Update check failed: {e}");
                std::process::exit(2);
            }
        }
        return;
    }
    if args.iter().any(|a| a == "--ui-self-test") {
        tray::attach_if_needed();
        if let Err(e) = tray::run_ui_test() {
            eprintln!("UI self-test failed: {e}");
            std::process::exit(2);
        }
        return;
    }
    if args.iter().any(|a| a == "--managed-self-test") {
        tray::attach_if_needed();
        if let Err(e) = runs::self_test() {
            eprintln!("Managed self-test failed: {e}");
            std::process::exit(2);
        }
        return;
    }
    if let Some(id) = args
        .windows(2)
        .find(|a| a[0] == "--managed-run")
        .map(|a| &a[1])
    {
        if runs::supervise(id).is_err() {
            std::process::exit(2);
        }
        return;
    }
    if !args.iter().any(|a| a == "--dump" || a == "--self-test") {
        if let Err(e) = tray::run(
            args.iter().any(|a| a == "--qa-panel"),
            args.iter().any(|a| a == "--startup"),
        ) {
            tray::error_box(&format!("Portbar could not start: {e}"));
        }
        return;
    }
    tray::attach_if_needed();
    if args.iter().any(|a| a == "--self-test") {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind test TCP");
        let port = listener.local_addr().unwrap().port();
        let listener6 = std::net::TcpListener::bind("[::1]:0").expect("bind test IPv6 TCP");
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind test UDP");
        let udp6 = std::net::UdpSocket::bind("[::1]:0").expect("bind test IPv6 UDP");
        let all = portbar_windows::Scanner::default().scan().expect("scanner");
        let own = all
            .iter()
            .find(|p| p.pid == std::process::id())
            .expect("own PID");
        assert!(
            own.endpoints
                .iter()
                .any(|p| p.protocol == "TCP" && p.port == port && p.address == "127.0.0.1"),
            "TCP endpoint not found"
        );
        assert!(
            own.start_100ns.is_some()
                && own.cwd.is_some()
                && own.accessible
                && !own.command.is_empty(),
            "missing own metadata"
        );
        for (protocol, addr, port) in [
            ("TCP", "::1", listener6.local_addr().unwrap().port()),
            ("UDP", "127.0.0.1", udp.local_addr().unwrap().port()),
            ("UDP", "::1", udp6.local_addr().unwrap().port()),
        ] {
            assert!(
                own.endpoints
                    .iter()
                    .any(|e| e.protocol == protocol && e.address == addr && e.port == port),
                "Missing {protocol} {addr}:{port}"
            );
        }
        assert_eq!(
            own.cwd.as_ref().unwrap().canonicalize().unwrap(),
            std::env::current_dir().unwrap().canonicalize().unwrap()
        );
        assert!(own.args.iter().any(|x| x == "--self-test"));
        assert!(own.owner.is_some(), "owner absent");
        println!("PASS PID, IPv4/IPv6 TCP+UDP, argv, exact cwd, start time and owner");
        return;
    }
    if !args.iter().any(|a| a == "--dump") {
        eprintln!("Phase 0 scanner: use portbar.exe --dump [--watch] or --self-test");
        return;
    }
    let mut scanner = portbar_windows::Scanner::default();
    let mut previous = BTreeMap::new();
    let mut last = Instant::now();
    loop {
        let all = match scanner.scan() {
            Ok(v) => v,
            Err(e) => {
                eprintln!("Scan failed: {e}");
                std::process::exit(2)
            }
        };
        let now = Instant::now();
        let elapsed = now.duration_since(last).as_secs_f64();
        last = now;
        let new = all
            .iter()
            .filter_map(|p| Some(((p.pid, p.start_100ns?), p.cpu_100ns?)))
            .collect();
        let services = portbar_core::fold(all, &previous, elapsed);
        previous = new;
        println!(
            "{}",
            serde_json::to_string_pretty(&services).expect("serialize services")
        );
        if !args.iter().any(|a| a == "--watch") {
            break;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}
