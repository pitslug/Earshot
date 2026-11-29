//! The model catalogue (T7.4d): what the Models page lists, read from the embedded
//! `models/manifest.toml`, plus the install state and removal of a model's files.
//!
//! - **Catalogue** ([`Catalogue::embedded`]): every artefact (url, cache path, size,
//!   SHA-256, archive extraction), every transcription model (`[[model]]`: engine,
//!   artefacts, languages), summary model (the artefacts of set `summary`, one file
//!   each) and the speech helpers ([`HELPERS_MODEL`]: the artefacts of this build's helpers
//!   set, [`helpers_set_for`]: x64 or ARM64 Windows, or Android, whose set holds no ONNX Runtime
//!   because the APK carries it, T10.4g), and the ladders (`[[ladder]]`). The manifest is parsed strictly (unknown fields
//!   are refused, as xtask's parser does) and a manifest that does not parse or holds a
//!   path outside the models directory is an error, never a partial catalogue. Tests pin
//!   it to the runtime's own tables (`model_check::LADDERS` and `MODELS`,
//!   `backends::WHISPER_MODELS` and `PARAKEET_MODELS`, `summary_model::SUMMARY_MODELS`).
//! - **Paths** ([`jail_join`]): every cache path (file, its `.part`, extraction directory
//!   and members) must be relative, without `..`, root, prefix or drive; the rule of xtask's
//!   `download::jail_join`, checked at parse and again when a path is joined.
//! - **Install state** ([`Catalogue::install_state`]): from file sizes only (installed when
//!   every artefact has its manifest size, an archive when every pinned member of it does;
//!   partly downloaded when bytes are held in a file or `.part`); the full SHA-256 check is a
//!   separate call ([`Catalogue::verify`]).
//! - **Removal** ([`Catalogue::remove`]): a model's files and `.part`s, refused for a
//!   chosen or protected model and for `host::FALLBACK_MODEL`; a file another installed model also uses stays. The speech
//!   helpers (VAD, segmentation, speaker embeddings, ONNX Runtime) are listed as one item
//!   ([`HELPERS_MODEL`]) and never removed: every meeting needs them.
//! - **Download** ([`Catalogue::download`], T7.4e): every artefact of a model, one after
//!   the other, through a fetch function (production: `download::Downloader::fetch`), with
//!   progress over the whole model; a cancelled or cut transfer keeps its `.part`. An
//!   archive is extracted after its download (`crate::archive`, only its pinned members) and
//!   then deleted; one already extracted costs no request.
//! - **The opt-in CUDA files** (`[[cuda_archive]]`, T8.4ae): read and checked here, never
//!   listed as models; everything done with them is [`crate::cuda`].
//! - **NPU versions** ([`ModelKind::NpuVersion`], set [`NPU_SET`], T8.4g): Earshot's own
//!   conversions of the Parakeet TDT models for the Snapdragon NPU, one pinned zip each,
//!   extracted into `parakeet-qnn/<model>`. Checked on every build, listed only on Windows on
//!   ARM64 ([`NPU_OFFERED`], [`npu_offered_for`]: never on the phone); downloaded and extracted like the helpers, removed folder and all
//!   (put aside whole first), and kept while their model is protected (`host::protected_models`).

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use earshot_core::asr::BackendKind;
use serde::Deserialize;

use crate::archive::{self, ExtractError};
use crate::backends::ModelDir;
use crate::cuda::CudaPart;
use earshot_core::asr::CancelToken;
use earshot_net::Url;

use crate::download::{DownloadError, Expected, MODELS_MANIFEST, Outcome, part_path, sha256_file};
use crate::model_check::Scope;

#[cfg(test)]
#[path = "catalogue_tests.rs"]
mod tests;

/// The manifest set of the shipped local summary models.
const SUMMARY_SET: &str = "summary";

// The model names the user sees live where the meeting views can read them without the
// engines (T10.2b1b).
pub use crate::model_names::{DISPLAY_NAMES, HELPERS_MODEL, display_name};

/// The manifest set holding the speech helpers of the x64 build.
pub const HELPERS_SET_X64: &str = "helpers-x64";

/// The manifest set holding the speech helpers of the ARM64 build.
pub const HELPERS_SET_ARM64: &str = "helpers-arm64";

/// The manifest set holding the speech helpers of the Android app (T10.4g): the models only,
/// because ONNX Runtime comes in the APK (T10.4f), never a Windows library.
pub const HELPERS_SET_ANDROID: &str = "helpers-android";

/// The speech helpers' set of a build for Android (`android`) or another system on ARM64
/// (`aarch64`) or x64: the one rule behind [`HELPERS_SET`], tested on every host.
#[must_use]
pub const fn helpers_set_for(android: bool, aarch64: bool) -> &'static str {
    if android {
        HELPERS_SET_ANDROID
    } else if aarch64 {
        HELPERS_SET_ARM64
    } else {
        HELPERS_SET_X64
    }
}

/// The manifest set of this build's speech helpers (on Windows its ONNX Runtime is that
/// architecture's; `earshot_onnx::ORT_CPU_DYLIB` follows the same test; on Android the models
/// only).
pub const HELPERS_SET: &str =
    helpers_set_for(cfg!(target_os = "android"), cfg!(target_arch = "aarch64"));

/// The manifest set of Earshot's own NPU conversions of Parakeet TDT models (T8.4g): one zip
/// each, extracted into `parakeet-qnn/<model>` (`backends::ParakeetModel::qnn_dir`).
pub const NPU_SET: &str = "qnn-models";

/// The folder under the models directory that holds the NPU conversions
/// (`backends::ParakeetModel::qnn_dir` is `<NPU_DIR>/<model>`).
const NPU_DIR: &str = "parakeet-qnn";

/// Whether a build for Android (`android`) or another system on ARM64 (`aarch64`) offers the
/// NPU conversions: Windows on ARM64 only (the Snapdragon NPU through QNN; never x64, never the
/// phone, whose ONNX Runtime has no QNN). The one rule behind [`NPU_OFFERED`].
#[must_use]
pub const fn npu_offered_for(android: bool, aarch64: bool) -> bool {
    aarch64 && !android
}

/// Whether this build offers the NPU conversions on the Models page ([`npu_offered_for`]).
pub const NPU_OFFERED: bool =
    npu_offered_for(cfg!(target_os = "android"), cfg!(target_arch = "aarch64"));

/// The first catalogue model id that `text` names other than inside a display name
/// (`"Whisper base.en"` names no id; `"base.en is too slow"` names `base.en`): the check
/// that user text never shows a manifest id, including the artefact ids of the speech
/// helpers, which are never named to the user.
#[must_use]
pub fn manifest_id_in(text: &str) -> Option<&'static str> {
    let mut names: Vec<&str> = DISPLAY_NAMES.iter().map(|(_, n)| *n).collect();
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    let mut rest = text.to_owned();
    for n in names {
        rest = rest.replace(n, "|");
    }
    let helper_files = Catalogue::embedded()
        .into_iter()
        .flat_map(|c| c.artefacts().iter())
        .filter(|a| a.is_helper())
        .map(|a| a.id.as_str());
    DISPLAY_NAMES
        .iter()
        .map(|(id, _)| *id)
        .chain(helper_files)
        .find(|id| rest.contains(id))
}

/// Why the catalogue, a path or an operation on a model failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogueError {
    /// The manifest does not parse or breaks a rule (a bug in the embedded manifest).
    Manifest(String),
    /// A cache path that would leave the models directory.
    Path {
        /// The path as written.
        path: String,
        /// What is wrong with it.
        why: &'static str,
    },
    /// No catalogue model has this name.
    UnknownModel(String),
    /// The model is the chosen one (transcription or summary): choose another first.
    Chosen(String),
    /// A file could not be read or removed.
    Io {
        /// The file.
        path: PathBuf,
        /// What failed.
        error: String,
    },
}

impl fmt::Display for CatalogueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Manifest(e) => write!(f, "the embedded models/manifest.toml: {e}"),
            Self::Path { path, why } => write!(f, "manifest path `{path}` {why}"),
            Self::UnknownModel(m) => write!(f, "model {m:?} is not in models/manifest.toml"),
            Self::Chosen(m) => write!(
                f,
                "{} is in use; choose another model first",
                display_name(m)
            ),
            Self::Io { path, error } => write!(f, "{}: {error}", path.display()),
        }
    }
}

impl std::error::Error for CatalogueError {}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> CatalogueError + '_ {
    move |e| CatalogueError::Io {
        path: path.to_path_buf(),
        error: e.to_string(),
    }
}

/// `root` joined with the manifest path `rel`, refusing anything that could leave `root`:
/// an empty path, a leading `/` or `\`, any `:` (drives, `C:x`, alternate streams), `..`,
/// a root or prefix component, or a path naming `root` itself. The rule of xtask's
/// `download::jail_join`.
///
/// # Errors
/// [`CatalogueError::Path`].
pub fn jail_join(root: &Path, rel: &str) -> Result<PathBuf, CatalogueError> {
    let bad = |why| CatalogueError::Path {
        path: rel.to_owned(),
        why,
    };
    if rel.is_empty() {
        return Err(bad("is empty"));
    }
    if rel.starts_with('/') || rel.starts_with('\\') || rel.contains(':') {
        return Err(bad("must be relative to the models directory"));
    }
    let mut out = root.to_path_buf();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(c) => out.push(c),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(bad("escapes the models directory"));
            }
        }
    }
    if out == root {
        return Err(bad("names the models directory itself"));
    }
    Ok(out)
}

/// The manifest as written (strict: unknown fields are refused, as by xtask's parser).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    #[allow(dead_code)]
    sets: Vec<String>,
    #[allow(dead_code)]
    hosts: Vec<String>,
    #[serde(default)]
    #[allow(dead_code)]
    redirect_hosts: Vec<String>,
    #[serde(default, rename = "artefact")]
    artefacts: Vec<RawArtefact>,
    #[serde(default, rename = "model")]
    models: Vec<RawModel>,
    #[serde(default, rename = "ladder")]
    ladders: Vec<RawLadder>,
    #[serde(default, rename = "cuda_archive")]
    cuda_archives: Vec<RawCudaArchive>,
    #[serde(default, rename = "cuda_retired")]
    cuda_retired: Vec<RawCudaRetired>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawArtefact {
    id: String,
    sets: Vec<String>,
    location: String,
    url: String,
    #[serde(default)]
    #[allow(dead_code)]
    source_member: Option<String>,
    path: String,
    sha256: String,
    size: u64,
    #[allow(dead_code)]
    licence: String,
    #[allow(dead_code)]
    attribution: String,
    #[serde(default)]
    #[allow(dead_code)]
    publisher_checksum: Option<String>,
    #[serde(default)]
    extract: Option<RawExtract>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawExtract {
    format: String,
    into: String,
    #[serde(default, rename = "member")]
    members: Vec<Member>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawModel {
    name: String,
    engine: String,
    artefacts: Vec<String>,
    languages: Vec<String>,
    detects_language: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLadder {
    backend: String,
    scope: String,
    models: Vec<String>,
    #[allow(dead_code)]
    source: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCudaArchive {
    part: String,
    artefact: String,
    format: String,
    #[serde(default, rename = "file")]
    files: Vec<CudaFile>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCudaRetired {
    name: String,
}

/// A downloadable file of the manifest (location `cache`, under the models directory).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artefact {
    /// Unique id.
    pub id: String,
    /// The `cargo xtask fetch-models` sets that hold it.
    pub sets: Vec<String>,
    /// Its https source.
    pub url: String,
    /// Its path relative to the models directory (jail-checked).
    pub path: String,
    /// Lower-case hex SHA-256.
    pub sha256: String,
    /// Size in bytes.
    pub size: u64,
    /// Archive extraction, if the file is an archive.
    pub extract: Option<Extract>,
}

impl Artefact {
    /// Its file under `models`.
    ///
    /// # Errors
    /// [`CatalogueError::Path`] (the catalogue already refused such a path at parse).
    pub fn file(&self, models: &ModelDir) -> Result<PathBuf, CatalogueError> {
        jail_join(models.root(), &self.path)
    }

    /// Whether it is one of the speech helpers of any build.
    fn is_helper(&self) -> bool {
        self.sets
            .iter()
            .any(|s| s == HELPERS_SET_X64 || s == HELPERS_SET_ARM64 || s == HELPERS_SET_ANDROID)
    }
}

impl Extract {
    /// The extraction directory under `models`.
    fn dir(&self, models: &ModelDir) -> Result<PathBuf, CatalogueError> {
        jail_join(models.root(), &self.into)
    }

    /// Whether every pinned member is in `models` with its manifest size (never for an
    /// archive that pins nothing: nothing says what it should hold).
    fn members_present(&self, models: &ModelDir) -> Result<bool, CatalogueError> {
        let dir = self.dir(models)?;
        let mut present = !self.members.is_empty();
        for m in &self.members {
            present &= matches!(
                file_state(&jail_join(&dir, &m.path)?, m.size),
                FileState::Present
            );
        }
        Ok(present)
    }

    /// What is wrong with the pinned members in `models`, reading every byte.
    fn member_problems(&self, models: &ModelDir) -> Result<Vec<String>, CatalogueError> {
        let dir = self.dir(models)?;
        let mut problems = Vec::new();
        if self.members.is_empty() {
            problems.push("the manifest pins no file of this archive".to_owned());
        }
        for m in &self.members {
            let path = jail_join(&dir, &m.path)?;
            if let Some(what) = file_problem(&path, &m.sha256, m.size)? {
                problems.push(format!("{}: {what}", m.path));
            }
        }
        Ok(problems)
    }
}

/// What is wrong with the file at `path` (missing, size, digest; reads every byte).
pub(crate) fn file_problem(
    path: &Path,
    sha256: &str,
    size: u64,
) -> Result<Option<String>, CatalogueError> {
    Ok(match std::fs::metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some("missing".to_owned()),
        Err(e) => return Err(io_error(path)(e)),
        Ok(m) if m.len() != size => Some(format!("{} bytes, the manifest says {size}", m.len())),
        Ok(_) => {
            let got = sha256_file(path).map_err(io_error(path))?;
            (!got.eq_ignore_ascii_case(sha256))
                .then(|| format!("sha256 {got}, the manifest says {sha256}"))
        }
    })
}

/// Extraction of an archive artefact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extract {
    /// The archive format (`zip`, the only one the app extracts).
    pub format: String,
    /// Directory (relative to the models directory) the archive is extracted into.
    pub into: String,
    /// Extracted files whose checksum is pinned (paths relative to `into`).
    pub members: Vec<Member>,
}

/// A pinned file inside an extracted archive.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Member {
    /// Path relative to the extraction directory.
    pub path: String,
    /// Lower-case hex SHA-256.
    pub sha256: String,
    /// Size in bytes.
    pub size: u64,
}

/// What runs a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    /// whisper.cpp (ggml).
    Whisper,
    /// Parakeet's CTC head (ONNX Runtime).
    ParakeetCtc,
    /// Parakeet's TDT transducer (ONNX Runtime).
    ParakeetTdt,
    /// llama.cpp (a GGUF summary model).
    Llama,
    /// ONNX Runtime and the speech models it runs ([`HELPERS_MODEL`]).
    Helpers,
}

impl Engine {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "whisper" => Some(Self::Whisper),
            "parakeet-ctc" => Some(Self::ParakeetCtc),
            "parakeet-tdt" => Some(Self::ParakeetTdt),
            _ => None,
        }
    }
}

/// What a model is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelKind {
    /// Speech to text (`[[model]]`).
    Transcription,
    /// A local summary model (set `summary`).
    Summary,
    /// What every meeting needs ([`HELPERS_MODEL`]; never chosen, never removed).
    Helpers,
    /// The NPU version of a Parakeet TDT model (set [`NPU_SET`], ARM64 only, [`NPU_OFFERED`]):
    /// an archive extracted into `parakeet-qnn/<model>`, never chosen on its own; its model
    /// runs on the NPU only while it is installed (`backends::npu_order`).
    NpuVersion,
}

/// A model the user can choose, download and remove.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    /// Its name (`[[model]]` name; a summary model's artefact id).
    pub name: String,
    /// Transcription or summary.
    pub kind: ModelKind,
    /// What runs it.
    pub engine: Engine,
    /// The artefact ids it needs.
    pub artefacts: Vec<String>,
    /// Language codes it transcribes (empty for a summary model).
    pub languages: Vec<String>,
    /// Whether it detects the language itself.
    pub detects_language: bool,
}

/// One backend's transcription models for one scope, best first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ladder {
    /// The backend.
    pub backend: BackendKind,
    /// English or multilingual meetings.
    pub scope: Scope,
    /// Model names, best first.
    pub models: Vec<String>,
}

/// An archive that fills part of the opt-in CUDA folder (`[[cuda_archive]]`, [`crate::cuda`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CudaArchive {
    /// The part its files belong to.
    pub part: CudaPart,
    /// The artefact that is the archive (its url, cache path, size and SHA-256).
    pub artefact: String,
    /// `zip`, the only format the app extracts.
    pub format: String,
    /// The files taken from it; nothing else of the archive is written.
    pub files: Vec<CudaFile>,
}

/// One file of the CUDA folder, taken from an archive.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CudaFile {
    /// Its name in the folder (no folders: everything lands flat, so a DLL finds its imports).
    pub name: String,
    /// Its path inside the archive.
    pub member: String,
    /// Lower-case hex SHA-256.
    pub sha256: String,
    /// Size in bytes.
    pub size: u64,
}

/// The parsed manifest (module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalogue {
    artefacts: Vec<Artefact>,
    models: Vec<Model>,
    ladders: Vec<Ladder>,
    cuda_archives: Vec<CudaArchive>,
    cuda_retired: Vec<String>,
}

fn manifest_err(msg: impl Into<String>) -> CatalogueError {
    CatalogueError::Manifest(msg.into())
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A path checked against a stand-in root (only its shape matters at parse).
fn check_path(rel: &str) -> Result<(), CatalogueError> {
    jail_join(Path::new("models"), rel).map(|_| ())
}

/// Every location an extraction into `into` uses: the folder, its temp and where it is put aside
/// (`archive::tmp_dir`, `archive::aside_dir`). The same list as xtask's `check_cache_overlaps`.
fn extract_cache_paths(into: &str) -> [String; 3] {
    [
        into.to_owned(),
        format!("{into}.tmp"),
        format!("{into}.old"),
    ]
}

/// Whether `name` is a plain file name of the CUDA folder: no folder, drive or dot entry.
fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', ':'])
}

/// Whether a manifest path is inside the CUDA folder. The rule of xtask's
/// `manifest::in_cuda_folder`, pinned by `fixtures/models/cuda_folder_cases.toml`.
fn in_cuda_folder(path: &str) -> bool {
    path.split(['/', '\\'])
        .find(|c| !c.is_empty() && *c != ".")
        .is_some_and(|c| c.eq_ignore_ascii_case(crate::cuda::FOLDER))
}

fn backend_of(s: &str) -> Option<BackendKind> {
    match s {
        "cuda" => Some(BackendKind::Cuda),
        "vulkan" => Some(BackendKind::Vulkan),
        "qnn" => Some(BackendKind::Qnn),
        "cpu" => Some(BackendKind::Cpu),
        _ => None,
    }
}

impl Catalogue {
    /// The catalogue of the manifest built into this binary, parsed once.
    ///
    /// # Errors
    /// As [`Catalogue::parse`] (a broken embedded manifest is a bug, reported every call).
    pub fn embedded() -> Result<&'static Self, CatalogueError> {
        static CATALOGUE: OnceLock<Result<Catalogue, CatalogueError>> = OnceLock::new();
        CATALOGUE
            .get_or_init(|| {
                let catalogue = Self::parse(MODELS_MANIFEST)?;
                if catalogue.model(HELPERS_MODEL).is_none() {
                    return Err(manifest_err(format!(
                        "no artefact is in set `{HELPERS_SET}`"
                    )));
                }
                Ok(catalogue)
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Parses and checks a models manifest (module docs).
    ///
    /// # Errors
    /// [`CatalogueError::Manifest`] for text that does not parse or a broken rule (an
    /// unknown engine, backend or scope, a model naming a missing artefact, a ladder
    /// naming an unknown model, a duplicate id, a model file that is not downloaded into
    /// the models directory, a bad URL or digest, a helper archive the app cannot extract);
    /// [`CatalogueError::Path`] for a cache path outside the models directory.
    pub fn parse(text: &str) -> Result<Self, CatalogueError> {
        Self::parse_with(text, NPU_OFFERED)
    }

    /// [`Catalogue::parse`], listing the NPU versions (set [`NPU_SET`]) as models only when
    /// `offers_npu` (an ARM64 build, [`NPU_OFFERED`]); they are checked either way.
    ///
    /// # Errors
    /// As [`Catalogue::parse`]; an NPU version that is not a pinned zip extracted into
    /// `parakeet-qnn/<model>` of a Parakeet TDT model, or that is in another set too.
    pub fn parse_with(text: &str, offers_npu: bool) -> Result<Self, CatalogueError> {
        Self::parse_for(text, offers_npu, HELPERS_SET)
    }

    /// [`Catalogue::parse_with`], with the speech helpers taken from manifest set `helpers` (one
    /// of [`HELPERS_SET_X64`], [`HELPERS_SET_ARM64`], [`HELPERS_SET_ANDROID`]): the catalogue
    /// another build parses, for what the phone lists on every host (`crate::phone_models`).
    ///
    /// # Errors
    /// As [`Catalogue::parse_with`].
    pub fn parse_for(text: &str, offers_npu: bool, helpers: &str) -> Result<Self, CatalogueError> {
        let raw: RawManifest = toml::from_str(text).map_err(|e| manifest_err(e.to_string()))?;
        let mut ids = BTreeSet::new();
        let mut artefacts = Vec::new();
        for a in raw.artefacts {
            if !ids.insert(a.id.clone()) {
                return Err(manifest_err(format!("artefact id `{}` repeats", a.id)));
            }
            if a.location != "cache" {
                // Committed files (location `repo`) are not models; none is listed today.
                return Err(manifest_err(format!(
                    "artefact `{}` has location `{}`; models are downloaded (`cache`)",
                    a.id, a.location
                )));
            }
            if !a.url.starts_with("https://") {
                return Err(manifest_err(format!(
                    "artefact `{}` url is not https",
                    a.id
                )));
            }
            if !is_sha256(&a.sha256) {
                return Err(manifest_err(format!(
                    "artefact `{}` sha256 is not lower-case hex",
                    a.id
                )));
            }
            check_path(&a.path)?;
            check_path(&format!("{}.part", a.path))?;
            let extract = match a.extract {
                None => None,
                Some(x) => {
                    // Every archive of this manifest is one the app extracts (zip only since
                    // T10.4s): another format is refused here, never half supported. The rule
                    // of xtask's `Manifest::parse_models` (a rule change edits both).
                    if archive::Format::parse(&x.format).is_none() {
                        return Err(manifest_err(format!(
                            "artefact `{}` is a `{}` archive; the app extracts only zip",
                            a.id, x.format
                        )));
                    }
                    for path in extract_cache_paths(&x.into) {
                        check_path(&path)?;
                    }
                    for m in &x.members {
                        check_path(&m.path)?;
                        check_path(&format!("{}/{}", x.into, m.path))?;
                        if !is_sha256(&m.sha256) {
                            return Err(manifest_err(format!(
                                "artefact `{}` member `{}` sha256 is not lower-case hex",
                                a.id, m.path
                            )));
                        }
                    }
                    Some(Extract {
                        format: x.format,
                        into: x.into,
                        members: x.members,
                    })
                }
            };
            artefacts.push(Artefact {
                id: a.id,
                sets: a.sets,
                url: a.url,
                path: a.path,
                sha256: a.sha256,
                size: a.size,
                extract,
            });
        }
        let mut names = BTreeSet::new();
        let mut models = Vec::new();
        for m in raw.models {
            let engine = Engine::parse(&m.engine)
                .ok_or_else(|| manifest_err(format!("model `{}` engine `{}`", m.name, m.engine)))?;
            Self::check_model_artefacts(&artefacts, &m.name, &m.artefacts)?;
            if !names.insert(m.name.clone()) {
                return Err(manifest_err(format!("model `{}` repeats", m.name)));
            }
            models.push(Model {
                name: m.name,
                kind: ModelKind::Transcription,
                engine,
                artefacts: m.artefacts,
                languages: m.languages,
                detects_language: m.detects_language,
            });
        }
        for a in artefacts
            .iter()
            .filter(|a| a.sets.iter().any(|s| s == SUMMARY_SET))
        {
            if a.extract.is_some() {
                return Err(manifest_err(format!(
                    "summary model `{}` is an archive",
                    a.id
                )));
            }
            if !names.insert(a.id.clone()) {
                return Err(manifest_err(format!("model `{}` repeats", a.id)));
            }
            models.push(Model {
                name: a.id.clone(),
                kind: ModelKind::Summary,
                engine: Engine::Llama,
                artefacts: vec![a.id.clone()],
                languages: Vec::new(),
                detects_language: false,
            });
        }
        for a in artefacts
            .iter()
            .filter(|a| a.sets.iter().any(|s| s == NPU_SET))
        {
            let base = Self::npu_base_of(a, &models)?;
            let (languages, detects_language) = (base.languages.clone(), base.detects_language);
            if !offers_npu {
                continue;
            }
            if !names.insert(a.id.clone()) {
                return Err(manifest_err(format!("model `{}` repeats", a.id)));
            }
            models.push(Model {
                name: a.id.clone(),
                kind: ModelKind::NpuVersion,
                engine: Engine::ParakeetTdt,
                artefacts: vec![a.id.clone()],
                languages,
                detects_language,
            });
        }
        let helpers = Self::helpers_of(&artefacts, helpers)?;
        if !helpers.is_empty() {
            if !names.insert(HELPERS_MODEL.to_owned()) {
                return Err(manifest_err(format!("model `{HELPERS_MODEL}` repeats")));
            }
            models.push(Model {
                name: HELPERS_MODEL.to_owned(),
                kind: ModelKind::Helpers,
                engine: Engine::Helpers,
                artefacts: helpers,
                languages: Vec::new(),
                detects_language: false,
            });
        }
        let mut ladders = Vec::new();
        for l in raw.ladders {
            let backend = backend_of(&l.backend)
                .ok_or_else(|| manifest_err(format!("ladder backend `{}`", l.backend)))?;
            let scope = match l.scope.as_str() {
                "english" => Scope::English,
                "multilingual" => Scope::Multilingual,
                other => return Err(manifest_err(format!("ladder scope `{other}`"))),
            };
            for name in &l.models {
                if !models
                    .iter()
                    .any(|m| m.name == *name && m.kind == ModelKind::Transcription)
                {
                    return Err(manifest_err(format!(
                        "ladder {} {} names unknown model `{name}`",
                        l.backend, l.scope
                    )));
                }
            }
            ladders.push(Ladder {
                backend,
                scope,
                models: l.models,
            });
        }
        let cuda_archives = Self::cuda_archives_of(&artefacts, raw.cuda_archives)?;
        let cuda_retired = Self::cuda_retired_of(&cuda_archives, raw.cuda_retired)?;
        Ok(Self {
            artefacts,
            models,
            ladders,
            cuda_archives,
            cuda_retired,
        })
    }

    /// Checks `[[cuda_archive]]` (the rules of xtask's `Manifest::validate_cuda`): a known part
    /// and an extractable format; an artefact that exists, used by one archive only; every file
    /// a plain name, unique without regard to case across both parts, its digest and size given
    /// and equal to the artefact's own pin of that member if it has one; and no artefact stored
    /// inside the CUDA folder, whose contents are the parts' alone.
    fn cuda_archives_of(
        artefacts: &[Artefact],
        raw: Vec<RawCudaArchive>,
    ) -> Result<Vec<CudaArchive>, CatalogueError> {
        for a in artefacts {
            let into = a.extract.as_ref().map_or("", |x| x.into.as_str());
            if in_cuda_folder(&a.path) || in_cuda_folder(into) {
                return Err(manifest_err(format!(
                    "artefact `{}` is stored inside the CUDA folder",
                    a.id
                )));
            }
        }
        let mut used = BTreeSet::new();
        let mut names = BTreeSet::new();
        let mut archives = Vec::new();
        for r in raw {
            let ctx = format!("cuda_archive `{}`", r.artefact);
            let part = CudaPart::parse(&r.part)
                .ok_or_else(|| manifest_err(format!("{ctx}: unknown part `{}`", r.part)))?;
            if archive::Format::parse(&r.format).is_none() {
                return Err(manifest_err(format!(
                    "{ctx}: the app cannot extract format `{}`",
                    r.format
                )));
            }
            let artefact = artefacts
                .iter()
                .find(|a| a.id == r.artefact)
                .ok_or_else(|| manifest_err(format!("{ctx}: unknown artefact")))?;
            if !used.insert(r.artefact.clone()) {
                return Err(manifest_err(format!("{ctx}: listed twice")));
            }
            if r.files.is_empty() {
                return Err(manifest_err(format!("{ctx}: names no file")));
            }
            for f in &r.files {
                if !is_plain_name(&f.name) {
                    return Err(manifest_err(format!(
                        "{ctx}: file name `{}` is not a plain name",
                        f.name
                    )));
                }
                if !names.insert(f.name.to_lowercase()) {
                    return Err(manifest_err(format!(
                        "{ctx}: file name `{}` repeats",
                        f.name
                    )));
                }
                check_path(&f.member)?;
                if !is_sha256(&f.sha256) || f.size == 0 {
                    return Err(manifest_err(format!(
                        "{ctx}: file `{}` needs a sha256 and a size",
                        f.name
                    )));
                }
                let pin = artefact
                    .extract
                    .as_ref()
                    .and_then(|x| x.members.iter().find(|m| m.path == f.member));
                if pin.is_some_and(|m| m.sha256 != f.sha256 || m.size != f.size) {
                    return Err(manifest_err(format!(
                        "{ctx}: file `{}` differs from the artefact's own pin",
                        f.name
                    )));
                }
            }
            archives.push(CudaArchive {
                part,
                artefact: r.artefact,
                format: r.format,
                files: r.files,
            });
        }
        Ok(archives)
    }

    /// Checks `[[cuda_retired]]` (T12.48, the rules of xtask's `Manifest::validate_cuda`): every
    /// name a plain name, unique without regard to case, and pinned by no part.
    fn cuda_retired_of(
        archives: &[CudaArchive],
        raw: Vec<RawCudaRetired>,
    ) -> Result<Vec<String>, CatalogueError> {
        let pinned: BTreeSet<String> = archives
            .iter()
            .flat_map(|a| a.files.iter().map(|f| f.name.to_lowercase()))
            .collect();
        let mut seen = BTreeSet::new();
        let mut names = Vec::new();
        for r in raw {
            let ctx = format!("cuda_retired `{}`", r.name);
            if !is_plain_name(&r.name) {
                return Err(manifest_err(format!("{ctx}: not a plain name")));
            }
            let lower = r.name.to_lowercase();
            if pinned.contains(&lower) {
                return Err(manifest_err(format!("{ctx}: a part still pins it")));
            }
            if !seen.insert(lower) {
                return Err(manifest_err(format!("{ctx}: repeats")));
            }
            names.push(r.name);
        }
        Ok(names)
    }

    /// The archives of the opt-in CUDA folder, in manifest order ([`crate::cuda`]).
    #[must_use]
    pub fn cuda_archives(&self) -> &[CudaArchive] {
        &self.cuda_archives
    }

    /// Names an earlier manifest put in the CUDA folder and no part pins now (T12.48): a load
    /// ignores them and a removal or download deletes them ([`crate::cuda`]).
    #[must_use]
    pub fn cuda_retired(&self) -> &[String] {
        &self.cuda_retired
    }

    /// The artefact ids of helpers set `set`; an archive among them must be one the app can
    /// extract and must pin what it holds (only pinned members are extracted).
    fn helpers_of(artefacts: &[Artefact], set: &str) -> Result<Vec<String>, CatalogueError> {
        let mut ids = Vec::new();
        for a in artefacts.iter().filter(|a| a.sets.iter().any(|s| s == set)) {
            if let Some(x) = &a.extract
                && (archive::Format::parse(&x.format).is_none() || x.members.is_empty())
            {
                return Err(manifest_err(format!(
                    "helper `{}` is an archive the app cannot extract (format `{}`, {} members)",
                    a.id,
                    x.format,
                    x.members.len()
                )));
            }
            ids.push(a.id.clone());
        }
        Ok(ids)
    }

    /// The Parakeet TDT transcription model (of `models`) whose NPU version artefact `a` is: a
    /// zip the app extracts, in set [`NPU_SET`] only, pinning what it holds, extracted into
    /// `parakeet-qnn/<model>`.
    fn npu_base_of<'m>(a: &Artefact, models: &'m [Model]) -> Result<&'m Model, CatalogueError> {
        let bad = |why: &str| manifest_err(format!("NPU version `{}` {why}", a.id));
        if a.sets.iter().any(|s| s != NPU_SET) {
            return Err(bad("is in another set too"));
        }
        let Some(x) = &a.extract else {
            return Err(bad("is not an archive"));
        };
        if archive::Format::parse(&x.format) != Some(archive::Format::Zip) || x.members.is_empty() {
            return Err(bad("is not a zip that pins its files"));
        }
        let base = x
            .into
            .strip_prefix(NPU_DIR)
            .and_then(|r| r.strip_prefix('/'))
            .ok_or_else(|| bad("is not extracted into parakeet-qnn/<model>"))?;
        models
            .iter()
            .find(|m| {
                m.name == base
                    && m.kind == ModelKind::Transcription
                    && m.engine == Engine::ParakeetTdt
            })
            .ok_or_else(|| bad("is for no Parakeet TDT model of the manifest"))
    }

    /// The NPU version of transcription model `base` when this catalogue lists one (an ARM64
    /// build, [`NPU_OFFERED`]).
    #[must_use]
    pub fn npu_version_of(&self, base: &str) -> Option<&Model> {
        self.models_of(ModelKind::NpuVersion)
            .find(|m| self.npu_base(&m.name) == Some(base))
    }

    /// The transcription model whose NPU version `name` is.
    #[must_use]
    pub fn npu_base(&self, name: &str) -> Option<&str> {
        let m = self
            .model(name)
            .filter(|m| m.kind == ModelKind::NpuVersion)?;
        let x = self.artefact(m.artefacts.first()?)?.extract.as_ref()?;
        x.into.strip_prefix(NPU_DIR)?.strip_prefix('/')
    }

    fn check_model_artefacts(
        artefacts: &[Artefact],
        model: &str,
        ids: &[String],
    ) -> Result<(), CatalogueError> {
        if ids.is_empty() {
            return Err(manifest_err(format!("model `{model}` has no artefacts")));
        }
        for id in ids {
            let a = artefacts.iter().find(|a| a.id == *id).ok_or_else(|| {
                manifest_err(format!("model `{model}` names unknown artefact `{id}`"))
            })?;
            // Removal reads files, not extracted archives; only the speech helpers, which
            // are never removed, are archives.
            if a.extract.is_some() {
                return Err(manifest_err(format!(
                    "model `{model}` artefact `{id}` is an archive"
                )));
            }
        }
        Ok(())
    }

    /// Every artefact, in manifest order.
    #[must_use]
    pub fn artefacts(&self) -> &[Artefact] {
        &self.artefacts
    }

    /// The artefact `id`.
    #[must_use]
    pub fn artefact(&self, id: &str) -> Option<&Artefact> {
        self.artefacts.iter().find(|a| a.id == id)
    }

    /// Every model, transcription models first, in manifest order.
    #[must_use]
    pub fn models(&self) -> &[Model] {
        &self.models
    }

    /// The model `name` (matched exactly).
    #[must_use]
    pub fn model(&self, name: &str) -> Option<&Model> {
        self.models.iter().find(|m| m.name == name)
    }

    /// The model that `path`, a file under any models directory, belongs to: an artefact's
    /// file or a pinned member of its archive. `None` for a file no model holds (a library of
    /// a set the app does not offer, a local NPU conversion).
    #[must_use]
    pub fn model_of_file(&self, path: &Path) -> Option<&Model> {
        let holds = |a: &Artefact| {
            path.ends_with(&a.path)
                || a.extract.as_ref().is_some_and(|x| {
                    x.members
                        .iter()
                        .any(|m| path.ends_with(Path::new(&x.into).join(&m.path)))
                })
        };
        self.models.iter().find(|m| {
            m.artefacts
                .iter()
                .filter_map(|id| self.artefact(id))
                .any(holds)
        })
    }

    /// Whether the speech helpers are installed in the models folder that holds `path`, a file
    /// some model's artefact names; `None` when `path` is no such file. Sizes only.
    #[must_use]
    pub fn helpers_beside(&self, path: &Path) -> Option<bool> {
        let rel = self
            .artefacts
            .iter()
            .find(|a| path.ends_with(&a.path))
            .map(|a| Path::new(&a.path))?;
        let keep = path
            .components()
            .count()
            .checked_sub(rel.components().count())?;
        let root: PathBuf = path.components().take(keep).collect();
        Some(self.is_installed(&ModelDir::new(root), HELPERS_MODEL))
    }

    /// The models of one kind, in manifest order.
    pub fn models_of(&self, kind: ModelKind) -> impl Iterator<Item = &Model> {
        self.models.iter().filter(move |m| m.kind == kind)
    }

    /// Every ladder, in manifest order.
    #[must_use]
    pub fn ladders(&self) -> &[Ladder] {
        &self.ladders
    }

    /// The ladder of `backend` and `scope`, if the manifest has one.
    #[must_use]
    pub fn ladder(&self, backend: BackendKind, scope: Scope) -> Option<&Ladder> {
        self.ladders
            .iter()
            .find(|l| l.backend == backend && l.scope == scope)
    }

    fn require(&self, name: &str) -> Result<&Model, CatalogueError> {
        self.model(name)
            .ok_or_else(|| CatalogueError::UnknownModel(name.to_owned()))
    }

    /// The artefacts model `name` needs.
    ///
    /// # Errors
    /// [`CatalogueError::UnknownModel`].
    pub fn artefacts_of(&self, name: &str) -> Result<Vec<&Artefact>, CatalogueError> {
        let model = self.require(name)?;
        Ok(model
            .artefacts
            .iter()
            .filter_map(|id| self.artefact(id))
            .collect())
    }

    /// The bytes model `name` downloads (all its artefacts).
    ///
    /// # Errors
    /// [`CatalogueError::UnknownModel`].
    pub fn download_size(&self, name: &str) -> Result<u64, CatalogueError> {
        Ok(self.artefacts_of(name)?.iter().map(|a| a.size).sum())
    }

    /// Model `name`'s files in `models`, from sizes only (module docs).
    ///
    /// # Errors
    /// [`CatalogueError::UnknownModel`]; [`CatalogueError::Path`].
    pub fn install_state(&self, models: &ModelDir, name: &str) -> Result<Install, CatalogueError> {
        let mut entries = Vec::new();
        for a in self.artefacts_of(name)? {
            let mut state = artefact_state(a, models)?;
            if state == FileState::Present && damaged::holds(models, &a.id) {
                state = FileState::Damaged;
            }
            entries.push((a.id.clone(), a.size, state));
        }
        Ok(Install::from_files(entries))
    }

    /// After a load of model `name`'s files was refused: the full check ([`Self::verify`]), and
    /// each artefact it finds damaged reads as [`FileState::Damaged`] in this process until a
    /// download of it succeeds, so a file of the right size with other bytes is offered for
    /// download again (a same-size damaged file once read as installed, so none was offered)
    /// while install state stays a size check. True when something
    /// was found.
    ///
    /// # Errors
    /// As [`Self::verify`].
    pub fn check_after_refused_load(
        &self,
        models: &ModelDir,
        name: &str,
    ) -> Result<bool, CatalogueError> {
        let problems = self.verify(models, name)?;
        for p in &problems {
            damaged::mark(models, &p.artefact);
        }
        Ok(!problems.is_empty())
    }

    /// The artefacts of `models` that a refused load in this process found damaged
    /// ([`Self::check_after_refused_load`]), in the order found: what a child process (the
    /// model check) reports to the app, which marks them with [`Self::mark_damaged`].
    #[must_use]
    pub fn found_damaged(models: &ModelDir) -> Vec<String> {
        damaged::of(models)
    }

    /// Marks `artefacts` of `models` damaged in this process, as a refused load here would
    /// have: another process (the model check's child) found them so. Ids this catalogue does
    /// not hold are ignored; returns how many were marked.
    pub fn mark_damaged(&self, models: &ModelDir, artefacts: &[String]) -> usize {
        artefacts
            .iter()
            .filter(|a| self.artefact(a).is_some())
            .inspect(|a| damaged::mark(models, a))
            .count()
    }

    /// Puts back every extraction a crash left aside in `models` (`archive::restore_aside`), so
    /// the install needs no new download. Call it at start, before any download can run: it would
    /// otherwise race that download's own swap. Goes on past a failure, which costs only that
    /// download; returns how many came back.
    ///
    /// Also tidies each [`RETIRED_EXTRACTIONS`] entry this catalogue no longer extracts
    /// ([`Self::tidy_retired`]); a folder put back there counts too.
    #[must_use]
    pub fn recover_extractions(&self, models: &ModelDir) -> usize {
        let current = self
            .artefacts
            .iter()
            .filter_map(|a| a.extract.as_ref()?.dir(models).ok())
            .filter(|into| matches!(archive::restore_aside(into), Ok(true)))
            .count();
        current + self.tidy_retired(models)
    }

    /// For each [`RETIRED_EXTRACTIONS`] entry whose folder and archive no artefact of this
    /// catalogue names: puts `<into>.old` back when a crash left it without `<into>` (the
    /// files there are what the plain artefacts that replaced the archive read), else removes a
    /// stale `<into>.old` and `<into>.tmp`; then removes the archive and its `.part`. Every path
    /// comes from the fixed entry, jailed under `models` and never from a listing; the
    /// extraction marker inside `<into>` is left alone. A failure costs only that item. Returns
    /// how many folders were put back.
    fn tidy_retired(&self, models: &ModelDir) -> usize {
        let mut restored = 0;
        for r in &RETIRED_EXTRACTIONS {
            let claimed = self.artefacts.iter().any(|a| {
                a.path == r.archive || a.extract.as_ref().is_some_and(|x| x.into == r.into)
            });
            if claimed {
                continue;
            }
            if let Ok(into) = jail_join(models.root(), r.into) {
                match archive::restore_aside(&into) {
                    Ok(true) => restored += 1,
                    Ok(false) => {
                        // `<into>` is there (or nothing is): an aside or temp copy is stale.
                        if into.exists() {
                            let _ = remove_entry(&archive::aside_dir(&into));
                        }
                        let _ = remove_entry(&archive::tmp_dir(&into));
                    }
                    Err(_) => {}
                }
            }
            if let Ok(file) = jail_join(models.root(), r.archive) {
                // Files only: a folder that happens to carry the archive's name is not ours.
                let _ = remove_file_entry(&part_path(&file));
                let _ = remove_file_entry(&file);
            }
        }
        restored
    }

    /// Whether every file of model `name` is in `models` with its manifest size.
    #[must_use]
    pub fn is_installed(&self, models: &ModelDir, name: &str) -> bool {
        self.install_state(models, name)
            .is_ok_and(|i| i.state == InstallState::Installed)
    }

    /// The full check of model `name`: every artefact's size and SHA-256, for an archive
    /// every pinned member's instead (reads every byte). Empty when all match.
    ///
    /// # Errors
    /// [`CatalogueError::UnknownModel`]; [`CatalogueError::Path`]; [`CatalogueError::Io`]
    /// for a file that exists but cannot be read.
    pub fn verify(&self, models: &ModelDir, name: &str) -> Result<Vec<Problem>, CatalogueError> {
        let mut problems = Vec::new();
        for a in self.artefacts_of(name)? {
            let found = match &a.extract {
                Some(x) => x.member_problems(models)?,
                None => file_problem(&a.file(models)?, &a.sha256, a.size)?
                    .into_iter()
                    .collect(),
            };
            problems.extend(found.into_iter().map(|what| Problem {
                artefact: a.id.clone(),
                what,
            }));
        }
        Ok(problems)
    }

    /// Removes model `name`'s files and partial downloads from `models` (module docs),
    /// unless it is one of `chosen` (the chosen transcription and summary models, the stored
    /// check's model and fallback: `host::protected_models`),
    /// [`crate::host::FALLBACK_MODEL`] or the speech helpers, which are always kept. A file
    /// that another installed model also uses is kept and listed.
    ///
    /// # Errors
    /// [`CatalogueError::Chosen`] (nothing removed); [`CatalogueError::UnknownModel`];
    /// [`CatalogueError::Path`]; [`CatalogueError::Io`] when a file cannot be removed
    /// (files removed before it stay removed and are not counted).
    pub fn remove(
        &self,
        models: &ModelDir,
        name: &str,
        chosen: &[&str],
    ) -> Result<Removed, CatalogueError> {
        let model = self.require(name)?;
        if chosen.contains(&name)
            || name == crate::host::FALLBACK_MODEL
            || model.kind == ModelKind::Helpers
        {
            return Err(CatalogueError::Chosen(name.to_owned()));
        }
        let shared: BTreeSet<&str> = self
            .models
            .iter()
            .filter(|m| m.name != name && self.is_installed(models, &m.name))
            .flat_map(|m| m.artefacts.iter().map(String::as_str))
            .collect();
        let mut removed = Removed::default();
        for a in self.artefacts_of(name)? {
            if shared.contains(a.id.as_str()) {
                removed.kept_shared.push(a.id.clone());
                continue;
            }
            let file = a.file(models)?;
            for path in [part_path(&file), file] {
                let size = match std::fs::metadata(&path) {
                    Ok(m) if m.is_file() => m.len(),
                    Ok(_) => continue,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(io_error(&path)(e)),
                };
                match std::fs::remove_file(&path) {
                    Ok(()) => {
                        removed.bytes_freed += size;
                        removed.files.push(path);
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(io_error(&path)(e)),
                }
            }
            if let Some(x) = &a.extract {
                remove_extraction(x, models, &mut removed)?;
            }
        }
        Ok(removed)
    }
}

/// Removes the extraction of `x` from `models` (an NPU version's folder; the speech helpers are
/// never removed): a copy a crash left aside and a temp folder first, then the folder itself, put
/// aside whole before it is deleted (`archive::aside_dir`), so a folder a meeting has a file of
/// open refuses the removal with every file in place. Counts the pinned members it held. Once the
/// rename succeeded nothing holds a file open, so the delete is not expected to stop part way; if it
/// does, the copy left aside reads as partly installed and is never loaded (`npu_order` needs every
/// file, `backends::verify_qnn_conversion` every digest).
fn remove_extraction(
    x: &Extract,
    models: &ModelDir,
    removed: &mut Removed,
) -> Result<(), CatalogueError> {
    let dir = x.dir(models)?;
    for leftover in [archive::aside_dir(&dir), archive::tmp_dir(&dir)] {
        match std::fs::remove_dir_all(&leftover) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_error(&leftover)(e)),
        }
    }
    if !dir.is_dir() {
        return Ok(());
    }
    let mut held = Vec::new();
    for m in &x.members {
        let path = jail_join(&dir, &m.path)?;
        if let Ok(meta) = std::fs::metadata(&path)
            && meta.is_file()
        {
            held.push((path, meta.len()));
        }
    }
    let aside = archive::aside_dir(&dir);
    std::fs::rename(&dir, &aside).map_err(io_error(&dir))?;
    std::fs::remove_dir_all(&aside).map_err(io_error(&aside))?;
    for (path, size) in held {
        removed.bytes_freed += size;
        removed.files.push(path);
    }
    Ok(())
}

/// Fetches one file: `(url, dest, expected, cancel, progress(done, total))`, as
/// `download::Downloader::fetch`.
pub type FetchFn<'a> = dyn FnMut(
        &Url,
        &Path,
        &Expected<'_>,
        &CancelToken,
        &mut dyn FnMut(u64, u64),
    ) -> Result<Outcome, DownloadError>
    + 'a;

/// Why [`Catalogue::download`] failed.
#[derive(Debug)]
pub enum ModelDownloadError {
    /// An unknown model, a bad path or URL.
    Catalogue(CatalogueError),
    /// An artefact's download failed.
    Download {
        /// The artefact id.
        artefact: String,
        /// What failed.
        error: DownloadError,
    },
    /// A downloaded archive could not be extracted; the archive is kept.
    Extract {
        /// The artefact id.
        artefact: String,
        /// What failed.
        error: ExtractError,
    },
}

impl ModelDownloadError {
    /// A failed extraction of artefact `a`; a cancelled one is a cancelled download (the archive
    /// is kept, so a later run picks up there).
    pub(crate) fn of_extraction(a: &Artefact, error: ExtractError) -> Self {
        match error {
            ExtractError::Cancelled => Self::Download {
                artefact: a.id.clone(),
                error: DownloadError::Cancelled {
                    done: a.size,
                    total: a.size,
                },
            },
            error => Self::Extract {
                artefact: a.id.clone(),
                error,
            },
        }
    }

    /// Whether it was cancelled (the `.part` is kept).
    #[must_use]
    pub fn cancelled(&self) -> bool {
        matches!(
            self,
            Self::Download {
                error: DownloadError::Cancelled { .. },
                ..
            }
        )
    }

    /// Whether starting it again can succeed without the user changing anything (a kept
    /// `.part`, a network or server failure).
    #[must_use]
    pub fn retryable(&self) -> bool {
        match self {
            Self::Catalogue(_) => false,
            Self::Download { error, .. } => {
                error.resumable()
                    || matches!(
                        error,
                        DownloadError::Request { .. }
                            | DownloadError::Status { .. }
                            | DownloadError::Verification { .. }
                            | DownloadError::TooLong { .. }
                    )
            }
            // A full disk can clear; an archive that matched its pin and is refused cannot.
            Self::Extract { error, .. } => {
                matches!(error, ExtractError::Io { .. } | ExtractError::InUse { .. })
            }
        }
    }
}

impl fmt::Display for ModelDownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Catalogue(e) => write!(f, "{e}"),
            Self::Download { error, .. } => write!(f, "{error}"),
            Self::Extract { error, .. } => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ModelDownloadError {}

impl Catalogue {
    /// Downloads model `name` into `models`: each artefact in manifest order through `fetch`
    /// (a file already present with its size and SHA-256 costs no request; the fetch checks
    /// that). `progress(done, total)` counts bytes over the whole model: the artefacts
    /// finished plus the current one's bytes held. Stops at the first failure (a
    /// cancellation is [`DownloadError::Cancelled`]); the artefacts finished before stay. An
    /// archive whose pinned members are already in place, with their SHA-256 (otherwise it is
    /// downloaded again, which repairs them), costs no request; a downloaded one is extracted
    /// and deleted (module docs).
    ///
    /// # Errors
    /// [`ModelDownloadError`].
    pub fn download(
        &self,
        models: &ModelDir,
        name: &str,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(u64, u64),
        fetch: &mut FetchFn<'_>,
    ) -> Result<(), ModelDownloadError> {
        let artefacts = self
            .artefacts_of(name)
            .map_err(ModelDownloadError::Catalogue)?;
        let total: u64 = artefacts.iter().map(|a| a.size).sum();
        let mut finished = 0u64;
        progress(0, total);
        for a in artefacts {
            if let Some(x) = &a.extract {
                // A crash's copy costs no request; a failure here is reported by the extraction.
                if let Ok(into) = x.dir(models) {
                    let _ = archive::restore_aside(&into);
                }
                let problems = x
                    .member_problems(models)
                    .map_err(ModelDownloadError::Catalogue)?;
                if problems.is_empty() {
                    damaged::clear(models, &a.id);
                    finished += a.size;
                    progress(finished, total);
                    continue;
                }
            }
            let dest = a.file(models).map_err(ModelDownloadError::Catalogue)?;
            let url = Url::parse(&a.url).map_err(|e| {
                ModelDownloadError::Catalogue(CatalogueError::Manifest(format!(
                    "artefact `{}` url: {e}",
                    a.id
                )))
            })?;
            let exp = Expected {
                sha256: &a.sha256,
                size: a.size,
            };
            fetch(&url, &dest, &exp, cancel, &mut |done, _| {
                progress(finished + done.min(a.size), total);
            })
            .map_err(|error| ModelDownloadError::Download {
                artefact: a.id.clone(),
                error,
            })?;
            if let Some(x) = &a.extract {
                extract_download(a, x, &dest, models, cancel)?;
            }
            damaged::clear(models, &a.id);
            finished += a.size;
            progress(finished, total);
        }
        Ok(())
    }
}

/// Extracts the archive just verified at `archive`, then deletes it (the members are what a
/// run reads; a failure to delete it only costs disk). A cancel before or during the extraction,
/// or a failed extraction, keeps the archive for the next run.
fn extract_download(
    a: &Artefact,
    x: &Extract,
    archive: &Path,
    models: &ModelDir,
    cancel: &CancelToken,
) -> Result<(), ModelDownloadError> {
    if cancel.is_cancelled() {
        return Err(ModelDownloadError::Download {
            artefact: a.id.clone(),
            error: DownloadError::Cancelled {
                done: a.size,
                total: a.size,
            },
        });
    }
    let into = x.dir(models).map_err(ModelDownloadError::Catalogue)?;
    archive::extract_verified(archive, x, &into, &a.sha256, cancel)
        .map_err(|error| ModelDownloadError::of_extraction(a, error))?;
    let _ = std::fs::remove_file(archive);
    Ok(())
}

/// Artefacts a refused load found damaged ([`Catalogue::check_after_refused_load`]), by models
/// folder: process-wide, cleared by a successful download of the artefact.
mod damaged {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use crate::backends::ModelDir;

    static FOUND: Mutex<Vec<(PathBuf, String)>> = Mutex::new(Vec::new());

    fn found() -> std::sync::MutexGuard<'static, Vec<(PathBuf, String)>> {
        FOUND
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The models folder as one key however it was named (relative, another case, a link):
    /// its canonical path, or the path as given when it cannot be resolved (a folder that does
    /// not exist holds nothing marked).
    fn root(models: &ModelDir) -> PathBuf {
        std::fs::canonicalize(models.root()).unwrap_or_else(|_| models.root().to_owned())
    }

    pub(super) fn mark(models: &ModelDir, artefact: &str) {
        let root = root(models);
        let mut f = found();
        if !f.iter().any(|(r, a)| *r == root && a == artefact) {
            f.push((root, artefact.to_owned()));
        }
    }

    pub(super) fn holds(models: &ModelDir, artefact: &str) -> bool {
        // Nothing marked, the usual case: no path to resolve.
        if found().is_empty() {
            return false;
        }
        let root = root(models);
        found().iter().any(|(r, a)| *r == root && a == artefact)
    }

    pub(super) fn of(models: &ModelDir) -> Vec<String> {
        if found().is_empty() {
            return Vec::new();
        }
        let root = root(models);
        found()
            .iter()
            .filter(|(r, _)| *r == root)
            .map(|(_, a)| a.clone())
            .collect()
    }

    pub(super) fn clear(models: &ModelDir, artefact: &str) {
        let root = root(models);
        found().retain(|(r, a)| !(*r == root && a == artefact));
    }
}

/// One artefact's file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    /// The file has its manifest size.
    Present,
    /// No file, but a `.part` holding this many bytes (at most the manifest size counts).
    Partial(u64),
    /// A file of another size (an interrupted copy): replaced by the next download.
    WrongSize(u64),
    /// Neither the file nor a `.part`.
    Missing,
    /// The manifest size, but a refused load found other bytes in it
    /// ([`Catalogue::check_after_refused_load`]): replaced by the next download.
    Damaged,
}

/// An archive the manifest no longer has, which older versions extracted (manifest paths
/// relative to the models folder).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RetiredExtraction {
    /// Its former `extract.into`.
    pub(crate) into: &'static str,
    /// Its former `path`.
    pub(crate) archive: &'static str,
}

/// Archives replaced by plain artefacts at their members' paths, tidied at start by
/// [`Catalogue::recover_extractions`]. T10.4s: the sherpa-onnx segmentation archive, whose
/// `model.onnx` and `LICENSE` are now plain files inside the same folder.
pub(crate) const RETIRED_EXTRACTIONS: [RetiredExtraction; 1] = [RetiredExtraction {
    into: "pyannote-segmentation-3.0",
    archive: "archives/sherpa-onnx-pyannote-segmentation-3-0.tar.bz2",
}];

/// Removes `path` if something is there: a folder with everything in it, a file, or a link
/// itself (never what it points to). Absent is success.
fn remove_entry(path: &Path) -> io::Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let kind = meta.file_type();
    if kind.is_symlink() {
        // A link to a folder is a directory entry on Windows: try both forms of the link.
        return std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path));
    }
    if kind.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// Removes path only when it is a file or a link (the link itself, never what it points to);
/// a folder there is left alone. Absent is success.
fn remove_file_entry(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_dir() => Ok(()),
        Ok(m) if m.file_type().is_symlink() => {
            std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
        }
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub(crate) fn file_state(path: &Path, size: u64) -> FileState {
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() && m.len() == size => FileState::Present,
        Ok(m) if m.is_file() => FileState::WrongSize(m.len()),
        _ => match std::fs::metadata(part_path(path)) {
            Ok(m) if m.is_file() => FileState::Partial(m.len()),
            _ => FileState::Missing,
        },
    }
}

/// One artefact on disk: its file; for an archive, present once its pinned members are, and
/// a complete archive that is not extracted yet is partial (the extraction is still to come).
fn artefact_state(a: &Artefact, models: &ModelDir) -> Result<FileState, CatalogueError> {
    let file = file_state(&a.file(models)?, a.size);
    let Some(x) = &a.extract else {
        return Ok(file);
    };
    if x.members_present(models)? {
        return Ok(FileState::Present);
    }
    Ok(match file {
        FileState::Present => FileState::Partial(a.size),
        other => other,
    })
}

/// A model's install state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallState {
    /// Every file has its manifest size.
    Installed,
    /// Some bytes are held (complete files or `.part`s), not all.
    Partial,
    /// Nothing is held.
    Missing,
}

/// A model's files on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Install {
    /// The summary.
    pub state: InstallState,
    /// Bytes held towards the download: complete files plus `.part` bytes (each at most
    /// its artefact's size); a file of the wrong size counts nothing.
    pub held: u64,
    /// The download size.
    pub total: u64,
    /// Each artefact's file.
    pub files: Vec<(String, FileState)>,
}

impl Install {
    /// From each artefact's id, manifest size and file state.
    fn from_files(entries: Vec<(String, u64, FileState)>) -> Self {
        let total = entries.iter().map(|(_, size, _)| size).sum();
        let installed = entries.iter().all(|(_, _, f)| *f == FileState::Present);
        let held = entries
            .iter()
            .map(|(_, size, f)| match f {
                FileState::Present => *size,
                FileState::Partial(n) => (*n).min(*size),
                FileState::WrongSize(_) | FileState::Missing | FileState::Damaged => 0,
            })
            .sum();
        let state = if installed {
            InstallState::Installed
        } else if held > 0 {
            InstallState::Partial
        } else {
            InstallState::Missing
        };
        Self {
            state,
            held,
            total,
            files: entries.into_iter().map(|(id, _, f)| (id, f)).collect(),
        }
    }
}

/// One artefact that failed [`Catalogue::verify`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// The artefact id.
    pub artefact: String,
    /// What is wrong (missing, size, digest).
    pub what: String,
}

/// What [`Catalogue::remove`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Removed {
    /// Bytes of the files removed (complete files and `.part`s).
    pub bytes_freed: u64,
    /// The files removed.
    pub files: Vec<PathBuf>,
    /// Artefacts kept because another installed model uses them.
    pub kept_shared: Vec<String>,
    /// What a CUDA part's removal left in the folder that belongs to no part (`crate::cuda`).
    pub left_in_folder: Vec<String>,
}
