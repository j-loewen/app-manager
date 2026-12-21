//! Globally installed npm packages (`npm install -g`): listed with
//! `npm ls -g --json`, updates from `npm outdated -g --json`.

use crate::process;
use am_core::source::{PackageSource, ProgressFn, report};
use am_core::{Package, SourceKind};
use async_trait::async_trait;
use std::collections::HashMap;
use std::time::Duration;

const QUERY_TIMEOUT: Duration = Duration::from_secs(180);
const CHANGE_TIMEOUT: Duration = Duration::from_secs(60 * 20);

#[derive(Clone, Debug, Default)]
pub struct Npm;

/// `npm` is a batch file on Windows.
fn program() -> &'static str {
    if cfg!(windows) { "npm.cmd" } else { "npm" }
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text.trim()).unwrap_or_default()
}

/// Name and version of each top-level package in `npm ls -g --json`.
pub fn parse_ls(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = json(text)["dependencies"]
        .as_object()
        .map(|deps| {
            deps.iter().filter_map(|(name, info)| Some((name.clone(), info["version"].as_str()?.to_string()))).collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

/// Latest version by package from `npm outdated -g --json`.
pub fn parse_outdated(text: &str) -> HashMap<String, String> {
    json(text)
        .as_object()
        .map(|o| {
            o.iter().filter_map(|(name, info)| Some((name.clone(), info["latest"].as_str()?.to_string()))).collect()
        })
        .unwrap_or_default()
}

impl Npm {
    /// Runs npm and returns stdout. `ok_codes`: `outdated` exits with 1 when
    /// something is outdated, `ls` when the tree has (harmless) problems.
    async fn query(&self, args: &[&str], ok_codes: &[i32]) -> anyhow::Result<String> {
        let out = process::run(program(), args, QUERY_TIMEOUT).await?;
        anyhow::ensure!(
            out.code.is_some_and(|c| ok_codes.contains(&c)) && !out.stdout.trim().is_empty(),
            "npm {} failed: {}",
            args[0],
            out.tail(2)
        );
        Ok(out.stdout)
    }

    async fn change(&self, args: &[&str], progress: &ProgressFn) -> anyhow::Result<()> {
        let progress = progress.clone();
        let out = process::run_streaming_all(program(), args, CHANGE_TIMEOUT, move |line| {
            if line.len() > 3 && !line.starts_with("npm notice") {
                report(&progress, line.to_string(), None);
            }
        })
        .await?;
        if !out.success() && (out.stderr.contains("EPERM") || out.stderr.contains("EACCES")) {
            anyhow::bail!("npm has no permission to change its global folder: {}", out.tail(1));
        }
        anyhow::ensure!(out.success(), "npm {} failed: {}", args[0], out.tail(2));
        Ok(())
    }
}

#[async_trait]
impl PackageSource for Npm {
    fn kind(&self) -> SourceKind {
        SourceKind::Npm
    }

    async fn is_available(&self) -> bool {
        process::run(program(), &["--version"], QUERY_TIMEOUT).await.is_ok_and(|o| o.success())
    }

    async fn list_installed(&self) -> anyhow::Result<Vec<Package>> {
        let installed = parse_ls(&self.query(&["ls", "-g", "--depth=0", "--json"], &[0, 1]).await?);
        // `outdated` asks the registry; without it the list still shows.
        let latest = match self.query(&["outdated", "-g", "--json"], &[0, 1]).await {
            Ok(text) => parse_outdated(&text),
            Err(e) => {
                tracing::warn!("{e:#}");
                HashMap::new()
            }
        };
        Ok(installed
            .into_iter()
            .map(|(name, version)| Package {
                fingerprint: format!("npm:{}", name.to_lowercase()),
                available_version: latest.get(&name).filter(|l| am_core::version::is_newer(l, &version)).cloned(),
                name: name.clone(),
                publisher: "npm".into(),
                installed_version: version,
                source: SourceKind::Npm,
                source_id: name,
                ..Default::default()
            })
            .collect())
    }

    async fn latest_version(&self, id: &str) -> anyhow::Result<Option<String>> {
        let text = self.query(&["view", id, "version"], &[0]).await?;
        Ok(text.lines().map(str::trim).find(|l| !l.is_empty()).map(String::from))
    }

    async fn update(&self, id: &str, progress: ProgressFn) -> anyhow::Result<()> {
        self.change(&["install", "-g", &format!("{id}@latest")], &progress).await
    }

    async fn uninstall(&self, id: &str, progress: ProgressFn) -> anyhow::Result<()> {
        self.change(&["uninstall", "-g", id], &progress).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ls() {
        let text = r#"{"name":"npm","dependencies":{
            "typescript":{"version":"7.1.2","overridden":false},
            "@expo/ngrok":{"version":"4.1.0"},
            "broken":{"missing":true}}}"#;
        assert_eq!(
            parse_ls(text),
            [("@expo/ngrok".to_string(), "4.1.0".to_string()), ("typescript".to_string(), "7.1.2".to_string())]
        );
        assert!(parse_ls("{}").is_empty());
        assert!(parse_ls("not json").is_empty());
    }

    #[test]
    fn outdated() {
        let text = r#"{"turbo":{"current":"2.11.17","wanted":"2.11.17","latest":"2.12.0","location":"C:\\npm\\node_modules\\turbo"}}"#;
        let map = parse_outdated(text);
        assert_eq!(map.get("turbo").map(String::as_str), Some("2.12.0"));
        assert!(parse_outdated("{}").is_empty());
    }
}
