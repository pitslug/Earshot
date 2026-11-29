//! ONNX Runtime environment, execution-provider selection and honest backend reporting.
//!
//! - ONNX Runtime is a shared library loaded at run time (ort `load-dynamic`) from Microsoft's
//!   official release, fetched by `cargo xtask fetch-models` ([`ORT_CPU_DYLIB`],
//!   [`ORT_CUDA_DYLIB`] relative to the models directory). [`init`] loads it once per process
//!   and must run before any session is created; nothing falls back to a library found on
//!   `PATH`.
//! - One process-wide [`ort::environment::Environment`] (ONNX Runtime allows only one), built
//!   by [`init`] with **telemetry disabled** (ONNX Runtime enables its Windows ETW telemetry
//!   by default; PLAN.md 3.9 forbids telemetry).
//! - [`OnnxSession::load`] registers the requested [`Provider`] with `error_on_failure`, so a
//!   provider that cannot be initialised is an error, never a silent CPU fallback. Falling
//!   back is the caller's decision (PLAN.md 3.4 auto-selection lives in the runtime).
//! - Which provider actually runs the graph is taken from ONNX Runtime's own node-placement
//!   log for the session (`"All nodes placed on [CPUExecutionProvider]"`,
//!   `"Node(s) placed on [CUDAExecutionProvider]"`), captured with a per-session logger, not
//!   inferred from what was requested. See [`Placement`].
//! - **A QNN session is never closed** (T12.12b). QNN plugin v2.7.0 ends the process (0xC0000005)
//!   when it loads an EP context model after any QNN session of the process was closed, unless an
//!   ordinary QNN load came after that close (measured, docs/live-previews.md). So dropping a QNN
//!   [`OnnxSession`] puts its ONNX Runtime session in an idle pool, keyed by the model file and
//!   the [`SessionConfig`], and a later QNN load of the same takes it from there instead of
//!   loading ([`idle_qnn_sessions`]). The pool lives as long as the process.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use earshot_core::asr::BackendKind;
use ort::environment::Environment;
use ort::ep::ExecutionProviderDispatch;
use ort::logging::LogLevel;
use ort::session::Session;

/// ONNX Runtime name of the CPU execution provider.
pub const CPU_EP: &str = "CPUExecutionProvider";
/// ONNX Runtime name of the CUDA execution provider.
pub const CUDA_EP: &str = "CUDAExecutionProvider";
/// ONNX Runtime name of the QNN execution provider.
pub const QNN_EP: &str = "QNNExecutionProvider";

/// ONNX Runtime version these adapters are built and pinned against (models manifest
/// `onnxruntime-win-x64`, ort 2.0.0-rc.15 C API 31).
pub const ORT_VERSION: &str = "1.31.0";
/// The official CPU build of ONNX Runtime for Windows x64, relative to the models directory
/// (manifest id `onnxruntime-win-x64`, set `ci`).
pub const ORT_CPU_DYLIB_X64: &str =
    "onnxruntime/win-x64-1.31.0/onnxruntime-win-x64-1.31.0/lib/onnxruntime.dll";
/// SHA-256 of [`ORT_CPU_DYLIB_X64`], as pinned in `models/manifest.toml`.
pub const ORT_CPU_DYLIB_X64_SHA256: &str =
    "0c42dc4e278f0968fdf9ebf1b1e54a74c657a9942e70803e453c91993451cf4c";
/// The official build of ONNX Runtime for Windows ARM64, relative to the models directory
/// (manifest id `onnxruntime-win-arm64`, sets `arm64` and `qnn`; T8.3).
pub const ORT_CPU_DYLIB_ARM64: &str =
    "onnxruntime/win-arm64-1.31.0/onnxruntime-win-arm64-1.31.0/lib/onnxruntime.dll";
/// SHA-256 of [`ORT_CPU_DYLIB_ARM64`], as pinned in `models/manifest.toml`.
pub const ORT_CPU_DYLIB_ARM64_SHA256: &str =
    "b6da671624bce049c13c34a3b48b7ddfd1b521dbf07d20e83ff9af4441110641";
/// ONNX Runtime for Android, as pinned in `xtask/android-build.toml` (a build input, never in the
/// app's `models/manifest.toml`; artefact `onnxruntime-android`, T10.4f): the arm64-v8a library
/// of Microsoft's `onnxruntime-android` AAR from Maven Central, relative to the models directory,
/// where `cargo xtask android build` reads it to place it in the APK. The APK is packed with legacy JNI
/// packaging (`useLegacyPackaging`, `extractNativeLibs="true"`, both checked by the build), so
/// Android extracts it into the app's native library folder at install, where a caller finds it
/// with [`android_library`]. On Android [`init`] checks its file name and digest; which folder it
/// is read from is the caller's.
pub const ORT_ANDROID_LIB: &str = "onnxruntime/android-1.31.0/jni/arm64-v8a/libonnxruntime.so";
/// The file name of [`ORT_ANDROID_LIB`] in the APK and in the app's native library folder.
pub const ORT_ANDROID_LIB_NAME: &str = "libonnxruntime.so";
/// SHA-256 of [`ORT_ANDROID_LIB`], as pinned in `xtask/android-build.toml`: on Android [`init`] loads
/// no library with any other digest.
pub const ORT_ANDROID_LIB_SHA256: &str =
    "8005a741e57117b4d7b476417706c0e9af13cf1b89db47e60f0cbc56e1af91e0";

/// The APK's ONNX Runtime in the app's native library folder `native_lib_dir`
/// (`ApplicationInfo.nativeLibraryDir`, where Android extracts it at install because the APK
/// uses legacy JNI packaging), to pass to [`init`] with [`ORT_ANDROID_LIB_SHA256`].
pub fn android_library(native_lib_dir: &Path) -> PathBuf {
    native_lib_dir.join(ORT_ANDROID_LIB_NAME)
}

/// Why [`init`] refuses `library` with `expected_sha256` on Android (`android`): a file not named
/// [`ORT_ANDROID_LIB_NAME`], or a digest other than [`ORT_ANDROID_LIB_SHA256`]. It reads only the
/// file name, not the folder. Off Android it refuses nothing.
fn refused_on_android(android: bool, library: &Path, expected_sha256: &str) -> Option<OnnxError> {
    if !android {
        return None;
    }
    let named = library.file_name().and_then(|n| n.to_str()) == Some(ORT_ANDROID_LIB_NAME);
    if named && expected_sha256.eq_ignore_ascii_case(ORT_ANDROID_LIB_SHA256) {
        return None;
    }
    Some(OnnxError::Library(format!(
        "{} with SHA-256 {expected_sha256}: on Android only the app's own {ORT_ANDROID_LIB_NAME} \
         with SHA-256 {ORT_ANDROID_LIB_SHA256} is loaded",
        library.display()
    )))
}

/// The official CPU build of ONNX Runtime for the architecture this binary was built for
/// ([`ORT_CPU_DYLIB_ARM64`] on ARM64, else [`ORT_CPU_DYLIB_X64`]); the QNN plugin is
/// registered into it ([`crate::qnn`]).
pub const ORT_CPU_DYLIB: &str = if cfg!(target_arch = "aarch64") {
    ORT_CPU_DYLIB_ARM64
} else {
    ORT_CPU_DYLIB_X64
};
/// The `cargo xtask fetch-models` set that provides [`ORT_CPU_DYLIB`].
pub const ORT_CPU_SET: &str = if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    "ci"
};
/// The official GPU (CUDA 13) build of ONNX Runtime, relative to the models directory
/// (manifest id `onnxruntime-win-x64-gpu-cuda13`, set `cuda`).
pub const ORT_CUDA_DYLIB: &str = "onnxruntime/win-x64-gpu_cuda13-1.31.0/onnxruntime-win-x64-gpu_cuda13-1.31.0/lib/onnxruntime.dll";
/// SHA-256 of [`ORT_CPU_DYLIB`], as pinned in `models/manifest.toml` (checked by the
/// `runtime_dylib_pins_match_the_manifest` test).
pub const ORT_CPU_DYLIB_SHA256: &str = if cfg!(target_arch = "aarch64") {
    ORT_CPU_DYLIB_ARM64_SHA256
} else {
    ORT_CPU_DYLIB_X64_SHA256
};
/// SHA-256 of [`ORT_CUDA_DYLIB`], as pinned in `models/manifest.toml`.
pub const ORT_CUDA_DYLIB_SHA256: &str =
    "00a206c08241370fdc363887428238fab1d926e9eef2539751c07c6e26059f01";

/// Errors of the ONNX adapters.
#[derive(Debug, Clone, PartialEq)]
pub enum OnnxError {
    /// [`init`] has not loaded ONNX Runtime yet.
    NotInitialised,
    /// The ONNX Runtime library could not be loaded (missing, wrong version, or [`init`] was
    /// already called with a different library).
    Library(String),
    /// The provider was requested but this build does not include it (cargo feature off).
    ProviderNotBuilt(Provider),
    /// The provider is built in but could not be registered (driver, DLL or device missing).
    ProviderFailed {
        /// The provider requested.
        provider: Provider,
        /// ONNX Runtime's message.
        message: String,
    },
    /// The model file is missing or could not be loaded.
    Model(String),
    /// The model's inputs or outputs are not what the adapter expects.
    Signature(String),
    /// ONNX Runtime failed at run time.
    Runtime(String),
}

impl fmt::Display for OnnxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OnnxError::NotInitialised => {
                f.write_str("ONNX Runtime is not loaded; call earshot_onnx::init first")
            }
            OnnxError::Library(m) => write!(f, "ONNX Runtime library: {m}"),
            OnnxError::ProviderNotBuilt(p) => write!(
                f,
                "execution provider {p} is not built into this binary (enable the `{}` feature of earshot-onnx)",
                p.feature()
            ),
            OnnxError::ProviderFailed { provider, message } => {
                write!(
                    f,
                    "execution provider {provider} failed to initialise: {message}"
                )
            }
            OnnxError::Model(m) => write!(f, "ONNX model error: {m}"),
            OnnxError::Signature(m) => write!(f, "unexpected ONNX model signature: {m}"),
            OnnxError::Runtime(m) => write!(f, "ONNX Runtime error: {m}"),
        }
    }
}

impl std::error::Error for OnnxError {}

pub(crate) fn runtime_err(e: impl fmt::Display) -> OnnxError {
    OnnxError::Runtime(e.to_string())
}

/// An execution provider that can be requested for a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provider {
    /// ONNX Runtime's default CPU provider (always built).
    Cpu,
    /// NVIDIA CUDA (cargo feature `cuda`).
    Cuda {
        /// CUDA device ordinal.
        device_id: i32,
    },
    /// Qualcomm QNN HTP (cargo feature `qnn`).
    Qnn,
}

impl Provider {
    /// The cargo feature that builds this provider in (`""` for the CPU).
    #[must_use]
    pub fn feature(self) -> &'static str {
        match self {
            Provider::Cpu => "",
            Provider::Cuda { .. } => "cuda",
            Provider::Qnn => "qnn",
        }
    }

    /// ONNX Runtime's name for the provider.
    #[must_use]
    pub fn ep_name(self) -> &'static str {
        match self {
            Provider::Cpu => CPU_EP,
            Provider::Cuda { .. } => CUDA_EP,
            Provider::Qnn => QNN_EP,
        }
    }

    /// Whether this binary was built with the provider (the cargo feature is on). Says
    /// nothing about whether the hardware or driver is present.
    #[must_use]
    pub fn is_built(self) -> bool {
        match self {
            Provider::Cpu => true,
            Provider::Cuda { .. } => cfg!(feature = "cuda"),
            Provider::Qnn => cfg!(feature = "qnn"),
        }
    }

    fn dispatch(self) -> Result<Option<ExecutionProviderDispatch>, OnnxError> {
        if !self.is_built() {
            return Err(OnnxError::ProviderNotBuilt(self));
        }
        Ok(match self {
            // The CPU provider is always appended by ONNX Runtime; nothing to register.
            Provider::Cpu => None,
            #[cfg(feature = "cuda")]
            Provider::Cuda { device_id } => Some({
                use ort::ep::ArbitrarilyConfigurableExecutionProvider;
                cuda_provider_options(device_id)
                    .into_iter()
                    .fold(ort::ep::CUDA::default(), |ep, (key, value)| {
                        ep.with_arbitrary_config(key, value)
                    })
                    .build()
                    .error_on_failure()
            }),
            // The QNN plugin goes through the device API, not a provider dispatch
            // (`crate::qnn::with_qnn_device`).
            Provider::Qnn => None,
            #[allow(unreachable_patterns)]
            _ => return Err(OnnxError::ProviderNotBuilt(self)),
        })
    }
}

/// The options every CUDA session's provider is built with, as ONNX Runtime's own keys and values
/// (T12.57); everything not listed keeps ONNX Runtime's default.
///
/// `arena_extend_strategy = kSameAsRequested`: by default the CUDA arena grows by powers of two, so
/// a session asking for its 2.27 GiB of encoder weights reserved far more. Measured on the desktop
/// (RTX 5080, Parakeet 0.6B v2, docs/live-previews.md, before this setting existed): the same stored
/// words and placement, real decode median 73 against 71 ms, and a whole call 7.69 -> 6.82 GiB on
/// the card with previews off, 11.24 -> 10.18 GiB with them on.
#[must_use]
pub fn cuda_provider_options(device_id: i32) -> Vec<(&'static str, String)> {
    vec![
        ("device_id", device_id.to_string()),
        ("arena_extend_strategy", "kSameAsRequested".to_owned()),
    ]
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Provider::Cpu => f.write_str("cpu"),
            Provider::Cuda { device_id } => write!(f, "cuda:{device_id}"),
            Provider::Qnn => f.write_str("qnn"),
        }
    }
}

/// Session options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionConfig {
    /// The execution provider to register (CPU nodes always remain available as ONNX
    /// Runtime's fallback for operators the provider does not support).
    pub provider: Provider,
    /// Intra-op threads (`None` = ONNX Runtime's default, one per physical core).
    pub intra_threads: Option<usize>,
    /// Background session (`None`: a normal one): each of ONNX Runtime's intra-op pool
    /// threads runs this first (for example to lower its OS priority), and the pool does
    /// not spin-wait between operators. Neither changes how work is split between the
    /// threads, so outputs equal a normal session's at the same thread count.
    pub background: Option<ThreadStart>,
}

/// A function an intra-op pool thread runs before any work ([`SessionConfig::background`]).
/// Compared by address.
#[derive(Clone, Copy)]
pub struct ThreadStart(pub fn());

impl fmt::Debug for ThreadStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ThreadStart(..)")
    }
}

impl PartialEq for ThreadStart {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::fn_addr_eq(self.0, other.0)
    }
}

impl Eq for ThreadStart {}

/// Spawns ONNX Runtime's pool threads as std threads that run a [`ThreadStart`] first.
struct StartingThreads(ThreadStart);

impl ort::environment::ThreadManager for StartingThreads {
    type Thread = std::thread::JoinHandle<()>;

    fn create(&self, work: impl FnOnce() + Send + 'static) -> ort::Result<Self::Thread> {
        let start = self.0.0;
        std::thread::Builder::new()
            .name("earshot-onnx-pool".into())
            .spawn(move || {
                start();
                work();
            })
            .map_err(|e| ort::Error::new(e.to_string()))
    }

    fn join(thread: Self::Thread) -> ort::Result<()> {
        thread
            .join()
            .map_err(|_| ort::Error::new("an ONNX Runtime pool thread panicked"))
    }
}

impl Default for SessionConfig {
    fn default() -> Self {
        SessionConfig {
            provider: Provider::Cpu,
            intra_threads: None,
            background: None,
        }
    }
}

impl SessionConfig {
    /// CPU with `threads` intra-op threads.
    #[must_use]
    pub fn cpu(threads: usize) -> Self {
        SessionConfig {
            provider: Provider::Cpu,
            intra_threads: Some(threads),
            background: None,
        }
    }
}

/// Where ONNX Runtime placed the graph's nodes, from its own session log.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Placement {
    /// Node count per execution-provider name (for example `"CUDAExecutionProvider" -> 41`).
    pub nodes: BTreeMap<String, usize>,
    /// Placed nodes per provider by operator type, from the node lines that follow each
    /// provider's header (a fused accelerator partition is one node).
    pub ops: BTreeMap<String, BTreeMap<String, usize>>,
    /// The provider whose node lines are being read.
    current: Option<String>,
}

/// `(op type, node name)` of an ONNX Runtime node line `  <op type> (<node name>)`.
fn node_line(message: &str) -> Option<(&str, &str)> {
    let line = message.strip_prefix("  ")?.trim_end();
    let (op, rest) = line.split_once(" (")?;
    let name = rest.strip_suffix(')')?;
    let ident = |s: &str| !s.is_empty() && !s.contains(char::is_whitespace);
    (ident(op) && !name.is_empty()).then_some((op, name))
}

impl Placement {
    /// Parses one ONNX Runtime log line; returns true if it was a placement line.
    ///
    /// ONNX Runtime 1.31 (`onnxruntime/core/framework/session_state_utils` /
    /// `inference_session.cc`, VERBOSE) logs either
    /// `All nodes placed on [CPUExecutionProvider]. Number of nodes: 12` or, per provider,
    /// `Node(s) placed on [CUDAExecutionProvider]. Number of nodes: 30`, each followed by one
    /// line per node, `  <op type> (<node name>)` (recorded in [`Placement::ops`]).
    pub fn observe(&mut self, message: &str) -> bool {
        if let (Some(ep), Some((op, _))) = (&self.current, node_line(message)) {
            *self
                .ops
                .entry(ep.clone())
                .or_default()
                .entry(op.to_owned())
                .or_insert(0) += 1;
            return true;
        }
        self.current = None;
        let Some((_, rest)) = message.split_once("placed on [") else {
            return false;
        };
        let Some((ep, tail)) = rest.split_once(']') else {
            return false;
        };
        let count = tail
            .split_once("Number of nodes:")
            .and_then(|(_, n)| n.split_whitespace().next())
            .and_then(|n| n.parse::<usize>().ok());
        match count {
            Some(n) => {
                *self.nodes.entry(ep.to_owned()).or_insert(0) += n;
                self.current = Some(ep.to_owned());
                true
            }
            None => false,
        }
    }

    /// Nodes placed on `ep`.
    #[must_use]
    pub fn nodes_on(&self, ep: &str) -> usize {
        self.nodes.get(ep).copied().unwrap_or(0)
    }

    /// The operator types placed on `ep` and how many nodes of each.
    #[must_use]
    pub fn ops_on(&self, ep: &str) -> BTreeMap<String, usize> {
        self.ops.get(ep).cloned().unwrap_or_default()
    }
}

/// What actually ran a session: the provider requested and ONNX Runtime's placement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionBackend {
    /// The provider that was requested and registered.
    pub requested: Provider,
    /// Node placement reported by ONNX Runtime.
    pub placement: Placement,
}

impl SessionBackend {
    /// The backend family that ran the graph: the accelerator if ONNX Runtime placed any
    /// node on it, otherwise the CPU. `None` if no placement was logged (then nothing is
    /// claimed).
    #[must_use]
    pub fn kind(&self) -> Option<BackendKind> {
        if self.placement.nodes.is_empty() {
            return None;
        }
        Some(if self.placement.nodes_on(CUDA_EP) > 0 {
            BackendKind::Cuda
        } else if self.placement.nodes_on(QNN_EP) > 0 {
            BackendKind::Qnn
        } else {
            BackendKind::Cpu
        })
    }

    /// Checks the placement of a model meant to run on the requested accelerator against its
    /// documented partition: ONNX Runtime must have placed nodes on the requested provider,
    /// at most `allowed_cpu_nodes` on the CPU provider (the documented exceptions; 0 for a
    /// model that runs whole on the accelerator) and none anywhere else. A session without
    /// a placement log is refused, never assumed.
    ///
    /// # Errors
    /// A message naming the placement and what was allowed.
    pub fn check_partition(&self, allowed_cpu_nodes: usize) -> Result<(), String> {
        let ep = self.requested.ep_name();
        let on_ep = self.placement.nodes_on(ep);
        let on_cpu = if ep == CPU_EP {
            0
        } else {
            self.placement.nodes_on(CPU_EP)
        };
        let elsewhere = self
            .placement
            .nodes
            .iter()
            .any(|(k, n)| k != ep && k != CPU_EP && *n > 0);
        if on_ep == 0 || on_cpu > allowed_cpu_nodes || elsewhere {
            return Err(format!(
                "{self}; the model's partition allows {allowed_cpu_nodes} node(s) on the CPU"
            ));
        }
        Ok(())
    }

    /// [`SessionBackend::check_partition`] by operator: nodes on the requested provider,
    /// none on a third provider, and the nodes left on the CPU exactly itemised in the log
    /// and within `allowed` (`(op type, most nodes)`, the model's documented partition).
    ///
    /// # Errors
    /// A message naming the placement and the CPU operators that are not allowed.
    pub fn check_partition_ops(&self, allowed: &[(&str, usize)]) -> Result<(), String> {
        // Requested provider used, no third provider; the CPU nodes are judged by operator.
        self.check_partition(usize::MAX)?;
        let on_cpu = self.placement.nodes_on(CPU_EP);
        if self.requested.ep_name() == CPU_EP || on_cpu == 0 {
            return Ok(());
        }
        let ops = self.placement.ops_on(CPU_EP);
        if ops.values().sum::<usize>() != on_cpu {
            return Err(format!(
                "{self}; the {on_cpu} CPU node(s) were not itemised in ONNX Runtime's log"
            ));
        }
        let extra: Vec<String> = ops
            .iter()
            .filter(|(op, n)| {
                allowed
                    .iter()
                    .find(|(a, _)| a == op)
                    .is_none_or(|(_, most)| *n > most)
            })
            .map(|(op, n)| format!("{op} x{n}"))
            .collect();
        if extra.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "{self}; CPU nodes outside the model's partition: {}",
                extra.join(", ")
            ))
        }
    }

    /// The device name for reports: the requested provider, with what the QNN device is
    /// (`qnn:npu`, or `qnn:htp-simulator` for Qualcomm's simulator on x64).
    #[must_use]
    pub fn device(&self) -> String {
        match (self.requested, crate::qnn::registered_qnn()) {
            (Provider::Qnn, Some(d)) => match d.hardware {
                crate::qnn::QnnHardware::Npu => "qnn:npu".to_owned(),
                crate::qnn::QnnHardware::Simulator => "qnn:htp-simulator".to_owned(),
            },
            (p, _) => p.to_string(),
        }
    }

    /// True if every node runs on the requested provider.
    #[must_use]
    pub fn fully_on_requested(&self) -> bool {
        let ep = self.requested.ep_name();
        !self.placement.nodes.is_empty() && self.placement.nodes.keys().all(|k| k == ep)
    }
}

impl fmt::Display for SessionBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "requested {}, placed:", self.requested)?;
        if self.placement.nodes.is_empty() {
            return f.write_str(" (not reported)");
        }
        for (ep, n) in &self.placement.nodes {
            write!(f, " {ep}={n}")?;
        }
        Ok(())
    }
}

/// The loaded ONNX Runtime: the library path and the process-wide environment.
struct Loaded {
    library: PathBuf,
    env: Environment,
}

static RUNTIME: OnceLock<Loaded> = OnceLock::new();
/// Serialises [`init`], and holds the library ort has bound (ort keeps the first library it loads
/// for the process and ignores any later path, so a second library must be refused here).
static ORT_BOUND: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Lower-case hex SHA-256 of a file, read in 1 MiB blocks: the shipped crates' one hasher for
/// the plain "hash this file" case (T12.52; the runtime's model, download and NPU checks call
/// it too). Three hash their own way: `earshot_runtime::update::verify_installer`, which
/// counts the size in the same pass; `earshot_runtime::download`, which hashes a transfer as
/// it writes it and a resume's kept bytes in cancellable pieces (T14.36); and xtask, which
/// ships nothing.
///
/// # Errors
/// Opening or reading the file.
pub fn file_sha256(path: &Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn one_runtime(requested: &Path, loaded: &Path) -> OnnxError {
    OnnxError::Library(format!(
        "{} requested but {} is already loaded (one ONNX Runtime per process)",
        requested.display(),
        loaded.display()
    ))
}

/// Why [`init`] stops before touching `canonical`, given the library ort has bound.
fn refused_before_load(bound: Option<&Path>, canonical: &Path) -> Option<OnnxError> {
    bound
        .filter(|held| *held != canonical)
        .map(|held| one_runtime(canonical, held))
}

/// Loads the ONNX Runtime shared library at `library` (normally `<models>/`[`ORT_CPU_DYLIB`]
/// with [`ORT_CPU_DYLIB_SHA256`], or [`ORT_CUDA_DYLIB`] with [`ORT_CUDA_DYLIB_SHA256`]) and
/// creates the process-wide environment with telemetry off. The file's SHA-256 must equal
/// `expected_sha256` (the models-manifest pin) before it is loaded. Idempotent for the same
/// (canonical) path.
///
/// # Errors
/// [`OnnxError::Library`] if the file is missing (with the fetch instruction), does not match
/// the pin, cannot be loaded, is older than ONNX Runtime 1.31, or a different library was
/// loaded already; on Android also for a file not named [`ORT_ANDROID_LIB_NAME`] or a digest
/// other than [`ORT_ANDROID_LIB_SHA256`] (the folder is not checked). A failure is not kept: another library can be tried after it.
pub fn init(library: &Path, expected_sha256: &str) -> Result<&'static Environment, OnnxError> {
    if let Some(refused) = refused_on_android(cfg!(target_os = "android"), library, expected_sha256)
    {
        return Err(refused);
    }
    if !library.is_file() {
        return Err(OnnxError::Library(format!(
            "{} not found; run `cargo xtask fetch-models --set {ORT_CPU_SET}` (CPU build) or \
             `--set cuda` (GPU build)",
            library.display()
        )));
    }
    let canonical = library
        .canonicalize()
        .map_err(|e| OnnxError::Library(format!("{}: {e}", library.display())))?;
    let mut bound = ORT_BOUND
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(l) = RUNTIME.get() {
        return if l.library == canonical {
            Ok(&l.env)
        } else {
            Err(one_runtime(&canonical, &l.library))
        };
    }
    if let Some(refused) = refused_before_load(bound.as_deref(), &canonical) {
        return Err(refused);
    }
    let actual = file_sha256(&canonical)
        .map_err(|e| OnnxError::Library(format!("{}: {e}", canonical.display())))?;
    if !actual.eq_ignore_ascii_case(expected_sha256) {
        return Err(OnnxError::Library(format!(
            "{} has SHA-256 {actual}, expected {expected_sha256}; refusing to load it \
             (re-run `cargo xtask fetch-models --verify`)",
            canonical.display()
        )));
    }
    // ort 2.0.0-rc.15's `OnceLock` (`util/once_lock.rs`) puts its library slot back to unset when
    // the load or its version check fails, so a refusal here leaves the process free to load
    // another library (`tests/init_retry.rs`). rc.14's did not, and needed a probe first: re-check
    // this on any ort upgrade (docs/cuda-install.md).
    let builder = ort::init_from(&canonical).map_err(|e| OnnxError::Library(e.to_string()))?;
    // ort holds this library for the process from here, whatever happens to the environment.
    *bound = Some(canonical.clone());
    let env = builder
        .with_name("earshot")
        .with_telemetry(false)
        .build()
        .map_err(|e| OnnxError::Library(e.to_string()))?;
    Ok(&RUNTIME
        .get_or_init(|| Loaded {
            library: canonical,
            env,
        })
        .env)
}

/// Loads the library at `path` for the life of the process, so a later load by its bare name finds
/// this copy instead of searching PATH (an execution provider's run-time dependency).
///
/// # Errors
/// [`OnnxError::Library`] if it cannot be loaded.
pub fn preload_library(path: &Path) -> Result<(), OnnxError> {
    ort::util::preload_dylib(path)
        .map_err(|e| OnnxError::Library(format!("{}: {e}", path.display())))
}

/// The ONNX Runtime library loaded by [`init`], if any.
#[must_use]
pub fn loaded_library() -> Option<&'static Path> {
    RUNTIME.get().map(|l| l.library.as_path())
}

/// The process-wide ONNX Runtime environment (telemetry off).
///
/// # Errors
/// [`OnnxError::NotInitialised`] before a successful [`init`].
pub fn environment() -> Result<&'static Environment, OnnxError> {
    RUNTIME
        .get()
        .map(|l| &l.env)
        .ok_or(OnnxError::NotInitialised)
}

/// An ONNX Runtime session plus the backend that actually runs it.
pub struct OnnxSession {
    pub(crate) session: Held,
    backend: SessionBackend,
    /// The weights this session uses instead of its own copy, kept alive with it.
    shared_weights: Option<Arc<crate::shared_weights::Weights>>,
    /// A QNN session's pool key: the absolute model path and its settings (module docs).
    keep: Option<(PathBuf, SessionConfig)>,
}

/// Graphics card memory held for evaluation ([`OnnxSession::hold_device_bytes`]): freed on drop,
/// the tensor before the allocator it came from.
pub struct DeviceBlock {
    _tensor: ort::value::Tensor<u8>,
    _allocator: ort::memory::Allocator,
}

impl fmt::Debug for DeviceBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeviceBlock")
    }
}

/// The ONNX Runtime session of an [`OnnxSession`]: always there, except while its drop moves a QNN
/// session to the idle pool.
pub(crate) struct Held(Option<Session>);

impl std::ops::Deref for Held {
    type Target = Session;

    fn deref(&self) -> &Session {
        self.0
            .as_ref()
            .expect("the session is only taken while it is dropped")
    }
}

impl std::ops::DerefMut for Held {
    fn deref_mut(&mut self) -> &mut Session {
        self.0
            .as_mut()
            .expect("the session is only taken while it is dropped")
    }
}

/// A QNN session no [`OnnxSession`] holds (module docs).
struct Idle {
    model: PathBuf,
    config: SessionConfig,
    session: Session,
    backend: SessionBackend,
}

/// The idle QNN sessions of this process.
static IDLE_QNN: Mutex<Vec<Idle>> = Mutex::new(Vec::new());

fn idle_qnn() -> std::sync::MutexGuard<'static, Vec<Idle>> {
    IDLE_QNN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// How many QNN sessions this process keeps without anyone using them (module docs).
#[must_use]
pub fn idle_qnn_sessions() -> usize {
    idle_qnn().len()
}

impl Drop for OnnxSession {
    fn drop(&mut self) {
        if let Some((model, config)) = self.keep.take()
            && let Some(session) = self.session.0.take()
        {
            idle_qnn().push(Idle {
                model,
                config,
                session,
                backend: self.backend.clone(),
            });
        }
    }
}

impl fmt::Debug for OnnxSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OnnxSession")
            .field("backend", &self.backend)
            .finish_non_exhaustive()
    }
}

impl OnnxSession {
    /// Loads `model` with `config`.
    ///
    /// # Errors
    /// [`OnnxError::Model`] if the file is missing or invalid, [`OnnxError::ProviderNotBuilt`]
    /// or [`OnnxError::ProviderFailed`] if the provider cannot be used (no silent fallback).
    pub fn load(model: &Path, config: &SessionConfig) -> Result<Self, OnnxError> {
        // A CPU session shares a model's external weights with the others that use them. If that
        // does not load, the ordinary way decides: saving memory never costs a meeting.
        if config.provider == Provider::Cpu
            && model.is_file()
            && let Some(weights) = crate::shared_weights::for_model(model)
            && let Ok(session) = Self::load_with(model, config, Some(weights), &[])
        {
            return Ok(session);
        }
        Self::load_with(model, config, None, &[])
    }

    /// [`OnnxSession::load`] that also has the execution provider write what it compiled as an
    /// EP context model at `context_model` (ONNX Runtime's `ep.context_enable=1`,
    /// `ep.context_file_path`, `ep.context_embed_mode=0`; T12.12a): an ONNX file holding one
    /// `EPContext` node and the model's metadata, beside a context binary the provider names after
    /// it (the QNN plugin: `<stem>_qnn.bin`) and that the node names relative to it, so the folder
    /// can be moved whole. A later session loads `context_model` with [`OnnxSession::load`] and
    /// skips the compile. The session returned runs as an ordinary one. No weight sharing.
    ///
    /// # Errors
    /// As [`OnnxSession::load`]; a provider that cannot write the context model fails the load.
    pub fn load_writing_context(
        model: &Path,
        config: &SessionConfig,
        context_model: &Path,
    ) -> Result<Self, OnnxError> {
        let path = context_model.display().to_string();
        Self::load_with(
            model,
            config,
            None,
            &[
                ("ep.context_enable", "1"),
                ("ep.context_file_path", &path),
                ("ep.context_embed_mode", "0"),
            ],
        )
    }

    fn load_with(
        model: &Path,
        config: &SessionConfig,
        shared_weights: Option<Arc<crate::shared_weights::Weights>>,
        entries: &[(&str, &str)],
    ) -> Result<Self, OnnxError> {
        if !model.is_file() {
            return Err(OnnxError::Model(format!(
                "{} not found; run `cargo xtask fetch-models --set ci`",
                model.display()
            )));
        }
        // A QNN session is kept under its absolute model path (module docs). A load that writes a
        // context model is never served from the pool: it must compile.
        let keep = match config.provider {
            Provider::Qnn => Some((
                std::path::absolute(model)
                    .map_err(|e| OnnxError::Model(format!("{}: {e}", model.display())))?,
                config.clone(),
            )),
            _ => None,
        };
        if let Some((path, settings)) = &keep
            && entries.is_empty()
        {
            let mut idle = idle_qnn();
            if let Some(i) = idle
                .iter()
                .position(|s| s.model == *path && s.config == *settings)
            {
                let found = idle.swap_remove(i);
                return Ok(OnnxSession {
                    session: Held(Some(found.session)),
                    backend: found.backend,
                    shared_weights: None,
                    keep,
                });
            }
        }
        let env = environment()?;
        let dispatch = config.provider.dispatch()?;
        let placement = Arc::new(Mutex::new(Placement::default()));
        let sink = Arc::clone(&placement);
        let logger: ort::logging::LoggerFunction = Arc::new(
            move |_level: LogLevel, _cat: &str, _id: &str, _loc: &str, msg: &str| {
                if let Ok(mut p) = sink.lock() {
                    p.observe(msg);
                }
            },
        );
        let mut builder = Session::builder(env)
            .map_err(runtime_err)?
            .with_logger(logger)
            .map_err(runtime_err)?
            .with_log_level(LogLevel::Verbose)
            .map_err(runtime_err)?;
        if let Some(n) = config.intra_threads {
            builder = builder.with_intra_threads(n).map_err(runtime_err)?;
        }
        for (key, value) in entries {
            builder = builder.with_config_entry(key, value).map_err(runtime_err)?;
        }
        if let Some(weights) = &shared_weights {
            for (name, value) in weights.initializers() {
                builder = builder
                    .with_initializer(name, Arc::clone(value))
                    .map_err(runtime_err)?;
            }
            // Prepacking would make each session its own second copy of the weights.
            builder = builder.with_prepacking(false).map_err(runtime_err)?;
        }
        if let Some(start) = config.background {
            builder = builder
                .with_thread_manager(StartingThreads(start))
                .map_err(runtime_err)?
                .with_intra_op_spinning(false)
                .map_err(runtime_err)?;
        }
        // ort 2.0.0-rc.15 (as rc.14) gives every new session ONNX Runtime's automatic device
        // selection with the "max efficiency" policy (prefer an NPU). Once the QNN plugin is registered
        // that would silently move a CPU session to QNN, so every session names its devices:
        // the CPU EP's own device for the CPU, the plugin's device for QNN (CUDA is appended
        // explicitly below, which replaces the policy).
        match config.provider {
            Provider::Qnn => builder = crate::qnn::with_qnn_device(builder)?,
            Provider::Cpu => {
                let cpu: Vec<_> = env
                    .devices()
                    .filter(|d| d.ep().ok() == Some(CPU_EP))
                    .collect();
                if cpu.is_empty() {
                    return Err(OnnxError::Runtime(
                        "ONNX Runtime reports no CPU execution-provider device".into(),
                    ));
                }
                builder = builder.with_devices(cpu, None).map_err(runtime_err)?;
            }
            Provider::Cuda { .. } => {}
        }
        if let Some(d) = dispatch {
            builder =
                builder
                    .with_execution_providers([d])
                    .map_err(|e| OnnxError::ProviderFailed {
                        provider: config.provider,
                        message: e.to_string(),
                    })?;
        }
        let session = builder.commit_from_file(model).map_err(|e| {
            let message = format!("{}: {e}", model.display());
            // A provider that registered but cannot run the graph (for example CUDA
            // without cuDNN) fails here; report it as the provider's failure.
            if config.provider != Provider::Cpu
                && (message.contains("Execution Provider") || message.contains("ExecutionProvider"))
            {
                OnnxError::ProviderFailed {
                    provider: config.provider,
                    message,
                }
            } else {
                OnnxError::Model(message)
            }
        })?;
        let placement = placement.lock().map(|p| p.clone()).unwrap_or_default();
        Ok(OnnxSession {
            session: Held(Some(session)),
            backend: SessionBackend {
                requested: config.provider,
                placement,
            },
            shared_weights,
            keep,
        })
    }

    /// Whether this session shares its weights with others of the same model
    /// ([`crate::shared_weights`]) rather than holding its own copy.
    #[must_use]
    pub fn shares_weights(&self) -> bool {
        self.shared_weights.is_some()
    }

    /// The provider requested and where ONNX Runtime placed the nodes.
    #[must_use]
    pub fn backend(&self) -> &SessionBackend {
        &self.backend
    }

    /// Evaluation only (T12.62, the card holder of `live_lag --hold-card-gib`): takes `bytes` of
    /// the graphics card's memory through this CUDA session's allocator, held until the block is
    /// dropped. With [`cuda_provider_options`]' arena setting the arena grows by what is asked.
    ///
    /// # Errors
    /// A session not on CUDA, or an allocation ONNX Runtime refuses.
    pub fn hold_device_bytes(&self, bytes: usize) -> Result<DeviceBlock, OnnxError> {
        use ort::memory::{AllocationDevice, Allocator, AllocatorType, MemoryInfo, MemoryType};
        let Provider::Cuda { device_id } = self.backend.requested else {
            return Err(OnnxError::Runtime(
                "card memory is held only through a CUDA session".to_owned(),
            ));
        };
        let info = MemoryInfo::new(
            AllocationDevice::CUDA,
            device_id,
            AllocatorType::Device,
            MemoryType::Default,
        )
        .map_err(runtime_err)?;
        let allocator = Allocator::new(&self.session, info).map_err(runtime_err)?;
        let tensor = ort::value::Tensor::<u8>::new(&allocator, [bytes]).map_err(runtime_err)?;
        Ok(DeviceBlock {
            _tensor: tensor,
            _allocator: allocator,
        })
    }

    /// Input names in model order.
    #[must_use]
    pub fn input_names(&self) -> Vec<String> {
        self.session
            .inputs()
            .iter()
            .map(|o| o.name().to_owned())
            .collect()
    }

    /// The declared shape of input `name` (`-1` for a dynamic dimension), `None` if there is
    /// no such tensor input.
    #[must_use]
    pub fn input_shape(&self, name: &str) -> Option<Vec<i64>> {
        self.session
            .inputs()
            .iter()
            .find(|o| o.name() == name)
            .and_then(|o| o.dtype().tensor_shape().map(|s| s.to_vec()))
    }

    /// Output names in model order.
    #[must_use]
    pub fn output_names(&self) -> Vec<String> {
        self.session
            .outputs()
            .iter()
            .map(|o| o.name().to_owned())
            .collect()
    }

    /// The model's custom metadata (sherpa-onnx exports record sample rate, window and
    /// feature settings there).
    ///
    /// # Errors
    /// [`OnnxError::Runtime`] if ONNX Runtime cannot read it.
    pub fn custom_metadata(&self) -> Result<BTreeMap<String, String>, OnnxError> {
        let meta = self.session.metadata().map_err(runtime_err)?;
        let mut out = BTreeMap::new();
        for key in meta.custom_keys().map_err(runtime_err)? {
            if let Some(v) = meta.custom(&key) {
                out.insert(key, v);
            }
        }
        Ok(out)
    }

    /// Fails with [`OnnxError::Signature`] unless the model has exactly these inputs and
    /// outputs, in this order.
    pub(crate) fn expect_signature(
        &self,
        what: &str,
        inputs: &[&str],
        outputs: &[&str],
    ) -> Result<(), OnnxError> {
        let (i, o) = (self.input_names(), self.output_names());
        if i != inputs || o != outputs {
            return Err(OnnxError::Signature(format!(
                "{what}: expected inputs {inputs:?} and outputs {outputs:?}, model has {i:?} and {o:?}"
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// T10.4f: on Android only the APK's own `libonnxruntime.so` with its pin is loaded.
    #[test]
    fn runtime_android_loads_only_the_apks_library_with_its_pin() {
        let dir = Path::new("/data/app/x/lib/arm64");
        let lib = android_library(dir);
        assert_eq!(lib, dir.join("libonnxruntime.so"));
        assert_eq!(ORT_ANDROID_LIB_NAME, "libonnxruntime.so");
        assert!(ORT_ANDROID_LIB.ends_with("/jni/arm64-v8a/libonnxruntime.so"));
        assert_eq!(refused_on_android(true, &lib, ORT_ANDROID_LIB_SHA256), None);
        // Any other digest, the Windows builds' included, is refused before anything is read.
        for other in [ORT_CPU_DYLIB_X64_SHA256, ORT_CPU_DYLIB_ARM64_SHA256] {
            let err = refused_on_android(true, &lib, other).expect("refused");
            let OnnxError::Library(message) = err else {
                panic!("{err:?}")
            };
            // One sentence: no run of spaces from a lost string continuation.
            assert!(!message.contains("  "), "{message}");
        }
        // The pin is compared without regard to case, as `init` compares digests.
        assert_eq!(
            refused_on_android(true, &lib, &ORT_ANDROID_LIB_SHA256.to_uppercase()),
            None
        );
        // Another file name, even with the pin, is refused.
        let renamed = dir.join("libother.so");
        assert!(refused_on_android(true, &renamed, ORT_ANDROID_LIB_SHA256).is_some());
        // Off Android the rule does nothing: the desktop's pins and paths stand.
        assert_eq!(
            refused_on_android(false, &renamed, ORT_CPU_DYLIB_X64_SHA256),
            None
        );
    }

    /// T12.57: every CUDA session's arena grows by what is asked, and nothing else differs from
    /// ONNX Runtime's defaults.
    #[test]
    fn runtime_cuda_provider_grows_its_arena_by_what_is_asked() {
        assert_eq!(
            cuda_provider_options(1),
            vec![
                ("device_id", "1".to_owned()),
                ("arena_extend_strategy", "kSameAsRequested".to_owned()),
            ]
        );
        // The value is ort's own spelling of the strategy.
        assert_eq!(
            ort::ep::ArenaExtendStrategy::SameAsRequested.to_string(),
            cuda_provider_options(0)[1].1
        );
    }

    /// What the source scans of `runtime.rs` read: its text with every `#[cfg(test)]` item
    /// blanked, everything else as it was (T10.8k).
    fn shipped(source: &str) -> String {
        crate::source_scan::without_test_items(source)
    }

    /// The CUDA provider scan of `code`: the CUDA arm of `Provider::dispatch` (if found), how
    /// many CUDA providers are built, and which typed option setters are named.
    fn cuda_provider_scan(code: &str) -> (Option<&str>, usize, Vec<&'static str>) {
        let arm = code
            .find("Provider::Cuda { device_id } => Some(")
            .and_then(|start| {
                code[start..]
                    .find("}),")
                    .map(|end| &code[start..start + end])
            });
        let setters = [
            "with_device_id(",
            "with_arena_extend_strategy(",
            "with_conv_algorithm_search(",
        ]
        .into_iter()
        .filter(|s| code.contains(s))
        .collect();
        (
            arm,
            code.matches("ort::ep::CUDA::default()").count(),
            setters,
        )
    }

    /// Review finding 4: `Provider::dispatch` is `cfg(feature = "cuda")`, so a source check pins
    /// that it builds the CUDA provider only from [`cuda_provider_options`] and sets nothing else.
    #[test]
    fn runtime_cuda_provider_is_built_only_from_its_options() {
        let code = shipped(include_str!("runtime.rs"));
        let (arm, providers, setters) = cuda_provider_scan(&code);
        let arm = arm.expect("the CUDA arm of Provider::dispatch");
        assert!(arm.contains("cuda_provider_options(device_id)"), "{arm}");
        assert!(arm.contains("with_arbitrary_config(key, value)"), "{arm}");
        // The one CUDA provider of the crate, with no typed option beside the list.
        assert_eq!(providers, 1);
        assert!(
            setters.is_empty(),
            "{setters:?} outside cuda_provider_options"
        );
    }

    /// The CUDA provider scan, through its own matcher on what it reads, sees a provider built
    /// after each kind of test-only item, once (T10.8k).
    #[test]
    fn runtime_cuda_provider_scan_finds_shipped_code_after_test_items() {
        for planted in crate::source_scan::after_test_items("let p = ort::ep::CUDA::default();") {
            assert_eq!(cuda_provider_scan(&shipped(&planted)).1, 1, "{planted}");
        }
    }

    #[test]
    fn onnx_init_refuses_only_a_second_library() {
        let (first, second) = (Path::new("first.dll"), Path::new("second.dll"));
        let text = |e: Option<OnnxError>| e.map(|e| e.to_string());
        assert!(
            text(refused_before_load(Some(first), second))
                .is_some_and(|t| t.contains("already loaded"))
        );
        assert!(refused_before_load(Some(first), first).is_none());
        assert!(refused_before_load(None, first).is_none());
    }

    #[test]
    fn onnx_pinned_runtime_matches_orts_api_floor() {
        // `init` leaves the version check to `ort::init_from`, which refuses a library whose
        // minor version is below ort's `MINOR_VERSION` (api-31: ONNX Runtime 1.31). This pins only
        // that floor against the pinned runtime; the refusal itself is untested, because no
        // older ONNX Runtime is fetched (docs/cuda-install.md).
        assert_eq!(ort::MINOR_VERSION, 31);
        assert!(ORT_VERSION.starts_with("1.31."), "{ORT_VERSION}");
    }

    #[test]
    fn vad_runtime_placement_parses_onnx_runtime_log_lines() {
        let mut p = Placement::default();
        assert!(p.observe("All nodes placed on [CPUExecutionProvider]. Number of nodes: 212"));
        assert!(!p.observe("Removing initializer 'x'. It is no longer used by any node."));
        assert!(!p.observe("placed on [CUDAExecutionProvider] but no count"));
        assert_eq!(p.nodes_on(CPU_EP), 212);
        let mut q = Placement::default();
        assert!(q.observe(" Node(s) placed on [CUDAExecutionProvider]. Number of nodes: 30"));
        assert!(q.observe(" Node(s) placed on [CPUExecutionProvider]. Number of nodes: 4"));
        let b = SessionBackend {
            requested: Provider::Cuda { device_id: 0 },
            placement: q,
        };
        assert_eq!(b.kind(), Some(BackendKind::Cuda));
        assert!(!b.fully_on_requested(), "4 nodes run on the CPU");
        let none = SessionBackend {
            requested: Provider::Cpu,
            placement: Placement::default(),
        };
        assert_eq!(
            none.kind(),
            None,
            "nothing is claimed without a placement log"
        );
        assert!(!none.fully_on_requested());
    }

    #[test]
    fn vad_runtime_cpu_only_placement_is_reported_as_cpu() {
        let mut p = Placement::default();
        p.observe("All nodes placed on [CPUExecutionProvider]. Number of nodes: 5");
        let b = SessionBackend {
            requested: Provider::Cuda { device_id: 0 },
            placement: p,
        };
        assert_eq!(b.kind(), Some(BackendKind::Cpu));
        assert!(!b.fully_on_requested());
    }

    #[test]
    fn vad_runtime_missing_model_is_a_model_error_with_fetch_hint() {
        let err = OnnxSession::load(Path::new("does/not/exist.onnx"), &SessionConfig::default())
            .unwrap_err();
        match err {
            OnnxError::Model(m) => assert!(m.contains("cargo xtask fetch-models"), "{m}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn vad_runtime_missing_library_is_an_error_with_fetch_hint() {
        let err = init(Path::new("does/not/onnxruntime.dll"), ORT_CPU_DYLIB_SHA256).unwrap_err();
        match err {
            OnnxError::Library(m) => assert!(m.contains("cargo xtask fetch-models"), "{m}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn vad_runtime_refuses_a_library_that_does_not_match_its_pin() {
        let dir = std::env::temp_dir().join(format!("earshot-onnx-pin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("onnxruntime.dll");
        std::fs::write(&fake, b"not onnxruntime").unwrap();
        let err = init(&fake, ORT_CPU_DYLIB_SHA256).unwrap_err();
        match err {
            OnnxError::Library(m) => assert!(m.contains("refusing to load"), "{m}"),
            other => panic!("{other:?}"),
        }
        assert!(loaded_library().is_none(), "nothing was loaded");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vad_runtime_file_sha256_is_lower_case_hex_across_blocks() {
        let dir = std::env::temp_dir().join(format!("earshot-onnx-sha-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("abc");
        std::fs::write(&small, b"abc").unwrap();
        assert_eq!(
            file_sha256(&small).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // Longer than one read block: the same digest as hashing the bytes at once.
        use sha2::{Digest, Sha256};
        let bytes: Vec<u8> = (0..(1usize << 20) + 4097)
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect();
        let big = dir.join("big");
        std::fs::write(&big, &bytes).unwrap();
        let want: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(file_sha256(&big).unwrap(), want);
        assert_eq!(
            file_sha256(&dir.join("missing")).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(feature = "cuda"))]
    #[test]
    fn vad_runtime_cuda_without_feature_is_an_error_not_a_cpu_fallback() {
        let p = Provider::Cuda { device_id: 0 };
        assert!(!p.is_built());
        assert_eq!(p.dispatch().err(), Some(OnnxError::ProviderNotBuilt(p)));
    }

    /// Placement lines recorded on the desktop (2026-10-24): Silero VAD (float, dynamic
    /// shapes) loaded with the QNN plugin 2.7.0 on Qualcomm's HTP simulator in ONNX Runtime
    /// 1.31; the QNN EP took one node of 212.
    const QNN_SILERO_PLACEMENT: [&str; 3] = [
        " Node(s) placed on [CPUExecutionProvider]. Number of nodes: 211",
        " Node(s) placed on [QNNExecutionProvider]. Number of nodes: 1",
        "  QNNExecutionProvider_14446177244157773527_1 (QNNExecutionProvider_QNNExecutionProvider_14446177244157773527_1_0)",
    ];

    fn qnn_backend(lines: &[&str]) -> SessionBackend {
        let mut p = Placement::default();
        for l in lines {
            p.observe(l);
        }
        SessionBackend {
            requested: Provider::Qnn,
            placement: p,
        }
    }

    #[test]
    fn vad_runtime_qnn_partition_refuses_cpu_nodes_beyond_the_documented_ones() {
        let b = qnn_backend(&QNN_SILERO_PLACEMENT);
        assert_eq!(b.placement.nodes_on(QNN_EP), 1);
        assert_eq!(b.placement.nodes_on(CPU_EP), 211);
        assert_eq!(
            b.kind(),
            Some(BackendKind::Qnn),
            "any QNN node makes it QNN"
        );
        let err = b.check_partition(0).unwrap_err();
        assert!(err.contains("CPUExecutionProvider=211"), "{err}");
        assert!(b.check_partition(210).is_err());
        assert!(b.check_partition(211).is_ok(), "a documented partition");
    }

    #[test]
    fn vad_runtime_placement_records_the_operators_of_each_provider() {
        // ONNX Runtime 1.31 logs each placed node as "  <op type> (<node name>)" after its
        // provider's header line.
        let mut p = Placement::default();
        for l in [
            " Node(s) placed on [CPUExecutionProvider]. Number of nodes: 2",
            "  Cast (/Cast_3)",
            "  Gather (/Gather_1)",
            " Node(s) placed on [QNNExecutionProvider]. Number of nodes: 1",
            "  QNNExecutionProvider_14446177244157773527_1 (QNNExecutionProvider_QNNExecutionProvider_14446177244157773527_1_0)",
            "Removing initializer 'x'. It is no longer used by any node.",
            "  Cast (/not_a_placement)",
        ] {
            p.observe(l);
        }
        assert_eq!(p.nodes_on(CPU_EP), 2);
        assert_eq!(
            p.ops_on(CPU_EP),
            BTreeMap::from([("Cast".to_owned(), 1), ("Gather".to_owned(), 1)])
        );
        assert_eq!(p.ops_on(QNN_EP).values().sum::<usize>(), 1);
        assert!(p.ops_on(CUDA_EP).is_empty());
    }

    #[test]
    fn vad_runtime_qnn_partition_by_operator_allows_only_the_documented_ones() {
        let mut b = qnn_backend(&[
            " Node(s) placed on [CPUExecutionProvider]. Number of nodes: 2",
            "  Cast (/Cast_3)",
            "  Gather (/Gather_1)",
            " Node(s) placed on [QNNExecutionProvider]. Number of nodes: 1",
            "  QNNExecutionProvider_1 (QNNExecutionProvider_QNNExecutionProvider_1_0)",
        ]);
        assert!(b.check_partition_ops(&[("Cast", 1), ("Gather", 1)]).is_ok());
        assert!(b.check_partition_ops(&[("Cast", 2), ("Gather", 1)]).is_ok());
        let err = b.check_partition_ops(&[("Cast", 1)]).unwrap_err();
        assert!(err.contains("Gather"), "{err}");
        assert!(b.check_partition_ops(&[]).is_err());
        // A placement whose CPU nodes were not itemised is refused, not assumed allowed.
        b.placement.ops.clear();
        assert!(
            b.check_partition_ops(&[("Cast", 1), ("Gather", 1)])
                .is_err()
        );
    }

    #[test]
    fn vad_runtime_qnn_partition_accepts_a_model_wholly_on_qnn() {
        let b = qnn_backend(&[" Node(s) placed on [QNNExecutionProvider]. Number of nodes: 1"]);
        assert!(b.check_partition(0).is_ok());
        assert!(b.fully_on_requested());
    }

    #[test]
    fn vad_runtime_qnn_partition_refuses_cpu_only_and_unlogged_sessions() {
        let all_cpu =
            qnn_backend(&["All nodes placed on [CPUExecutionProvider]. Number of nodes: 5"]);
        assert!(
            all_cpu.check_partition(usize::MAX).is_err(),
            "nothing on QNN"
        );
        let unlogged = qnn_backend(&[]);
        assert!(unlogged.check_partition(usize::MAX).is_err());
        let mut mixed =
            qnn_backend(&[" Node(s) placed on [QNNExecutionProvider]. Number of nodes: 3"]);
        mixed
            .placement
            .observe(" Node(s) placed on [CUDAExecutionProvider]. Number of nodes: 1");
        assert!(
            mixed.check_partition(usize::MAX).is_err(),
            "a third provider"
        );
    }

    #[test]
    fn vad_runtime_cpu_partition_is_every_node_on_the_cpu() {
        let mut p = Placement::default();
        p.observe("All nodes placed on [CPUExecutionProvider]. Number of nodes: 5");
        let b = SessionBackend {
            requested: Provider::Cpu,
            placement: p,
        };
        assert!(b.check_partition(0).is_ok());
    }

    #[cfg(not(feature = "qnn"))]
    #[test]
    fn vad_runtime_qnn_without_feature_is_an_error() {
        assert_eq!(
            Provider::Qnn.dispatch().err(),
            Some(OnnxError::ProviderNotBuilt(Provider::Qnn))
        );
    }
}
