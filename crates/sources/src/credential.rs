//! Secrets in Windows Credential Manager (generic credentials of the
//! signed-in user), so the GitHub token is not stored in settings.toml.
//! Other systems keep it in the settings file.

/// Whether secrets go to the credential store on this system.
pub const SUPPORTED: bool = cfg!(windows);

/// The secret stored under `target`, if any.
pub fn read(target: &str) -> Option<String> {
    imp::read(target)
}

/// Stores `secret` under `target`; an empty secret deletes it.
pub fn write(target: &str, secret: &str) -> anyhow::Result<()> {
    if secret.is_empty() { imp::delete(target) } else { imp::write(target, secret) }
}

#[cfg(windows)]
mod imp {
    use anyhow::Context;
    use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError};
    use windows_sys::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn read(target: &str) -> Option<String> {
        let target = wide(target);
        let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `target` is NUL-terminated; on success `cred` points to a
        // buffer owned by the system, released with CredFree below.
        unsafe {
            if CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred) == 0 {
                return None;
            }
            let c = &*cred;
            let blob = if c.CredentialBlob.is_null() {
                &[][..]
            } else {
                std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize)
            };
            let secret = String::from_utf8(blob.to_vec()).ok();
            CredFree(cred as *const _);
            secret
        }
    }

    pub fn write(target: &str, secret: &str) -> anyhow::Result<()> {
        let mut target_w = wide(target);
        let mut user = wide("App Manager");
        let mut blob = secret.as_bytes().to_vec();
        // SAFETY: an all-zero CREDENTIALW is valid (null pointers, no
        // attributes); every pointer set below lives until CredWriteW returns.
        let mut cred: CREDENTIALW = unsafe { std::mem::zeroed() };
        cred.Type = CRED_TYPE_GENERIC;
        cred.TargetName = target_w.as_mut_ptr();
        cred.UserName = user.as_mut_ptr();
        cred.CredentialBlobSize = u32::try_from(blob.len()).context("the secret is too long")?;
        cred.CredentialBlob = blob.as_mut_ptr();
        cred.Persist = CRED_PERSIST_LOCAL_MACHINE;
        // SAFETY: see above.
        if unsafe { CredWriteW(&cred, 0) } == 0 {
            anyhow::bail!("could not save it in Windows Credential Manager (error {})", unsafe { GetLastError() });
        }
        Ok(())
    }

    pub fn delete(target: &str) -> anyhow::Result<()> {
        let target = wide(target);
        // SAFETY: `target` is NUL-terminated.
        if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
            let error = unsafe { GetLastError() };
            anyhow::ensure!(
                error == ERROR_NOT_FOUND,
                "could not remove it from Windows Credential Manager (error {error})"
            );
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn read(_target: &str) -> Option<String> {
        None
    }

    pub fn write(_target: &str, _secret: &str) -> anyhow::Result<()> {
        anyhow::bail!("no credential store on this system")
    }

    pub fn delete(_target: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn secrets_roundtrip() {
        let target = format!("AppManager/test-{}", std::process::id());
        assert_eq!(read(&target), None);
        write(&target, "ghp_example").unwrap();
        assert_eq!(read(&target).as_deref(), Some("ghp_example"));
        write(&target, "github_pat_ü").unwrap();
        assert_eq!(read(&target).as_deref(), Some("github_pat_ü"), "overwritten");
        write(&target, "").unwrap();
        assert_eq!(read(&target), None, "an empty secret deletes it");
        write(&target, "").unwrap();
    }
}
