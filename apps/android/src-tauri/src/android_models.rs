//! The phone's real model files (T10.4g): [`crate::models::ModelFiles`] over
//! `earshot_runtime::phone_models` in the phone's models folder ([`crate::models::models_dir`]).
//!
//! The one place the phone opens a network connection: each download builds its own downloader
//! for the manifest (`earshot-net` over `download::manifest_allowlist()`, the
//! manifest's hosts on hop 0 and its redirect hosts after) and passes its `fetch` to
//! `phone_models::download`, which goes through `Catalogue::download` with the desktop's `.part`,
//! resume, size and SHA-256 rules and its extraction. A scan test in this crate
//! (`network_scan::network_requests_go_only_through_the_models_download`) keeps it the only one.

use std::path::PathBuf;
use std::sync::Arc;

use earshot_core::asr::CancelToken;
use earshot_runtime::backends::ModelDir;
use earshot_runtime::catalogue::{InstallState, ModelDownloadError};
use earshot_runtime::download::Downloader;
use earshot_runtime::phone_models::{self, Refusal};
use earshot_runtime::{SystemClock, host};

use crate::PhoneError;
use crate::models::{Installed, ModelEntry, ModelFiles};

/// The phone's model files in one models folder.
pub struct PhoneModelFiles {
    models: ModelDir,
}

impl PhoneModelFiles {
    /// The files in `dir` (the phone's models folder).
    #[must_use]
    pub fn new(dir: PathBuf) -> Self {
        Self {
            models: ModelDir::new(dir),
        }
    }
}

fn refused(r: Refusal) -> PhoneError {
    PhoneError::new(r.kind, &r.message, r.retryable)
}

fn installed(state: InstallState) -> Installed {
    match state {
        InstallState::Installed => Installed::Yes,
        InstallState::Partial => Installed::Partly,
        InstallState::Missing => Installed::No,
    }
}

impl ModelFiles for PhoneModelFiles {
    fn list(&self) -> Result<Vec<ModelEntry>, PhoneError> {
        let c =
            phone_models::catalogue().map_err(|e| refused(phone_models::catalogue_refusal(&e)))?;
        let in_use = host::models_in_use(&self.models);
        let list = phone_models::list(c, &self.models, &in_use)
            .map_err(|e| refused(phone_models::catalogue_refusal(&e)))?;
        Ok(list
            .into_iter()
            .map(|m| ModelEntry {
                name: m.name,
                title: m.title.to_owned(),
                size: m.size,
                installed: installed(m.state),
                held: m.held,
                removable: m.removable,
            })
            .collect())
    }

    fn download(
        &self,
        name: &str,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<(), PhoneError> {
        let c =
            phone_models::catalogue().map_err(|e| refused(phone_models::catalogue_refusal(&e)))?;
        let downloader = Downloader::for_manifest(Arc::new(SystemClock)).map_err(|error| {
            refused(phone_models::download_refusal(
                &ModelDownloadError::Download {
                    artefact: String::new(),
                    error,
                },
            ))
        })?;
        phone_models::download(
            c,
            &self.models,
            name,
            cancel,
            progress,
            &mut |url, dest, exp, cancel, p| downloader.fetch(url, dest, exp, cancel, p),
        )
        .map_err(|e| refused(phone_models::download_refusal(&e)))
    }

    fn recover(&self) {
        // `host::recover_extractions` over the phone's catalogue, as every method here reads it.
        if let Ok(c) = phone_models::catalogue() {
            let _ = c.recover_extractions(&self.models);
        }
    }

    fn remove(&self, name: &str) -> Result<(), PhoneError> {
        let c =
            phone_models::catalogue().map_err(|e| refused(phone_models::catalogue_refusal(&e)))?;
        let in_use = host::models_in_use(&self.models);
        phone_models::remove(c, &self.models, name, &in_use)
            .map(drop)
            .map_err(|e| refused(phone_models::catalogue_refusal(&e)))
    }
}
