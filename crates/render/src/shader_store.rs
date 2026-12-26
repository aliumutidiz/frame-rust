//! Compiled shaders of one wallpaper, kept on disk between loads ("Create wallpaper cache").
//!
//! DirectX 12 receives every shader as text and compiles it on each load, which in scenes with many
//! effects takes a good part of the load. The bytecode takes some 2 KB per shader. The file is read
//! once, when the wallpaper starts, and written only after a load that compiled something new.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

const MAGIC: &[u8; 8] = b"FRSHDR01";
/// Changing options adds variants of the same shaders; past this, those not in use are dropped.
const MAX_BYTES: usize = 4 * 1024 * 1024;

type Key = [u64; 2];

struct Entry {
    bytecode: Vec<u8>,
    used: bool,
}

#[derive(Default)]
struct State {
    entries: HashMap<Key, Entry>,
    reused: usize,
    compiled: usize,
}

struct ShaderStore {
    file: PathBuf,
    state: Mutex<State>,
}

/// What a load took from the cache.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShaderStoreUse {
    /// Shaders that did not have to be compiled.
    pub reused: usize,
    /// Shaders that were not in the cache.
    pub compiled: usize,
    /// Bytes written to disk; 0 when nothing changed.
    pub written: usize,
}

static STORE: OnceLock<ShaderStore> = OnceLock::new();

/// Keeps the shaders of this process in `dir` from now on.
pub fn use_cache_dir(dir: &Path) {
    let _ = STORE.set(ShaderStore::open(
        dir.join(frame_scene::wallpaper_cache::SHADERS_FILE),
    ));
}

/// Whether the wallpaper cache is on for this process.
pub(crate) fn in_use() -> bool {
    STORE.get().is_some()
}

/// The bytecode of a shader: the one kept from another load, or what `compile` returns, which is
/// kept for the next one. The key is the whole source, so a shader that changes in an update is
/// compiled again and the rest are not.
pub(crate) fn get_or_compile(
    source: &str,
    entry_point: &str,
    profile: &str,
    compile: impl FnOnce() -> Result<Vec<u8>, String>,
) -> Result<Vec<u8>, String> {
    let Some(store) = STORE.get() else {
        return compile();
    };
    let key = key_of([source, entry_point, profile]);
    if let Some(bytecode) = store.get(key) {
        return Ok(bytecode);
    }
    let bytecode = compile()?;
    store.put(key, &bytecode);
    Ok(bytecode)
}

/// Saves what the last load compiled. `None` when the cache is off.
pub fn finish_load() -> Option<ShaderStoreUse> {
    STORE.get().map(ShaderStore::finish_load)
}

/// Two independent 64-bit hashes, with the length of each part.
fn key_of(parts: [&str; 3]) -> Key {
    let mut key = [0xcbf2_9ce4_8422_2325, 0x8422_2325_cbf2_9ce4];
    for part in parts {
        feed(&mut key, &(part.len() as u64).to_le_bytes());
        feed(&mut key, part.as_bytes());
    }
    key
}

fn feed([a, b]: &mut Key, bytes: &[u8]) {
    for &byte in bytes {
        *a = (*a ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        *b = b
            .wrapping_add(u64::from(byte) + 1)
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            .rotate_left(23);
    }
}

impl ShaderStore {
    fn open(file: PathBuf) -> Self {
        let entries = std::fs::metadata(&file)
            .ok()
            .filter(|meta| meta.len() <= 4 * MAX_BYTES as u64)
            .and_then(|_| std::fs::read(&file).ok())
            .and_then(|bytes| decode(&bytes))
            .unwrap_or_default();
        Self {
            file,
            state: Mutex::new(State {
                entries,
                ..State::default()
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get(&self, key: Key) -> Option<Vec<u8>> {
        let mut state = self.state();
        let entry = state.entries.get_mut(&key)?;
        entry.used = true;
        let bytecode = entry.bytecode.clone();
        state.reused += 1;
        Some(bytecode)
    }

    fn put(&self, key: Key, bytecode: &[u8]) {
        let mut state = self.state();
        state.compiled += 1;
        let bytecode = bytecode.to_vec();
        let used = true;
        state.entries.insert(key, Entry { bytecode, used });
    }

    fn finish_load(&self) -> ShaderStoreUse {
        let mut state = self.state();
        let mut result = ShaderStoreUse {
            reused: std::mem::take(&mut state.reused),
            compiled: std::mem::take(&mut state.compiled),
            written: 0,
        };
        if result.compiled > 0 {
            let total: usize = state.entries.values().map(|e| e.bytecode.len()).sum();
            if total > MAX_BYTES {
                state.entries.retain(|_, entry| entry.used);
            }
            let bytes = encode(&state.entries);
            match self.write(&bytes) {
                Ok(()) => result.written = bytes.len(),
                Err(error) => {
                    tracing::warn!(file = %self.file.display(), %error, "wallpaper cache not saved");
                }
            }
        }
        for entry in state.entries.values_mut() {
            entry.used = false;
        }
        result
    }

    /// Through a temporary file, so a cut never leaves half of one. The same wallpaper can be
    /// running on another monitor: each process has its own temporary file and the last one stays.
    fn write(&self, bytes: &[u8]) -> std::io::Result<()> {
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let temporary = self
            .file
            .with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&temporary, bytes)
            .and_then(|()| std::fs::rename(&temporary, &self.file))
            .inspect_err(|_| {
                let _ = std::fs::remove_file(&temporary);
            })
    }
}

/// `MAGIC`, then key, length and bytecode of each shader, then a hash of all of it.
fn encode(entries: &HashMap<Key, Entry>) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    for (key, entry) in entries {
        out.extend(key.iter().flat_map(|half| half.to_le_bytes()));
        out.extend((entry.bytecode.len() as u32).to_le_bytes());
        out.extend(&entry.bytecode);
    }
    let sum = checksum(&out);
    out.extend(sum);
    out
}

/// `None` for a file that is damaged or from another version: it is as if there was none.
fn decode(bytes: &[u8]) -> Option<HashMap<Key, Entry>> {
    let (body, sum) = bytes.split_last_chunk::<16>()?;
    if checksum(body) != *sum {
        return None;
    }
    let mut rest = body.strip_prefix(MAGIC)?;
    let mut entries = HashMap::new();
    while !rest.is_empty() {
        let (a, after) = rest.split_first_chunk::<8>()?;
        let (b, after) = after.split_first_chunk::<8>()?;
        let (len, after) = after.split_first_chunk::<4>()?;
        let (bytecode, after) = after.split_at_checked(u32::from_le_bytes(*len) as usize)?;
        let entry = Entry {
            bytecode: bytecode.to_vec(),
            used: false,
        };
        entries.insert([u64::from_le_bytes(*a), u64::from_le_bytes(*b)], entry);
        rest = after;
    }
    Some(entries)
}

fn checksum(bytes: &[u8]) -> [u8; 16] {
    let mut key = [bytes.len() as u64, !(bytes.len() as u64)];
    feed(&mut key, bytes);
    let mut out = [0; 16];
    out[..8].copy_from_slice(&key[0].to_le_bytes());
    out[8..].copy_from_slice(&key[1].to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("frame-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn store(dir: &TempDir) -> ShaderStore {
        ShaderStore::open(dir.0.join("wallpaper").join("shaders.bin"))
    }

    #[test]
    fn a_shader_is_compiled_once_and_the_file_written_once() {
        let dir = TempDir::new("shaders-once");
        let (a, b) = (
            key_of(["a", "main", "vs_5_1"]),
            key_of(["b", "main", "ps_5_1"]),
        );
        let first = store(&dir);
        assert_eq!(first.get(a), None);
        first.put(a, b"bytecode of a");
        first.put(b, b"");
        let saved = first.finish_load();
        assert_eq!((saved.reused, saved.compiled), (0, 2));
        assert!(saved.written > 0);

        for store in [&first, &store(&dir)] {
            assert_eq!(store.get(a).as_deref(), Some(&b"bytecode of a"[..]));
            assert_eq!(store.get(b).as_deref(), Some(&b""[..]));
            let again = store.finish_load();
            assert_eq!((again.reused, again.compiled, again.written), (2, 0, 0));
        }
    }

    #[test]
    fn every_part_of_the_shader_counts() {
        let key = key_of(["source", "main", "vs_5_1"]);
        assert_ne!(key, key_of(["source", "main", "ps_5_1"]));
        assert_ne!(key, key_of(["source", "main2", "vs_5_1"]));
        assert_ne!(key, key_of(["sourcem", "ain", "vs_5_1"]));
    }

    #[test]
    fn a_damaged_file_is_ignored() {
        let dir = TempDir::new("shaders-damaged");
        let key = key_of(["a", "main", "vs_5_1"]);
        let first = store(&dir);
        first.put(key, b"bytecode");
        first.finish_load();
        let good = std::fs::read(&first.file).unwrap();
        for at in [0, 9, good.len() / 2, good.len() - 1] {
            let mut bad = good.clone();
            bad[at] ^= 1;
            std::fs::write(&first.file, &bad).unwrap();
            assert_eq!(store(&dir).get(key), None, "byte {at}");
        }
        std::fs::write(&first.file, &good[..good.len() - 3]).unwrap();
        assert_eq!(store(&dir).get(key), None);
        std::fs::write(&first.file, &good).unwrap();
        assert!(store(&dir).get(key).is_some());
    }

    #[test]
    fn a_full_cache_drops_what_the_wallpaper_no_longer_uses() {
        let dir = TempDir::new("shaders-full");
        let first = store(&dir);
        let (old, new) = (key_of(["old", "", ""]), key_of(["new", "", ""]));
        first.put(old, &vec![1; MAX_BYTES / 2 + 1]);
        first.finish_load();
        first.put(new, &vec![2; MAX_BYTES / 2 + 1]);
        first.finish_load();
        assert_eq!(first.get(old), None);
        assert!(first.get(new).is_some());
    }
}
