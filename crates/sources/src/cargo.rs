//! Binaries installed with `cargo install`. Cargo records them in
//! `$CARGO_HOME/.crates2.json`; the latest versions come from the crates.io
//! sparse index (one small file per crate, served by a CDN). Updating runs
//! `cargo install` again with the features the crate was installed with.

use crate::process;
use am_core::source::{PackageSource, ProgressFn, report};
use am_core::{Package, SourceKind};
use async_trait::async_trait;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

const INDEX: &str = "https://index.crates.io";
const QUERY_TIMEOUT: Duration = Duration::from_secs(60);
/// Building from source can take a while.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Default)]
pub struct Cargo {
    home: Option<PathBuf>,
    http: OnceLock<reqwest::Client>,
}

/// Where a crate was installed from.
#[derive(Clone, Debug, PartialEq)]
pub enum Origin {
    CratesIo,
    /// Another registry, a git repository or a local path: no updates.
    Other(String),
}

/// One entry of `.crates2.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct Install {
    pub name: String,
    pub version: String,
    pub origin: Origin,
    pub bins: Vec<String>,
    pub features: Vec<String>,
    pub all_features: bool,
    pub no_default_features: bool,
}

/// `$CARGO_HOME`, or `~/.cargo`.
fn default_home() -> Option<PathBuf> {
    std::env::var_os("CARGO_HOME").map(PathBuf::from).or_else(|| {
        std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(|h| PathBuf::from(h).join(".cargo"))
    })
}

/// Parses `.crates2.json`. Keys look like
/// `ripgrep 14.1.1 (registry+https://github.com/rust-lang/crates.io-index)`.
pub fn parse_crates2(text: &str) -> Vec<Install> {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(text) else { return Vec::new() };
    let Some(installs) = json["installs"].as_object() else { return Vec::new() };
    let strings = |v: &serde_json::Value| -> Vec<String> {
        v.as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default()
    };
    let mut out: Vec<Install> = installs
        .iter()
        .filter_map(|(key, info)| {
            let mut parts = key.splitn(3, ' ');
            let (name, version, source) = (parts.next()?, parts.next()?, parts.next()?);
            let source = source.trim_start_matches('(').trim_end_matches(')');
            let origin =
                if source.contains("github.com/rust-lang/crates.io-index") || source.contains("index.crates.io") {
                    Origin::CratesIo
                } else {
                    Origin::Other(source.to_string())
                };
            Some(Install {
                name: name.to_string(),
                version: version.to_string(),
                origin,
                bins: strings(&info["bins"]),
                features: strings(&info["features"]),
                all_features: info["all_features"].as_bool().unwrap_or(false),
                no_default_features: info["no_default_features"].as_bool().unwrap_or(false),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// The sparse index path of a crate: `1/a`, `2/ab`, `3/a/abc`, `ri/pg/ripgrep`.
pub fn index_path(name: &str) -> String {
    let name = name.to_lowercase();
    match name.len() {
        1 => format!("1/{name}"),
        2 => format!("2/{name}"),
        3 => format!("3/{}/{name}", &name[..1]),
        _ => format!("{}/{}/{name}", &name[..2], &name[2..4]),
    }
}

/// The newest version in a sparse index file (one JSON object per line),
/// skipping yanked versions and prereleases.
pub fn latest_from_index(text: &str) -> Option<String> {
    text.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| !v["yanked"].as_bool().unwrap_or(false))
        .filter_map(|v| v["vers"].as_str().map(String::from))
        .filter(|v| !v.contains('-'))
        .reduce(|best, v| if am_core::version::is_newer(&v, &best) { v } else { best })
}

/// `cargo install` arguments that reinstall a crate with the same features.
pub fn install_args(install: &Install) -> Vec<String> {
    let mut args = vec!["install".to_string(), install.name.clone()];
    if !install.features.is_empty() {
        args.extend(["--features".to_string(), install.features.join(",")]);
    }
    if install.all_features {
        args.push("--all-features".into());
    }
    if install.no_default_features {
        args.push("--no-default-features".into());
    }
    args.extend(["--color".to_string(), "never".to_string()]);
    args
}

impl Cargo {
    pub fn new(home: Option<PathBuf>) -> Cargo {
        Cargo { home, http: OnceLock::new() }
    }

    pub fn detect() -> Cargo {
        Cargo::new(default_home())
    }

    fn http(&self) -> &reqwest::Client {
        self.http.get_or_init(|| {
            crate::install_crypto_provider();
            reqwest::Client::builder()
                .user_agent(concat!(
                    "app-manager/",
                    env!("CARGO_PKG_VERSION"),
                    " (+https://github.com/j-loewen/app-manager)"
                ))
                .timeout(QUERY_TIMEOUT)
                .build()
                .unwrap_or_default()
        })
    }

    fn cargo_exe(&self) -> String {
        let exe = self.home.as_ref().map(|h| h.join("bin").join(if cfg!(windows) { "cargo.exe" } else { "cargo" }));
        match exe {
            Some(e) if e.is_file() => e.display().to_string(),
            _ => "cargo".into(),
        }
    }

    fn installs(&self) -> Vec<Install> {
        self.home
            .as_ref()
            .and_then(|h| std::fs::read_to_string(h.join(".crates2.json")).ok())
            .map(|t| parse_crates2(&t))
            .unwrap_or_default()
    }

    async fn latest(&self, name: &str) -> anyhow::Result<Option<String>> {
        let url = format!("{INDEX}/{}", index_path(name));
        let response = self.http().get(&url).send().await?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let text = response.error_for_status()?.text().await?;
        Ok(latest_from_index(&text))
    }

    async fn cargo(&self, args: &[String], progress: &ProgressFn) -> anyhow::Result<()> {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let progress = progress.clone();
        let out = process::run_streaming_all(&self.cargo_exe(), &args, INSTALL_TIMEOUT, move |line| {
            if line.len() > 3 {
                report(&progress, line.to_string(), None);
            }
        })
        .await?;
        anyhow::ensure!(out.success(), "cargo {} failed: {}", args[0], out.tail(2));
        Ok(())
    }
}

#[async_trait]
impl PackageSource for Cargo {
    fn kind(&self) -> SourceKind {
        SourceKind::Cargo
    }

    async fn is_available(&self) -> bool {
        process::run(&self.cargo_exe(), &["--version"], QUERY_TIMEOUT).await.is_ok_and(|o| o.success())
    }

    async fn list_installed(&self) -> anyhow::Result<Vec<Package>> {
        let installs = self.installs();
        let lookups = installs.iter().map(|i| async move {
            match i.origin {
                Origin::CratesIo => self.latest(&i.name).await.unwrap_or_else(|e| {
                    tracing::warn!("crates.io lookup for {}: {e:#}", i.name);
                    None
                }),
                Origin::Other(_) => None,
            }
        });
        let latest = futures_join(lookups.collect()).await;
        Ok(installs
            .into_iter()
            .zip(latest)
            .map(|(i, latest)| Package {
                fingerprint: format!("cargo:{}", i.name.to_lowercase()),
                name: i.name.clone(),
                publisher: match &i.origin {
                    Origin::CratesIo => "crates.io".into(),
                    Origin::Other(source) => source.split('+').next().unwrap_or_default().to_string(),
                },
                available_version: latest.filter(|l| am_core::version::is_newer(l, &i.version)),
                installed_version: i.version,
                source: SourceKind::Cargo,
                source_id: i.name,
                ..Default::default()
            })
            .collect())
    }

    async fn latest_version(&self, id: &str) -> anyhow::Result<Option<String>> {
        self.latest(id).await
    }

    async fn update(&self, id: &str, progress: ProgressFn) -> anyhow::Result<()> {
        let install =
            self.installs().into_iter().find(|i| i.name.eq_ignore_ascii_case(id)).unwrap_or_else(|| Install {
                name: id.to_string(),
                version: String::new(),
                origin: Origin::CratesIo,
                bins: Vec::new(),
                features: Vec::new(),
                all_features: false,
                no_default_features: false,
            });
        report(&progress, format!("Building {}…", install.name), None);
        self.cargo(&install_args(&install), &progress).await
    }

    async fn uninstall(&self, id: &str, progress: ProgressFn) -> anyhow::Result<()> {
        self.cargo(&["uninstall".to_string(), id.to_string()], &progress).await
    }
}

/// Runs the futures concurrently, a few at a time, keeping their order.
async fn futures_join<F: std::future::Future>(futures: Vec<F>) -> Vec<F::Output> {
    let mut out = Vec::with_capacity(futures.len());
    let mut iter = futures.into_iter();
    loop {
        let batch: Vec<F> = iter.by_ref().take(8).collect();
        if batch.is_empty() {
            return out;
        }
        out.extend(crate::engine::join_all(batch).await);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CRATES2: &str = r#"{"installs":{
        "ripgrep 14.1.1 (registry+https://github.com/rust-lang/crates.io-index)":{"version_req":null,"bins":["rg.exe"],"features":[],"all_features":false,"no_default_features":false,"profile":"release","target":"x86_64-pc-windows-msvc","rustc":"rustc 1.100.1"},
        "cargo-edit 0.13.0 (sparse+https://index.crates.io/)":{"bins":["cargo-add.exe","cargo-rm.exe"],"features":["vendored-openssl"],"all_features":false,"no_default_features":true},
        "mytool 0.1.0 (git+https://github.com/someone/mytool#4f2a9c1)":{"bins":["mytool.exe"],"features":[],"all_features":true,"no_default_features":false}
    }}"#;

    #[test]
    fn parses_installs() {
        let installs = parse_crates2(CRATES2);
        let names: Vec<&str> = installs.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["cargo-edit", "mytool", "ripgrep"]);
        assert_eq!(installs[0].origin, Origin::CratesIo, "sparse crates.io");
        assert_eq!(installs[0].features, ["vendored-openssl"]);
        assert!(installs[0].no_default_features);
        assert!(matches!(&installs[1].origin, Origin::Other(s) if s.starts_with("git+https://github.com/someone")));
        assert_eq!(installs[2].version, "14.1.1");
        assert_eq!(installs[2].bins, ["rg.exe"]);
        assert!(parse_crates2("").is_empty(), "an empty file (no installs yet)");
    }

    #[test]
    fn index_paths() {
        assert_eq!(index_path("a"), "1/a");
        assert_eq!(index_path("ab"), "2/ab");
        assert_eq!(index_path("abc"), "3/a/abc");
        assert_eq!(index_path("RipGrep"), "ri/pg/ripgrep");
    }

    #[test]
    fn latest_skips_yanked_and_prereleases() {
        let index = [
            r#"{"name":"x","vers":"1.2.0","yanked":false}"#,
            r#"{"name":"x","vers":"1.10.0","yanked":false}"#,
            r#"{"name":"x","vers":"2.0.0-beta.1","yanked":false}"#,
            r#"{"name":"x","vers":"1.11.0","yanked":true}"#,
        ]
        .join("\n");
        assert_eq!(latest_from_index(&index).as_deref(), Some("1.10.0"));
        assert_eq!(latest_from_index(""), None);
    }

    #[test]
    fn reinstall_keeps_features() {
        let installs = parse_crates2(CRATES2);
        assert_eq!(
            install_args(&installs[0]),
            ["install", "cargo-edit", "--features", "vendored-openssl", "--no-default-features", "--color", "never"]
        );
        assert_eq!(install_args(&installs[1])[2], "--all-features");
        assert_eq!(install_args(&installs[2]), ["install", "ripgrep", "--color", "never"]);
    }

    #[test]
    fn lists_from_cargo_home() {
        let home = std::env::temp_dir().join(format!("am-cargo-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".crates2.json"), CRATES2).unwrap();
        let installs = Cargo::new(Some(home.clone())).installs();
        assert_eq!(installs.len(), 3);
        std::fs::remove_dir_all(&home).unwrap();
        assert!(Cargo::new(None).installs().is_empty());
    }
}
