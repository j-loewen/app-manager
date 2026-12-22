//! GitHub releases: finding the latest release of a repo and the asset to
//! install from it. Responses are cached with ETags, which GitHub does not
//! count against the rate limit.

use am_core::{GithubBinding, InstallMethod};
use anyhow::Context;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Mutex, RwLock};

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

impl Release {
    pub fn version(&self) -> String {
        tag_to_version(&self.tag_name)
    }
}

/// `v0.6.0` → `0.6.0`, `magpie-v1.2` → `1.2`, `release-2024.10` → `2024.10`.
pub fn tag_to_version(tag: &str) -> String {
    let tag = tag.trim();
    match tag.find(|c: char| c.is_ascii_digit()) {
        Some(i) => tag[i..].to_string(),
        None => tag.to_string(),
    }
}

pub struct GithubClient {
    http: reqwest::Client,
    token: RwLock<String>,
    cache: Mutex<HashMap<String, (String, Vec<Release>)>>,
}

impl GithubClient {
    pub fn new(token: &str) -> anyhow::Result<Self> {
        crate::install_crypto_provider();
        let http = reqwest::Client::builder()
            .user_agent(concat!("app-manager/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(std::time::Duration::from_secs(20))
            .build()?;
        Ok(GithubClient { http, token: RwLock::new(token.trim().to_string()), cache: Mutex::new(HashMap::new()) })
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// The token set in Settings (empty: none).
    pub fn token(&self) -> String {
        self.token.read().expect("token lock").clone()
    }

    pub fn set_token(&self, token: &str) {
        *self.token.write().expect("token lock") = token.trim().to_string();
    }

    /// The newest releases of a repo, newest first.
    pub async fn releases(&self, owner: &str, repo: &str) -> anyhow::Result<Vec<Release>> {
        let url = format!("https://api.github.com/repos/{owner}/{repo}/releases?per_page=15");
        let mut req = self
            .http
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        let token = self.token.read().expect("token lock").clone();
        if !token.is_empty() {
            req = req.bearer_auth(token);
        }
        let cached = self.cache.lock().expect("cache lock").get(&url).cloned();
        if let Some((etag, _)) = &cached {
            req = req.header("If-None-Match", etag);
        }
        let resp = req.send().await.with_context(|| format!("could not reach GitHub for {owner}/{repo}"))?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_MODIFIED
            && let Some((_, releases)) = cached
        {
            return Ok(releases);
        }
        if status == reqwest::StatusCode::NOT_FOUND {
            anyhow::bail!("GitHub repo {owner}/{repo} not found (or it is private and no token is set)");
        }
        if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let remaining = resp.headers().get("x-ratelimit-remaining").and_then(|v| v.to_str().ok()).unwrap_or("");
            if remaining == "0" || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                anyhow::bail!("GitHub API rate limit reached. Add a GitHub token in Settings to raise the limit.");
            }
        }
        anyhow::ensure!(status.is_success(), "GitHub answered {status} for {owner}/{repo}");
        let etag = resp.headers().get("etag").and_then(|v| v.to_str().ok()).map(str::to_string);
        let releases: Vec<Release> = resp.json().await.context("unexpected answer from GitHub")?;
        if let Some(etag) = etag {
            self.cache.lock().expect("cache lock").insert(url, (etag, releases.clone()));
        }
        Ok(releases)
    }

    /// The release an app bound to `binding` should be on.
    pub async fn latest(&self, binding: &GithubBinding) -> anyhow::Result<Option<Release>> {
        let (owner, repo) = binding.owner_repo().with_context(|| format!("'{}' is not an owner/repo", binding.repo))?;
        let releases = self.releases(owner, repo).await?;
        Ok(pick_release(&releases, binding.include_prereleases).cloned())
    }

    /// Downloads a small text asset (checksum files).
    pub async fn text(&self, url: &str) -> anyhow::Result<String> {
        let resp = self.http.get(url).send().await?.error_for_status()?;
        Ok(resp.text().await?)
    }
}

pub fn pick_release(releases: &[Release], include_prereleases: bool) -> Option<&Release> {
    releases.iter().find(|r| !r.draft && (include_prereleases || !r.prerelease))
}

fn extensions(method: &InstallMethod) -> &'static [&'static str] {
    match method {
        InstallMethod::Exe { .. } | InstallMethod::Portable { .. } => &[".exe"],
        InstallMethod::Msi { .. } => &[".msi"],
        InstallMethod::Msix => &[".msixbundle", ".msix", ".appxbundle", ".appx"],
        InstallMethod::Zip { .. } => &[".zip"],
    }
}

pub(crate) fn is_checksum_file(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with(".sha256")
        || n.ends_with(".sha256sum")
        || n.ends_with(".sig")
        || n.ends_with(".asc")
        || n.contains("sha256sums")
        || n.contains("checksums")
}

pub type Matcher = Box<dyn Fn(&str) -> bool + Send + Sync>;

/// Compiles an asset pattern: `re:<regex>` or a case-insensitive glob.
pub fn pattern_matcher(pattern: &str) -> anyhow::Result<Matcher> {
    let pattern = pattern.trim();
    if let Some(re) = pattern.strip_prefix("re:") {
        let re = regex::RegexBuilder::new(re).case_insensitive(true).build()?;
        return Ok(Box::new(move |s| re.is_match(s)));
    }
    let glob =
        globset::GlobBuilder::new(pattern).case_insensitive(true).literal_separator(false).build()?.compile_matcher();
    Ok(Box::new(move |s| glob.is_match(s)))
}

/// Score for picking an asset without a pattern: prefer this machine's
/// architecture and installers over other files.
pub(crate) fn auto_score(name: &str) -> i32 {
    let n = name.to_ascii_lowercase();
    let mut score = 0;
    let arm = ["arm64", "aarch64"].iter().any(|a| n.contains(a));
    let x86_only = ["x86", "win32", "i686", "ia32"].iter().any(|a| n.contains(a))
        && !n.contains("x86_64")
        && !n.contains("x86-64");
    let x64 = ["x64", "x86_64", "x86-64", "amd64", "win64"].iter().any(|a| n.contains(a));
    if cfg!(target_arch = "aarch64") {
        score += if arm {
            30
        } else if x64 {
            10
        } else {
            0
        };
    } else {
        score += if arm {
            -50
        } else if x64 {
            20
        } else if x86_only {
            -10
        } else {
            0
        };
    }
    if ["setup", "installer", "install"].iter().any(|w| n.contains(w)) {
        score += 10;
    }
    if ["windows", "win"].iter().any(|w| n.contains(w)) {
        score += 5;
    }
    if ["linux", "macos", "darwin", "mac", "apple"].iter().any(|w| n.contains(w)) {
        score -= 40;
    }
    if n.contains("portable") {
        score -= 5;
    }
    if n.contains("debug") || n.contains("symbols") || n.contains("pdb") {
        score -= 30;
    }
    score
}

/// The asset to install from a release.
pub fn pick_asset<'a>(release: &'a Release, binding: &GithubBinding) -> anyhow::Result<Option<&'a Asset>> {
    let candidates = release.assets.iter().filter(|a| !is_checksum_file(&a.name));
    if !binding.asset_pattern.trim().is_empty() {
        let matcher = pattern_matcher(&binding.asset_pattern)?;
        return Ok(candidates.filter(|a| matcher(&a.name)).max_by_key(|a| auto_score(&a.name)));
    }
    let exts = extensions(&binding.method);
    Ok(candidates
        .filter(|a| exts.iter().any(|e| a.name.to_ascii_lowercase().ends_with(e)))
        .max_by_key(|a| auto_score(&a.name)))
}

/// A checksum file in the release that covers `asset`, if any.
pub fn checksum_asset<'a>(release: &'a Release, asset: &Asset) -> Option<&'a Asset> {
    let own = [format!("{}.sha256", asset.name), format!("{}.sha256sum", asset.name)];
    release.assets.iter().find(|a| own.iter().any(|o| a.name.eq_ignore_ascii_case(o))).or_else(|| {
        release.assets.iter().find(|a| {
            let n = a.name.to_ascii_lowercase();
            n.contains("sha256sums")
                || n == "checksums.txt"
                || n.ends_with("_checksums.txt")
                || n.ends_with("-checksums.txt")
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str) -> Asset {
        Asset { name: name.into(), browser_download_url: format!("https://example.invalid/{name}"), size: 1 }
    }

    fn release(tag: &str, pre: bool, assets: &[&str]) -> Release {
        Release {
            tag_name: tag.into(),
            name: None,
            prerelease: pre,
            draft: false,
            html_url: String::new(),
            published_at: None,
            assets: assets.iter().map(|a| asset(a)).collect(),
        }
    }

    #[test]
    fn tags() {
        assert_eq!(tag_to_version("v0.6.0"), "0.6.0");
        assert_eq!(tag_to_version("magpie-v1.2"), "1.2");
        assert_eq!(tag_to_version("nightly"), "nightly");
    }

    #[test]
    fn magpie_release_assets() {
        let r = release("v0.6.0", false, &["magpie-0.6.0-setup.exe", "magpie-0.6.0.apk", "SHA256SUMS"]);
        let b = GithubBinding {
            repo: "j-loewen/magpie".into(),
            asset_pattern: "magpie-*-setup.exe".into(),
            ..Default::default()
        };
        let a = pick_asset(&r, &b).unwrap().unwrap();
        assert_eq!(a.name, "magpie-0.6.0-setup.exe");
        assert_eq!(checksum_asset(&r, a).unwrap().name, "SHA256SUMS");

        // Without a pattern the method's extension decides.
        let auto = GithubBinding { repo: "j-loewen/magpie".into(), ..Default::default() };
        assert_eq!(pick_asset(&r, &auto).unwrap().unwrap().name, "magpie-0.6.0-setup.exe");
    }

    #[test]
    fn auto_pick_prefers_x64_windows() {
        let r = release(
            "1.0",
            false,
            &[
                "tool-1.0-arm64.zip",
                "tool-1.0-x64.zip",
                "tool-1.0-linux-x64.zip",
                "tool-1.0-x86.zip",
                "tool-1.0-x64.zip.sha256",
            ],
        );
        let b = GithubBinding {
            repo: "a/tool".into(),
            method: InstallMethod::Zip { target_dir: String::new(), keep: vec![] },
            ..Default::default()
        };
        let a = pick_asset(&r, &b).unwrap().unwrap();
        if cfg!(target_arch = "aarch64") {
            assert_eq!(a.name, "tool-1.0-arm64.zip");
        } else {
            assert_eq!(a.name, "tool-1.0-x64.zip");
            assert_eq!(checksum_asset(&r, a).unwrap().name, "tool-1.0-x64.zip.sha256");
        }
    }

    #[test]
    fn regex_pattern_and_no_match() {
        let r = release("1.0", false, &["App-Setup-1.0.exe", "App-1.0.msi"]);
        let b = GithubBinding {
            repo: "a/b".into(),
            asset_pattern: r"re:^app-setup-[\d.]+\.exe$".into(),
            ..Default::default()
        };
        assert_eq!(pick_asset(&r, &b).unwrap().unwrap().name, "App-Setup-1.0.exe");
        let none = GithubBinding { repo: "a/b".into(), asset_pattern: "*.dmg".into(), ..Default::default() };
        assert!(pick_asset(&r, &none).unwrap().is_none());
        let bad = GithubBinding { repo: "a/b".into(), asset_pattern: "re:(".into(), ..Default::default() };
        assert!(pick_asset(&r, &bad).is_err());
    }

    #[test]
    fn prerelease_and_draft_filtering() {
        let mut draft = release("3.0", false, &[]);
        draft.draft = true;
        let releases = vec![draft, release("2.0-beta", true, &[]), release("1.0", false, &[])];
        assert_eq!(pick_release(&releases, false).unwrap().tag_name, "1.0");
        assert_eq!(pick_release(&releases, true).unwrap().tag_name, "2.0-beta");
    }
}
