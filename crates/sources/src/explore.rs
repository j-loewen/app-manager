//! Explore: finds Windows apps on GitHub, ranked by stars.
//!
//! With a token, one GraphQL search returns the repos with their latest
//! release, so repos without a download for this PC are left out. Without a
//! token the REST search is used (10 searches a minute); the download is
//! then checked when the user installs. Results are cached for six hours.

use crate::asset_pick;
use crate::github::{Asset, GithubClient, Release};
use anyhow::Context;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// How long a search result is reused before GitHub is asked again.
pub const CACHE_HOURS: i64 = 6;
/// Apps on the general shelves need this many stars.
const MIN_STARS: u32 = 200;
/// Topic shelves are smaller, so fewer stars still make an app.
const TOPIC_STARS: u32 = 100;
/// Repos younger than this are left out: lure repos (fake "pro" or
/// "cracked" versions of paid apps, with bought stars) are new and many.
const MIN_AGE_DAYS: i64 = 90;
/// Words of lure and piracy repos, matched in name and description.
const LURE_WORDS: &[&str] = &[
    "crack",
    "keygen",
    "activator",
    "activation",
    "license key",
    "serial key",
    "full version",
    "free download",
    "pre-activated",
    "preactivated",
    "torrent",
];

/// A shelf of the Explore page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Category {
    pub label: &'static str,
    /// Added to `topic:windows`.
    pub topic: Option<&'static str>,
    /// Repos with a recent release, newest first.
    pub recent: bool,
}

const fn shelf(label: &'static str, topic: &'static str) -> Category {
    Category { label, topic: Some(topic), recent: false }
}

/// GitHub search cannot OR topics, so each shelf is one topic that enough
/// Windows apps use.
pub const CATEGORIES: &[Category] = &[
    Category { label: "Popular", topic: None, recent: false },
    Category { label: "Recently released", topic: None, recent: true },
    shelf("Productivity", "productivity"),
    shelf("Utilities", "utilities"),
    shelf("Developer tools", "developer-tools"),
    shelf("Customization", "customization"),
    shelf("Tweaks", "tweaks"),
    shelf("Privacy", "privacy"),
    shelf("Security", "security"),
    shelf("Audio", "audio"),
    shelf("Video", "video"),
    shelf("Games", "game"),
];

/// One app on the Explore page.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExploreRepo {
    /// `owner/name`
    pub repo: String,
    pub name: String,
    pub owner: String,
    pub description: String,
    pub stars: u64,
    pub language: String,
    pub avatar_url: String,
    pub url: String,
    /// The latest release's tag and date (`2026-12-06`), when known.
    pub release: String,
    pub released: String,
    /// Whether the latest release has a download for this PC; `None` when
    /// it was not checked (search without a token).
    pub windows: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExploreResult {
    pub repos: Vec<ExploreRepo>,
    /// The releases were checked: every repo has a download for this PC.
    pub checked: bool,
    /// When GitHub was asked (RFC 3339).
    pub fetched: String,
    /// Set when an older result is shown because GitHub could not answer.
    #[serde(skip)]
    pub stale: Option<String>,
}

/// The GitHub search query for a shelf or a typed search.
pub fn search_query(category: &Category, text: &str, checked: bool, today: chrono::NaiveDate) -> String {
    let text = text.trim();
    let born = today - chrono::Duration::days(MIN_AGE_DAYS);
    if !text.is_empty() {
        // With release checks the results are filtered to Windows downloads
        // anyway; without, "windows" keeps libraries and dotfiles out.
        return if checked {
            format!("{text} stars:>5 archived:false created:<{born}")
        } else {
            format!("{text} windows stars:>10 archived:false created:<{born}")
        };
    }
    let mut q = match category.topic {
        Some(topic) => format!("topic:windows topic:{topic} stars:>{TOPIC_STARS} archived:false created:<{born}"),
        None => format!("topic:windows stars:>{MIN_STARS} archived:false created:<{born}"),
    };
    if category.recent {
        let since = today - chrono::Duration::days(30);
        q.push_str(&format!(" pushed:>{since}"));
    }
    q
}

/// Whether a repo looks like a lure for pirated software.
pub fn is_lure(repo: &ExploreRepo) -> bool {
    let text = format!("{} {}", repo.repo.replace(['-', '_'], " "), repo.description).to_lowercase();
    LURE_WORDS.iter().any(|w| text.contains(w))
}

/// The sort the search asks for: stars for shelves, relevance for text.
fn rest_sort(category: &Category, text: &str) -> Option<&'static str> {
    if !text.trim().is_empty() {
        None
    } else if category.recent {
        Some("updated")
    } else {
        Some("stars")
    }
}

/// Whether a release has a download this PC can install.
pub fn fits_this_pc(assets: Vec<Asset>) -> bool {
    let release = Release {
        tag_name: String::new(),
        name: None,
        prerelease: false,
        draft: false,
        html_url: String::new(),
        published_at: None,
        assets,
    };
    !asset_pick::candidates(&release).is_empty()
}

// --- REST ---------------------------------------------------------------

#[derive(Deserialize)]
struct RestPage {
    #[serde(default)]
    items: Vec<RestRepo>,
}

#[derive(Deserialize)]
struct RestRepo {
    full_name: String,
    name: String,
    owner: RestOwner,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    stargazers_count: u64,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    html_url: String,
}

#[derive(Deserialize)]
struct RestOwner {
    login: String,
    #[serde(default)]
    avatar_url: String,
}

pub fn parse_rest(json: &str) -> anyhow::Result<Vec<ExploreRepo>> {
    let page: RestPage = serde_json::from_str(json).context("unexpected answer from GitHub search")?;
    Ok(page
        .items
        .into_iter()
        .map(|r| ExploreRepo {
            repo: r.full_name,
            name: r.name,
            owner: r.owner.login,
            description: r.description.unwrap_or_default(),
            stars: r.stargazers_count,
            language: r.language.unwrap_or_default(),
            avatar_url: r.owner.avatar_url,
            url: r.html_url,
            ..Default::default()
        })
        .collect())
}

// --- GraphQL ------------------------------------------------------------

const GRAPHQL: &str = "query($q: String!) { search(query: $q, type: REPOSITORY, first: 50) { nodes { ... on Repository { \
    nameWithOwner name owner { login avatarUrl } description stargazerCount primaryLanguage { name } url \
    latestRelease { tagName publishedAt releaseAssets(first: 50) { nodes { name size } } } } } } }";

#[derive(Deserialize)]
struct GqlAnswer {
    data: Option<GqlData>,
    #[serde(default)]
    errors: Vec<GqlError>,
}

#[derive(Deserialize)]
struct GqlError {
    message: String,
}

#[derive(Deserialize)]
struct GqlData {
    search: GqlSearch,
}

#[derive(Deserialize)]
struct GqlSearch {
    nodes: Vec<Option<GqlRepo>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlRepo {
    name_with_owner: Option<String>,
    #[serde(default)]
    name: String,
    owner: Option<GqlOwner>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    stargazer_count: u64,
    #[serde(default)]
    primary_language: Option<GqlName>,
    #[serde(default)]
    url: String,
    #[serde(default)]
    latest_release: Option<GqlRelease>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlOwner {
    login: String,
    #[serde(default)]
    avatar_url: String,
}

#[derive(Deserialize)]
struct GqlName {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlRelease {
    tag_name: String,
    #[serde(default)]
    published_at: Option<String>,
    release_assets: GqlAssets,
}

#[derive(Deserialize)]
struct GqlAssets {
    nodes: Vec<Option<GqlAsset>>,
}

#[derive(Deserialize)]
struct GqlAsset {
    name: String,
    #[serde(default)]
    size: u64,
}

/// The repos of a GraphQL search that have a download for this PC.
pub fn parse_graphql(json: &str) -> anyhow::Result<Vec<ExploreRepo>> {
    let answer: GqlAnswer = serde_json::from_str(json).context("unexpected answer from GitHub")?;
    let Some(data) = answer.data else {
        let message = answer.errors.into_iter().map(|e| e.message).collect::<Vec<_>>().join("; ");
        anyhow::bail!("GitHub search failed: {message}");
    };
    Ok(data
        .search
        .nodes
        .into_iter()
        .flatten()
        .filter_map(|r| {
            // Nodes of other types (users) come back empty.
            let repo = r.name_with_owner?;
            let owner = r.owner?;
            let release = r.latest_release?;
            let assets = release
                .release_assets
                .nodes
                .into_iter()
                .flatten()
                .map(|a| Asset { name: a.name, browser_download_url: String::new(), size: a.size })
                .collect();
            fits_this_pc(assets).then(|| ExploreRepo {
                repo,
                name: r.name,
                owner: owner.login,
                description: r.description.unwrap_or_default(),
                stars: r.stargazer_count,
                language: r.primary_language.map(|l| l.name).unwrap_or_default(),
                avatar_url: owner.avatar_url,
                url: r.url,
                release: release.tag_name,
                released: release.published_at.as_deref().and_then(|d| d.get(..10)).unwrap_or("").to_string(),
                windows: Some(true),
            })
        })
        .collect())
}

/// Keeps the repos released in the last 30 days, newest release first.
pub fn recent_first(mut repos: Vec<ExploreRepo>, today: chrono::NaiveDate) -> Vec<ExploreRepo> {
    let since = (today - chrono::Duration::days(30)).to_string();
    repos.retain(|r| r.released >= since);
    repos.sort_by(|a, b| b.released.cmp(&a.released).then(b.stars.cmp(&a.stars)));
    repos
}

/// A plain sentence for GitHub's rate limit answer.
fn limit_message(reset: Option<i64>, token: bool) -> String {
    let when = reset
        .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
        .map(|t| t.with_timezone(&chrono::Local).format("%H:%M").to_string());
    let mut text = match when {
        Some(t) => format!("GitHub's search limit is used up until {t}."),
        None => "GitHub's search limit is used up for now.".to_string(),
    };
    if !token {
        text.push_str(" A GitHub token in Settings raises it.");
    }
    text
}

/// Searches GitHub, reusing a result of the last six hours.
pub async fn search(
    client: &GithubClient,
    cache_dir: &Path,
    category: &Category,
    text: &str,
) -> anyhow::Result<ExploreResult> {
    let token = client.token();
    let checked = !token.is_empty();
    let today = chrono::Local::now().date_naive();
    let query = search_query(category, text, checked, today);
    let sort = rest_sort(category, text);
    let file = cache_file(cache_dir, &query, checked, sort);
    let cached: Option<ExploreResult> =
        tokio::fs::read_to_string(&file).await.ok().and_then(|t| serde_json::from_str(&t).ok());
    if let Some(c) = &cached
        && age_hours(&c.fetched).is_some_and(|h| h < CACHE_HOURS)
    {
        return Ok(c.clone());
    }

    match fetch(client, &query, sort, &token, category, today).await {
        Ok(repos) => {
            let result = ExploreResult { repos, checked, fetched: chrono::Utc::now().to_rfc3339(), stale: None };
            if let Some(dir) = file.parent() {
                let _ = tokio::fs::create_dir_all(dir).await;
            }
            if let Ok(json) = serde_json::to_string(&result) {
                let _ = tokio::fs::write(&file, json).await;
            }
            Ok(result)
        }
        Err(e) => match cached {
            Some(mut old) => {
                old.stale = Some(format!("{e:#} Showing the result from {}.", local_time(&old.fetched)));
                Ok(old)
            }
            None => Err(e),
        },
    }
}

async fn fetch(
    client: &GithubClient,
    query: &str,
    sort: Option<&str>,
    token: &str,
    category: &Category,
    today: chrono::NaiveDate,
) -> anyhow::Result<Vec<ExploreRepo>> {
    let request = if token.is_empty() {
        let mut params = vec![("q", query.to_string()), ("per_page", "40".to_string())];
        if let Some(sort) = sort {
            params.push(("sort", sort.to_string()));
            params.push(("order", "desc".to_string()));
        }
        let url = reqwest::Url::parse_with_params("https://api.github.com/search/repositories", &params)?;
        client.http().get(url)
    } else {
        let sorted = match sort {
            Some("stars") => format!("{query} sort:stars-desc"),
            Some("updated") => format!("{query} sort:updated-desc"),
            _ => query.to_string(),
        };
        client
            .http()
            .post("https://api.github.com/graphql")
            .bearer_auth(token)
            .json(&serde_json::json!({ "query": GRAPHQL, "variables": { "q": sorted } }))
    };
    let resp = request
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .context("could not reach GitHub — check the internet connection.")?;
    let status = resp.status();
    let headers = resp.headers().clone();
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    if status == reqwest::StatusCode::UNAUTHORIZED {
        anyhow::bail!("GitHub rejected the token — check it in Settings.");
    }
    if (status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::TOO_MANY_REQUESTS)
        && (header("x-ratelimit-remaining").as_deref() == Some("0") || header("retry-after").is_some())
    {
        let reset = header("x-ratelimit-reset").and_then(|v| v.parse().ok());
        anyhow::bail!(limit_message(reset, !token.is_empty()));
    }
    anyhow::ensure!(status.is_success(), "GitHub search answered {status}.");
    let body = resp.text().await?;
    let mut repos = if token.is_empty() { parse_rest(&body)? } else { parse_graphql(&body)? };
    repos.retain(|r| !is_lure(r));
    Ok(if category.recent && !token.is_empty() { recent_first(repos, today) } else { repos })
}

fn cache_file(dir: &Path, query: &str, checked: bool, sort: Option<&str>) -> PathBuf {
    let key = format!("{query}|{checked}|{}", sort.unwrap_or(""));
    let hash = Sha256::digest(key.as_bytes());
    let name: String = hash.iter().take(10).map(|b| format!("{b:02x}")).collect();
    dir.join("explore").join(format!("{name}.json"))
}

fn age_hours(fetched: &str) -> Option<i64> {
    let then = chrono::DateTime::parse_from_rfc3339(fetched).ok()?;
    Some((chrono::Utc::now() - then.with_timezone(&chrono::Utc)).num_hours())
}

fn local_time(fetched: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(fetched)
        .map(|t| t.with_timezone(&chrono::Local).format("%H:%M").to_string())
        .unwrap_or_else(|_| "earlier".into())
}

/// Downloads an owner's avatar once (small, `s=64`) and returns its file.
pub async fn avatar(client: &GithubClient, cache_dir: &Path, owner: &str, url: &str) -> Option<PathBuf> {
    if url.is_empty() || owner.is_empty() {
        return None;
    }
    let dir = cache_dir.join("avatars");
    let stem = crate::asset_pick::safe_file_name(&owner.to_lowercase());
    for ext in ["png", "jpg", "gif"] {
        let file = dir.join(format!("{stem}.{ext}"));
        if file.is_file() {
            return Some(file);
        }
    }
    let sep = if url.contains('?') { '&' } else { '?' };
    let resp = client.http().get(format!("{url}{sep}s=64")).send().await.ok()?.error_for_status().ok()?;
    let ext = match resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("") {
        t if t.contains("png") => "png",
        t if t.contains("gif") => "gif",
        _ => "jpg",
    };
    let bytes = resp.bytes().await.ok()?;
    tokio::fs::create_dir_all(&dir).await.ok()?;
    let file = dir.join(format!("{stem}.{ext}"));
    tokio::fs::write(&file, &bytes).await.ok()?;
    Some(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day() -> chrono::NaiveDate {
        chrono::NaiveDate::from_ymd_opt(2026, 12, 22).unwrap()
    }

    #[test]
    fn queries() {
        let popular = &CATEGORIES[0];
        let q = |c: &Category, text: &str, checked: bool| search_query(c, text, checked, day());
        assert_eq!(q(popular, "", true), "topic:windows stars:>200 archived:false created:<2026-09-23");
        let recent = &CATEGORIES[1];
        assert_eq!(
            q(recent, "", false),
            "topic:windows stars:>200 archived:false created:<2026-09-23 pushed:>2026-11-22"
        );
        let tools = CATEGORIES.iter().find(|c| c.label == "Developer tools").unwrap();
        assert_eq!(
            q(tools, "", true),
            "topic:windows topic:developer-tools stars:>100 archived:false created:<2026-09-23"
        );
        assert_eq!(q(tools, " notes ", true), "notes stars:>5 archived:false created:<2026-09-23");
        assert_eq!(q(tools, "notes", false), "notes windows stars:>10 archived:false created:<2026-09-23");
        assert_eq!(rest_sort(popular, ""), Some("stars"));
        assert_eq!(rest_sort(recent, ""), Some("updated"));
        assert_eq!(rest_sort(popular, "x"), None);
    }

    #[test]
    fn graphql_keeps_apps_with_a_windows_download() {
        let json = r#"{"data":{"search":{"nodes":[
          {"nameWithOwner":"files-community/Files","name":"Files","owner":{"login":"files-community","avatarUrl":"https://a/u/1?v=4"},
           "description":"A file manager","stargazerCount":47448,"primaryLanguage":{"name":"C#"},"url":"https://github.com/files-community/Files",
           "latestRelease":{"tagName":"v4.4","publishedAt":"2026-12-06T20:51:19Z","releaseAssets":{"nodes":[]}}},
          {"nameWithOwner":"sxyazi/yazi","name":"yazi","owner":{"login":"sxyazi","avatarUrl":"https://a/u/2?v=4"},
           "description":null,"stargazerCount":44241,"primaryLanguage":{"name":"Rust"},"url":"https://github.com/sxyazi/yazi",
           "latestRelease":{"tagName":"v26.9.1","publishedAt":"2026-09-01T08:52:30Z","releaseAssets":{"nodes":[
             {"name":"yazi-x86_64-unknown-linux-gnu.zip","size":1},{"name":"yazi-x86_64-pc-windows-msvc.zip","size":2},{"name":"yazi-aarch64-apple-darwin.zip","size":3}]}}},
          {"nameWithOwner":"mac/only","name":"only","owner":{"login":"mac","avatarUrl":""},"stargazerCount":5,"url":"",
           "latestRelease":{"tagName":"1.0","releaseAssets":{"nodes":[{"name":"only.dmg","size":1}]}}},
          {"nameWithOwner":"no/release","name":"release","owner":{"login":"no","avatarUrl":""},"stargazerCount":5,"url":"","latestRelease":null},
          {}
        ]}}}"#;
        let repos = parse_graphql(json).unwrap();
        assert_eq!(repos.len(), 1, "{repos:?}");
        let yazi = &repos[0];
        assert_eq!(yazi.repo, "sxyazi/yazi");
        assert_eq!((yazi.release.as_str(), yazi.released.as_str()), ("v26.9.1", "2026-09-01"));
        assert_eq!(yazi.language, "Rust");
        assert_eq!(yazi.windows, Some(true));

        let err = parse_graphql(r#"{"data":null,"errors":[{"message":"Bad credentials"}]}"#).unwrap_err();
        assert!(err.to_string().contains("Bad credentials"));
    }

    #[test]
    fn lures_are_left_out() {
        let r = |repo: &str, description: &str| ExploreRepo {
            repo: repo.into(),
            description: description.into(),
            ..Default::default()
        };
        assert!(is_lure(&r("someone/typora-pro", "Typora Pro full version, free download")));
        assert!(is_lure(&r("massgravel/Microsoft-Activation-Scripts", "Open-source Windows and Office activator")));
        assert!(is_lure(&r("x/Photoshop-Crack", "")));
        assert!(!is_lure(&r("files-community/Files", "A modern file manager")));
        assert!(!is_lure(&r("rustdesk/rustdesk", "An open-source remote desktop application")));
    }

    #[test]
    fn rest_results() {
        let json = r#"{"total_count":2,"items":[
          {"full_name":"a/b","name":"b","owner":{"login":"a","avatar_url":"https://a/u/3"},"description":"Tool","stargazers_count":900,"language":"Go","html_url":"https://github.com/a/b"},
          {"full_name":"c/d","name":"d","owner":{"login":"c"},"description":null,"stargazers_count":10,"language":null,"html_url":""}]}"#;
        let repos = parse_rest(json).unwrap();
        assert_eq!(repos.len(), 2);
        assert_eq!(repos[0].stars, 900);
        assert_eq!(repos[1].windows, None, "not checked without a token");
    }

    #[test]
    fn recent_releases_first() {
        let r = |name: &str, released: &str| ExploreRepo {
            repo: name.into(),
            released: released.into(),
            ..Default::default()
        };
        let out = recent_first(vec![r("old", "2026-10-01"), r("a", "2026-12-01"), r("b", "2026-12-20")], day());
        let names: Vec<&str> = out.iter().map(|r| r.repo.as_str()).collect();
        assert_eq!(names, ["b", "a"]);
    }

    #[test]
    fn limit_messages() {
        assert!(limit_message(None, false).contains("token"));
        assert!(!limit_message(Some(1_800_000_000), true).contains("token"));
        assert!(limit_message(Some(1_800_000_000), true).contains("until"));
    }

    /// `cargo test -p am-sources -- --ignored explore_live`; set
    /// `AM_TEST_GITHUB_TOKEN` to also try the GraphQL search.
    #[tokio::test]
    #[ignore = "uses the network"]
    async fn explore_live() {
        let dir = std::env::temp_dir().join(format!("am-explore-live-{}", std::process::id()));
        let tools = CATEGORIES.iter().find(|c| c.label == "Utilities").unwrap();
        let rest = search(&GithubClient::new("").unwrap(), &dir, tools, "").await.unwrap();
        assert!(!rest.checked && rest.repos.len() > 5, "{rest:?}");
        println!("REST: {:?}", rest.repos.iter().map(|r| &r.repo).collect::<Vec<_>>());
        if let Ok(token) = std::env::var("AM_TEST_GITHUB_TOKEN") {
            let gql = search(&GithubClient::new(&token).unwrap(), &dir, tools, "").await.unwrap();
            assert!(gql.checked && !gql.repos.is_empty());
            assert!(gql.repos.iter().all(|r| r.windows == Some(true) && !r.release.is_empty()));
            println!(
                "GraphQL kept {} of 50: {:?}",
                gql.repos.len(),
                gql.repos.iter().map(|r| &r.repo).take(8).collect::<Vec<_>>()
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn cached_results_are_reused() {
        let dir = std::env::temp_dir().join(format!("am-explore-{}", std::process::id()));
        let client = GithubClient::new("").unwrap();
        let popular = &CATEGORIES[0];
        let query = search_query(popular, "", false, chrono::Local::now().date_naive());
        let file = cache_file(&dir, &query, false, Some("stars"));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let saved = ExploreResult {
            repos: vec![ExploreRepo { repo: "cached/app".into(), ..Default::default() }],
            checked: false,
            fetched: chrono::Utc::now().to_rfc3339(),
            stale: None,
        };
        std::fs::write(&file, serde_json::to_string(&saved).unwrap()).unwrap();
        // No network: a fresh cache answers.
        let got = search(&client, &dir, popular, "").await.unwrap();
        assert_eq!(got.repos[0].repo, "cached/app");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
