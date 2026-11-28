//! The Kotlin plugin `VaultPlugin` as the [`VaultBridge`] of [`crate::vault_folder`], and the
//! vault's documents as its [`TreeCheck`] (T10.5bc, Android only).
//!
//! The plugin is registered here as the Tauri plugin [`PLUGIN_NAME`] and called only from Rust:
//! the window's capabilities do not name it. Its `load` hands the vault's JNI the application
//! context (`SafDocuments.nativeInit`). Every call here blocks until the plugin answers, so the
//! commands run them off the main thread, where Tauri runs the plugin.

use std::sync::Arc;

use serde::de::IgnoredAny;
use tauri::plugin::mobile::PluginInvokeError;
use tauri::plugin::{Builder, PluginHandle, TauriPlugin};
use tauri::{Manager, Runtime};

use crate::recording::PLUGIN_PACKAGE;
use crate::vault_folder::{
    CHOOSE_FOLDER, GRANT_HELD, GrantArgs, Held, IS_READY, PLUGIN_CLASS, PLUGIN_NAME, PickRefusal,
    Picked, RELEASE_GRANT, Ready, SHARE_NOTE, ShareArgs, TreeCheck, VaultBridge, usable_through,
};

/// The plugin's commands over its handle.
pub struct PluginBridge<R: Runtime>(PluginHandle<R>);

fn refusal(e: &PluginInvokeError) -> PickRefusal {
    match e {
        PluginInvokeError::InvokeRejected(r) => PickRefusal::from_code(r.code.as_deref()),
        _ => PickRefusal::Failed,
    }
}

impl<R: Runtime> VaultBridge for PluginBridge<R> {
    fn ready(&self) -> bool {
        self.0
            .run_mobile_plugin::<Ready>(IS_READY, ())
            .is_ok_and(|r| r.ready)
    }

    fn choose(&self) -> Result<String, PickRefusal> {
        self.0
            .run_mobile_plugin::<Picked>(CHOOSE_FOLDER, ())
            .map(|p| p.uri)
            .map_err(|e| refusal(&e))
    }

    fn grant_held(&self, uri: &str) -> bool {
        self.0
            .run_mobile_plugin::<Held>(GRANT_HELD, GrantArgs { uri: uri.into() })
            .is_ok_and(|h| h.held)
    }

    fn release(&self, uri: &str) {
        let _ = self
            .0
            .run_mobile_plugin::<IgnoredAny>(RELEASE_GRANT, GrantArgs { uri: uri.into() });
    }

    fn share(&self, args: ShareArgs) -> Result<(), PickRefusal> {
        self.0
            .run_mobile_plugin::<IgnoredAny>(SHARE_NOTE, args)
            .map(drop)
            .map_err(|e| refusal(&e))
    }
}

/// The tree's documents over the vault's JNI (`earshot_vault_android::android`).
pub struct SafTrees;

impl TreeCheck for SafTrees {
    fn name(&self, uri: &str) -> Option<String> {
        use earshot_vault_android::Documents;
        let _attached = earshot_vault_android::android::attach().ok()?;
        earshot_vault_android::android::tree_documents(uri)
            .root()
            .ok()
            .map(|doc| doc.name)
    }

    fn usable(&self, uri: &str) -> bool {
        let Ok(_attached) = earshot_vault_android::android::attach() else {
            return false;
        };
        usable_through(earshot_vault_android::android::tree_documents(uri))
    }
}

/// The plugin, registered at start: its `load` makes the vault's JNI ready.
pub fn plugin<R: Runtime>() -> TauriPlugin<R> {
    Builder::new(PLUGIN_NAME)
        .setup(|app, api| {
            let handle = api.register_android_plugin(PLUGIN_PACKAGE, PLUGIN_CLASS)?;
            app.manage(crate::VaultHost {
                bridge: Arc::new(PluginBridge(handle)),
                check: Arc::new(SafTrees),
            });
            Ok(())
        })
        .build()
}
