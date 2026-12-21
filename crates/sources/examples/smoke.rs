//! Live check against this machine: registry + WinGet merge, Chocolatey,
//! Scoop, cargo, npm and pip when installed, and a GitHub release lookup.
//! `cargo run -p am-sources --example smoke [owner/repo]`
use am_core::source::PackageSource;
use am_core::{GithubBinding, SourceKind};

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

    let mut merged = merged;
    let choco = am_sources::chocolatey::Chocolatey::default();
    let scoop = am_sources::scoop::Scoop::detect();
    let cargo = am_sources::cargo::Cargo::detect();
    let npm = am_sources::npm::Npm;
    let pip = am_sources::pip::Pip::default();
    for source in [&choco as &dyn PackageSource, &scoop, &cargo, &npm, &pip] {
        let kind = source.kind().label();
        if !source.is_available().await {
            println!("{kind}: not installed");
            continue;
        }
        let t = std::time::Instant::now();
        let packages = source.list_installed().await?;
        println!("{kind}: {} packages ({:.1}s)", packages.len(), t.elapsed().as_secs_f32());
        for p in &packages {
            println!(
                "  {:<28} {:<14} -> {:<12} owns {:?}",
                p.source_id,
                p.installed_version,
                p.available_version.as_deref().unwrap_or("-"),
                p.owns
            );
        }
        merged = am_sources::merge::attach(merged, packages);
    }
    println!("crates.io ripgrep: {:?}", cargo.latest_version("ripgrep").await?);
    println!("npm view typescript: {:?}", npm.latest_version("typescript").await?);
    println!("pip index pip: {:?}", pip.latest_version("pip").await?);
    println!("pip needs admin for pip: {}", pip.needs_admin("pip").await);
    for p in merged.iter().filter(|p| matches!(p.source, SourceKind::Scoop | SourceKind::Npm | SourceKind::Pip)) {
        println!("  shown: {:<40} {:<10} {} {}", p.name, p.source.label(), p.source_id, p.fingerprint);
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
