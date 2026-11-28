//! Test helpers (std only, AGENTS.md).

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;

use earshot_core::identity::ManualClock;
use earshot_runtime::Services;
use earshot_store::DataDir;

use crate::{DamageReport, DamageScope};

/// A directory under the system temp dir, removed on drop.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("earshot-views-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The clock of test services (one value for every views test, from the testkit).
pub use earshot_views_testkit::T0;

/// Services over a fresh store in `dir`, on a manual clock at [`T0`].
pub fn services(dir: &TempDir) -> Services {
    let data = DataDir::new(dir.0.join("data"));
    data.create().unwrap();
    let store = data.open_store().unwrap();
    let clock = Arc::new(ManualClock::new(T0));
    Services::new(store, data, clock as _).unwrap()
}

/// Every report a view made, in order (zero counts included).
#[derive(Default)]
pub struct Heard(pub RefCell<Vec<(DamageScope, usize)>>);

impl DamageReport for Heard {
    fn report(&self, scope: DamageScope, count: usize) {
        self.0.borrow_mut().push((scope, count));
    }
}

impl Heard {
    /// The reports with a count above 0.
    pub fn nonzero(&self) -> Vec<(DamageScope, usize)> {
        self.0
            .borrow()
            .iter()
            .copied()
            .filter(|r| r.1 > 0)
            .collect()
    }
}
