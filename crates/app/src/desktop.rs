//! Desktop integration: tray icon, toasts, autostart and bringing the window
//! to the front. Windows only for now; other platforms get no-ops until the
//! Linux phase.

// Only the Windows tray and autostart use it so far.
#[cfg_attr(not(windows), allow(dead_code))]
/// Tray menu choices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAction {
    Open,
    Check,
    UpdateAll,
    Quit,
}

/// Whether the tray, autostart and toasts work on this platform.
pub const SUPPORTED: bool = cfg!(windows);

// Only the Windows tray and autostart use it so far.
#[cfg_attr(not(windows), allow(dead_code))]
/// The package family name from an MSIX install folder,
/// `…\WindowsApps\<Name>_<Version>_<Arch>_<ResourceId>_<PublisherId>\app.exe`.
pub fn package_family(exe: &std::path::Path) -> Option<String> {
    let mut parts = exe.components().map(|c| c.as_os_str().to_string_lossy().into_owned());
    parts.find(|c| c.eq_ignore_ascii_case("WindowsApps"))?;
    let full = parts.next()?;
    let fields: Vec<&str> = full.split('_').collect();
    (fields.len() == 5).then(|| format!("{}_{}", fields[0], fields[4]))
}

// Only the Windows tray and autostart use it so far.
#[cfg_attr(not(windows), allow(dead_code))]
/// The autostart command for this exe. An MSIX app is started through its
/// execution alias, which gives it its package identity.
pub fn autostart_command(exe: &std::path::Path, local_app_data: Option<&std::path::Path>) -> String {
    match (package_family(exe), local_app_data) {
        (Some(_), Some(local)) => {
            format!("\"{}\" --background", local.join(r"Microsoft\WindowsApps\app-manager.exe").display())
        }
        _ => format!("\"{}\" --background", exe.display()),
    }
}

#[cfg(windows)]
pub use windows_impl::*;

#[cfg(windows)]
mod windows_impl {
    use super::TrayAction;
    use std::path::Path;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const RUN_VALUE: &str = "AppManager";
    /// The AppUserModelID toasts of the ZIP and installer builds use.
    const AUMID: &str = "j-loewen.AppManager";
    const ICON_PNG: &[u8] = include_bytes!("../../../packaging/windows/Assets/Square44x44Logo.targetsize-256.png");

    pub struct Tray {
        icon: TrayIcon,
        update_all: MenuItem,
    }

    /// Adds the tray icon. Its events arrive on the UI thread's message
    /// loop; `on_action` gets them.
    pub fn tray(on_action: impl Fn(TrayAction) + Send + Sync + 'static) -> anyhow::Result<Tray> {
        let open = MenuItem::with_id("open", "Open App Manager", true, None);
        let check = MenuItem::with_id("check", "Check for updates", true, None);
        let update_all = MenuItem::with_id("update-all", "Update all", false, None);
        let quit = MenuItem::with_id("quit", "Quit", true, None);
        let menu = Menu::new();
        menu.append_items(&[&open, &check, &update_all, &PredefinedMenuItem::separator(), &quit])?;

        // The exe's own icon (resource 1) at the small-icon size.
        let size = unsafe { wm::GetSystemMetrics(wm::SM_CXSMICON) }.max(16) as u32;
        let icon = Icon::from_resource(1, Some((size, size)))?;
        let icon = TrayIconBuilder::new()
            .with_icon(icon)
            .with_tooltip("App Manager")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()?;

        let on_action = std::sync::Arc::new(on_action);
        let on_menu = on_action.clone();
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
            let action = match event.id.as_ref() {
                "open" => TrayAction::Open,
                "check" => TrayAction::Check,
                "update-all" => TrayAction::UpdateAll,
                "quit" => TrayAction::Quit,
                _ => return,
            };
            on_menu(action);
        })));
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                on_action(TrayAction::Open);
            }
        }));
        Ok(Tray { icon, update_all })
    }

    impl Tray {
        pub fn set_updates(&self, count: usize) {
            let tip = match count {
                0 => "App Manager — up to date".to_string(),
                1 => "App Manager — 1 update".to_string(),
                n => format!("App Manager — {n} updates"),
            };
            let _ = self.icon.set_tooltip(Some(tip));
            self.update_all.set_text(if count == 0 { "Update all".into() } else { format!("Update all ({count})") });
            self.update_all.set_enabled(count > 0);
        }
    }

    fn run_key() -> std::io::Result<winreg::RegKey> {
        winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .open_subkey_with_flags(RUN_KEY, winreg::enums::KEY_READ | winreg::enums::KEY_WRITE)
    }

    pub fn autostart_enabled() -> bool {
        run_key().is_ok_and(|k| k.get_value::<String, _>(RUN_VALUE).is_ok())
    }

    pub fn set_autostart(on: bool) -> anyhow::Result<()> {
        let key = run_key()?;
        if on {
            let exe = std::env::current_exe()?;
            let local = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from);
            key.set_value(RUN_VALUE, &super::autostart_command(&exe, local.as_deref()))?;
        } else {
            match key.delete_value(RUN_VALUE) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }

    /// The id toasts are sent with: the package's app for MSIX, otherwise our
    /// own id, registered with a name and icon so Windows shows the toasts.
    fn toast_app_id(data_dir: &Path) -> String {
        if let Some(family) = std::env::current_exe().ok().and_then(|e| super::package_family(&e)) {
            return format!("{family}!AppManager");
        }
        let icon = data_dir.join("app-icon.png");
        if std::fs::read(&icon).ok().as_deref() != Some(ICON_PNG) {
            let _ = std::fs::write(&icon, ICON_PNG);
        }
        let path = format!(r"Software\Classes\AppUserModelId\{AUMID}");
        match winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).create_subkey(&path) {
            Ok((key, _)) => {
                let _ = key.set_value("DisplayName", &"App Manager");
                let _ = key.set_value("IconUri", &icon.display().to_string());
            }
            Err(e) => tracing::warn!("could not register for notifications: {e}"),
        }
        AUMID.to_string()
    }

    /// Shows a toast; `on_click` runs (on a Windows thread) when it is clicked.
    pub fn toast(data_dir: &Path, title: &str, body: &str, on_click: impl Fn() + Send + 'static) {
        static APP_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let app_id = APP_ID.get_or_init(|| toast_app_id(data_dir));
        let result = tauri_winrt_notification::Toast::new(app_id)
            .title(title)
            .text1(body)
            .on_activated(move |_| {
                on_click();
                Ok(())
            })
            .show();
        if let Err(e) = result {
            tracing::warn!("notification failed: {e}");
        }
    }

    /// Lets the process `pid` take the foreground (a second start hands its
    /// right to the running instance).
    pub fn allow_foreground(pid: u32) {
        unsafe { wm::AllowSetForegroundWindow(pid) };
    }

    /// Waits (up to `timeout`) until the process `pid` has exited.
    pub fn wait_for_exit(pid: u32, timeout: std::time::Duration) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
        unsafe {
            let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if !process.is_null() {
                WaitForSingleObject(process, timeout.as_millis() as u32);
                CloseHandle(process);
            }
        }
    }

    /// Restores the window if minimized and brings it to the front.
    pub fn bring_to_front(window: &slint::Window) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let handle = window.window_handle();
        let Ok(handle) = handle.window_handle() else { return };
        if let RawWindowHandle::Win32(h) = handle.as_raw() {
            let hwnd = h.hwnd.get() as windows_sys::Win32::Foundation::HWND;
            unsafe {
                if wm::IsIconic(hwnd) != 0 {
                    wm::ShowWindow(hwnd, wm::SW_RESTORE);
                }
                wm::SetForegroundWindow(hwnd);
            }
        }
    }
}

#[cfg(not(windows))]
pub use other::*;

#[cfg(not(windows))]
mod other {
    use super::TrayAction;
    use std::path::Path;

    pub struct Tray;

    pub fn tray(_on_action: impl Fn(TrayAction) + Send + Sync + 'static) -> anyhow::Result<Tray> {
        anyhow::bail!("no tray on this platform yet")
    }

    impl Tray {
        pub fn set_updates(&self, _count: usize) {}
    }

    pub fn autostart_enabled() -> bool {
        false
    }

    pub fn set_autostart(_on: bool) -> anyhow::Result<()> {
        anyhow::bail!("autostart is not supported on this platform yet")
    }

    pub fn toast(_data_dir: &Path, _title: &str, _body: &str, _on_click: impl Fn() + Send + 'static) {}

    pub fn allow_foreground(_pid: u32) {}

    pub fn wait_for_exit(pid: u32, timeout: std::time::Duration) {
        let start = std::time::Instant::now();
        while Path::new(&format!("/proc/{pid}")).exists() && start.elapsed() < timeout {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    pub fn bring_to_front(_window: &slint::Window) {}
}

// Windows paths: they only split into components on Windows.
#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn msix_family_from_install_folder() {
        let exe =
            Path::new(r"C:\Program Files\WindowsApps\j-loewen.AppManager_0.2.0.0_x64__abcd1234efgh5\app-manager.exe");
        assert_eq!(package_family(exe).as_deref(), Some("j-loewen.AppManager_abcd1234efgh5"));
        assert_eq!(package_family(Path::new(r"C:\Tools\AppManager\app-manager.exe")), None);
    }

    #[test]
    fn autostart_commands() {
        let local = Path::new(r"C:\Users\me\AppData\Local");
        let zip = Path::new(r"C:\Tools\AppManager\app-manager.exe");
        assert_eq!(autostart_command(zip, Some(local)), format!("\"{}\" --background", zip.display()));
        let msix =
            Path::new(r"C:\Program Files\WindowsApps\j-loewen.AppManager_0.2.0.0_x64__abcd1234efgh5\app-manager.exe");
        let alias = local.join(r"Microsoft\WindowsApps\app-manager.exe");
        assert_eq!(autostart_command(msix, Some(local)), format!("\"{}\" --background", alias.display()));
    }
}
