//! The phone's models (T10.4g, PLAN D26): what the Android app downloads into its models
//! folder, listed, downloaded and removed through the catalogue's own rules.
//!
//! - **What the phone offers:** the speech helpers of the Android build
//!   ([`HELPERS_SET_ANDROID`]: Silero, segmentation and CAM++; ONNX Runtime comes in the APK,
//!   T10.4f) and the transcription models of the in-person ladder on the CPU (English), best
//!   first, the ladder `in_person::choose_in_person` steps down ([`model_names`]). Nothing else
//!   of the manifest is listed, downloaded or removed from here.
//! - **The catalogue:** [`catalogue`] is the embedded manifest parsed as an Android build parses
//!   it (no NPU versions, the Android helpers), on every host, so the phone's list is tested on
//!   the build host; on Android it holds what `Catalogue::embedded` holds
//!   (`catalogue::helpers_set_for`, `npu_offered_for`).
//! - **Downloads:** [`download`] is `Catalogue::download` for an offered model only; its `fetch`
//!   is `download::Downloader::fetch` on a downloader built with `Downloader::for_manifest`
//!   (`earshot-net` over `download::manifest_allowlist()`: the manifest's hosts on hop 0, its
//!   redirect hosts after), so the desktop's `.part`, resume, size and SHA-256 rules, its
//!   progress throttle and its extraction all apply. It is the phone's only network path.
//! - **Words:** refusals are fixed copy in the phone's words ([`download_refusal`],
//!   [`catalogue_refusal`]), by kind, naming models only by `catalogue::display_name`: never a
//!   URL, a path or a manifest id.

use std::sync::OnceLock;

use earshot_core::asr::{BackendKind, CancelToken};

use crate::backends::ModelDir;
use crate::catalogue::{
    Catalogue, CatalogueError, FetchFn, HELPERS_MODEL, HELPERS_SET_ANDROID, InstallState,
    ModelDownloadError, ModelKind, Removed, display_name,
};
use crate::download::MODELS_MANIFEST;
use crate::model_check::Scope;

/// The embedded manifest as an Android build reads it (module docs), parsed once.
///
/// # Errors
/// As [`Catalogue::parse_for`] (a broken embedded manifest is a bug, reported every call).
pub fn catalogue() -> Result<&'static Catalogue, CatalogueError> {
    static PHONE: OnceLock<Result<Catalogue, CatalogueError>> = OnceLock::new();
    PHONE
        .get_or_init(|| Catalogue::parse_for(MODELS_MANIFEST, false, HELPERS_SET_ANDROID))
        .as_ref()
        .map_err(Clone::clone)
}

/// What the phone offers, in the order it lists them: the speech helpers, then the CPU English
/// ladder best first.
#[must_use]
pub fn model_names(c: &Catalogue) -> Vec<String> {
    let helpers = c
        .model(HELPERS_MODEL)
        .filter(|m| m.kind == ModelKind::Helpers)
        .map(|m| m.name.clone());
    let ladder = c
        .ladder(BackendKind::Cpu, Scope::English)
        .map(|l| l.models.clone())
        .unwrap_or_default();
    helpers.into_iter().chain(ladder).collect()
}

/// One model as the phone's models page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhoneModel {
    /// The manifest id: what the commands take, never shown.
    pub name: String,
    /// The name the user sees (`catalogue::display_name`).
    pub title: String,
    /// The download size in bytes.
    pub size: u64,
    /// Its files on the phone, from sizes only (`Catalogue::install_state`).
    pub state: InstallState,
    /// Bytes held towards the download (complete files and `.part`s).
    pub held: u64,
    /// Whether Remove may be offered: it holds bytes and is neither kept by the phone (the
    /// speech helpers, `host::FALLBACK_MODEL`) nor in use by a meeting (`in_use`).
    pub removable: bool,
}

/// Whether the phone always keeps `name` (`Catalogue::remove` refuses it whatever is chosen).
fn kept(name: &str) -> bool {
    name == HELPERS_MODEL || name == crate::host::FALLBACK_MODEL
}

/// The phone's models in `models` ([`model_names`] order). `in_use`: the models a meeting holds
/// (`host::models_in_use`), which are not removable while it does.
///
/// # Errors
/// [`CatalogueError::Path`] (a bug: the manifest's paths are checked at parse).
pub fn list(
    c: &Catalogue,
    models: &ModelDir,
    in_use: &[String],
) -> Result<Vec<PhoneModel>, CatalogueError> {
    model_names(c)
        .into_iter()
        .map(|name| {
            let install = c.install_state(models, &name)?;
            Ok(PhoneModel {
                title: display_name(&name).to_owned(),
                size: install.total,
                state: install.state,
                held: install.held,
                removable: install.held > 0 && !kept(&name) && !in_use.contains(&name),
                name,
            })
        })
        .collect()
}

/// Whether the phone offers `name`; [`CatalogueError::UnknownModel`] otherwise, even for a
/// model of the manifest.
fn offered(c: &Catalogue, name: &str) -> Result<(), CatalogueError> {
    if model_names(c).iter().any(|m| m == name) {
        Ok(())
    } else {
        Err(CatalogueError::UnknownModel(name.to_owned()))
    }
}

/// Downloads `name` into `models` through `fetch` (`Catalogue::download`), refusing a model the
/// phone does not offer before anything is fetched.
///
/// # Errors
/// [`ModelDownloadError`]; `Catalogue(UnknownModel)` for a model the phone does not offer.
pub fn download(
    c: &Catalogue,
    models: &ModelDir,
    name: &str,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(u64, u64),
    fetch: &mut FetchFn<'_>,
) -> Result<(), ModelDownloadError> {
    offered(c, name).map_err(ModelDownloadError::Catalogue)?;
    c.download(models, name, cancel, progress, fetch)
}

/// Removes `name`'s files from `models` (`Catalogue::remove`, keeping `in_use` as chosen).
///
/// # Errors
/// As `Catalogue::remove`; `UnknownModel` for a model the phone does not offer.
pub fn remove(
    c: &Catalogue,
    models: &ModelDir,
    name: &str,
    in_use: &[String],
) -> Result<Removed, CatalogueError> {
    offered(c, name)?;
    let keep: Vec<&str> = in_use.iter().map(String::as_str).collect();
    c.remove(models, name, &keep)
}

/// A refusal as the phone shows it: a stable kind, fixed copy, and whether trying again can work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// `download_failed`, `cancelled`, `model_in_use`, `unknown_model` or `model`.
    pub kind: &'static str,
    /// What the user is told.
    pub message: String,
    /// Whether the same action can work again without the user changing anything.
    pub retryable: bool,
}

/// The phone could not write a download.
pub const DISK_COPY: &str = "Earshot could not save the download on this phone. Check that \
     the phone has free space, then try again.";
/// A download that did not match its pin.
pub const MISMATCH_COPY: &str = "The download did not match what Earshot expected, so it was \
     thrown away. Try again.";
/// A download cut by the network (a retry resumes it).
pub const NETWORK_COPY: &str = "The download stopped because of a network problem. Try again: \
     it carries on from where it stopped.";
/// A download that reached no server.
pub const NO_SERVER_COPY: &str = "The download could not reach its server. Check that the \
     phone is online, then try again. Earshot does not use a proxy, so a network that reaches \
     the internet only through one cannot download models.";
/// A download this version cannot use.
pub const NOT_THIS_VERSION_COPY: &str =
    "This version of Earshot cannot use this download. An update may fix it.";
/// A file the download replaces is held open.
pub const IN_USE_COPY: &str = "A file this download replaces is in use. Close Earshot, open it \
     again and try once more.";
/// The models folder or the built-in model list could not be used.
pub const MODEL_FILES_COPY: &str = "Earshot could not read or change its model files on this \
     phone. Close Earshot, open it again and try once more.";
/// A model the phone does not offer.
pub const UNKNOWN_MODEL: &str = "That model is not offered on the phone.";

/// The phone's words for a failed download (module docs).
#[must_use]
pub fn download_refusal(e: &ModelDownloadError) -> Refusal {
    use crate::archive::ExtractError;
    use crate::download::DownloadError as D;
    let message = match e {
        ModelDownloadError::Catalogue(_) => NOT_THIS_VERSION_COPY.to_owned(),
        ModelDownloadError::Extract { error, .. } => match error {
            ExtractError::Io { .. } => DISK_COPY.to_owned(),
            ExtractError::InUse { .. } => IN_USE_COPY.to_owned(),
            // `of_extraction` makes a cancelled extraction a cancelled download; never shown.
            ExtractError::Cancelled => return cancelled(),
            ExtractError::Refused(_) => NOT_THIS_VERSION_COPY.to_owned(),
        },
        ModelDownloadError::Download { error, .. } => match error {
            D::Io { .. } => DISK_COPY.to_owned(),
            D::Verification { .. } | D::TooLong { .. } => MISMATCH_COPY.to_owned(),
            D::Status { status, .. } => format!(
                "The download server answered with an error (HTTP {status}). Try again later."
            ),
            D::Manifest(_) | D::Host { .. } | D::Setup(_) => NOT_THIS_VERSION_COPY.to_owned(),
            D::Cancelled { .. } => return cancelled(),
            e @ D::Request { .. } if e.reached_no_server() => NO_SERVER_COPY.to_owned(),
            D::Request { .. } | D::ContentRange { .. } | D::Interrupted { .. } => {
                NETWORK_COPY.to_owned()
            }
        },
    };
    Refusal {
        kind: "download_failed",
        message,
        retryable: e.retryable(),
    }
}

/// A stopped download: the page shows it stopped, not failed.
fn cancelled() -> Refusal {
    Refusal {
        kind: "cancelled",
        message: "The download was stopped.".to_owned(),
        retryable: true,
    }
}

/// The phone's words for a refused list or removal (module docs).
#[must_use]
pub fn catalogue_refusal(e: &CatalogueError) -> Refusal {
    match e {
        CatalogueError::Chosen(m) if kept(m) => Refusal {
            kind: "model_in_use",
            message: format!(
                "Earshot needs {} on this phone, so it is kept.",
                display_name(m)
            ),
            retryable: false,
        },
        CatalogueError::Chosen(m) => Refusal {
            kind: "model_in_use",
            message: format!(
                "A meeting is still using {}. Remove it when the meeting has finished.",
                display_name(m)
            ),
            retryable: true,
        },
        CatalogueError::UnknownModel(_) => Refusal {
            kind: "unknown_model",
            message: UNKNOWN_MODEL.to_owned(),
            retryable: false,
        },
        CatalogueError::Manifest(_) | CatalogueError::Path { .. } | CatalogueError::Io { .. } => {
            Refusal {
                kind: "model",
                message: MODEL_FILES_COPY.to_owned(),
                retryable: false,
            }
        }
    }
}

#[cfg(test)]
#[path = "phone_models_tests.rs"]
mod tests;
