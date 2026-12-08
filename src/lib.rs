#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-dependency-pinning: apt preferences(5) pinning.
//!
//! Inspired by Debian's `apt_preferences(5)` and `apt-cache policy(1)`:
//! parses `Package:`/`Pin:`/`Pin-Priority:` stanzas from
//! /etc/apt/preferences and preferences.d, manages a SigmaOS drop-in,
//! and verifies effective policy via `apt-cache policy`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// One pin stanza from an apt preferences file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    /// Package glob: `*`, exact name, or `name*` pattern.
    pub package: String,
    /// Pin expression, e.g. `release a=noble-security`, `origin …`,
    /// `version 1.2*`, `release v=24.04`.
    pub pin: String,
    /// Pin priority (-32768..=1000000 in apt; we allow i32).
    pub priority: i32,
}

impl Pin {
    /// Does this pin's package glob match a package name?
    /// apt semantics: `*` matches all; trailing `*` is a prefix glob;
    /// otherwise exact match.
    pub fn matches(&self, pkg: &str) -> bool {
        if self.package == "*" {
            return true;
        }
        if let Some(prefix) = self.package.strip_suffix('*') {
            return pkg.starts_with(prefix);
        }
        self.package == pkg
    }

    /// Render the stanza (multi-line).
    pub fn to_stanza(&self) -> String {
        format!(
            "Package: {}\nPin: {}\nPin-Priority: {}\n",
            self.package, self.pin, self.priority
        )
    }
}

/// Parse one preferences file. Stanzas are separated by blank lines or
/// just consecutive field lines; `#` comments skipped.
pub fn parse_preferences(text: &str) -> Vec<Pin> {
    let mut pins = Vec::new();
    let mut cur: Option<Pin> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((field, value)) = line.split_once(':') else {
            continue;
        };
        let field = field.trim();
        let value = value.trim();
        match field {
            "Package" => {
                if let Some(p) = cur.take() {
                    pins.push(p);
                }
                cur = Some(Pin {
                    package: value.to_string(),
                    pin: String::new(),
                    priority: 0,
                });
            }
            "Pin" => {
                if let Some(p) = cur.as_mut() {
                    p.pin = value.to_string();
                }
            }
            "Pin-Priority" => {
                if let Some(p) = cur.as_mut() {
                    p.priority = value.parse().unwrap_or(0);
                }
            }
            _ => {}
        }
    }
    if let Some(p) = cur.take() {
        pins.push(p);
    }
    pins
}

/// Render pins to preferences text.
pub fn render_preferences(pins: &[Pin]) -> String {
    let mut out =
        String::from("# SigmaOS apt pinning drop-in\n# Managed by sigmaos-dependency-pinning.\n");
    for p in pins {
        out.push('\n');
        out.push_str(&p.to_stanza());
    }
    out
}

/// Managed drop-in path (`$SIGMAOS_PIN_CONF` or `/etc/apt/preferences.d/99-sigmaos-pin`).
pub fn default_pin_path() -> PathBuf {
    std::env::var("SIGMAOS_PIN_CONF")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/etc/apt/preferences.d/99-sigmaos-pin"))
}

/// All apt preferences files (main + preferences.d/*.pref sorted).
pub fn all_preferences_files() -> Vec<PathBuf> {
    let mut out = vec![PathBuf::from("/etc/apt/preferences")];
    let dir = PathBuf::from("/etc/apt/preferences.d");
    if let Ok(rd) = fs::read_dir(&dir) {
        let mut files: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("pref"))
            .collect();
        files.sort();
        out.extend(files);
    }
    out
}

/// Load all pins from every preferences file.
pub fn load_all_pins() -> Result<Vec<(PathBuf, Pin)>, String> {
    let mut out = Vec::new();
    for path in all_preferences_files() {
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        for pin in parse_preferences(&text) {
            out.push((path.clone(), pin));
        }
    }
    Ok(out)
}

/// Atomic write of the managed pin file.
pub fn write_pins(path: &Path, pins: &[Pin]) -> Result<(), String> {
    for p in pins {
        if p.package.trim().is_empty() {
            return Err("pin package must not be empty".into());
        }
        if p.pin.trim().is_empty() {
            return Err(format!("pin for {:?} has empty Pin field", p.package));
        }
        if !(-32768..=1000000).contains(&p.priority) {
            return Err(format!("priority {} out of apt range", p.priority));
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("pref.tmp");
    fs::write(&tmp, render_preferences(pins)).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// Load pins from the managed file only.
pub fn load_managed(path: &Path) -> Result<Vec<Pin>, String> {
    match fs::read_to_string(path) {
        Ok(t) => Ok(parse_preferences(&t)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// `apt-cache policy` binary (`$SIGMAOS_APT_CACHE` override).
pub fn apt_cache_bin() -> String {
    std::env::var("SIGMAOS_APT_CACHE").unwrap_or_else(|_| "apt-cache".into())
}

/// One version-table row from `apt-cache policy <pkg>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyVersion {
    /// Version string.
    pub version: String,
    /// Priority number.
    pub priority: i32,
    /// Repo URLs/origins listed under the version.
    pub origins: Vec<String>,
}

/// Parsed `apt-cache policy` output for a package.
#[derive(Debug, Clone, Default)]
pub struct Policy {
    /// Installed version, if any.
    pub installed: Option<String>,
    /// Candidate version apt would pick.
    pub candidate: Option<String>,
    /// Version table entries.
    pub versions: Vec<PolicyVersion>,
}

/// Parse `apt-cache policy <pkg>` output.
pub fn parse_policy(text: &str) -> Policy {
    let mut p = Policy::default();
    let mut cur: Option<PolicyVersion> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(v) = line.strip_prefix("Installed:") {
            let v = v.trim();
            p.installed = if v.is_empty() || v == "(none)" {
                None
            } else {
                Some(v.to_string())
            };
            continue;
        }
        if let Some(v) = line.strip_prefix("Candidate:") {
            let v = v.trim();
            p.candidate = if v.is_empty() || v == "(none)" {
                None
            } else {
                Some(v.to_string())
            };
            continue;
        }
        // Version rows look like ` *** 1.2.3 500` or `     1.2.3 500`
        let trimmed = line.trim_start();
        if trimmed.starts_with("Version table:") {
            continue;
        }
        // A version row: optional */spaces then version then priority int.
        let cleaned = trimmed.trim_start_matches('*').trim_start();
        let toks: Vec<&str> = cleaned.split_whitespace().collect();
        if toks.len() >= 2 {
            if let Ok(prio) = toks[1].parse::<i32>() {
                if let Some(v) = cur.take() {
                    p.versions.push(v);
                }
                cur = Some(PolicyVersion {
                    version: toks[0].to_string(),
                    priority: prio,
                    origins: Vec::new(),
                });
                continue;
            }
        }
        // Origin lines are deeper-indented repo URLs.
        if let Some(v) = cur.as_mut() {
            let indent = raw.len() - raw.trim_start().len();
            if indent >= 8 && !trimmed.is_empty() {
                // Strip the leading repo-priority number apt prints.
                let origin = trimmed
                    .split_once(char::is_whitespace)
                    .map(|(_, rest)| rest.trim().to_string())
                    .unwrap_or_else(|| trimmed.to_string());
                v.origins.push(origin);
            }
        }
    }
    if let Some(v) = cur.take() {
        p.versions.push(v);
    }
    p
}

/// Live `apt-cache policy <pkg>`.
pub fn package_policy(pkg: &str) -> Result<Policy, String> {
    let out = Command::new(apt_cache_bin())
        .args(["policy", pkg])
        .output()
        .map_err(|e| format!("cannot run apt-cache: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "apt-cache policy {pkg}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(parse_policy(&String::from_utf8_lossy(&out.stdout)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_stanzas() {
        let text = "# comment\n\
                    Package: snapd\n\
                    Pin: release a=*\n\
                    Pin-Priority: -10\n\
                    \n\
                    Package: *\nPin: release a=noble-security\nPin-Priority: 500\n";
        let pins = parse_preferences(text);
        assert_eq!(pins.len(), 2);
        assert_eq!(pins[0].package, "snapd");
        assert_eq!(pins[0].priority, -10);
        assert_eq!(pins[1].pin, "release a=noble-security");
    }

    #[test]
    fn pin_matching() {
        let p = Pin {
            package: "libfoo*".into(),
            pin: "x".into(),
            priority: 1,
        };
        assert!(p.matches("libfoo1"));
        assert!(p.matches("libfoo"));
        assert!(!p.matches("other"));
        let all = Pin {
            package: "*".into(),
            pin: "x".into(),
            priority: 1,
        };
        assert!(all.matches("anything"));
    }

    #[test]
    fn parse_policy_output() {
        let text = "bash:\n  Installed: 5.2.21-2ubuntu4\n  Candidate: 5.2.21-2ubuntu4\n  Version table:\n *** 5.2.21-2ubuntu4 500\n        500 http://ftp.example/ubuntu noble/main amd64 Packages\n        100 /var/lib/dpkg/status\n     5.1-1 400\n        400 http://old.example/ubuntu noble/main amd64 Packages\n";
        let p = parse_policy(text);
        assert_eq!(p.installed.as_deref(), Some("5.2.21-2ubuntu4"));
        assert_eq!(p.candidate.as_deref(), Some("5.2.21-2ubuntu4"));
        assert_eq!(p.versions.len(), 2);
        assert_eq!(p.versions[0].priority, 500);
        assert_eq!(p.versions[0].origins.len(), 2);
        assert_eq!(p.versions[1].priority, 400);
    }

    #[test]
    fn write_and_load_managed() {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "spin-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let path = dir.join("99-test-pin");
        write_pins(
            &path,
            &[Pin {
                package: "testpkg".into(),
                pin: "release a=stable".into(),
                priority: 700,
            }],
        )
        .unwrap();
        let pins = load_managed(&path).unwrap();
        assert_eq!(pins.len(), 1);
        assert_eq!(pins[0].priority, 700);
        let _ = fs::remove_dir_all(&dir);
    }
}
