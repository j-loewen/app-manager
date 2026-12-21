# App Manager

[![CI](https://github.com/j-loewen/app-manager/actions/workflows/ci.yml/badge.svg)](https://github.com/j-loewen/app-manager/actions/workflows/ci.yml)

Keeps installed apps up to date from WinGet and GitHub releases, in Rust with a Slint (Fluent) UI. Windows first; Linux follows.

What is different from other WinGet front ends: when an app is matched to the wrong package (for example a self-built `Magpie` matched to `newdee.Magpie`), **Edit entry** lets you unlink it, link it to a GitHub repo or another WinGet id, rename it, and choose how its version is read. The correction is stored by the app's registry identity, so it survives rescans and updates.

## Run

```sh
cargo run -p app-manager            # debug
cargo build --release               # target/release/app-manager.exe
cargo test --workspace
cargo run -p am-sources --example smoke [owner/repo]   # live check of WinGet + GitHub on this PC
```

## Layout

| Crate | Contents |
|---|---|
| `crates/core` (`am-core`) | Model, version comparison, identity and overrides, settings (TOML), SQLite storage |
| `crates/sources` (`am-sources`) | Registry scan, WinGet CLI and table parser, GitHub releases, installers (EXE/MSI/MSIX/ZIP), merge, update engine |
| `crates/app` (`app-manager`) | Slint UI (`ui/*.slint`) and the glue in `src/` |

Data lives in `%LOCALAPPDATA%\AppManager\data` (database, logs) and `%APPDATA%\AppManager\config\settings.toml`.

## GitHub apps

- **Edit entry → Source: GitHub releases** links an installed app to a repo. Its version stays the registry version.
- **Add GitHub app** tracks an app that is not installed through an installer (portable ZIP). Its version is the one App Manager installed last.
- Asset pattern: a glob such as `magpie-*-setup.exe`, or `re:` + regex. Left empty, the asset is picked by install type and CPU architecture.
- Downloads are checked against `SHA256SUMS`, `checksums.txt` or `<asset>.sha256` when the release has one.
- A GitHub token (Settings) raises the API limit from 60 to 5000 requests per hour.

## Running apps

Before an update, App Manager looks for the app's running processes: executables in its install, icon, uninstaller or ZIP folder, its MSIX package folder, or (when no folder is known) an executable named like the app. If any run, it asks to **Close and update** (close politely, end the app after 6 s, open it again afterwards), **Update anyway**, or skip the running apps. Scheduled auto-updates never close apps; running apps wait for the next check. After every update the version is checked again, and an update that only finishes after a restart is shown as such.

## Status

Phase 1 (shell, themes, views) and phase 2 (WinGet, registry, GitHub, overrides, manual and automatic updates, history) are implemented. Next: Scoop, Chocolatey, cargo/npm/pip (phase 3), then Linux sources (phase 4), then tray, notifications, app icons and packaging (phase 5).

## Releases

Pushing a tag `v<version>` that matches the version in `Cargo.toml` runs the tests and publishes `app-manager.exe` and a `SHA256SUMS` file as a GitHub release. Tags with a suffix, such as `v0.2.0-rc.1`, become prereleases.

```sh
git tag v0.1.0
git push origin v0.1.0
```

## License

GNU Affero General Public License v3.0, see [LICENSE](LICENSE).
