<img src="https://raw.githubusercontent.com/j-loewen/app-manager/main/crates/app/ui/app-icon.svg" alt="" width="96" height="96">

# App Manager

[![CI](https://github.com/j-loewen/app-manager/actions/workflows/ci.yml/badge.svg)](https://github.com/j-loewen/app-manager/actions/workflows/ci.yml)

Keeps installed apps up to date from WinGet, Scoop, Chocolatey, cargo, npm, pip and GitHub releases, in Rust with a Slint (Fluent) UI. Windows first; Linux is on hold until Windows is complete.

What is different from other WinGet front ends: when an app is matched to the wrong package (for example a self-built `Magpie` matched to `newdee.Magpie`), **Edit entry** lets you unlink it, link it to a GitHub repo or another WinGet id, Scoop app or Chocolatey package, rename it, and choose how its version is read. The correction is stored by the app's registry identity, so it survives rescans and updates.

> [!NOTE]
> **App Manager is built with AI.** Almost all of its code, tests and documentation were written by an AI coding assistant ([Claude Code](https://claude.com/claude-code)), directed by a human maintainer. Nothing here has been reviewed or audited by an independent professional, including the parts that download and run installers, some with administrator rights. If that matters to you, read [how App Manager is made](https://github.com/j-loewen/app-manager/blob/main/docs/how-it-is-made.md) before you use it.

## Run

```sh
cargo run -p app-manager            # debug
cargo build --release               # target/release/app-manager.exe
cargo test --workspace
cargo run -p am-sources --example smoke [owner/repo]   # live check of every source + GitHub on this PC
cargo test -p am-sources -- --ignored                  # live WinGet search and install checks
```

Debug builds read `APP_MANAGER_HOME`: with it set, settings, database, cache and the single-instance lock live in that folder, so a test run never touches your real profile or the running App Manager.

## Starting apps

Apps that can be started have a **▶** button on their entry and **Open** at the top of their ⋯ menu. Double-click still opens Edit entry.
- **Store (MSIX) apps** start by their app ID, as the Start menu does.
- **Other apps** start through their Start menu shortcut. If there is none, they start through their program: the one the registry names, or the matching program in the install folder.
- **Never started:**
  - command-line tools (console programs, and cargo, npm and pip packages);
  - setups, uninstallers and redistributables;
  - programs inside Windows' own folders.

## Autostart

**Autostart** shows what starts when you sign in to Windows, wherever it is configured:

| Place | Switch off | Remove |
|---|---|---|
| Registry (`Run`), yours and for all users | As Task Manager does it | Deletes the entry |
| Startup folder, yours and for all users | As Task Manager does it | Moves the file to the Recycle Bin |
| Store apps | As Task Manager does it | Not possible; Windows only lets them be switched off |
| Scheduled tasks that run at sign-in or when the PC starts (Task Manager does not list these) | Disables the task | Deletes the task |
| Registry (`RunOnce`) and group policies | Only shown | Only shown |

- An app can have several entries; each is shown with its place. Removing an entry never uninstalls the app, and some apps create their entry again.
- **Show system apps** adds what is part of Windows, mostly scheduled tasks. These entries are marked "System app"; they can be switched off after a warning, but not removed.
- **Add app** takes an installed app, or a program, script or shortcut you browse to, with optional arguments. It puts a shortcut into your Startup folder. If the app already has an entry that is switched off, that one is switched on instead.
- Windows asks for an administrator only when an entry needs it: those for all users and some scheduled tasks.
- Changes are listed in History. Windows services are not shown.

## Filter

The filter button in the footer chooses which apps **Installed** and **Updates** show:
- one checkbox per source: WinGet (with Microsoft Store apps), the package managers that are installed or have apps, and GitHub while it is turned on;
- **No update source**, off by default. Apps that nothing can update (the "Local" ones) stay out of the way until you turn it on, or link one to a source with Edit entry;
- **Show hidden and ignored apps.**

The choice is saved. The footer shows how many apps the filter leaves out, the sidebar counts follow it, and **Update all** updates only the apps it shows. **Ignored & hidden** lists everything, whatever the filter.

## Settings

**General** has App Manager's own updates, the theme, automatic checks, background and tray, and export/import of your corrections.

**Sources** has a card for each source, with its switch and options:

| Source | Options |
|---|---|
| All package managers and GitHub | **Updates:** like the general setting, install automatically, or only show them. An app's own choice in Edit entry wins. |
| WinGet | **Install new apps for:** what the package prefers, only me (`--scope user`) or all users (`--scope machine`). Used by Explore and lists. |
| Microsoft Store / MSIX | Show MSIX packages (off by default; many are part of Windows). |
| Scoop | Update Scoop and its buckets before checking (at most once an hour). |
| Chocolatey | Offer pre-release versions (`--pre`). |
| GitHub | The token, and what new GitHub apps start with: the folder for portable apps (default `%LOCALAPPDATA%\Programs`), Start menu and Desktop shortcuts, pre-releases, checksum verification. The install dialog and Edit entry can change them per app. |

## Layout

| Crate | Contents |
|---|---|
| `crates/core` (`am-core`) | Model, version comparison, identity and overrides, settings (TOML), SQLite storage |
| `crates/sources` (`am-sources`) | Registry scan, WinGet CLI and table parser, Scoop, Chocolatey, cargo, npm, pip, GitHub releases, installers (EXE/MSI/MSIX/ZIP), merge, update engine |
| `crates/app` (`app-manager`) | Slint UI (`ui/*.slint`) and the glue in `src/` |

Data lives in `%LOCALAPPDATA%\AppManager\data` (database, logs) and `%APPDATA%\AppManager\config\settings.toml`.

## GitHub apps

- **Edit entry → Source: GitHub releases** links an installed app to a repo. Its version stays the registry version.
- **Add GitHub app** installs an app from a repo's latest release (see below). **Already installed? Track it** in that dialog only adds an app App Manager does not find (portable ZIP). Its version is the one App Manager installed last.
- EXE installers with empty arguments are checked: Inno Setup, NSIS and WiX installers get their silent switches. Other installers run as they are and may show their own window.
- Asset pattern: a glob such as `magpie-*-setup.exe`, or `re:` + regex. Left empty, the asset is picked by install type and CPU architecture.
- Downloads are checked against `SHA256SUMS`, `checksums.txt` or `<asset>.sha256` when the release has one.
- A GitHub token (Settings → Sources → GitHub) raises the API limit from 60 to 5000 requests per hour. It is optional: without one, your own GitHub apps are still added and updated.
- **Where the token is kept:** in Windows Credential Manager (a generic credential named `AppManager/github`), not in `settings.toml`. A token left in the settings file by an older version is moved there at the next start.
- **Settings → Sources → GitHub** turns GitHub off. Then:
  - links to repos are kept, but the apps update through their other source (or not at all);
  - apps added only from GitHub are hidden;
  - "Add GitHub app", GitHub in the app filter, the token field and GitHub on Explore go away;
  - GitHub apps in lists show "GitHub is off".

## Installing from GitHub

**Add GitHub app** looks up a repo (`owner/repo` or its link) and lists the downloads of the latest release that fit this PC. Builds for other systems or CPUs, checksum files and debug symbols are left out. Setup programs come first, then MSI, MSIX, plain programs (`.exe`) and ZIP archives. The download's name becomes the asset pattern, with the version replaced by `*`, so later updates find the same file.

- **Installers** (EXE, MSI) can be given a folder. App Manager passes it to Inno Setup (`/DIR=`), NSIS (`/D=`) and MSI (`INSTALLDIR`). Other installers use their default. The app's new "Installed apps" entry is linked to the repo.
- **Portable apps** (ZIP, or an `.exe` copied as it is) go into a new or empty folder, by default `%LOCALAPPDATA%\Programs\<Name>`. Updates replace the files in the same place, so the shortcuts keep working.
  - Start menu and Desktop shortcuts are optional.
  - **List in Windows Installed apps** writes a per-user Uninstall entry (`HKCU\…\Uninstall\AppManager.GitHub.<owner>.<repo>`). Windows then shows the app with its version, and uninstalling it there runs `app-manager.exe --uninstall <id>`.
  - Uninstalling deletes the folder, the shortcuts and the entry. If the app is running, App Manager asks you to close it first.
- An `.exe` that turns out to be an installer is run as one, into the chosen folder.

## Explore

**Explore**, at the top of the sidebar, finds Windows apps on GitHub, ranked by stars, and searches WinGet.

- **Shelves:** "Popular" covers repos with the `windows` topic. "Recently released" and topic shelves (Productivity, Utilities, Developer tools, Customization, Tweaks, Privacy, Security, Audio, Video, Games) narrow it down.
- **Search:** typing searches GitHub and WinGet at once. WinGet results get their own section and install through WinGet.
- **Browsing GitHub needs a GitHub token** (Settings → Sources → GitHub). One GraphQL search also returns each repo's latest release, and repos without a download for this PC are left out.
- **Without a token**, Explore searches WinGet only. GitHub's search without a token can't tell which repos have a Windows download, so most of its results could not be installed.
- **Spam filter:** results leave out repos younger than 90 days and repos whose name or description reads like a piracy lure (crack, keygen, activator, "free download"…). Fake "pro" versions of paid apps with bought stars are common in GitHub search.
- Results are cached for 6 hours in `%LOCALAPPDATA%\AppManager\cache\explore`. If GitHub's limit is reached, the last result is shown together with the time the limit resets.
- Apps that are already installed show **Installed**, or **Update** when an update is waiting.

## Lists

Lists collect apps you want together, for example for a new PC. They are in the sidebar under **LISTS**.

- **Adding apps:** use "Add to list…" in an app's ⋯ menu, or **+** on an Explore card or WinGet result. To add any GitHub repo without installing it, look it up in **Add GitHub app**, pick the download and settings, and press **Add to list…**. A folder left at the default is not saved, so each PC uses its own default. Lists hold WinGet packages and GitHub apps. GitHub apps keep their install settings: download pattern, install type, folder and shortcuts.
- **List page:** shows each app as Installed, Update or Install. **Install missing** installs everything not yet installed, after one confirmation. GitHub apps without saved settings use the best download, and portable apps go to `%LOCALAPPDATA%\Programs\<App>`. Install on a single GitHub app without saved settings opens the install dialog instead.
- **Sharing:** **Export…** saves `<name>.applist.json`. Folders are written with variables such as `%LOCALAPPDATA%`, so they work for other users. **New list** can import a file, or a URL (http or https, at most 1 MB).
- **Imports are checked first:** a preview shows the apps before the list is added. Invalid entries are dropped. Folders are only kept under `%LOCALAPPDATA%`, `%APPDATA%`, `%USERPROFILE%` or `%PROGRAMFILES%`. Importing installs nothing.

```json
{
  "format": "app-manager-list",
  "version": 1,
  "name": "New PC",
  "apps": [
    { "source": "winget", "id": "Mozilla.Firefox", "name": "Firefox" },
    { "source": "github", "repo": "ventoy/Ventoy", "name": "Ventoy", "install_as": "portable", "desktop": true }
  ]
}
```

## Your corrections

**Settings → Your corrections** exports every edited entry and added GitHub app to a JSON file, for a backup or another PC.

**Import…** shows first what the file would change:
- Each app is marked **New**, **Changed** (with the old and new values) or **Already the same**.
- Only the checked apps are imported.
- Entries whose version check runs a command are marked with a warning and are not checked by default, because importing them makes App Manager run that command.
- Corrections that already exist keep this PC's "last installed version".

## Scoop and Chocolatey

Both are found automatically and can be turned off in Settings → Sources.

- **Scoop:** apps and versions are read from Scoop's folders, and the latest versions from the local bucket manifests. A check runs `scoop update` (Scoop and its buckets) at most once an hour. Held apps (`scoop hold`) show no updates. Apps installed with `--global` ask for administrator approval when updated.
- **Chocolatey:** packages are read from its `lib` folder, and updates from `choco outdated`. Chocolatey records which registry entries a package created, so an app installed through Chocolatey shows up once, as that registry entry, and updates through Chocolatey rather than WinGet. Pinned packages show no updates.
- Chocolatey changes need administrator rights. All Chocolatey updates of one run go through one elevated `choco upgrade`, so Windows asks once. Scheduled auto-updates skip every update that would ask for administrator approval (Chocolatey, global Scoop apps, pip for a Python installed for all users) unless App Manager runs as administrator, because nobody is there to approve the prompt.

## cargo, npm and pip

Developer package managers, each with a card in Settings → Sources. The app filter lists a package manager when it is installed or has apps.

- **cargo:** binaries installed with `cargo install`, read from `~/.cargo/.crates2.json`. Latest versions come from the crates.io sparse index. An update runs `cargo install` again with the same features, building from source. Crates from git, a path or another registry show no updates.
- **npm:** global packages (`npm ls -g`), with updates from `npm outdated -g`. An update runs `npm install -g <name>@latest`.
- **pip:** top-level packages of the default Python (`pip list --not-required`), so dependencies stay out of the list. Updates come from `pip list --outdated`. On Windows, the `py` launcher picks the interpreter, which avoids the Microsoft Store `python.exe` stub. Before a change, App Manager asks Python where the package's files go and checks that it can write there, the scripts folder included. A Python installed for all users (such as Chocolatey's `C:\Python315`) gets one administrator prompt per run. Packages in the user site are updated with `--user`.

## Running apps

Before an update, App Manager looks for the app's running processes: executables in its install, icon, uninstaller or ZIP folder, its MSIX package folder, or (when no folder is known) an executable named like the app. If any run, it asks to **Close and update** (close politely, end the app after 6 s, open it again afterwards), **Update anyway**, or skip the running apps. Scheduled auto-updates never close apps; running apps wait for the next check. After every update the version is checked again, and an update that only finishes after a restart is shown as such.

## Operations

Every install, update and uninstall goes into the operations queue. The footer shows what is running, waiting or failed (for example "1 running · 1 failed"); clicking it lists each operation with its progress:

- **Cancel** removes a waiting operation. A running GitHub download can be cancelled too, and its partial file is deleted. Installers are not stopped once they run.
- **Retry** runs a failed or cancelled operation again; an update asks about running apps again first.
- **Show log** shows the operation's output.

Installers run one at a time, because Windows installers block each other. GitHub downloads run side by side (three at a time) before that. Failures from WinGet and Windows Installer say what happened in a sentence ("The app is running. Close it, then try again.") with the exit code.

- **Progress:** WinGet operations show their step (downloading, verifying, installing), with a progress bar while the download runs.
- **Fewer prompts:** when Update all includes two or more WinGet apps installed for all users, they are updated in one elevated run, so Windows asks for administrator approval once. Each app still gets its own result and log. Chocolatey updates are batched the same way.
- **Error notices** give the first line of what went wrong and a **Show log** button for the details. When several updates fail, the button opens the operations list instead.

## Keyboard

| Key | Action |
|---|---|
| Ctrl+F | Search (Esc clears it) |
| F5 | Check for updates |
| Ctrl+U | Update all |
| ↑ ↓ (and ← → in the tile views), Home, End | Select an app |
| Enter | Open the selected app's menu; Tab moves through it, Enter picks, Esc closes |
| Delete | Hide the selected app, or show it again on Ignored & hidden |

Buttons, list rows and menu entries carry labels for screen readers.

## App icons (Windows)

Apps show their own icons. For each app, App Manager uses the first of these that exists:
1. An MSIX package's logo; apps that WinGet matched to a store id are found by package name.
2. The registry's `DisplayIcon`, or an MSI product's `ProductIcon`.
3. The program in the install folder whose name matches the app.
4. A Start menu shortcut with the app's name.

Icons are extracted once at 64 px and cached as PNG files in `%LOCALAPPDATA%\AppManager\cache\icons`. An updated program gets its new icon. Apps without an icon keep the letter avatar.

## Tray and background (Windows)

- Closing the window hides App Manager to the tray, so scheduled checks and automatic updates go on. The tray menu has Open, Check for updates, Update all and Quit; a left click opens the window. "Close button" in Settings turns this off.
- "Start with Windows" in Settings starts App Manager in the tray when you sign in (`app-manager.exe --background`, in the `HKCU\…\Run` key); it is the same switch as on the Autostart page and in Task Manager. The first check runs 90 seconds after sign-in.
- While the window is hidden or minimized, a toast announces new updates (each version once) and the results of automatic updates. Clicking it opens the Updates page.
- Only one App Manager runs per user: starting it again shows the running one. `app-manager.exe --quit` asks the running one to exit; the installer uses it before an upgrade and on uninstall.

## Updating App Manager

App Manager looks for new versions of itself 20 seconds after it starts and then twice a day; you can turn this off in Settings → App Manager. A new version shows up in the sidebar and in Settings, and as a notification while the window is away. Every download is checked against the release's `SHA256SUMS`. How it updates depends on how it was installed:

| Installed with | Update |
|---|---|
| MSI | The new MSI installs over the old version, showing only its progress, and starts App Manager again (`msiexec /i … /passive RELAUNCH=1`). No administrator prompt. |
| ZIP | The running `app-manager.exe` is renamed to `app-manager.exe.old`, the new files are copied in, and the new version starts; the `.old` file is deleted on its next start. Needs a folder App Manager can write to. |
| Built from source | Only tells you about the new version. |

**App Manager in its own list:** if you track App Manager as a GitHub app (`j-loewen/app-manager`), its entry shows the version that is running. Its **Update** button starts the self-update above, because an app cannot replace the folder it runs from. Update all and automatic updates leave it out.

## Status

Phase 1 (shell, themes, views) and phase 2 (WinGet, registry, GitHub, overrides, manual and automatic updates, history) are implemented, and so is phase 3 (Scoop, Chocolatey, cargo, npm, pip). Phase 5 (tray, autostart, notifications, app icons, self-update) is implemented too. Linux sources are phase 4. Windows packages (MSI and ZIP) are built on every release.

## Install

Download **`app-manager-<version>-x64.msi`** from the [latest release](https://github.com/j-loewen/app-manager/releases/latest) and double-click it. It installs for your user, without an administrator prompt. For Windows 10 or later, x64.

The MSI is not signed, so Windows may warn that the publisher is unknown. To go on, choose **More info → Run anyway**.

| Package | How to install |
|---|---|
| `app-manager-<version>-x64.msi` | Double-click it. Installs into `%LOCALAPPDATA%\Programs\App Manager`. Silent: `msiexec /i <file> /qn`; another folder: add `INSTALLFOLDER="D:\Apps\App Manager"`. |
| `app-manager-<version>-windows-x64.zip` | Portable: unzip anywhere and run `app-manager.exe`. |

Both use the same data folder, `%LOCALAPPDATA%\AppManager`, so you can switch between them without losing settings or corrections. Uninstalling keeps that folder.

**Coming from `setup.exe` (0.3.x or older):** those copies cannot update themselves to the MSI. Uninstall the old version in Windows Settings → Apps → Installed apps, then run the MSI. Your settings are kept. "Start with Windows" has to be turned on again.

`SHA256SUMS` lists the checksums of all files.

## Releases

Pushing a tag `v<version>` that matches the version in `Cargo.toml` runs the tests, builds the packages above with [packaging/windows/package.ps1](packaging/windows/package.ps1) and publishes them as a GitHub release. Tags with a suffix, such as `v0.2.0-rc.1`, become prereleases.

```sh
git tag v0.1.0
git push origin v0.1.0
```

To package locally, build the release, then run `./packaging/windows/package.ps1`. The MSI ([app-manager.wxs](packaging/windows/app-manager.wxs)) needs WiX 5 and two extensions:

```sh
dotnet tool install --global wix --version 5.0.2
wix extension add -g WixToolset.UI.wixext/5.0.2
wix extension add -g WixToolset.Util.wixext/5.0.2
```

After changing `crates/app/ui/app-icon.svg`, regenerate the exe icon, the notification icon and the installer images with `cargo run --manifest-path packaging/icons/Cargo.toml`.

## License

GNU Affero General Public License v3.0, see [LICENSE](LICENSE).
