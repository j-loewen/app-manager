//! Installing a portable app from a ZIP: extract next to the target, carry
//! over the files the user wants to keep, then swap folders. If the swap
//! fails (the app is still running and holds its files open), the old
//! version is put back.

use anyhow::Context;
use std::fs;
use std::path::{Path, PathBuf};

fn sibling(target: &Path, suffix: &str) -> anyhow::Result<PathBuf> {
    let parent = target.parent().context("the target folder has no parent folder")?;
    let name = target.file_name().context("the target folder has no name")?.to_string_lossy();
    Ok(parent.join(format!(".{name}.{suffix}")))
}

fn remove_dir_if_exists(dir: &Path) -> std::io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// When the archive holds a single folder (`app-1.2/…`), use its contents.
pub(crate) fn content_root(staging: &Path) -> anyhow::Result<PathBuf> {
    let entries: Vec<_> = fs::read_dir(staging)?.collect::<Result<_, _>>()?;
    if entries.len() == 1 && entries[0].file_type()?.is_dir() {
        return Ok(entries[0].path());
    }
    Ok(staging.to_path_buf())
}

pub(crate) fn walk(dir: &Path, base: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            walk(&path, base, out)?;
        } else if let Ok(rel) = path.strip_prefix(base) {
            out.push(rel.to_path_buf());
        }
    }
    Ok(())
}

pub fn install_zip(archive: &Path, target: &Path, keep: &[String]) -> anyhow::Result<()> {
    let staging = sibling(target, "am-new")?;
    let backup = sibling(target, "am-old")?;
    remove_dir_if_exists(&staging)?;
    fs::create_dir_all(&staging)?;

    let file = fs::File::open(archive)?;
    let mut zip = zip::ZipArchive::new(file).context("the download is not a valid ZIP file")?;
    zip.extract(&staging).context("could not extract the ZIP file")?;
    let root = content_root(&staging)?;

    // Carry over the files to keep (settings, data) from the current version.
    if target.exists() && !keep.is_empty() {
        let mut set = globset::GlobSetBuilder::new();
        for k in keep.iter().filter(|k| !k.trim().is_empty()) {
            set.add(globset::GlobBuilder::new(k.trim()).case_insensitive(true).literal_separator(false).build()?);
        }
        let set = set.build()?;
        let mut files = Vec::new();
        walk(target, target, &mut files)?;
        for rel in files {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if set.is_match(&rel_str) {
                let dest = root.join(&rel);
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::copy(target.join(&rel), dest)?;
            }
        }
    }

    remove_dir_if_exists(&backup)?;
    if target.exists() {
        fs::rename(target, &backup)
            .with_context(|| format!("could not replace {} — close the app and try again", target.display()))?;
    } else if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Err(e) = fs::rename(&root, target) {
        if backup.exists() {
            let _ = fs::rename(&backup, target);
        }
        return Err(e).with_context(|| format!("could not move the new version into {}", target.display()));
    }
    let _ = remove_dir_if_exists(&backup);
    let _ = remove_dir_if_exists(&staging);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn make_zip(path: &Path, files: &[(&str, &str)]) {
        let mut w = zip::ZipWriter::new(fs::File::create(path).unwrap());
        for (name, body) in files {
            w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        w.finish().unwrap();
    }

    #[test]
    fn replaces_folder_and_keeps_config() {
        let base = std::env::temp_dir().join(format!("am-zip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let target = base.join("Tool");
        fs::create_dir_all(target.join("cfg")).unwrap();
        fs::write(target.join("tool.exe"), "old").unwrap();
        fs::write(target.join("old.dll"), "old").unwrap();
        fs::write(target.join("cfg").join("settings.ini"), "mine").unwrap();

        let archive = base.join("tool-2.0.zip");
        make_zip(&archive, &[("tool-2.0/tool.exe", "new"), ("tool-2.0/cfg/settings.ini", "default")]);
        install_zip(&archive, &target, &["cfg/*".into()]).unwrap();

        assert_eq!(fs::read_to_string(target.join("tool.exe")).unwrap(), "new");
        assert_eq!(fs::read_to_string(target.join("cfg").join("settings.ini")).unwrap(), "mine");
        assert!(!target.join("old.dll").exists());
        assert!(!sibling(&target, "am-old").unwrap().exists());
        assert!(!sibling(&target, "am-new").unwrap().exists());

        // Fresh install into a folder that does not exist yet, flat archive.
        let fresh = base.join("Fresh");
        let flat = base.join("flat.zip");
        make_zip(&flat, &[("a.exe", "1"), ("b.txt", "2")]);
        install_zip(&flat, &fresh, &[]).unwrap();
        assert!(fresh.join("a.exe").exists() && fresh.join("b.txt").exists());
        fs::remove_dir_all(&base).unwrap();
    }
}
