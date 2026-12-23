//! Package sources, installers and the update engine of App Manager.

#[cfg(windows)]
pub mod arp;
pub mod arp_register;
pub mod asset_pick;
pub mod autostart;
pub mod cargo;
pub mod chocolatey;
pub mod credential;
pub mod engine;
pub mod errors;
pub mod explore;
pub mod github;
pub mod icons;
pub mod install;
pub mod launch;
pub mod merge;
pub mod npm;
pub mod ops;
pub mod pip;
pub mod process;
pub mod running;
pub mod scoop;
pub mod self_update;
pub mod shortcut;
pub mod winget;

pub use engine::{Engine, Event, NoticeLink, UpdateOptions};

/// reqwest is built without a default TLS crypto provider (to avoid the
/// aws-lc C toolchain); install `ring` once per process.
pub fn install_crypto_provider() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // Deprecated only for lacking post-quantum key exchange; classic
        // TLS 1.3 is what GitHub's endpoints need.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}
