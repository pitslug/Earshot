//! A fake [`Calls`]: the app's files in memory and a toy authenticated cipher that behaves like
//! Keystore's AES-GCM where the rules can tell (a random-looking IV per wrap, a tag that fails
//! on any changed byte, on other associated data and after the key changes). It can fail any
//! call once, with any kind and with words that name the secret (so a test can see the words
//! are replaced), and can give a wrap of the wrong shape.

use std::collections::BTreeMap;
use std::io;
use std::sync::{Mutex, MutexGuard, PoisonError};

use zeroize::Zeroizing;

use crate::secrets::{Calls, IV_LEN, TAG_LEN};

/// A call of [`Calls`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Wrap,
    Unwrap,
    Write,
    Read,
    Delete,
}

/// A planned failure: the op, and for file ops the file name it applies to (`None`: any).
#[derive(Debug, Clone)]
pub struct Fault {
    pub op: Op,
    pub name: Option<&'static str>,
    pub kind: io::ErrorKind,
}

#[derive(Debug, Default)]
pub struct State {
    pub files: BTreeMap<String, Vec<u8>>,
    pub key: u8,
    pub ivs: u64,
    pub faults: Vec<Fault>,
    /// The next wraps answer this many bytes only.
    pub short_wrap: Option<usize>,
    /// Deletes answer false without deleting.
    pub delete_does_nothing: bool,
    /// Deletes answer false after deleting.
    pub delete_says_false: bool,
    pub calls: Vec<Op>,
}

/// Runs at the start of each read, with the file's name, outside the fake's own lock (so it may
/// block, or let another thread call the fake meanwhile).
pub type ReadHook = std::sync::Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Default)]
pub struct FakeCalls {
    state: Mutex<State>,
    read_hook: Mutex<Option<ReadHook>>,
}

impl std::fmt::Debug for FakeCalls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeCalls").finish_non_exhaustive()
    }
}

/// The words a failing fake call gives: they hold text a secret could be, so a test sees they
/// never reach an error.
pub const LEAKY_WORDS: &str = "failed while holding invented-token-0123456789";

fn keystream(key: u8, iv: &[u8], i: usize) -> u8 {
    let mut x = u64::from(key) ^ 0x9E37_79B9_7F4A_7C15;
    for &b in iv {
        x = x.rotate_left(7) ^ u64::from(b);
    }
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9) ^ (i as u64).wrapping_mul(0x94D0_49BB_1331_11EB);
    (x >> 29).to_le_bytes()[0]
}

fn tag(key: u8, aad: &[u8], iv: &[u8], ct: &[u8]) -> [u8; TAG_LEN] {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325 ^ u64::from(key);
    for &b in aad.iter().chain([0xFF].iter()).chain(iv).chain(ct) {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01B3);
    }
    let mut out = [0u8; TAG_LEN];
    out[..8].copy_from_slice(&h.to_le_bytes());
    out[8..].copy_from_slice(&h.rotate_left(17).to_le_bytes());
    out
}

impl FakeCalls {
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn on_read(&self, hook: ReadHook) {
        *self
            .read_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(hook);
    }

    pub fn fail(&self, op: Op, name: Option<&'static str>, kind: io::ErrorKind) {
        self.state().faults.push(Fault { op, name, kind });
    }

    /// Android dropped the Keystore key and made another (a restore, a factory reset of the
    /// keystore): every file wrapped before no longer opens.
    pub fn change_key(&self) {
        let mut s = self.state();
        s.key = s.key.wrapping_add(1);
    }

    fn enter(&self, op: Op, name: Option<&str>) -> io::Result<MutexGuard<'_, State>> {
        let mut s = self.state();
        s.calls.push(op);
        let at = s
            .faults
            .iter()
            .position(|f| f.op == op && (f.name.is_none() || f.name == name));
        if let Some(at) = at {
            let fault = s.faults.remove(at);
            return Err(io::Error::new(fault.kind, LEAKY_WORDS));
        }
        Ok(s)
    }
}

impl Calls for FakeCalls {
    fn wrap(&self, aad: &[u8], plain: &[u8]) -> io::Result<Vec<u8>> {
        let mut s = self.enter(Op::Wrap, None)?;
        s.ivs += 1;
        let mut iv = [0u8; IV_LEN];
        iv[..8].copy_from_slice(&s.ivs.wrapping_mul(0x9E37_79B9_7F4A_7C15).to_le_bytes());
        let ct: Vec<u8> = plain
            .iter()
            .enumerate()
            .map(|(i, b)| b ^ keystream(s.key, &iv, i))
            .collect();
        let mut out = iv.to_vec();
        out.extend_from_slice(&ct);
        out.extend_from_slice(&tag(s.key, aad, &iv, &ct));
        if let Some(n) = s.short_wrap {
            out.truncate(n);
        }
        Ok(out)
    }

    fn unwrap(&self, aad: &[u8], iv: &[u8], sealed: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
        let s = self.enter(Op::Unwrap, None)?;
        if iv.len() != IV_LEN || sealed.len() < TAG_LEN {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "bad shape"));
        }
        let (ct, t) = sealed.split_at(sealed.len() - TAG_LEN);
        if tag(s.key, aad, iv, ct) != t {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "bad tag"));
        }
        Ok(Zeroizing::new(
            ct.iter()
                .enumerate()
                .map(|(i, b)| b ^ keystream(s.key, iv, i))
                .collect(),
        ))
    }

    fn write(&self, name: &str, blob: &[u8]) -> io::Result<()> {
        let mut s = self.enter(Op::Write, Some(name))?;
        s.files.insert(name.to_owned(), blob.to_vec());
        Ok(())
    }

    fn read(&self, name: &str, max: i32) -> io::Result<Option<Vec<u8>>> {
        let hook = self
            .read_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(hook) = hook {
            hook(name);
        }
        let s = self.enter(Op::Read, Some(name))?;
        let max = usize::try_from(max).unwrap_or(0);
        Ok(s.files.get(name).map(|f| f[..f.len().min(max)].to_vec()))
    }

    fn delete(&self, name: &str) -> io::Result<bool> {
        let mut s = self.enter(Op::Delete, Some(name))?;
        if s.delete_does_nothing {
            return Ok(false);
        }
        let deleted = s.files.remove(name).is_some();
        Ok(deleted && !s.delete_says_false)
    }
}
