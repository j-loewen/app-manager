use std::path::PathBuf;

/// Folders used by the app. Created on first use.
#[derive(Clone, Debug)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
}

impl AppPaths {
    pub fn detect() -> anyhow::Result<Self> {
        // Debug builds can run against a throwaway profile, so testing never
        // touches the real settings, database or running instance.
        #[cfg(debug_assertions)]
        if let Some(home) = std::env::var_os("APP_MANAGER_HOME") {
            let home = PathBuf::from(home);
            let paths = AppPaths {
                config_dir: home.join("config"),
                data_dir: home.join("data"),
                cache_dir: home.join("cache"),
            };
            for dir in [&paths.config_dir, &paths.data_dir, &paths.cache_dir] {
                std::fs::create_dir_all(dir)?;
            }
            return Ok(paths);
        }
        let dirs = directories::ProjectDirs::from("", "", "AppManager")
            .ok_or_else(|| anyhow::anyhow!("could not determine the user's home folder"))?;
        let paths = AppPaths {
            config_dir: dirs.config_dir().to_path_buf(),
            data_dir: dirs.data_local_dir().to_path_buf(),
            cache_dir: dirs.cache_dir().to_path_buf(),
        };
        for dir in [&paths.config_dir, &paths.data_dir, &paths.cache_dir] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(paths)
    }

    /// The Credential Manager name of a secret (`AppManager/github`). Any
    /// profile but the real one (tests, `APP_MANAGER_HOME`) gets its own
    /// name, so it never reads or replaces the real secret.
    pub fn credential_target(&self, name: &str) -> String {
        let real =
            directories::ProjectDirs::from("", "", "AppManager").is_some_and(|d| d.config_dir() == self.config_dir);
        if real { format!("AppManager/{name}") } else { format!("AppManager/{name}@{}", self.config_dir.display()) }
    }

    pub fn settings_file(&self) -> PathBuf {
        self.config_dir.join("settings.toml")
    }

    pub fn database_file(&self) -> PathBuf {
        self.data_dir.join("app-manager.sqlite")
    }

    pub fn downloads_dir(&self) -> PathBuf {
        self.cache_dir.join("downloads")
    }

    pub fn log_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }
}
