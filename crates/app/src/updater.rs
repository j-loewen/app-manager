//! Updates of App Manager itself: checks on a schedule and on request, and
//! installs the new version the way this copy was installed.

use crate::{
    AppState, ConfirmState, MainWindow, SelfUpdateState, SettingsState, show_notice, toast, window_in_view, with_ui,
};
use am_sources::engine::Engine;
use am_sources::self_update::{self, Available, Channel};
use slint::ComponentHandle;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Between automatic checks.
const CHECK_EVERY: Duration = Duration::from_secs(12 * 3600);

/// The running version. Debug builds can pretend to be older
/// (`APP_MANAGER_TEST_VERSION`), to try an update against a real release.
pub fn current_version() -> String {
    if cfg!(debug_assertions)
        && let Ok(v) = std::env::var("APP_MANAGER_TEST_VERSION")
    {
        return v;
    }
    env!("CARGO_PKG_VERSION").to_string()
}

fn exe() -> PathBuf {
    std::env::current_exe().unwrap_or_default()
}

pub fn channel() -> Channel {
    Channel::detect(&exe())
}

fn channel_name(channel: Channel) -> &'static str {
    match channel {
        Channel::Installer { all_users: false } => "installed for this user",
        Channel::Installer { all_users: true } => "installed for all users",
        Channel::Portable | Channel::ReadOnly => "portable",
        Channel::Msix => "MSIX package",
        Channel::Source => "built from source",
    }
}

pub fn init(ui: &MainWindow, engine: &Arc<Engine>, rt: &tokio::runtime::Handle, background: bool) {
    let state = ui.global::<SelfUpdateState>();
    state.set_current(current_version().into());
    if current_version() != env!("CARGO_PKG_VERSION") {
        engine.set_own_version(&current_version());
    }
    state.set_channel(channel_name(channel()).into());

    // What a portable update left behind.
    std::thread::spawn(|| self_update::cleanup(&exe()));

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    state.on_check(move || check(&weak, &eng, &h, true));

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    state.on_install(move || confirm_install(&weak, &eng, &h));

    state.on_open_notes(|| {
        if let Some(url) = with_ui(|u| u.self_update.as_ref().map(|a| a.url.clone())) {
            let _ = open::that_detached(url);
        }
    });

    // Automatic checks: soon after the start, then twice a day. A copy
    // built from source has nothing to install.
    if channel() != Channel::Source || std::env::var_os("APP_MANAGER_TEST_VERSION").is_some() {
        let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
        rt.spawn(async move {
            tokio::time::sleep(Duration::from_secs(if background { 150 } else { 20 })).await;
            loop {
                if eng.settings().self_update_check {
                    let (eng, h, weak) = (eng.clone(), h.clone(), weak.clone());
                    let _ = slint::invoke_from_event_loop(move || check(&weak, &eng, &h, false));
                }
                tokio::time::sleep(CHECK_EVERY).await;
            }
        });
    }
}

fn set_status(ui: &MainWindow, text: &str, error: bool) {
    let state = ui.global::<SelfUpdateState>();
    state.set_status(text.into());
    state.set_status_error(error);
}

/// Looks for a newer release. `manual`: the user asked, so "up to date" and
/// errors are shown too; otherwise a new version is announced with a toast
/// while the window is away.
fn check(weak: &slint::Weak<MainWindow>, engine: &Arc<Engine>, rt: &tokio::runtime::Handle, manual: bool) {
    let Some(ui) = weak.upgrade() else { return };
    if ui.global::<SelfUpdateState>().get_busy() {
        return;
    }
    if manual {
        ui.global::<SelfUpdateState>().set_busy(true);
        set_status(&ui, "Checking…", false);
    }
    let (eng, weak) = (engine.clone(), weak.clone());
    rt.spawn(async move {
        let result = self_update::check(eng.github(), &current_version(), channel()).await;
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let state = ui.global::<SelfUpdateState>();
            if manual {
                state.set_busy(false);
            }
            match result {
                Ok(Some(available)) => {
                    let dir = exe().parent().map(PathBuf::from).unwrap_or_default();
                    state.set_available(available.version.as_str().into());
                    state.set_can_install(available.asset.is_some());
                    let how = if available.asset.is_some() || channel() == Channel::Source {
                        channel().describe(&dir)
                    } else {
                        format!("The release has no package for this copy. {}", channel().describe(&dir))
                    };
                    set_status(&ui, &format!("Version {} is available. {how}", available.version), false);
                    let first = with_ui(|u| {
                        let first = u.self_update_announced.as_deref() != Some(available.version.as_str());
                        u.self_update_announced = Some(available.version.clone());
                        u.self_update = Some(available.clone());
                        first
                    });
                    if !manual && first && eng.settings().notifications && !window_in_view(&ui) {
                        toast(
                            &eng.paths().data_dir,
                            &weak,
                            &format!("App Manager {} is available", available.version),
                            "Open Settings to update.",
                            "settings",
                        );
                    }
                }
                Ok(None) => {
                    with_ui(|u| u.self_update = None);
                    state.set_available("".into());
                    if manual {
                        set_status(&ui, "App Manager is up to date.", false);
                    }
                }
                Err(e) => {
                    tracing::warn!("App Manager update check: {e:#}");
                    if manual {
                        set_status(&ui, &format!("Could not check for a new version: {e:#}"), true);
                    }
                }
            }
        });
    });
}

/// The Update button of App Manager's own entry in the list: the
/// self-update, which can replace the running program.
pub fn update_self(ui: &MainWindow, engine: &Arc<Engine>, rt: &tokio::runtime::Handle) {
    let ready = with_ui(|u| u.self_update.as_ref().is_some_and(|a| a.asset.is_some()));
    if ready {
        confirm_install(&ui.as_weak(), engine, rt);
        return;
    }
    // Not checked yet, or nothing this copy can install: Settings says
    // which and offers the update.
    ui.global::<SettingsState>().set_tab(0);
    ui.global::<AppState>().set_page("settings".into());
    check(&ui.as_weak(), engine, rt, true);
}

fn confirm_install(weak: &slint::Weak<MainWindow>, engine: &Arc<Engine>, rt: &tokio::runtime::Handle) {
    let Some(ui) = weak.upgrade() else { return };
    let Some(available) = with_ui(|u| u.self_update.clone()) else { return };
    let dir = exe().parent().map(PathBuf::from).unwrap_or_default();
    let cs = ui.global::<ConfirmState>();
    cs.set_title(format!("Update App Manager to {}?", available.version).into());
    cs.set_text(channel().describe(&dir).into());
    cs.set_action("Update".into());
    let (eng, h, weak) = (engine.clone(), rt.clone(), weak.clone());
    with_ui(|u| u.confirm = Some(Box::new(move || install(&weak, &eng, &h, available))));
    cs.set_open(true);
}

/// Downloads the update and hands over to it.
fn install(weak: &slint::Weak<MainWindow>, engine: &Arc<Engine>, rt: &tokio::runtime::Handle, available: Available) {
    let Some(ui) = weak.upgrade() else { return };
    ui.global::<SelfUpdateState>().set_busy(true);
    set_status(&ui, "Downloading…", false);
    let (eng, weak) = (engine.clone(), weak.clone());
    rt.spawn(async move {
        let progress: am_core::source::ProgressFn = {
            let weak = weak.clone();
            Arc::new(move |p: am_core::source::Progress| {
                let weak = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        set_status(&ui, &p.message, false);
                    }
                });
            })
        };
        let dir = eng.paths().cache_dir.join("self-update");
        let result = match self_update::download(eng.github(), &available, &dir, &progress).await {
            Ok(file) => hand_over(&file).await,
            Err(e) => Err(e),
        };
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.global::<SelfUpdateState>().set_busy(false);
            match result {
                Ok(Next::Quit) => {
                    set_status(&ui, "Installing… App Manager starts again in a moment.", false);
                    let _ = slint::quit_event_loop();
                }
                Ok(Next::Wait(message)) => set_status(&ui, &message, false),
                Err(e) => {
                    let message = format!("The update failed: {e:#}");
                    set_status(&ui, &message, true);
                    show_notice(&ui, &message, true);
                }
            }
        });
    });
}

enum Next {
    /// The new version takes over: exit.
    Quit,
    /// Something else finishes the update (App Installer).
    Wait(String),
}

async fn hand_over(file: &std::path::Path) -> anyhow::Result<Next> {
    let pid = std::process::id().to_string();
    match channel() {
        Channel::Installer { all_users } => {
            std::process::Command::new(file).args(self_update::installer_args(all_users)).spawn()?;
            Ok(Next::Quit)
        }
        Channel::Portable => {
            let (file, exe) = (file.to_path_buf(), exe());
            let swapped = exe.clone();
            tokio::task::spawn_blocking(move || self_update::apply_portable(&file, &swapped)).await??;
            // The new copy waits until this one has exited.
            std::process::Command::new(&exe).args(["--wait-for", &pid]).spawn()?;
            Ok(Next::Quit)
        }
        Channel::Msix => {
            open::that_detached(file)?;
            Ok(Next::Wait("App Installer is open: confirm the update there.".into()))
        }
        Channel::ReadOnly | Channel::Source => anyhow::bail!("this copy of App Manager cannot update itself"),
    }
}
