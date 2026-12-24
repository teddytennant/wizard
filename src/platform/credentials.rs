//! Plaintext API keys for cloud providers, stored in
//! `~/.wizard/credentials.toml` (0600) keyed by provider name. Unlike
//! `config.toml`, which only ever names the env var holding a key, this file
//! holds the secret itself, so it is written atomically with tight
//! permissions and reads never hard-fail.
//!
//! "Tight permissions" is the platform's business, not this module's: the
//! write goes through [`crate::platform::secrets`], which owns the 0600/0700
//! mode bits today and the Windows ACL later.

use super::lockfile;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::platform::secrets;

/// On-disk shape of `credentials.toml`: a `[keys]` table mapping provider name
/// to its API key.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    keys: BTreeMap<String, String>,
}

/// Key the messaging gateway's bot token is stored under.
///
/// The *name* is core's and the transport that reads it is not, which is the
/// same split [`crate::llm::registry`] makes for a provider `kind`: this file
/// owns the key namespace of `credentials.toml`, and a key namespace with a
/// hole in it on a build that left a plugin out is a namespace two features
/// can collide in. Onboarding writes the token here (core, and it asks for
/// one whether or not this build can run a gateway, because the config it is
/// writing outlives the binary that wrote it) and `plugins::gateway` reads it
/// back. Naming it in one place is what stops a paste and a read drifting
/// apart into a gateway that reports "token not set" over a token that was
/// pasted.
pub const GATEWAY_TOKEN: &str = "telegram";

/// `~/.wizard/credentials.toml`.
pub fn path() -> Result<PathBuf> {
    Ok(crate::platform::paths::state_dir()?.join("credentials.toml"))
}

/// Read and parse the store at `path`. A missing file is an empty store.
/// A file that cannot be read or parsed is an error naming it: a caller
/// about to write must not mistake it for an empty store and save over every
/// key in it.
fn load_at(path: &Path) -> Result<Store> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Store::default()),
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    };
    parse(path, &raw)
}

/// `raw` as a store. The error names the file and line but leaves out the
/// line itself, which toml would quote and which can be a key.
fn parse(path: &Path, raw: &str) -> Result<Store> {
    toml::from_str(raw).map_err(|err| {
        let line = err
            .span()
            .map_or(0, |span| raw[..span.start].matches('\n').count() + 1);
        anyhow!(
            "parsing {} (line {line}): {}; left alone",
            path.display(),
            err.message()
        )
    })
}

/// The stored key for `name` at `path`, or `None` when absent or empty. A
/// broken file reads as no keys, with a warning, so provider setup still
/// runs; writes refuse it instead.
fn get_at(path: &Path, name: &str) -> Option<String> {
    let store = load_at(path)
        .inspect_err(|err| tracing::warn!("{err:#}"))
        .ok()?;
    store.keys.get(name).filter(|key| !key.is_empty()).cloned()
}

/// Held across a read-modify-write, so two writers cannot drop each other's
/// key. The lock is on the directory, so no file is added beside the secrets
/// and the rename in `write_at` does not move it.
fn lock(path: &Path) -> Option<lockfile::Guard> {
    let dir = path.parent()?;
    // `write_at` reports a directory that cannot be made private.
    let _ = std::fs::create_dir_all(dir);
    lockfile::exclusive_dir(dir, std::time::Duration::from_secs(5))
}

/// Insert `key` for `name` and persist atomically, owner-only: the parent dir
/// is created and tightened, then a private temp file is written and renamed
/// over the target.
fn store_at(path: &Path, name: &str, key: &str) -> Result<()> {
    let _lock = lock(path);
    let mut store = load_at(path)?;
    store.keys.insert(name.to_string(), key.to_string());
    write_at(path, &store)
}

/// Remove `name` from the store and persist the result.
fn remove_at(path: &Path, name: &str) -> Result<()> {
    let _lock = lock(path);
    let mut store = load_at(path)?;
    store.keys.remove(name);
    write_at(path, &store)
}

/// Serialize `store` to `path` as a private file, atomically.
///
/// A failure to make the file (or its directory) private aborts the write.
/// That is the strict half of [`secrets`]' two policies, and the right one
/// here: the state tree degrades to a warning on a filesystem with no mode
/// bits so Wizard still starts, but a plaintext API key that cannot be kept
/// from other local users is better not written at all.
fn write_at(path: &Path, store: &Store) -> Result<()> {
    let raw = toml::to_string_pretty(store).context("serializing credentials")?;
    secrets::write_private_atomic(path, raw.as_bytes())
        .with_context(|| format!("storing credentials in {}", path.display()))
}

/// Keys held in memory ahead of the file: the first run stages a pasted key
/// here, checks it against the provider, and only then writes it. A
/// rejected key never touches the disk, and a write that fails is reported
/// as a write that failed, not as a bad key.
static STAGED: std::sync::Mutex<BTreeMap<String, String>> = std::sync::Mutex::new(BTreeMap::new());

/// Hold `key` for `name` in memory, where [`get`] finds it first.
pub fn stage(name: &str, key: &str) {
    if let Ok(mut staged) = STAGED.lock() {
        staged.insert(name.to_string(), key.to_string());
    }
}

/// Forget the staged key for `name`, if any. The file is untouched.
pub fn unstage(name: &str) {
    if let Ok(mut staged) = STAGED.lock() {
        staged.remove(name);
    }
}

/// The API key for provider `name`: staged first, then stored; `None` when
/// neither is set.
pub fn get(name: &str) -> Option<String> {
    if let Some(key) = STAGED
        .lock()
        .ok()
        .and_then(|staged| staged.get(name).cloned())
    {
        return Some(key);
    }
    let path = path().ok()?;
    get_at(&path, name)
}

/// Store `key` as the API key for provider `name`, persisting atomically
/// (0600).
pub fn store(name: &str, key: &str) -> Result<()> {
    store_at(&path()?, name, key)
}

/// Remove any stored API key for provider `name`.
pub fn remove(name: &str) -> Result<()> {
    remove_at(&path()?, name)
}

/// Strictly parse the store at `path` for diagnostics (`wizard doctor`),
/// returning the number of stored keys. A missing file is an error here.
pub fn parse_strict(path: &Path) -> Result<usize> {
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(parse(path, &raw)?.keys.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_get_remove_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("credentials.toml");

        // Missing file: nothing stored.
        assert_eq!(get_at(&path, "openai"), None);

        // Store then read back.
        store_at(&path, "openai", "sk-test-123").expect("store");
        assert_eq!(get_at(&path, "openai"), Some("sk-test-123".to_string()));

        // A second key coexists with the first.
        store_at(&path, "claude", "sk-ant-456").expect("store second");
        assert_eq!(get_at(&path, "openai"), Some("sk-test-123".to_string()));
        assert_eq!(get_at(&path, "claude"), Some("sk-ant-456".to_string()));

        // Empty values read back as None.
        store_at(&path, "blank", "").expect("store empty");
        assert_eq!(get_at(&path, "blank"), None);

        // Remove drops just the one key.
        remove_at(&path, "openai").expect("remove");
        assert_eq!(get_at(&path, "openai"), None);
        assert_eq!(get_at(&path, "claude"), Some("sk-ant-456".to_string()));
    }

    #[test]
    fn corrupt_file_degrades_to_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("credentials.toml");
        std::fs::write(&path, "this is not valid toml = = =").expect("write garbage");
        assert_eq!(get_at(&path, "openai"), None);
    }

    #[test]
    fn a_corrupt_file_is_never_written_over() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("credentials.toml");
        let garbage = "[keys]\nopenai = \"sk-kept\"\nclaude = \"sk-kept-too\n";
        std::fs::write(&path, garbage).expect("write garbage");

        let err = store_at(&path, "xai", "sk-new").expect_err("store must refuse");
        let msg = format!("{err:#}");
        assert!(msg.contains("credentials.toml"), "no file named: {msg}");
        assert!(msg.contains("parsing"), "no reason given: {msg}");
        assert!(!msg.contains("sk-kept"), "the error quotes a key: {msg}");
        remove_at(&path, "openai").expect_err("remove must refuse");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), garbage);
    }

    #[test]
    fn parse_strict_counts_keys_and_surfaces_corruption() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("credentials.toml");

        // Missing file is an error under strict parsing (doctor skips it
        // before calling this).
        assert!(parse_strict(&path).is_err());

        store_at(&path, "openai", "sk-test").expect("store");
        store_at(&path, "claude", "sk-ant").expect("store");
        assert_eq!(parse_strict(&path).expect("valid store"), 2);

        std::fs::write(&path, "this is not valid toml = = =").expect("write garbage");
        let err = parse_strict(&path).expect_err("corrupt store must error");
        assert!(format!("{err:#}").contains("parsing"), "got: {err:#}");
    }

    #[test]
    fn stored_file_is_private() {
        // The exact protection, not merely "no wider than": `wizard doctor`
        // and every reader here assume the file is still writable by its
        // owner, and an unpinned create under a hostile umask produces one
        // that is not.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("credentials.toml");
        store_at(&path, "openai", "sk-test").expect("store");
        assert!(
            secrets::is_private_file(&path).expect("stat"),
            "the credentials file is {}",
            secrets::protection_summary(&path)
        );
    }

    #[test]
    fn a_store_hardens_its_directory_and_leaves_no_readable_copy() {
        // Routing the write through the platform layer must not lose any of
        // the three properties the hand-rolled version had: a private parent
        // (created if missing), a private file, and no leftover temp file
        // holding the same key at whatever mode it was created with.
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().join("fresh-home");
        let path = dir.join("credentials.toml");
        store_at(&path, "openai", "sk-secret").expect("store");

        assert!(
            secrets::is_private_dir(&dir).expect("stat"),
            "the credentials directory is {}",
            secrets::protection_summary(&dir)
        );
        assert!(secrets::is_protected(&path).expect("stat"));

        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .expect("read_dir")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name != "credentials.toml")
            .collect();
        assert!(leftovers.is_empty(), "temp file left behind: {leftovers:?}");

        // A directory an older release left world-readable is tightened by the
        // next write rather than trusted.
        secrets::expose_to_other_users(&dir).expect("loosen");
        store_at(&path, "claude", "sk-ant").expect("store again");
        assert!(
            secrets::is_private_dir(&dir).expect("stat"),
            "a loose directory stayed {}",
            secrets::protection_summary(&dir)
        );
        assert_eq!(get_at(&path, "openai"), Some("sk-secret".to_string()));
    }

    #[test]
    fn a_staged_key_is_read_without_touching_the_file() {
        let name = "staged-test-provider";
        assert_eq!(get(name), None);
        stage(name, "sk-staged");
        assert_eq!(get(name).as_deref(), Some("sk-staged"));
        unstage(name);
        assert_eq!(get(name), None, "unstaging forgets it; nothing was written");
    }

    #[test]
    fn concurrent_stores_keep_every_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.toml");
        std::thread::scope(|scope| {
            for n in 0..8 {
                let path = &path;
                scope.spawn(move || store_at(path, &format!("k{n}"), "v").unwrap());
            }
        });
        assert_eq!(load_at(&path).unwrap().keys.len(), 8);
    }
}
