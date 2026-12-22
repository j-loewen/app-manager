//! App icons. Each app's icon is found from what the scan recorded (an MSIX
//! package's logo, the registry's `DisplayIcon` or an MSI's `ProductIcon`,
//! the program in the install folder, or a Start menu shortcut with the
//! app's name), extracted once at [`SIZE`] pixels and cached as a PNG in
//! the cache folder. The cache key includes the source file's size and date,
//! so an updated app gets its new icon. Windows only for now.

use am_core::Package;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Edge length of extracted icons: sharp for the 44 px avatar at 150 %.
pub const SIZE: u32 = 64;

/// Where an app's icon comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// An icon resource in an exe, dll or ico file (index, or negative id).
    Resource { file: PathBuf, index: i32 },
    /// A ready image file (MSIX logos).
    Image(PathBuf),
    /// A Start menu shortcut: the icon Explorer shows for it.
    Shortcut(PathBuf),
}

/// The user's MSIX packages: install folder by package family, and the
/// family by package name and by display name, for apps WinGet matched to a
/// store id (`winget:Canva.Affinity` is the package `Canva.Affinity`).
#[derive(Debug, Default)]
pub struct Msix {
    pub roots: HashMap<String, PathBuf>,
    pub names: HashMap<String, String>,
    pub display_names: HashMap<String, String>,
    /// The family as written (`Name_PublisherId`), by its lowercase form.
    pub families: HashMap<String, String>,
}

impl Msix {
    /// Adds a package by its full name (`Name_Version_Arch_ResourceId_PublisherId`).
    pub fn add(&mut self, full_name: &str, root: PathBuf, display_name: Option<&str>) {
        let written = crate::winget::msix_family(full_name);
        let family = written.to_lowercase();
        self.families.insert(family.clone(), written);
        if let Some(name) = full_name.split('_').next() {
            self.names.insert(name.to_lowercase(), family.clone());
        }
        // Localized names are `ms-resource:` references; only plain ones help.
        if let Some(display) = display_name.filter(|d| !d.starts_with("ms-resource") && !d.starts_with('@')) {
            self.display_names.insert(display.to_lowercase(), family.clone());
        }
        self.roots.insert(family, root);
    }

    /// The app's package family, lowercase.
    fn key_for(&self, pkg: &Package) -> Option<String> {
        if let Some(family) = pkg.fingerprint.strip_prefix("msix:") {
            return Some(family.to_lowercase());
        }
        if pkg.fingerprint.starts_with("winget:") {
            return self
                .names
                .get(&pkg.source_id.to_lowercase())
                .or_else(|| self.display_names.get(&pkg.name.to_lowercase()))
                .cloned();
        }
        None
    }

    fn root_for(&self, pkg: &Package) -> Option<&PathBuf> {
        self.roots.get(&self.key_for(pkg)?)
    }

    /// The app's package family as written, and its install folder.
    pub(crate) fn package_for(&self, pkg: &Package) -> Option<(&str, &PathBuf)> {
        let key = self.key_for(pkg)?;
        Some((self.families.get(&key)?.as_str(), self.roots.get(&key)?))
    }
}

/// Start menu shortcuts by squashed name (see [`squash`]).
#[derive(Debug, Default)]
pub struct Shortcuts(pub HashMap<String, PathBuf>);

impl Shortcuts {
    /// The shortcuts in the given Start menu folders (and their subfolders).
    pub fn scan(dirs: &[PathBuf]) -> Shortcuts {
        fn walk(dir: &Path, depth: u32, out: &mut HashMap<String, PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else { return };
            for path in entries.flatten().map(|e| e.path()) {
                if path.is_dir() {
                    if depth < 3 {
                        walk(&path, depth + 1, out);
                    }
                } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
                    let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
                    if !stem.to_lowercase().contains("uninstall") {
                        out.entry(squash(&stem)).or_insert(path);
                    }
                }
            }
        }
        let mut out = HashMap::new();
        for dir in dirs {
            walk(dir, 0, &mut out);
        }
        Shortcuts(out)
    }

    /// The user's and the machine's Start menu.
    pub fn start_menu() -> Shortcuts {
        let mut dirs = Vec::new();
        for (var, sub) in [
            ("APPDATA", r"Microsoft\Windows\Start Menu\Programs"),
            ("ProgramData", r"Microsoft\Windows\Start Menu\Programs"),
        ] {
            if let Some(base) = std::env::var_os(var) {
                dirs.push(PathBuf::from(base).join(sub));
            }
        }
        Shortcuts::scan(&dirs)
    }

    /// The shortcut named like the app; a trailing version in the app's name
    /// (`Blockbench 5.2.4`) is ignored.
    pub(crate) fn for_app(&self, name: &str) -> Option<&PathBuf> {
        let without_version: Vec<&str> = name
            .split_whitespace()
            .filter(|w| !w.trim_start_matches(['v', 'V']).starts_with(|c: char| c.is_ascii_digit()))
            .collect();
        self.0.get(&squash(name)).or_else(|| self.0.get(&squash(&without_version.join(" "))))
    }
}

/// Expands `%NAME%` environment variables, as `REG_EXPAND_SZ` values hold.
pub fn expand_env(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => match std::env::var(&after[..end]) {
                Ok(v) => {
                    out.push_str(&v);
                    rest = &after[end + 1..];
                }
                Err(_) => {
                    out.push('%');
                    rest = after;
                }
            },
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Letters and digits only, lowercase: `"Visual Studio Code"` → `"visualstudiocode"`.
fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Programs that are never the app itself.
pub(crate) fn is_helper(stem: &str) -> bool {
    let stem = stem.to_lowercase();
    ["unins", "uninst", "update", "updater", "crash", "helper", "setup", "install", "elevate", "notification"]
        .iter()
        .any(|h| stem.starts_with(h) || stem.ends_with(h))
}

/// The app's program in its install folder: the exe whose name matches the
/// app's name, or the only exe there.
pub fn guess_exe(dir: &Path, app_name: &str) -> Option<PathBuf> {
    let exes: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")))
        .filter(|p| p.file_stem().is_some_and(|s| !is_helper(&s.to_string_lossy())))
        .collect();
    let name = squash(app_name);
    let first_word = app_name.split_whitespace().next().map(squash).unwrap_or_default();
    let score = |p: &PathBuf| {
        let stem = squash(&p.file_stem().unwrap_or_default().to_string_lossy());
        if stem.is_empty() {
            0
        } else if stem == name {
            3
        } else if name.starts_with(&stem) || stem.starts_with(&name) {
            2
        } else if !first_word.is_empty() && stem.starts_with(&first_word) {
            1
        } else {
            0
        }
    };
    match exes.iter().max_by_key(|p| score(p)) {
        Some(best) if score(best) > 0 => Some(best.clone()),
        _ if exes.len() == 1 => exes.into_iter().next(),
        _ => None,
    }
}

fn is_image(path: &Path) -> bool {
    path.extension().is_some_and(|e| ["png", "jpg", "jpeg"].iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// Picks an app's icon source.
pub fn source_for(pkg: &Package, msix: &Msix, shortcuts: &Shortcuts) -> Option<Source> {
    if let Some(root) = msix.root_for(pkg)
        && let Some(logo) = msix_logo(root)
    {
        return Some(Source::Image(logo));
    }
    from_paths(pkg).or_else(|| {
        let lnk = shortcuts.for_app(&pkg.name)?;
        // The shortcut's own icon or target, so the icon has no shortcut arrow.
        let target = std::fs::read(lnk)
            .ok()
            .and_then(|bytes| shortcut_icon(&bytes))
            .map(|(path, index)| (PathBuf::from(expand_env(&path.to_string_lossy())), index))
            .filter(|(path, _)| path.is_file());
        Some(match target {
            Some((file, _)) if is_image(&file) => Source::Image(file),
            Some((file, index)) => Source::Resource { file, index },
            None => Source::Shortcut(lnk.clone()),
        })
    })
}

/// Where a shortcut (`.lnk`, [MS-SHLLINK]) takes its icon from: its icon
/// location with the icon index, else its target with index 0.
pub fn shortcut_icon(lnk: &[u8]) -> Option<(PathBuf, i32)> {
    const HAS_ID_LIST: u32 = 0x1;
    const HAS_LINK_INFO: u32 = 0x2;
    const IS_UNICODE: u32 = 0x80;
    const ICON_ENVIRONMENT: u32 = 0xA000_0007;
    const ENVIRONMENT: u32 = 0xA000_0001;
    let u16_at = |at: usize| Some(u16::from_le_bytes(lnk.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(lnk.get(at..at + 4)?.try_into().ok()?));
    let utf16 = |bytes: &[u8]| {
        let units: Vec<u16> =
            bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|&u| u != 0).collect();
        String::from_utf16_lossy(&units)
    };
    let ansi = |bytes: &[u8]| bytes.iter().take_while(|&&b| b != 0).map(|&b| b as char).collect::<String>();

    if u32_at(0)? != 0x4C {
        return None;
    }
    let flags = u32_at(20)?;
    let icon_index = u32_at(56)? as i32;
    let mut at = 76;
    if flags & HAS_ID_LIST != 0 {
        at += 2 + u16_at(at)? as usize;
    }
    let mut target = None;
    if flags & HAS_LINK_INFO != 0 {
        let info = lnk.get(at..at + u32_at(at)? as usize)?;
        let field = |offset: usize| Some(u32::from_le_bytes(info.get(offset..offset + 4)?.try_into().ok()?) as usize);
        let has_local_path = field(8)? & 0x1 != 0;
        if has_local_path {
            let unicode = (field(4)? >= 0x24).then(|| field(28)).flatten().filter(|&o| o > 0);
            target = match unicode {
                Some(offset) => info.get(offset..).map(utf16),
                None => info.get(field(16)?..).map(ansi),
            };
        }
        at += info.len();
    }
    // NAME, RELATIVE_PATH, WORKING_DIR, ARGUMENTS, ICON_LOCATION, each
    // present when its flag (0x4 … 0x40) is set.
    let unicode = flags & IS_UNICODE != 0;
    let mut icon_location = None;
    for bit in [0x4, 0x8, 0x10, 0x20, 0x40] {
        if flags & bit == 0 {
            continue;
        }
        let chars = u16_at(at)? as usize;
        let len = if unicode { chars * 2 } else { chars };
        let bytes = lnk.get(at + 2..at + 2 + len)?;
        at += 2 + len;
        if bit == 0x40 {
            icon_location = Some(if unicode { utf16(bytes) } else { ansi(bytes) });
        }
    }
    // Extra data blocks: the icon and target paths with environment variables.
    let mut icon_env = None;
    while let Some(size) = u32_at(at).map(|s| s as usize) {
        if size < 8 {
            break;
        }
        let block = lnk.get(at..at + size)?;
        let unicode_path = block.get(8 + 260..8 + 260 + 520).map(utf16);
        match u32_at(at + 4)? {
            ICON_ENVIRONMENT => icon_env = unicode_path,
            ENVIRONMENT if target.as_deref().is_none_or(str::is_empty) => target = unicode_path,
            _ => {}
        }
        at += size;
    }
    let icon = icon_env.or(icon_location).filter(|p| !p.trim().is_empty());
    match icon {
        Some(path) => Some((PathBuf::from(path.trim()), icon_index)),
        None => target.filter(|t| !t.trim().is_empty()).map(|t| (PathBuf::from(t.trim()), 0)),
    }
}

/// The icon from the paths the scan recorded.
fn from_paths(pkg: &Package) -> Option<Source> {
    if let Some(path) = &pkg.icon_path {
        let path = PathBuf::from(expand_env(&path.to_string_lossy()));
        if path.is_file() {
            return Some(if is_image(&path) {
                Source::Image(path)
            } else {
                Source::Resource { file: path, index: pkg.icon_index }
            });
        }
        // DisplayIcon sometimes names the install folder.
        if path.is_dir()
            && let Some(exe) = guess_exe(&path, &pkg.name)
        {
            return Some(Source::Resource { file: exe, index: 0 });
        }
    }
    let dir = PathBuf::from(expand_env(&pkg.install_location.as_ref()?.to_string_lossy()));
    guess_exe(&dir, &pkg.name).map(|exe| Source::Resource { file: exe, index: 0 })
}

/// The logo an MSIX package shows in the Start menu: the manifest's
/// `Square44x44Logo` (or `Logo`), in the variant closest to [`SIZE`].
pub fn msix_logo(root: &Path) -> Option<PathBuf> {
    let manifest = std::fs::read_to_string(root.join("AppxManifest.xml")).ok()?;
    let attr = |name: &str| {
        let re = regex::Regex::new(&format!(r#"\b{name}="([^"]+)""#)).ok()?;
        re.captures(&manifest).map(|c| c[1].to_string())
    };
    let tag = regex::Regex::new(r"<Logo>([^<]+)</Logo>").ok()?;
    let logo = attr("Square44x44Logo").or_else(|| tag.captures(&manifest).map(|c| c[1].trim().to_string()))?;
    let logo = root.join(logo.replace('\\', "/"));
    if logo.is_file() {
        return Some(logo);
    }
    // `Assets\Logo.png` exists only as `Logo.targetsize-48.png`,
    // `Logo.scale-200.png`, …
    let stem = logo.file_stem()?.to_string_lossy().to_lowercase();
    let mut variants: Vec<(u32, PathBuf)> = std::fs::read_dir(logo.parent()?)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter_map(|p| {
            let name = p.file_name()?.to_string_lossy().to_lowercase();
            let qualifiers = name.strip_prefix(&format!("{stem}."))?.strip_suffix(".png")?.to_string();
            // Light-theme and contrast variants look wrong on a plain avatar.
            if qualifiers.contains("contrast") || qualifiers.contains("theme-light") {
                return None;
            }
            let size = msix_variant_size(&qualifiers)?;
            Some((size, p))
        })
        .collect();
    // The smallest one at least SIZE, else the largest.
    variants.sort_by_key(|(size, _)| (*size < SIZE, if *size >= SIZE { *size } else { u32::MAX - size }));
    variants.into_iter().next().map(|(_, p)| p)
}

/// Pixel size of an MSIX asset variant from its qualifiers:
/// `targetsize-48_altform-unplated` → 48, `scale-200` → 88 (44 × 2).
fn msix_variant_size(qualifiers: &str) -> Option<u32> {
    for part in qualifiers.split(['_', '.']) {
        if let Some(n) = part.strip_prefix("targetsize-") {
            return n.parse().ok();
        }
        if let Some(n) = part.strip_prefix("scale-") {
            return n.parse::<u32>().ok().map(|s| 44 * s / 100);
        }
    }
    None
}

/// The user's MSIX packages, from the AppModel repository in the registry.
#[cfg(windows)]
pub fn msix_packages() -> Msix {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    const PACKAGES: &str =
        r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";
    let mut out = Msix::default();
    let Ok(root) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(PACKAGES) else { return out };
    for full_name in root.enum_keys().flatten() {
        let Ok(key) = root.open_subkey(&full_name) else { continue };
        if let Ok(folder) = key.get_value::<String, _>("PackageRootFolder") {
            let display: Option<String> = key.get_value("DisplayName").ok();
            out.add(&full_name, PathBuf::from(folder), display.as_deref());
        }
    }
    out
}

#[cfg(not(windows))]
pub fn msix_packages() -> Msix {
    Msix::default()
}

/// The cache file name for a source: changes when the file does.
fn cache_key(file: &Path, index: i32) -> String {
    let meta = std::fs::metadata(file).ok();
    let modified = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let len = meta.map_or(0, |m| m.len());
    let digest = Sha256::digest(format!("{}|{index}|{modified}|{len}|{SIZE}", file.display()).as_bytes());
    digest.iter().take(10).map(|b| format!("{b:02x}")).collect()
}

/// Finds and extracts the icons of `packages`, using and filling the cache
/// in `cache_dir`. Returns fingerprint → image file; cache files no package
/// uses any more are removed.
pub fn resolve(packages: &[Package], cache_dir: &Path) -> HashMap<String, PathBuf> {
    resolve_with(packages, cache_dir, &msix_packages(), &Shortcuts::start_menu())
}

/// [`resolve`] with the MSIX packages and Start menu shortcuts already read.
pub fn resolve_with(
    packages: &[Package],
    cache_dir: &Path,
    msix: &Msix,
    shortcuts: &Shortcuts,
) -> HashMap<String, PathBuf> {
    let _ = std::fs::create_dir_all(cache_dir);
    #[cfg(windows)]
    let _com = com::Apartment::enter();
    let mut out = HashMap::new();
    let mut used = HashSet::new();
    for pkg in packages {
        let image = match source_for(pkg, msix, shortcuts) {
            Some(Source::Image(path)) => Some(path),
            Some(source @ (Source::Resource { .. } | Source::Shortcut(_))) => {
                let (file, index) = match &source {
                    Source::Resource { file, index } => (file.clone(), *index),
                    Source::Shortcut(lnk) => (lnk.clone(), i32::MIN),
                    Source::Image(_) => unreachable!(),
                };
                let key = cache_key(&file, index);
                let png = cache_dir.join(format!("{key}.png"));
                let none = cache_dir.join(format!("{key}.none"));
                used.insert(png.clone());
                used.insert(none.clone());
                if png.is_file() {
                    Some(png)
                } else if none.is_file() {
                    None
                } else {
                    let icon = match &source {
                        Source::Shortcut(lnk) => extract_shortcut(lnk),
                        _ => extract(&file, index),
                    };
                    match icon.and_then(|rgba| save_png(&png, &rgba).ok()) {
                        Some(()) => Some(png),
                        None => {
                            // Not again until the file changes.
                            let _ = std::fs::write(&none, b"");
                            None
                        }
                    }
                }
            }
            None => None,
        };
        if let Some(image) = image {
            out.insert(pkg.fingerprint.clone(), image);
        }
    }
    if let Ok(entries) = std::fs::read_dir(cache_dir) {
        for path in entries.flatten().map(|e| e.path()) {
            if !used.contains(&path) {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    out
}

/// An icon as square RGBA pixels.
pub struct Rgba {
    pub size: u32,
    pub pixels: Vec<u8>,
}

#[cfg(windows)]
fn save_png(path: &Path, icon: &Rgba) -> anyhow::Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let file = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
        let mut encoder = png::Encoder::new(file, icon.size, icon.size);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header()?.write_image_data(&icon.pixels)?;
    }
    std::fs::rename(tmp, path)?;
    Ok(())
}

#[cfg(not(windows))]
fn save_png(_path: &Path, _icon: &Rgba) -> anyhow::Result<()> {
    anyhow::bail!("icons are extracted on Windows only")
}

/// Extracts one icon from an exe, dll or ico file at [`SIZE`] pixels.
#[cfg(windows)]
pub fn extract(file: &Path, index: i32) -> Option<Rgba> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON, PrivateExtractIconsW};
    // The API takes a MAX_PATH buffer.
    let wide: Vec<u16> = file.as_os_str().encode_wide().collect();
    if wide.len() >= 260 {
        return None;
    }
    let mut buf = [0u16; 260];
    buf[..wide.len()].copy_from_slice(&wide);
    let mut icon: HICON = std::ptr::null_mut();
    let mut id = 0u32;
    let size = SIZE as i32;
    let n = unsafe { PrivateExtractIconsW(buf.as_ptr(), index, size, size, &mut icon, &mut id, 1, 0) };
    if n == 0 || n == u32::MAX || icon.is_null() {
        return None;
    }
    let rgba = unsafe { icon_pixels(icon) };
    unsafe { DestroyIcon(icon) };
    rgba
}

#[cfg(not(windows))]
pub fn extract(_file: &Path, _index: i32) -> Option<Rgba> {
    None
}

/// The icon Explorer shows for a shortcut (its target's), at the system's
/// large icon size, without the shortcut arrow.
#[cfg(windows)]
pub fn extract_shortcut(lnk: &Path) -> Option<Rgba> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
    use windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon;
    let wide: Vec<u16> = lnk.as_os_str().encode_wide().chain([0]).collect();
    let mut info: SHFILEINFOW = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        SHGetFileInfoW(
            wide.as_ptr(),
            0,
            &mut info,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        )
    };
    if ok == 0 || info.hIcon.is_null() {
        return None;
    }
    let rgba = unsafe { icon_pixels(info.hIcon) };
    unsafe { DestroyIcon(info.hIcon) };
    rgba
}

#[cfg(not(windows))]
pub fn extract_shortcut(_lnk: &Path) -> Option<Rgba> {
    None
}

/// COM for the shell calls, for as long as the icon job runs.
#[cfg(windows)]
pub(crate) mod com {
    use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

    pub struct Apartment(bool);

    impl Apartment {
        pub fn enter() -> Apartment {
            // S_OK or S_FALSE: initialized here, so uninitialize on drop.
            let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
            Apartment(hr >= 0)
        }
    }

    impl Drop for Apartment {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }
}

/// The icon's colour bitmap as RGBA. Old icons without alpha get it from
/// their mask.
#[cfg(windows)]
unsafe fn icon_pixels(icon: windows_sys::Win32::UI::WindowsAndMessaging::HICON) -> Option<Rgba> {
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject,
        GetDIBits, GetObjectW, HBITMAP,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};

    let mut info: ICONINFO = unsafe { std::mem::zeroed() };
    if unsafe { GetIconInfo(icon, &mut info) } == 0 {
        return None;
    }
    let free = |info: &ICONINFO| unsafe {
        if !info.hbmColor.is_null() {
            DeleteObject(info.hbmColor);
        }
        if !info.hbmMask.is_null() {
            DeleteObject(info.hbmMask);
        }
    };
    if info.hbmColor.is_null() {
        // Monochrome icon: rare, and the letter avatar looks better.
        free(&info);
        return None;
    }
    let mut bitmap: BITMAP = unsafe { std::mem::zeroed() };
    let got =
        unsafe { GetObjectW(info.hbmColor, std::mem::size_of::<BITMAP>() as i32, (&mut bitmap as *mut BITMAP).cast()) };
    let (w, h) = (bitmap.bmWidth, bitmap.bmHeight);
    if got == 0 || w <= 0 || w != h || w > 512 {
        free(&info);
        return None;
    }
    let read = |bmp: HBITMAP| -> Option<Vec<u8>> {
        let mut header: BITMAPINFO = unsafe { std::mem::zeroed() };
        header.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down rows
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..unsafe { std::mem::zeroed() }
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let dc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
        let lines = unsafe { GetDIBits(dc, bmp, 0, h as u32, px.as_mut_ptr().cast(), &mut header, DIB_RGB_COLORS) };
        unsafe { DeleteDC(dc) };
        (lines == h).then_some(px)
    };
    let Some(mut px) = read(info.hbmColor) else {
        free(&info);
        return None;
    };
    if px.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
        // No alpha channel: opaque where the mask is black.
        let mask = if info.hbmMask.is_null() { None } else { read(info.hbmMask) };
        for (i, p) in px.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let transparent = mask.as_ref().is_some_and(|m| m[i * 4] != 0);
            p[3] = if transparent { 0 } else { 255 };
        }
    }
    free(&info);
    // BGRA → RGBA.
    for p in px.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    Some(Rgba { size: w as u32, pixels: px })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("am-icons-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn env_expansion() {
        // SAFETY: tests in this module do not read this variable concurrently.
        unsafe { std::env::set_var("AM_ICON_TEST", "C:/Apps") };
        assert_eq!(expand_env("%AM_ICON_TEST%/x.exe"), "C:/Apps/x.exe");
        assert_eq!(expand_env("%AM_UNSET_VAR%/x"), "%AM_UNSET_VAR%/x");
        assert_eq!(expand_env("100% sure"), "100% sure");
    }

    #[test]
    fn program_in_install_folder() {
        let dir = temp_dir("guess");
        for name in ["unins000.exe", "Code.exe", "CodeHelper.exe", "readme.txt"] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        assert_eq!(guess_exe(&dir, "Code").unwrap().file_name().unwrap(), "Code.exe");
        // "Visual Studio Code": no name matches, and two programs remain.
        std::fs::write(dir.join("bootstrap.exe"), b"").unwrap();
        assert_eq!(guess_exe(&dir, "Visual Studio Code"), None);
        std::fs::remove_file(dir.join("bootstrap.exe")).unwrap();
        // The only program besides helpers.
        assert_eq!(guess_exe(&dir, "Visual Studio Code").unwrap().file_name().unwrap(), "Code.exe");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn msix_logo_variants() {
        let root = temp_dir("msix");
        std::fs::create_dir_all(root.join("Assets")).unwrap();
        std::fs::write(
            root.join("AppxManifest.xml"),
            r#"<Package><Properties><Logo>Assets\StoreLogo.png</Logo></Properties>
               <uap:VisualElements Square150x150Logo="Assets\Big.png" Square44x44Logo="Assets\Small.png" /></Package>"#,
        )
        .unwrap();
        for name in [
            "Small.targetsize-16.png",
            "Small.targetsize-48.png",
            "Small.targetsize-96.png",
            "Small.targetsize-256.png",
            "Small.targetsize-256_contrast-black.png",
            "Small.scale-100.png",
        ] {
            std::fs::write(root.join("Assets").join(name), b"").unwrap();
        }
        assert_eq!(msix_logo(&root).unwrap().file_name().unwrap(), "Small.targetsize-96.png");
        assert_eq!(msix_variant_size("scale-200"), Some(88));
        assert_eq!(msix_variant_size("targetsize-48_altform-unplated"), Some(48));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn sources_in_order() {
        let dir = temp_dir("sources");
        std::fs::write(dir.join("App.exe"), b"").unwrap();
        std::fs::write(dir.join("app.ico"), b"").unwrap();
        let mut pkg = Package { name: "App".into(), install_location: Some(dir.clone()), ..Default::default() };
        let (msix, none) = (Msix::default(), Shortcuts::default());
        assert_eq!(source_for(&pkg, &msix, &none), Some(Source::Resource { file: dir.join("App.exe"), index: 0 }));
        pkg.icon_path = Some(dir.join("app.ico"));
        pkg.icon_index = 0;
        assert_eq!(source_for(&pkg, &msix, &none), Some(Source::Resource { file: dir.join("app.ico"), index: 0 }));
        // A DisplayIcon that no longer exists falls back to the folder.
        pkg.icon_path = Some(dir.join("gone.exe"));
        assert_eq!(source_for(&pkg, &msix, &none), Some(Source::Resource { file: dir.join("App.exe"), index: 0 }));

        // Nothing recorded: a Start menu shortcut with the app's name.
        let menu = dir.join("Start Menu");
        std::fs::create_dir_all(menu.join("ArtCraft")).unwrap();
        std::fs::write(menu.join("ArtCraft").join("ArtCraft Launcher.lnk"), b"").unwrap();
        std::fs::write(menu.join("Uninstall ArtCraft Launcher.lnk"), b"").unwrap();
        std::fs::write(menu.join("Blockbench.lnk"), b"").unwrap();
        let shortcuts = Shortcuts::scan(std::slice::from_ref(&menu));
        let bare = |name: &str| Package { name: name.into(), ..Default::default() };
        assert_eq!(
            source_for(&bare("ArtCraft Launcher"), &msix, &shortcuts),
            Some(Source::Shortcut(menu.join("ArtCraft").join("ArtCraft Launcher.lnk")))
        );
        assert_eq!(
            source_for(&bare("Blockbench 5.2.4"), &msix, &shortcuts),
            Some(Source::Shortcut(menu.join("Blockbench.lnk")))
        );
        assert_eq!(source_for(&bare("Something Else"), &msix, &shortcuts), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Builds a `.lnk`: header, optional LinkInfo with a local path, and an
    /// optional Unicode icon location.
    fn lnk(target: Option<&str>, icon: Option<&str>, index: i32) -> Vec<u8> {
        let mut flags = 0x80u32; // IsUnicode
        if target.is_some() {
            flags |= 0x2;
        }
        if icon.is_some() {
            flags |= 0x40;
        }
        let mut out = vec![0u8; 76];
        out[0..4].copy_from_slice(&0x4Cu32.to_le_bytes());
        out[20..24].copy_from_slice(&flags.to_le_bytes());
        out[56..60].copy_from_slice(&index.to_le_bytes());
        if let Some(t) = target {
            // LinkInfo with a 0x1C header and the ANSI local base path after it.
            let path: Vec<u8> = t.bytes().chain([0]).collect();
            let size = 0x1C + path.len() as u32;
            let mut info = Vec::new();
            for v in [size, 0x1C, 0x1, 0, 0x1C, 0, 0] {
                info.extend_from_slice(&v.to_le_bytes());
            }
            info.extend_from_slice(&path);
            out.extend_from_slice(&info);
        }
        if let Some(i) = icon {
            let units: Vec<u16> = i.encode_utf16().collect();
            out.extend_from_slice(&(units.len() as u16).to_le_bytes());
            out.extend(units.iter().flat_map(|u| u.to_le_bytes()));
        }
        out.extend_from_slice(&0u32.to_le_bytes()); // terminal block
        out
    }

    #[test]
    fn shortcut_icons() {
        let both = lnk(Some(r"C:\App\app.exe"), Some(r"%ProgramFiles%\App\app.ico"), 3);
        assert_eq!(shortcut_icon(&both), Some((PathBuf::from(r"%ProgramFiles%\App\app.ico"), 3)));
        let target_only = lnk(Some(r"C:\App\app.exe"), None, 7);
        assert_eq!(shortcut_icon(&target_only), Some((PathBuf::from(r"C:\App\app.exe"), 0)));
        assert_eq!(shortcut_icon(&lnk(None, None, 0)), None);
        assert_eq!(shortcut_icon(b"not a shortcut"), None);
        // Cut short anywhere: no panic.
        for end in 0..both.len() {
            let _ = shortcut_icon(&both[..end]);
        }
    }

    #[test]
    fn msix_packages_matched_by_winget_id_or_name() {
        let mut msix = Msix::default();
        msix.add("Canva.Affinity_3.2.3.4646_x64__8a0j1tnjnt4a4", PathBuf::from("/apps/affinity"), Some("Affinity"));
        msix.add(
            "Microsoft.DesktopAppInstaller_1.30.320.0_x64__8wekyb3d8bbwe",
            PathBuf::from("/apps/installer"),
            Some("ms-resource:appDisplayName"),
        );
        let pkg = |fp: &str, id: &str, name: &str| Package {
            fingerprint: fp.into(),
            source_id: id.into(),
            name: name.into(),
            ..Default::default()
        };
        let root = |p: &Package| msix.root_for(p).cloned();
        assert_eq!(root(&pkg("winget:Canva.Affinity", "Canva.Affinity", "Affinity")), Some("/apps/affinity".into()));
        assert_eq!(root(&pkg("winget:Other.Id", "Other.Id", "Affinity")), Some("/apps/affinity".into()));
        assert_eq!(
            root(&pkg("msix:Microsoft.DesktopAppInstaller_8wekyb3d8bbwe", "", "App Installer")),
            Some("/apps/installer".into())
        );
        // Localized display names are not matched.
        assert_eq!(root(&pkg("winget:Microsoft.AppInstaller", "Microsoft.AppInstaller", "App Installer")), None);
        assert_eq!(root(&pkg("arp:user:Affinity", "", "Affinity")), None);
    }

    /// Windows' own programs have icons: extract and cache one.
    #[cfg(windows)]
    #[test]
    fn extracts_and_caches_a_system_icon() {
        let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
        let notepad = Path::new(&windir).join("System32").join("notepad.exe");
        let icon = extract(&notepad, 0).expect("notepad has an icon");
        assert_eq!(icon.size, SIZE);
        assert!(icon.pixels.as_chunks::<4>().0.iter().any(|p| p[3] > 200), "some pixels are (nearly) opaque");
        assert!(icon.pixels.as_chunks::<4>().0.iter().any(|p| p[3] == 0), "the corners are transparent");

        let cache = temp_dir("cache");
        std::fs::write(cache.join("stale.png"), b"").unwrap();
        let pkg = Package {
            fingerprint: "arp:user:notepad".into(),
            name: "Notepad".into(),
            icon_path: Some(notepad),
            ..Default::default()
        };
        let icons = resolve(std::slice::from_ref(&pkg), &cache);
        let png = icons.get("arp:user:notepad").expect("icon resolved");
        assert!(png.starts_with(&cache) && png.is_file());
        assert!(!cache.join("stale.png").exists(), "unused cache files are removed");
        // Cached: the same file again.
        assert_eq!(resolve(&[pkg], &cache).get("arp:user:notepad"), Some(png));
        std::fs::remove_dir_all(&cache).unwrap();
    }
}
