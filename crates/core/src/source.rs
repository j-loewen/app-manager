use crate::model::{Package, SourceKind};
use async_trait::async_trait;
use std::sync::Arc;

/// Progress of a long-running operation.
#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub message: String,
    /// 0.0 ..= 1.0 when known.
    pub fraction: Option<f32>,
}

pub type ProgressFn = Arc<dyn Fn(Progress) + Send + Sync>;

pub fn report(progress: &ProgressFn, message: impl Into<String>, fraction: Option<f32>) {
    progress(Progress { message: message.into(), fraction });
}

/// Who an installation is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Scope {
    /// The current user only; usually no administrator prompt.
    User,
    /// Everyone on the PC; needs administrator rights.
    Machine,
}

/// Choices for a new installation. Everything left `None` is the
/// installer's default.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct InstallOptions {
    pub location: Option<std::path::PathBuf>,
    pub scope: Option<Scope>,
}

/// One package found by a search.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SearchHit {
    pub id: String,
    pub name: String,
    pub version: String,
    /// The package manager's own source, such as `winget` or `msstore`.
    pub source: String,
}

/// A package manager that can list installed packages and update them by id.
/// GitHub releases are handled separately because they attach to apps found
/// by other scanners.
#[async_trait]
pub trait PackageSource: Send + Sync {
    fn kind(&self) -> SourceKind;
    /// Whether the package manager is installed and usable.
    async fn is_available(&self) -> bool;
    /// Installed packages, with `available_version` filled when the source
    /// knows a newer version.
    async fn list_installed(&self) -> anyhow::Result<Vec<Package>>;
    /// Latest version of a package id, used when the user binds an app to an
    /// id the source did not detect itself.
    async fn latest_version(&self, id: &str) -> anyhow::Result<Option<String>>;
    async fn update(&self, id: &str, progress: ProgressFn) -> anyhow::Result<()>;
    /// Updates several packages; one result per id, in order. Sources that
    /// need administrator rights override this to ask only once.
    async fn update_many(&self, ids: &[String], progress: ProgressFn) -> Vec<anyhow::Result<()>> {
        let mut results = Vec::with_capacity(ids.len());
        for id in ids {
            results.push(self.update(id, progress.clone()).await);
        }
        results
    }
    /// Installs a package that is not installed yet.
    async fn install(&self, _id: &str, _options: &InstallOptions, _progress: ProgressFn) -> anyhow::Result<()> {
        anyhow::bail!("installing from {} is not supported yet", self.kind().label())
    }
    /// Packages matching a search, best matches first.
    async fn search(&self, _query: &str) -> anyhow::Result<Vec<SearchHit>> {
        anyhow::bail!("searching {} is not supported yet", self.kind().label())
    }
    async fn uninstall(&self, id: &str, progress: ProgressFn) -> anyhow::Result<()>;
    /// Whether changing a package shows an administrator prompt. Scheduled
    /// updates skip those: nobody is there to approve it.
    async fn needs_admin(&self, _id: &str) -> bool {
        false
    }
}
