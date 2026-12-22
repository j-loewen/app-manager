//! Core of App Manager: the domain model, version comparison, identity and
//! override resolution, settings and persistent storage. No I/O to package
//! managers happens here; see the `am-sources` crate for that.

pub mod db;
pub mod fixes;
pub mod identity;
pub mod lists;
pub mod model;
pub mod paths;
pub mod settings;
pub mod source;
pub mod version;

pub use identity::{
    GithubBinding, InstallMethod, Override, PortableSetup, ResolvedApp, SourceBinding, UpdatePolicy, UpdateTarget,
    VersionDetection,
};
pub use model::{Package, SourceKind};
