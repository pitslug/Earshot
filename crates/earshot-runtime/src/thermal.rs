//! How hot the device runs, for the in-person policy (T10.4b, the `in_person` module): beside
//! [`crate::power`], which reports where the power comes from. The phone reads it from
//! Android's `PowerManager` thermal status (T10.4 maps that status onto [`ThermalState`]);
//! no other platform has a reading here, so [`system_thermal`] answers
//! [`ThermalState::Unknown`] everywhere and the policy then behaves as on a cool device,
//! as [`crate::power::PowerSupply::Unknown`] behaves as mains.
//!
//! Needs no engine: an ungated module (the summary worker's build has it too).

use std::fmt;
use std::sync::Arc;

/// How hot the device runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThermalState {
    /// No throttling.
    Cool,
    /// Warm: the device is close to throttling. Optional work waits (the in-person cleanup).
    Warm,
    /// Hot: the device throttles or is about to. The in-person model steps down and no
    /// re-transcription runs.
    Hot,
    /// The OS does not report it (or could not be asked): treated as cool.
    Unknown,
}

impl ThermalState {
    /// Whether the device is hot.
    #[must_use]
    pub fn is_hot(self) -> bool {
        self == Self::Hot
    }

    /// Whether the device counts as cool: [`ThermalState::Cool`] or
    /// [`ThermalState::Unknown`] (module docs).
    #[must_use]
    pub fn counts_as_cool(self) -> bool {
        matches!(self, Self::Cool | Self::Unknown)
    }
}

/// Something that reports the thermal state (the OS, or a test fake).
pub trait ThermalSource: Send + Sync {
    /// The state now. Must not block.
    fn state(&self) -> ThermalState;
}

/// The OS's thermal state ([`system_thermal`]).
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemThermal;

impl ThermalSource for SystemThermal {
    fn state(&self) -> ThermalState {
        system_thermal()
    }
}

/// The thermal state as the OS reports it: [`ThermalState::Unknown`] on every platform this
/// build reads nothing from (all of them until T10.4 adds the phone's reading; no OS call is
/// made).
#[must_use]
pub fn system_thermal() -> ThermalState {
    ThermalState::Unknown
}

/// A shared [`ThermalSource`] (default: [`ThermalProbe::system`]). Every system probe equals
/// every other; any other probe equals only its clones, as [`crate::power::PowerProbe`].
#[derive(Clone)]
pub struct ThermalProbe {
    source: Arc<dyn ThermalSource>,
    system: bool,
}

impl ThermalProbe {
    /// A probe reading `source` (a test fake, or the phone's reading).
    pub fn new(source: impl ThermalSource + 'static) -> Self {
        Self {
            source: Arc::new(source),
            system: false,
        }
    }

    /// The OS's thermal state ([`SystemThermal`]).
    #[must_use]
    pub fn system() -> Self {
        Self {
            source: Arc::new(SystemThermal),
            system: true,
        }
    }

    /// The state now.
    #[must_use]
    pub fn state(&self) -> ThermalState {
        self.source.state()
    }
}

impl Default for ThermalProbe {
    fn default() -> Self {
        Self::system()
    }
}

impl PartialEq for ThermalProbe {
    fn eq(&self, other: &Self) -> bool {
        (self.system && other.system)
            || std::ptr::addr_eq(Arc::as_ptr(&self.source), Arc::as_ptr(&other.source))
    }
}

impl fmt::Debug for ThermalProbe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.system {
            "ThermalProbe(system)"
        } else {
            "ThermalProbe(custom)"
        })
    }
}

/// A thermal state a test sets ([`ThermalSource`]); clones share the state.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct FakeThermal(Arc<std::sync::Mutex<ThermalState>>);

#[cfg(test)]
impl FakeThermal {
    pub(crate) fn new(state: ThermalState) -> Self {
        Self(Arc::new(std::sync::Mutex::new(state)))
    }

    pub(crate) fn set(&self, state: ThermalState) {
        *self.0.lock().unwrap() = state;
    }
}

#[cfg(test)]
impl ThermalSource for FakeThermal {
    fn state(&self) -> ThermalState {
        *self.0.lock().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_person_thermal_system_reading_is_unknown_and_counts_as_cool() {
        // No platform reads a thermal state in this build: the desktop's policy is unchanged.
        let probe = ThermalProbe::default();
        assert_eq!(probe.state(), ThermalState::Unknown);
        assert!(probe.state().counts_as_cool());
        assert!(!probe.state().is_hot());
        assert_eq!(probe, ThermalProbe::system());
    }

    #[test]
    fn in_person_thermal_fake_follows_what_the_test_sets() {
        let fake = FakeThermal::new(ThermalState::Cool);
        let probe = ThermalProbe::new(fake.clone());
        assert_eq!(probe.state(), ThermalState::Cool);
        fake.set(ThermalState::Hot);
        assert_eq!(probe.state(), ThermalState::Hot);
        assert!(probe.state().is_hot());
        fake.set(ThermalState::Warm);
        assert!(!probe.state().counts_as_cool() && !probe.state().is_hot());
        // A fake equals only its own clones, never the system probe.
        assert_eq!(probe, probe.clone());
        assert_ne!(probe, ThermalProbe::system());
        assert_ne!(probe, ThermalProbe::new(fake));
    }
}
