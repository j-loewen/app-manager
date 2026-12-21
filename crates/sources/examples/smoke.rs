//! Live check against this machine: registry + WinGet merge and a GitHub
//! release lookup. `cargo run -p am-sources --example smoke [owner/repo]`
use am_core::GithubBinding;
use am_core::source::PackageSource;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let repo = std::env::args().nth(1).unwrap_or_else(|| "j-loewen/magpie".into());
    #[cfg(windows)]
    let registry = am_sources::arp::scan();
    #[cfg(not(windows))]
    let registry = Vec::new();
    let winget = am_sources::winget::WinGet::default();
    let t = std::time::Instant::now();
    let wg = winget.list_installed().await?;
    println!("registry: {}, winget rows: {} ({:.1}s)", registry.len(), wg.len(), t.elapsed().as_secs_f32());
    let merged = am_sources::merge::merge(registry, wg);
    let updates = merged.iter().filter(|p| p.available_version.is_some()).count();
    println!("merged: {} apps, {} with WinGet updates", merged.len(), updates);
    for p in merged.iter().filter(|p| p.name.to_lowercase().contains("magpie")) {
        println!("  {p:?}");
    }
    let gh = am_sources::github::GithubClient::new("")?;
    let b = GithubBinding { repo: repo.clone(), asset_pattern: String::new(), ..Default::default() };
    let r = gh.latest(&b).await?.expect("release");
    let a = am_sources::github::pick_asset(&r, &b)?;
    println!(
        "github {repo}: {} -> {}, asset {:?}, sums {:?}",
        r.tag_name,
        r.version(),
        a.map(|a| &a.name),
        a.and_then(|a| am_sources::github::checksum_asset(&r, a)).map(|s| &s.name)
    );
    println!("winget search newdee.Magpie: {:?}", winget.latest_version("newdee.Magpie").await?);
    Ok(())
}
