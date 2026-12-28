pub mod issue;
pub mod scripts;

/// Normalize Win32 and extended-length paths for UI identity without filesystem access.
pub fn windows_path_key(path: &std::path::Path) -> String {
    let text = path.to_string_lossy().replace('/', "\\");
    let lower = text.to_ascii_lowercase();
    let key = if let Some(rest) = lower.strip_prefix(r"\\?\unc\") {
        format!(r"\\{rest}")
    } else {
        lower.strip_prefix(r"\\?\").unwrap_or(&lower).to_owned()
    };
    key.trim_end_matches('\\').to_owned()
}
#[cfg(test)]
#[test]
fn windows_path_identity() {
    assert_eq!(
        windows_path_key(std::path::Path::new(r"C:\Work\App")),
        windows_path_key(std::path::Path::new(r"\\?\c:\work\app\"))
    );
    assert_eq!(
        windows_path_key(std::path::Path::new(r"\\host\share")),
        windows_path_key(std::path::Path::new(r"\\?\UNC\host\share"))
    );
}

use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Endpoint {
    pub protocol: String,
    pub address: String,
    pub port: u16,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Process {
    pub pid: u32,
    pub parent: u32,
    pub name: String,
    pub executable: String,
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub owner: Option<String>,
    pub start_100ns: Option<u64>,
    pub cpu_100ns: Option<u64>,
    pub memory: Option<u64>,
    pub endpoints: Vec<Endpoint>,
    pub accessible: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Role {
    Service,
    Wrapper,
    Worker,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Kind {
    pub id: String,
    pub name: String,
    pub specific: bool,
    pub http: bool,
    pub role: Role,
}
fn kind(id: &str, name: &str, specific: bool, http: bool, role: Role) -> Kind {
    Kind {
        id: id.into(),
        name: name.into(),
        specific,
        http,
        role,
    }
}
fn base(s: &str) -> String {
    s.rsplit(['\\', '/'])
        .next()
        .unwrap_or(s)
        .trim_matches('"')
        .to_ascii_lowercase()
        .trim_end_matches(".exe")
        .trim_end_matches(".cmd")
        .trim_end_matches(".ps1")
        .to_string()
}
pub fn classify(p: &Process) -> Kind {
    let exe = base(if p.executable.is_empty() {
        &p.name
    } else {
        &p.executable
    });
    let runtime = if exe.starts_with("python") {
        "python"
    } else if exe.starts_with("node") {
        "node"
    } else {
        exe.as_str()
    };
    let generic = |role| {
        kind(
            runtime,
            match runtime {
                "node" => "Node.js",
                "python" => "Python",
                "bun" => "Bun",
                "deno" => "Deno",
                _ => runtime,
            },
            false,
            true,
            role,
        )
    };
    let args: Vec<_> = p
        .args
        .iter()
        .map(|x| x.replace('\\', "/").to_ascii_lowercase())
        .collect();
    let combined = args.join(" ");
    let mut tokens = BTreeSet::new();
    tokens.insert(exe.clone());
    for (i, a) in args.iter().enumerate() {
        if i <= 4 {
            tokens.insert(base(a));
        }
        if let Some((_, rest)) = a.rsplit_once("node_modules/") {
            let mut parts = rest.split('/');
            if let Some(first) = parts.next() {
                if first == ".bin" {
                    if let Some(n) = parts.next() {
                        tokens.insert(base(n));
                    }
                } else if first.starts_with('@') {
                    if let Some(n) = parts.next() {
                        tokens.insert(format!("{first}/{n}"));
                    }
                } else {
                    tokens.insert(first.into());
                }
            }
        }
    }
    let has = |s: &str| tokens.contains(s);
    if (has("esbuild") && combined.contains("--service"))
        || exe == "esbuild"
        || [
            "jest-worker",
            "/workers/",
            "tsserver",
            "typingsinstaller",
            "postcss.js",
            "processchild.js",
        ]
        .iter()
        .any(|s| combined.contains(s))
    {
        return generic(Role::Worker);
    }
    if [
        "npm",
        "npm-cli.js",
        "npx",
        "npx-cli.js",
        "pnpm",
        "pnpm.cjs",
        "yarn",
        "yarn.js",
        "concurrently",
        "turbo",
        "nodemon",
        "cross-env",
        "dotenv",
        "run-p",
        "run-s",
        "npm-run-all",
        "nx",
        "lerna",
        "wireit",
        "doppler",
        "infisical",
        "mise",
        "direnv",
        "watchexec",
        "uv",
        "poetry",
        "pipenv",
        "cmd",
        "powershell",
        "pwsh",
        "bash",
        "sh",
    ]
    .iter()
    .any(|s| has(s))
        || ((exe == "bun" || exe == "deno")
            && args
                .get(1)
                .is_some_and(|a| ["run", "dev", "start", "x", "task"].contains(&a.as_str())))
        || exe == "bunx"
    {
        return generic(Role::Wrapper);
    }
    let rules: &[(&str, &str, bool, &[&str])] = &[
        (
            "next",
            "Next.js",
            true,
            &["next", "next-server", "next-router-worker"],
        ),
        ("astro", "Astro", true, &["astro"]),
        ("nuxt", "Nuxt", true, &["nuxt", "nuxi"]),
        ("remix", "Remix", true, &["remix", "react-router"]),
        ("sveltekit", "SvelteKit", true, &["svelte-kit"]),
        (
            "storybook",
            "Storybook",
            true,
            &["storybook", "sb", "start-storybook"],
        ),
        (
            "expo",
            "Expo / Metro",
            true,
            &["expo", "metro", "react-native"],
        ),
        (
            "wrangler",
            "Wrangler",
            true,
            &["wrangler", "workerd", "miniflare"],
        ),
        ("vercel", "Vercel", true, &["vercel"]),
        (
            "convex",
            "Convex",
            false,
            &["convex", "convex-local-backend"],
        ),
        ("supabase", "Supabase", false, &["supabase"]),
        ("prisma", "Prisma Studio", true, &["prisma"]),
        ("drizzle", "Drizzle Studio", true, &["drizzle-kit"]),
        ("angular", "Angular", true, &["ng", "@angular/cli"]),
        ("vue", "Vue", true, &["vue-cli-service"]),
        (
            "webpack",
            "webpack",
            true,
            &["webpack", "webpack-dev-server", "webpack-cli"],
        ),
        ("vitest", "Vitest", false, &["vitest"]),
        ("jest", "Jest", false, &["jest"]),
        ("playwright", "Playwright", false, &["playwright"]),
        (
            "electron",
            "Electron",
            false,
            &["electron", "electron-vite"],
        ),
        ("tauri", "Tauri", false, &["tauri"]),
        ("tsc", "TypeScript", false, &["tsc"]),
        ("tsx", "TypeScript/tsx", true, &["tsx", "ts-node"]),
        ("hono", "Hono", true, &["hono"]),
        ("vite", "Vite", true, &["vite"]),
        (
            "fastapi",
            "FastAPI",
            true,
            &["uvicorn", "fastapi", "hypercorn"],
        ),
        (
            "django",
            "Django",
            true,
            &["manage.py", "django-admin", "daphne"],
        ),
        ("flask", "Flask", true, &["flask"]),
        ("gunicorn", "Gunicorn", true, &["gunicorn"]),
        (
            "jupyter",
            "Jupyter",
            true,
            &["jupyter", "jupyter-lab", "jupyter-notebook"],
        ),
        ("rails", "Rails", true, &["rails", "puma", "foreman"]),
        ("laravel", "Laravel", true, &["artisan"]),
        ("phoenix", "Phoenix", true, &["phx.server"]),
        ("go", "Go", true, &["air", "go"]),
        ("rust", "Rust", true, &["cargo", "cargo-watch"]),
        ("postgres", "PostgreSQL", false, &["postgres", "postmaster"]),
        ("redis", "Redis", false, &["redis-server", "valkey-server"]),
        ("mongodb", "MongoDB", false, &["mongod"]),
        ("mysql", "MySQL", false, &["mysqld", "mariadbd"]),
        ("nginx", "nginx", true, &["nginx"]),
        ("ollama", "Ollama", true, &["ollama"]),
        (
            "docker",
            "Docker",
            false,
            &[
                "com.docker.backend",
                "docker-proxy",
                "docker desktop",
                "vpnkit-bridge",
            ],
        ),
        ("wsl", "WSL", false, &["wslhost", "wslrelay", "wslservice"]),
        (
            "emulator",
            "Android emulator",
            false,
            &["emulator", "qemu-system-x86_64"],
        ),
        ("adb", "adb", false, &["adb"]),
        ("aspnet", "ASP.NET", true, &["dotnet"]),
        ("iis", "IIS Express", true, &["iisexpress"]),
        ("sqlserver", "SQL Server", false, &["sqlservr"]),
        (
            "java",
            "Java / Spring",
            true,
            &["java", "javaw", "spring-boot"],
        ),
        ("php", "PHP", true, &["php"]),
    ];
    for (id, name, http, names) in rules {
        if names.iter().any(|n| has(n))
            || (*id == "rust" && p.executable.replace('\\', "/").contains("/target/debug/"))
        {
            return kind(id, name, true, *http, Role::Service);
        }
    }
    generic(Role::Service)
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GitLocation {
    pub repo: PathBuf,
    pub worktree: PathBuf,
    pub branch: String,
}
fn absolute_join(base: &Path, s: &str) -> PathBuf {
    let p = Path::new(s);
    let p = if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    };
    p.canonicalize().unwrap_or(p)
}
fn text(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > 16384 {
        return None;
    }
    std::fs::read_to_string(path).ok()
}
pub fn git_location(cwd: &Path) -> Option<GitLocation> {
    for dir in cwd.ancestors() {
        let dot = dir.join(".git");
        if !dot.exists() {
            continue;
        }
        let wd = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        let gd = if dot.is_dir() {
            dot
        } else {
            let val = text(&dot)?;
            absolute_join(
                dir,
                val.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim(),
            )
        };
        let repo = if let Some(c) = text(&gd.join("commondir")) {
            let common = absolute_join(&gd, c.trim());
            if common.file_name().is_some_and(|x| x == ".git") {
                common.parent()?.to_path_buf()
            } else {
                common
            }
        } else {
            wd.clone()
        };
        let head = text(&gd.join("HEAD")).unwrap_or_default();
        let head = head.trim();
        let branch = head
            .strip_prefix("ref: refs/heads/")
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if head.is_empty() {
                    "?".into()
                } else {
                    head.chars().take(7).collect()
                }
            });
        return Some(GitLocation {
            repo,
            worktree: wd,
            branch,
        });
    }
    None
}
#[derive(Clone, Debug, Serialize)]
pub struct Service {
    pub root: Process,
    pub kind: Kind,
    pub members: Vec<u32>,
    pub launchers: Vec<Process>,
    pub endpoints: Vec<Endpoint>,
    pub location: Option<GitLocation>,
    pub cpu_percent: f64,
    pub memory: u64,
    pub detached: bool,
}
fn ancestors(p: &Process, all: &BTreeMap<u32, Process>) -> Vec<u32> {
    let mut out = Vec::new();
    let mut current = p;
    while out.len() < 64 {
        let Some(parent) = all.get(&current.parent) else {
            break;
        };
        if parent.pid == current.pid
            || out.contains(&parent.pid)
            || parent
                .start_100ns
                .zip(current.start_100ns)
                .is_some_and(|(a, b)| a > b)
        {
            break;
        }
        out.push(parent.pid);
        current = parent
    }
    out
}
pub fn fold(
    processes: Vec<Process>,
    prev: &BTreeMap<(u32, u64), u64>,
    elapsed: f64,
) -> Vec<Service> {
    let all: BTreeMap<_, _> = processes.into_iter().map(|p| (p.pid, p)).collect();
    let classes: BTreeMap<_, _> = all.iter().map(|(id, p)| (*id, classify(p))).collect();
    let sig: BTreeSet<_> = all
        .iter()
        .filter(|(id, p)| {
            !p.endpoints.is_empty()
                || (p.accessible && classes[id].specific && classes[id].role == Role::Service)
        })
        .map(|(id, _)| *id)
        .collect();
    let mut owners = BTreeMap::new();
    for &pid in &sig {
        let mut root = pid;
        for a in ancestors(&all[&pid], &all) {
            if !sig.contains(&a) {
                continue;
            }
            let mine = &classes[&root];
            let theirs = &classes[&a];
            // A desktop launcher can itself own a TCP/UDP endpoint. It is not
            // the owner of independent developer listeners below it.
            let same_runtime = matches!(mine.id.as_str(), "node" | "python" | "bun" | "deno")
                && mine.id == theirs.id;
            let related =
                (theirs.specific && (mine.id == theirs.id || !mine.specific)) || same_runtime;
            if theirs.role == Role::Service && related {
                root = a
            } else {
                break;
            }
        }
        owners.insert(pid, root);
    }
    for (pid, p) in &all {
        if owners.contains_key(pid) {
            continue;
        }
        if let Some(root) = ancestors(p, &all)
            .iter()
            .find_map(|a| owners.get(a).copied())
        {
            owners.insert(*pid, root);
        }
    }
    let mut groups: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for (pid, root) in owners {
        groups.entry(root).or_default().push(pid)
    }
    let mut out = Vec::new();
    for (pid, members) in groups {
        let root = &all[&pid];
        let lineage = ancestors(root, &all);
        let launchers: Vec<_> = lineage
            .iter()
            .filter_map(|id| all.get(id))
            .filter(|p| {
                classes[&p.pid].role == Role::Wrapper
                    || matches!(
                        base(&p.name).as_str(),
                        "windowsterminal" | "code" | "explorer"
                    )
            })
            .cloned()
            .collect();
        let loc = std::iter::once(root)
            .chain(launchers.iter())
            .filter_map(|p| p.cwd.as_deref())
            .find_map(git_location);
        let endpoints = members
            .iter()
            .flat_map(|m| all[m].endpoints.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let cpu = members
            .iter()
            .map(|m| {
                let p = &all[m];
                p.start_100ns
                    .zip(p.cpu_100ns)
                    .and_then(|(start, c)| prev.get(&(*m, start)).map(|old| c.saturating_sub(*old)))
                    .unwrap_or(0)
            })
            .sum::<u64>() as f64
            / 10_000_000.0
            / elapsed.max(0.001)
            * 100.0;
        let memory = members.iter().map(|m| all[m].memory.unwrap_or(0)).sum();
        let detached = root.parent != 0 && lineage.is_empty() && root.accessible;
        out.push(Service {
            root: root.clone(),
            kind: classes[&pid].clone(),
            members,
            launchers,
            endpoints,
            location: loc,
            cpu_percent: cpu,
            memory,
            detached,
        });
    }
    out.sort_by_key(|s| {
        (
            s.location.is_none(),
            s.location
                .as_ref()
                .map(|l| l.repo.to_string_lossy().to_lowercase()),
            s.location
                .as_ref()
                .map(|l| l.worktree.to_string_lossy().to_lowercase()),
            s.endpoints.first().map(|e| e.port),
            s.root.pid,
        )
    });
    out
}
/// The native panel lists development services, not every OS networking process.
/// The raw diagnostic dump still retains all endpoints and inaccessible processes.
pub fn is_panel_candidate(s: &Service) -> bool {
    if s.kind.specific || s.location.is_some() {
        return true;
    }
    if !s.endpoints.iter().any(|p| p.protocol == "TCP") {
        return false;
    }
    if matches!(
        s.kind.id.as_str(),
        "node" | "python" | "bun" | "deno" | "ruby" | "php"
    ) {
        return true;
    }
    let name = base(&s.root.name);
    if matches!(
        name.as_str(),
        "system"
            | "svchost"
            | "lsass"
            | "wininit"
            | "winlogon"
            | "services"
            | "spoolsv"
            | "sshd"
            | "steam"
            | "steamwebhelper"
            | "brave"
            | "chrome"
            | "msedge"
            | "discord"
            | "chatgpt"
            | "codex"
            | "prism"
            | "simpmusic"
            | "tailscaled"
            | "explorer"
            | "argus"
            | "arke"
    ) {
        return false;
    }
    let exe = s.root.executable.replace('/', "\\").to_ascii_lowercase();
    !exe.contains(r"\windows\")
        && !exe.contains(r"\program files\")
        && !exe.contains(r"\program files (x86)\")
        && !exe.contains(r"\appdata\local\programs\")
}

#[cfg(test)]
mod tests {
    use super::*;
    fn p(pid: u32, parent: u32, name: &str, args: &[&str]) -> Process {
        Process {
            pid,
            parent,
            name: name.into(),
            executable: name.into(),
            args: args.iter().map(|s| s.to_string()).collect(),
            accessible: true,
            start_100ns: Some(pid as u64),
            ..Default::default()
        }
    }
    #[test]
    fn framework_paths() {
        assert_eq!(
            classify(&p(
                1,
                0,
                "node.exe",
                &["node", r"C:\a\node_modules\vite\bin\vite.js", "--host"]
            ))
            .id,
            "vite"
        );
        assert_eq!(
            classify(&p(
                1,
                0,
                "node.exe",
                &["node", r"C:\a\node_modules\.bin\next", "dev"]
            ))
            .id,
            "next"
        );
        assert_eq!(
            classify(&p(
                1,
                0,
                "python.exe",
                &["python", "-m", "uvicorn", "app:app"]
            ))
            .id,
            "fastapi"
        );
        assert_eq!(
            classify(&p(1, 0, "bun.exe", &["bun", "run", "dev"])).role,
            Role::Wrapper
        )
    }
    #[test]
    fn fold_workers() {
        let a = p(1, 0, "bun.exe", &["bun", "run", "dev"]);
        let b = p(2, 1, "node.exe", &["node", "concurrently"]);
        let mut c = p(3, 2, "node.exe", &["node", "next", "dev"]);
        c.endpoints.push(Endpoint {
            protocol: "TCP".into(),
            address: "127.0.0.1".into(),
            port: 3000,
        });
        let d = p(4, 3, "node.exe", &["node", "jest-worker"]);
        let s = fold(vec![a, b, c, d], &BTreeMap::new(), 2.0);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].members, vec![3, 4]);
        assert_eq!(s[0].launchers.len(), 2)
    }
    #[test]
    fn reused_pid_not_parent() {
        let mut a = p(1, 0, "node.exe", &["node", "vite"]);
        a.start_100ns = Some(20);
        let b = p(2, 1, "node.exe", &["node", "vite"]);
        assert_eq!(fold(vec![a, b], &BTreeMap::new(), 2.0).len(), 2)
    }
    #[test]
    fn two_distinct_services() {
        let a = p(1, 0, "node.exe", &["node", "next"]);
        let b = p(2, 1, "node.exe", &["node", "vite"]);
        assert_eq!(fold(vec![a, b], &BTreeMap::new(), 2.0).len(), 2)
    }
    #[test]
    fn unrelated_desktop_listener_does_not_swallow_child_servers() {
        let mut parent = p(10, 0, "ChatGPT.exe", &["ChatGPT"]);
        let mut node = p(11, 10, "node.exe", &["node", "-e", "serve"]);
        let mut python = p(12, 10, "python.exe", &["python", "-m", "http.server"]);
        for (proc, port) in [(&mut parent, 4000), (&mut node, 4001), (&mut python, 4002)] {
            proc.endpoints.push(Endpoint {
                protocol: "TCP".into(),
                address: "127.0.0.1".into(),
                port,
            });
        }
        let services = fold(vec![parent, node, python], &BTreeMap::new(), 2.0);
        assert_eq!(services.len(), 3);
        assert!(services
            .iter()
            .any(|s| s.root.pid == 11 && s.kind.id == "node"));
        assert!(services
            .iter()
            .any(|s| s.root.pid == 12 && s.kind.id == "python"));
    }
    #[test]
    fn windows_framework_labels() {
        assert_eq!(classify(&p(1, 0, "wslhost.exe", &["wslhost"])).id, "wsl");
        assert_eq!(
            classify(&p(1, 0, "com.docker.backend.exe", &["com.docker.backend"])).id,
            "docker"
        );
        assert_eq!(
            classify(&p(1, 0, "dotnet.exe", &["dotnet", "watch"])).id,
            "aspnet"
        );
    }
    #[test]
    fn dev_panel_excludes_os_but_keeps_real_dev_servers_and_other() {
        let mut all = vec![
            p(1, 0, "svchost.exe", &["svchost"]),
            p(2, 0, "steam.exe", &["steam"]),
            p(3, 0, "node.exe", &["node", "server.js"]),
            p(4, 0, "custom-dev.exe", &["custom-dev"]),
        ];
        for (i, proc) in all.iter_mut().enumerate() {
            proc.endpoints.push(Endpoint {
                protocol: "TCP".into(),
                address: "127.0.0.1".into(),
                port: 4000 + i as u16,
            });
        }
        let all = fold(all, &BTreeMap::new(), 2.0);
        assert_eq!(all.len(), 4);
        let panel: Vec<_> = all.iter().filter(|s| is_panel_candidate(s)).collect();
        assert_eq!(panel.len(), 2);
        assert!(panel.iter().any(|s| s.root.pid == 3));
        assert!(panel.iter().any(|s| s.root.pid == 4));
    }
    #[test]
    fn git_worktree() {
        let root = std::env::temp_dir().join(format!("portbar-git-test-{}", std::process::id()));
        let main = root.join("main");
        let linked = root.join("linked");
        let gd = main.join(".git/worktrees/a");
        std::fs::create_dir_all(&gd).unwrap();
        std::fs::create_dir_all(&linked).unwrap();
        std::fs::write(main.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(gd.join("HEAD"), "ref: refs/heads/feature\n").unwrap();
        std::fs::write(gd.join("commondir"), "../..\n").unwrap();
        std::fs::write(linked.join(".git"), format!("gitdir: {}\n", gd.display())).unwrap();
        let a = git_location(&main).unwrap();
        let b = git_location(&linked).unwrap();
        assert_eq!(a.repo, b.repo);
        assert_eq!(b.branch, "feature");
        std::fs::remove_dir_all(root).unwrap();
    }
}
