//! Platform-neutral package script discovery, command model, ANSI decoding and bounded log.
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScriptKind {
    Package { manager: String },
    PowerShell,
    Cmd,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Script {
    pub name: String,
    pub command: String,
    pub cwd: PathBuf,
    pub kind: ScriptKind,
    #[serde(default)]
    pub stop: Option<String>,
}
pub fn package_manager(path: &Path) -> &'static str {
    if path.join("bun.lock").is_file() || path.join("bun.lockb").is_file() {
        "bun"
    } else if path.join("pnpm-lock.yaml").is_file() {
        "pnpm"
    } else if path.join("yarn.lock").is_file() {
        "yarn"
    } else {
        "npm"
    }
}
pub fn valid_package_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c))
}
pub fn package_scripts(path: &Path) -> Vec<Script> {
    let f = path.join("package.json");
    if !std::fs::metadata(&f).is_ok_and(|m| m.len() <= 512 * 1024) {
        return vec![];
    }
    let Ok(raw) = std::fs::read_to_string(f) else {
        return vec![];
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return vec![];
    };
    let manager = package_manager(path);
    v.get("scripts")
        .and_then(|v| v.as_object())
        .into_iter()
        .flatten()
        .filter_map(|(name, value)| {
            if !valid_package_name(name) {
                return None;
            }
            Some(Script {
                name: name.clone(),
                command: value.as_str()?.to_owned(),
                cwd: path.to_owned(),
                kind: ScriptKind::Package {
                    manager: manager.into(),
                },
                stop: None,
            })
        })
        .take(128)
        .collect()
}

#[derive(Clone, Debug, Default)]
pub struct LogRing {
    lines: VecDeque<String>,
    bytes: usize,
    partial: Vec<u8>,
}
impl LogRing {
    pub const MAX_LINES: usize = 2000;
    pub const MAX_BYTES: usize = 1024 * 1024;
    pub fn append(&mut self, chunk: &[u8]) {
        for &b in chunk {
            if b == b'\n' {
                let line = String::from_utf8_lossy(&self.partial)
                    .trim_end_matches('\r')
                    .to_string();
                self.partial.clear();
                self.push(line);
            } else {
                if self.partial.len() >= 64 * 1024 {
                    let tail = String::from_utf8_lossy(&self.partial).to_string();
                    self.partial.clear();
                    self.push(tail);
                }
                self.partial.push(b);
            }
        }
        self.prune();
    }
    fn push(&mut self, line: String) {
        self.bytes += line.len() + 1;
        self.lines.push_back(line);
        self.prune();
    }
    fn prune(&mut self) {
        while self.lines.len() > Self::MAX_LINES
            || self.bytes + self.partial.len() > Self::MAX_BYTES
        {
            if let Some(s) = self.lines.pop_front() {
                self.bytes = self.bytes.saturating_sub(s.len() + 1);
            } else {
                break;
            }
        }
    }
    pub fn finish(&mut self) {
        if !self.partial.is_empty() {
            let p = std::mem::take(&mut self.partial);
            self.push(String::from_utf8_lossy(&p).into_owned());
        }
    }
    pub fn text(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            out.push_str(line);
            out.push('\n');
        }
        out.push_str(&String::from_utf8_lossy(&self.partial));
        out
    }
}
#[derive(Debug, PartialEq, Eq)]
pub struct AnsiSpan {
    pub text: String,
    pub foreground: Option<u8>,
    pub bold: bool,
}
/// Preserve printable text; support common SGR foreground/bold. Drop other CSI/OSC controls,
/// never interpret terminal escape sequences as commands.
pub fn ansi_spans(line: &str) -> Vec<AnsiSpan> {
    let mut spans = vec![];
    let mut text = String::new();
    let mut fg = None;
    let mut bold = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.next() {
                Some('[') => {
                    if !text.is_empty() {
                        spans.push(AnsiSpan {
                            text: std::mem::take(&mut text),
                            foreground: fg,
                            bold,
                        });
                    }
                    let mut arg = String::new();
                    while let Some(c) = chars.next() {
                        if ('@'..='~').contains(&c) {
                            if c == 'm' {
                                for n in arg.split(';').map(|s| s.parse::<u8>().unwrap_or(0)) {
                                    match n {
                                        0 => {
                                            fg = None;
                                            bold = false
                                        }
                                        1 => bold = true,
                                        22 => bold = false,
                                        30..=37 => fg = Some(n - 30),
                                        90..=97 => fg = Some(n - 82),
                                        39 => fg = None,
                                        _ => {}
                                    }
                                }
                            }
                            break;
                        } else if arg.len() < 128 {
                            arg.push(c);
                        }
                    }
                }
                Some(']') => {
                    let mut prev = false;
                    for c in chars.by_ref() {
                        if c == '\u{7}' || (prev && c == '\\') {
                            break;
                        }
                        prev = c == '\u{1b}';
                    }
                }
                _ => {}
            }
        } else if !c.is_control() || c == '\t' {
            text.push(c);
        }
    }
    if !text.is_empty() {
        spans.push(AnsiSpan {
            text,
            foreground: fg,
            bold,
        });
    }
    spans
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_are_shell_safe() {
        assert!(valid_package_name("dev:api"));
        for s in ["-x", "a&b", "x %PATH%", "a\"b", "a|b", ""] {
            assert!(!valid_package_name(s));
        }
    }
    #[test]
    fn ring_is_bounded_and_handles_split_unicode() {
        let mut r = LogRing::default();
        for _ in 0..2100 {
            r.append(b"line\n");
        }
        r.append(&[0xc3]);
        r.append(&[0xa9, b'\n']);
        assert_eq!(r.text().lines().count(), 2000);
        assert!(r.text().ends_with("é\n"));
        for _ in 0..100 {
            r.append(&vec![b'x'; 65536]);
        }
        r.finish();
        assert!(r.text().len() <= LogRing::MAX_BYTES);
    }
    #[test]
    fn ansi_keeps_colors_and_discards_osc() {
        let x = ansi_spans("a\x1b[31mred\x1b[0mz\x1b]8;;https://example.com\x07link");
        assert_eq!(x[1].foreground, Some(1));
        assert_eq!(
            x.iter().map(|s| s.text.as_str()).collect::<String>(),
            "aredzlink"
        );
    }
}
