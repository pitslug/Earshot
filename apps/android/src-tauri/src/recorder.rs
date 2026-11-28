//! Starting and stopping the microphone foreground service (T10.3, Android only).
//!
//! The Kotlin plugin `RecorderPlugin` (in the Gradle project) is registered here as the Tauri
//! plugin [`PLUGIN_NAME`] and called only from Rust: the window's capabilities do not name it,
//! so the web view cannot start a recording. Only the start and stop commands cross the plugin
//! bridge; the audio reaches [`AndroidSource`] over JNI from the service itself
//! (`earshot-capture-android`).
//!
//! Nothing calls [`start`] yet: T10.4 makes real meetings from it.

use earshot_capture_android::{AndroidSource, DEFAULT_RATE};
use earshot_core::audio::SampleRate;
use serde::Serialize;
use serde::de::IgnoredAny;
use tauri::plugin::{Builder, PluginHandle, TauriPlugin};
use tauri::{AppHandle, Manager, Runtime};

/// The Tauri plugin's name.
pub const PLUGIN_NAME: &str = "recorder";
/// The Kotlin package and class of the plugin (`RecorderPlugin.kt`).
const PLUGIN_PACKAGE: &str = "io.github.pitslug.earshot";
const PLUGIN_CLASS: &str = "RecorderPlugin";

/// The plugin's rejection codes (`RecorderPlugin.kt`'s companion constants).
const PERMISSION_DENIED: &str = "permission_denied";
const NOT_ALLOWED: &str = "not_allowed";

/// The registered plugin, kept in the app's state.
struct Recorder<R: Runtime>(PluginHandle<R>);

/// The plugin, registered at start (the Kotlin class is created then; nothing records).
pub fn plugin<R: Runtime>() -> TauriPlugin<R> {
    Builder::new(PLUGIN_NAME)
        .setup(|app, api| {
            let handle = api.register_android_plugin(PLUGIN_PACKAGE, PLUGIN_CLASS)?;
            app.manage(Recorder(handle));
            Ok(())
        })
        .build()
}

/// What the service is started with (`RecorderPlugin.kt`'s `StartArgs`).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StartArgs {
    session: i64,
    sample_rate: u32,
}

/// Why a recording did not start. No user copy yet: T10.4 says what the phone shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartError {
    /// Another recording is still active.
    Busy,
    /// The person did not grant the microphone.
    PermissionDenied,
    /// Android did not allow the foreground service (the app was not in the foreground).
    NotAllowed,
    /// The plugin is missing, the clock could not be read, or the plugin failed otherwise.
    Failed,
}

/// Starts recording: begins a capture session, then asks the plugin to start the service with
/// its id, which first asks the person for the microphone when it is not granted. Blocks until
/// the plugin answers (the person's answer to a prompt included), so never call it on the main
/// thread. The returned source's stop (or drop) stops the service.
///
/// # Errors
/// [`StartError`]; the session is ended again on every error.
pub fn start<R: Runtime>(app: &AppHandle<R>) -> Result<AndroidSource, StartError> {
    let recorder = app.try_state::<Recorder<R>>().ok_or(StartError::Failed)?;
    let rate = SampleRate::new(DEFAULT_RATE).ok_or(StartError::Failed)?;
    let origin = earshot_capture_android::android::monotonic_now().ok_or(StartError::Failed)?;
    let (source, id) =
        earshot_capture_android::begin(rate, origin).map_err(|_| StartError::Busy)?;
    let stopper = recorder.0.clone();
    let source = source.with_stopper(move || {
        // Never waits: the stop is sent from Tauri's async runtime.
        tauri::async_runtime::spawn(async move {
            let _ = stopper
                .run_mobile_plugin_async::<IgnoredAny>("stopRecording", ())
                .await;
        });
    });
    let args = StartArgs {
        session: id.raw(),
        sample_rate: DEFAULT_RATE,
    };
    match recorder
        .0
        .run_mobile_plugin::<IgnoredAny>("startRecording", args)
    {
        Ok(_) => Ok(source),
        Err(e) => {
            // Dropping the source ends the session (and sends a harmless stop).
            drop(source);
            Err(match e {
                tauri::plugin::mobile::PluginInvokeError::InvokeRejected(r) => {
                    match r.code.as_deref() {
                        Some(PERMISSION_DENIED) => StartError::PermissionDenied,
                        Some(NOT_ALLOWED) => StartError::NotAllowed,
                        _ => StartError::Failed,
                    }
                }
                _ => StartError::Failed,
            })
        }
    }
}
