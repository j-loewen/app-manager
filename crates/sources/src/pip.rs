//! Python packages of the default interpreter, through `python -m pip`.
//! Only top-level packages are listed (`--not-required`): the ones somebody
//! installed, not their dependencies. On Windows the `py` launcher picks the
//! interpreter, which also avoids the Microsoft Store `python.exe` stub.

use crate::process;
use am_core::source::{PackageSource, ProgressFn, report};
use am_core::{Package, SourceKind};
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

const QUERY_TIMEOUT: Duration = Duration::from_secs(300);
const CHANGE_TIMEOUT: Duration = Duration::from_secs(60 * 20);

#[derive(Debug, Default)]
pub struct Pip {
    python: OnceLock<Option<String>>,
}

/// PEP 503 name: lowercase, runs of `-`, `_` and `.` become `-`.
pub fn normalize(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '-' | '_' | '.') {
            if !out.ends_with('-') {
                out.push('-');
            }
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out
}

/// `pip list --format json`: `[{"name", "version", "latest_version"?}]`.
pub fn parse_list(text: &str) -> Vec<(String, String, Option<String>)> {
    let json: serde_json::Value = serde_json::from_str(text.trim()).unwrap_or_default();
    json.as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|p| {
                    Some((
                        p["name"].as_str()?.to_string(),
                        p["version"].as_str()?.to_string(),
                        p["latest_version"].as_str().map(String::from),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `pip index versions <name>` starts with `name (1.2.3)`.
pub fn parse_index_versions(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let start = line.find('(')? + 1;
    let end = line[start..].find(')')? + start;
    Some(line[start..end].trim().to_string()).filter(|v| !v.is_empty())
}

impl Pip {
    /// The interpreter to run pip with, once found.
    async fn python(&self) -> Option<String> {
        if let Some(found) = self.python.get() {
            return found.clone();
        }
        let candidates: &[&str] = if cfg!(windows) { &["py", "python"] } else { &["python3", "python"] };
        let mut found = None;
        for candidate in candidates {
            let ok =
                process::run(candidate, &["-m", "pip", "--version"], QUERY_TIMEOUT).await.is_ok_and(|o| o.success());
            if ok {
                found = Some(candidate.to_string());
                break;
            }
        }
        self.python.get_or_init(|| found).clone()
    }

    async fn pip(&self, args: &[&str]) -> anyhow::Result<process::CmdOutput> {
        let python = self.python().await.ok_or_else(|| anyhow::anyhow!("pip was not found"))?;
        let mut all = vec!["-m", "pip"];
        all.extend_from_slice(args);
        all.push("--disable-pip-version-check");
        process::run(&python, &all, QUERY_TIMEOUT).await
    }

    async fn change(&self, args: &[&str], progress: &ProgressFn) -> anyhow::Result<()> {
        let python = self.python().await.ok_or_else(|| anyhow::anyhow!("pip was not found"))?;
        let mut all = vec!["-m", "pip"];
        all.extend_from_slice(args);
        all.extend(["--disable-pip-version-check", "--no-input"]);
        let progress = progress.clone();
        let out = process::run_streaming_all(&python, &all, CHANGE_TIMEOUT, move |line| {
            if line.len() > 3 {
                report(&progress, line.to_string(), None);
            }
        })
        .await?;
        anyhow::ensure!(out.success(), "pip {} failed: {}", args[0], out.tail(2));
        Ok(())
    }
}

#[async_trait]
impl PackageSource for Pip {
    fn kind(&self) -> SourceKind {
        SourceKind::Pip
    }

    async fn is_available(&self) -> bool {
        self.python().await.is_some()
    }

    async fn list_installed(&self) -> anyhow::Result<Vec<Package>> {
        let out = self.pip(&["list", "--not-required", "--format", "json"]).await?;
        anyhow::ensure!(out.success(), "pip list failed: {}", out.tail(2));
        let installed = parse_list(&out.stdout);
        // `--outdated` asks PyPI; without it the list still shows.
        let latest: HashMap<String, String> =
            match self.pip(&["list", "--outdated", "--not-required", "--format", "json"]).await {
                Ok(o) if o.success() => parse_list(&o.stdout)
                    .into_iter()
                    .filter_map(|(name, _, latest)| Some((normalize(&name), latest?)))
                    .collect(),
                Ok(o) => {
                    tracing::warn!("pip list --outdated failed: {}", o.tail(2));
                    HashMap::new()
                }
                Err(e) => {
                    tracing::warn!("pip list --outdated: {e:#}");
                    HashMap::new()
                }
            };
        Ok(installed
            .into_iter()
            .map(|(name, version, _)| {
                let key = normalize(&name);
                Package {
                    fingerprint: format!("pip:{key}"),
                    available_version: latest.get(&key).filter(|l| am_core::version::is_newer(l, &version)).cloned(),
                    name: name.clone(),
                    publisher: "PyPI".into(),
                    installed_version: version,
                    source: SourceKind::Pip,
                    source_id: name,
                    ..Default::default()
                }
            })
            .collect())
    }

    async fn latest_version(&self, id: &str) -> anyhow::Result<Option<String>> {
        let out = self.pip(&["index", "versions", id]).await?;
        Ok(if out.success() { parse_index_versions(&out.stdout) } else { None })
    }

    async fn update(&self, id: &str, progress: ProgressFn) -> anyhow::Result<()> {
        self.change(&["install", "--upgrade", id], &progress).await
    }

    async fn uninstall(&self, id: &str, progress: ProgressFn) -> anyhow::Result<()> {
        self.change(&["uninstall", "-y", id], &progress).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(normalize("Django"), "django");
        assert_eq!(normalize("ruamel.yaml"), "ruamel-yaml");
        assert_eq!(normalize("typing__extensions"), "typing-extensions");
    }

    #[test]
    fn lists() {
        let installed = r#"[{"name": "pip", "version": "26.3"}, {"name": "black", "version": "25.1.0"}]"#;
        assert_eq!(
            parse_list(installed),
            [("pip".into(), "26.3".into(), None), ("black".into(), "25.1.0".into(), None)]
        );
        let outdated =
            r#"[{"name": "pip", "version": "26.3", "latest_version": "26.3.1", "latest_filetype": "wheel"}]"#;
        assert_eq!(parse_list(outdated)[0].2.as_deref(), Some("26.3.1"));
        assert!(parse_list("").is_empty());
    }

    #[test]
    fn index_versions() {
        let text = "pip (26.3.1)\nAvailable versions: 26.3.1, 26.3, 26.2\n  INSTALLED: 26.3\n  LATEST:    26.3.1\n";
        assert_eq!(parse_index_versions(text).as_deref(), Some("26.3.1"));
        assert_eq!(parse_index_versions("ERROR: No matching distribution found"), None);
    }
}
