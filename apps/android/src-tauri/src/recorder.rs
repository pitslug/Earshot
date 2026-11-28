//! The Kotlin plugin `RecorderPlugin` as the [`Bridge`] of [`crate::recording`] (T10.3, Android
//! only).
//!
//! The plugin is registered here as the Tauri plugin [`PLUGIN_NAME`] and called only from Rust:
//! the window's capabilities do not name it, so the web view cannot start a recording. Only the
//! permission, start and stop commands cross the plugin bridge; the audio reaches the source over
//! JNI from the service itself (`earshot-capture-android`).

use std::sync::Arc;

use serde::de::IgnoredAny;
use tauri::plugin::mobile::PluginInvokeError;
use tauri::plugin::{Builder, PluginHandle, TauriPlugin};
use tauri::{AppHandle, Manager, Runtime};

use crate::recording::{
    Bridge, ENSURE_PERMISSIONS, PLUGIN_CLASS, PLUGIN_NAME, PLUGIN_PACKAGE, Recorder, Refusal,
    START_RECORDING, STOP_RECORDING, StartArgs, StopArgs,
};

/// The plugin's commands over its handle.
pub struct PluginBridge<R: Runtime>(PluginHandle<R>);

fn refusal(e: &PluginInvokeError) -> Refusal {
    match e {
        PluginInvokeError::InvokeRejected(r) => Refusal::from_code(r.code.as_deref()),
        _ => Refusal::Failed,
    }
}

impl<R: Runtime> Bridge for PluginBridge<R> {
    fn ensure_permissions(&self) -> Result<(), Refusal> {
        self.0
            .run_mobile_plugin::<IgnoredAny>(ENSURE_PERMISSIONS, ())
            .map(drop)
            .map_err(|e| refusal(&e))
    }

    fn start(&self, args: StartArgs) -> Result<(), Refusal> {
        self.0
            .run_mobile_plugin::<IgnoredAny>(START_RECORDING, args)
            .map(drop)
            .map_err(|e| refusal(&e))
    }

    fn stop(&self, args: StopArgs, done: Box<dyn FnOnce() + Send>) {
        // Never waits: the stop is sent from Tauri's async runtime, and `done` runs once the
        // plugin answered (it queues the stop for the service before answering).
        let handle = self.0.clone();
        tauri::async_runtime::spawn(async move {
            let _ = handle
                .run_mobile_plugin_async::<IgnoredAny>(STOP_RECORDING, args)
                .await;
            done();
        });
    }
}

/// The app's recorder, kept in its state.
pub struct AppRecorder<R: Runtime>(pub Arc<Recorder<PluginBridge<R>>>);

/// The plugin, registered at start (the Kotlin class is created then; nothing records).
pub fn plugin<R: Runtime>() -> TauriPlugin<R> {
    Builder::new(PLUGIN_NAME)
        .setup(|app, api| {
            let handle = api.register_android_plugin(PLUGIN_PACKAGE, PLUGIN_CLASS)?;
            let recorder = Recorder::new(
                PluginBridge(handle),
                earshot_capture_android::Registry::global().clone(),
                Arc::new(earshot_capture_android::android::monotonic_now),
            );
            let recorder = Arc::new(recorder);
            // The recording screen (T10.4h) starts and stops this recorder.
            app.manage(crate::RecordHost(Arc::new(
                crate::record_screen::RecordScreen::new(Arc::clone(&recorder)),
            )));
            app.manage(AppRecorder(recorder));
            Ok(())
        })
        .build()
}

/// The app's recorder, if the plugin was registered.
pub fn recorder<R: Runtime>(app: &AppHandle<R>) -> Option<Arc<Recorder<PluginBridge<R>>>> {
    app.try_state::<AppRecorder<R>>().map(|r| Arc::clone(&r.0))
}
