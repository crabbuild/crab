//! Content-addressed stage hashing.
//!
//! The stage hash is a 32-byte Blake3 digest over a canonical
//! serialization of everything that can affect a stage's output:
//! command, resolved dep hashes, params, env, declared outs, and a
//! version-prefix byte. Canonicalization uses sorted keys and length-
//! prefixed framing so that permutations of declared sets produce the
//! same hash and distinct inputs never collide.
//!
//! The format is bound to the literal prefix `b"crab.stage.v1\n"`.
//! Changing any framing rule requires bumping that prefix, which
//! invalidates every existing stage cache entry — treat as
//! semver-relevant.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::checkpoint::{CHECKPOINT_PROTOCOL_VERSION, CHECKPOINT_SCHEMA_VERSION};
use crate::sandbox::HERMETIC_SANDBOX_POLICY_VERSION;
use crate::stage::{Cmd, EnvSpec, Out, Stage};
use crate::stage_cmd::platform_shell;
use crab_types::workflow::StageHash;

/// A stage with all deps resolved to concrete content hashes plus any
/// params / environment contributing to the hash input.
///
/// `dep_hashes` keys are repo-relative path strings in NFC form; values
/// are the Blake3 content hash of the file (matching the whole-file
/// hash pattern used by `git/clean.rs`). `params` keys are dotted
/// names (e.g. `model.lr`); values are the raw scalar as a UTF-8
/// string so different scalar formats round-trip identically.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedStage {
    pub stage: Stage,
    pub dep_hashes: BTreeMap<String, [u8; 32]>,
    pub params: BTreeMap<String, String>,
    pub env: EnvSpec,
    pub cmd: Cmd,
    pub outs: Vec<Out>,
}

/// Version prefix. Bumping this invalidates every existing cache entry.
const V1_STAGE_PREFIX: &[u8] = b"crab.stage.v1\n";

/// Discriminator bytes placed ahead of each structured section. Fixed
/// values so adding new sections in a future version bump doesn't
/// collide with existing bytes.
mod tag {
    pub const CMD_ARGV: u8 = 0x00;
    pub const CMD_SHELL: u8 = 0xFF;
    pub const CMD_SHELL_LIST: u8 = 0xFE;

    pub const SECT_NAME: u8 = 0x10;
    pub const SECT_CMD: u8 = 0x11;
    pub const SECT_DEPS: u8 = 0x12;
    pub const SECT_PARAMS: u8 = 0x13;
    pub const SECT_ENV: u8 = 0x14;
    pub const SECT_OUTS: u8 = 0x15;
    pub const SECT_FLAGS: u8 = 0x16;
    pub const SECT_WDIR: u8 = 0x17;
    pub const SECT_PLATFORM: u8 = 0x18;

    pub const ENV_INHERIT: u8 = 0x00;
    pub const ENV_ALLOWLIST: u8 = 0x01;
    pub const ENV_EMPTY: u8 = 0x02;
}

/// Compute the Blake3 stage hash for a resolved stage.
pub fn compute(resolved: &ResolvedStage) -> StageHash {
    compute_with_policy_version(resolved, HERMETIC_SANDBOX_POLICY_VERSION)
}

fn compute_with_policy_version(
    resolved: &ResolvedStage,
    hermetic_policy_version: u16,
) -> StageHash {
    let mut h = blake3::Hasher::new();
    h.update(V1_STAGE_PREFIX);

    push_platform(&mut h);
    push_name(&mut h, resolved.stage.name.as_str());
    push_cmd(&mut h, &resolved.cmd);
    push_deps(&mut h, &resolved.dep_hashes);
    push_params(&mut h, &resolved.params);
    push_env(&mut h, &resolved.env);
    push_outs(&mut h, &resolved.outs);
    push_flags(
        &mut h,
        resolved.stage.nondeterministic,
        resolved.stage.hermetic,
        hermetic_policy_version,
    );
    push_wdir(&mut h, resolved.stage.wdir.as_deref());

    let digest: [u8; 32] = h.finalize().into();
    StageHash(digest)
}

fn push_platform(h: &mut blake3::Hasher) {
    h.update(&[tag::SECT_PLATFORM]);
    push_bytes(h, std::env::consts::OS.as_bytes());
    push_bytes(h, std::env::consts::ARCH.as_bytes());
    push_bytes(h, platform_shell().family.as_bytes());
}

fn push_len(h: &mut blake3::Hasher, n: usize) {
    // Little-endian u64 length prefix keeps framing unambiguous even
    // when two adjacent sections happen to share a byte sequence.
    let len = u64::try_from(n).unwrap_or(u64::MAX);
    h.update(&len.to_le_bytes());
}

fn push_bytes(h: &mut blake3::Hasher, bytes: &[u8]) {
    push_len(h, bytes.len());
    h.update(bytes);
}

fn push_name(h: &mut blake3::Hasher, name: &str) {
    h.update(&[tag::SECT_NAME]);
    push_bytes(h, name.as_bytes());
}

fn push_cmd(h: &mut blake3::Hasher, cmd: &Cmd) {
    h.update(&[tag::SECT_CMD]);
    match cmd {
        Cmd::Argv(args) => {
            h.update(&[tag::CMD_ARGV]);
            push_len(h, args.len());
            for arg in args {
                push_bytes(h, arg.as_bytes());
            }
        }
        Cmd::Shell(s) => {
            h.update(&[tag::CMD_SHELL]);
            push_bytes(h, s.as_bytes());
        }
        Cmd::ShellList(commands) => {
            h.update(&[tag::CMD_SHELL_LIST]);
            push_len(h, commands.len());
            for command in commands {
                push_bytes(h, command.as_bytes());
            }
        }
    }
}

fn push_deps(h: &mut blake3::Hasher, deps: &BTreeMap<String, [u8; 32]>) {
    h.update(&[tag::SECT_DEPS]);
    push_len(h, deps.len());
    // BTreeMap iteration is already sorted — order-independence is
    // baked into the data structure choice.
    for (path, hash) in deps {
        push_bytes(h, path.as_bytes());
        h.update(hash);
    }
}

fn push_params(h: &mut blake3::Hasher, params: &BTreeMap<String, String>) {
    h.update(&[tag::SECT_PARAMS]);
    push_len(h, params.len());
    for (key, value) in params {
        push_bytes(h, key.as_bytes());
        push_bytes(h, value.as_bytes());
    }
}

fn push_env(h: &mut blake3::Hasher, env: &EnvSpec) {
    h.update(&[tag::SECT_ENV]);
    match env {
        EnvSpec::Inherit => {
            h.update(&[tag::ENV_INHERIT]);
        }
        EnvSpec::Allowlist(vars) => {
            h.update(&[tag::ENV_ALLOWLIST]);
            let mut sorted: Vec<&String> = vars.iter().collect();
            sorted.sort();
            sorted.dedup();
            push_len(h, sorted.len());
            for v in sorted {
                push_bytes(h, v.as_bytes());
            }
        }
        EnvSpec::Empty => {
            h.update(&[tag::ENV_EMPTY]);
        }
    }
}

fn push_outs(h: &mut blake3::Hasher, outs: &[Out]) {
    h.update(&[tag::SECT_OUTS]);
    // Outs contribute declaration-level fields only — content hashes
    // flow through the cache entry, not the stage hash. Sort by path
    // string for order independence.
    let mut sorted: Vec<&Out> = outs.iter().collect();
    sorted.sort_by(|a, b| a.path.as_os_str().cmp(b.path.as_os_str()));
    push_len(h, sorted.len());
    for out in sorted {
        let path_bytes = out.path.to_string_lossy().into_owned();
        push_bytes(h, path_bytes.as_bytes());
        push_bytes(h, out.kind.as_str().as_bytes());
        if !out.cache {
            h.update(&[0x01]);
        }
        if !out.push {
            h.update(&[0x02]);
        }
        if out.checkpoint {
            h.update(&[0x03]);
            h.update(&CHECKPOINT_SCHEMA_VERSION.to_le_bytes());
            h.update(&CHECKPOINT_PROTOCOL_VERSION.to_le_bytes());
        }
    }
}

fn push_flags(
    h: &mut blake3::Hasher,
    nondeterministic: bool,
    hermetic: bool,
    hermetic_policy_version: u16,
) {
    h.update(&[tag::SECT_FLAGS]);
    h.update(&[u8::from(nondeterministic), u8::from(hermetic)]);
    if hermetic {
        h.update(&hermetic_policy_version.to_le_bytes());
    }
}

fn push_wdir(h: &mut blake3::Hasher, wdir: Option<&std::path::Path>) {
    h.update(&[tag::SECT_WDIR]);
    match wdir {
        Some(path) => {
            h.update(&[0x01]);
            let path_str = path.to_string_lossy();
            push_bytes(h, path_str.as_bytes());
        }
        None => {
            h.update(&[0x00]);
        }
    }
}

// --- Directory tree hashing ---------------------------------------
//
// Directory deps and outs hash via a canonical tree manifest rather
// than per-file mixing into the stage hash. The manifest is an
// enumeration of every retained entry under the root, in NFC-sorted
// order, serialized with fixed framing and digested with a distinct
// version prefix (`b"crab.tree.v1\n"`). Stability rules mirror the
// stage hash:
//
//   * enumeration excludes `.git/`, `.crab/`, any file whose name
//     contains `.crab.tmp.` (sidecars R11), plus anything matched
//     by the repo's `.gitignore` when `ignore_gitignore` is on.
//   * non-regular, non-directory entries (symlinks, FIFOs, devices,
//     sockets) are rejected — the caller converts the generic error
//     into `StageDepMalformed` / `StageOutMalformed`.
//   * empty directories become zero-entry subtrees (still hashed).
//   * NFC normalization applies to every retained relative path so a
//     working tree that stores a decomposed filename hashes the same
//     as a composed one.
//
// The manifest is returned alongside the hash so the executor can
// persist it later (phase-3 task wires it to a manifest-xorb).

use std::path::{Path, PathBuf};

use globset::{Glob, GlobMatcher};
use unicode_normalization::UnicodeNormalization;

use crate::{Result, WorkflowError as CrabError};

/// Output of [`hash_directory`]. `hash` is the 32-byte Blake3 digest
/// of the canonical manifest; `manifest` is the (path-sorted) entries
/// the hash was computed over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryHash {
    pub hash: [u8; 32],
    pub manifest: Vec<TreeEntry>,
}

/// One entry in the directory manifest.
///
/// `path` is repo-relative to the hashed root, NFC-normalized. `mode`
/// captures the unix permission + special bits (masked to `0o7777`);
/// on non-unix platforms it falls back to a stable placeholder so the
/// manifest still round-trips deterministically across builds of the
/// same OS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    pub path: PathBuf,
    pub kind: TreeEntryKind,
    pub file_hash: [u8; 32],
    pub size: u64,
    pub mode: u32,
}

/// Kind discriminator for [`TreeEntry`]. Matches the file/directory
/// dichotomy of `OutKind` — the tree hasher rejects every other kind
/// at enumeration time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeEntryKind {
    File,
    Directory,
}

impl TreeEntryKind {
    fn tag(self) -> u8 {
        match self {
            Self::File => 0x01,
            Self::Directory => 0x02,
        }
    }
}

const V1_TREE_PREFIX: &[u8] = b"crab.tree.v1\n";

/// `.crab.tmp.` appears in the sidecar naming scheme (R11).
/// Matched as a substring of the file name, not a suffix, so
/// users can't accidentally slip one into a dir by renaming.
const SIDECAR_MARKER: &str = ".crab.tmp.";

/// Hash the contents of `root` into a canonical tree manifest + digest.
///
/// `ignore_gitignore` asks the hasher to consult the `.gitignore`
/// rooted at `root` and drop matching entries. Rules that the
/// directory itself lives under a `.gitignore` above `root` are *not*
/// consulted — the hasher is a local read. This mirrors how DVC and
/// Make traditionally treat directory dependencies.
///
/// Returns [`CrabError::StageDepMalformed`] / [`CrabError::StageOutMalformed`]
/// on non-regular, non-directory entries is the *caller's*
/// responsibility — this function returns [`CrabError::Io`] with a
/// `InvalidInput` kind for those so the caller can convert it to the
/// variant that carries stage / path context. Plain I/O problems
/// surface as [`CrabError::Io`].
pub fn hash_directory(root: &Path, ignore_gitignore: bool) -> Result<DirectoryHash> {
    let root_meta = std::fs::symlink_metadata(root).map_err(CrabError::Io)?;
    if !root_meta.file_type().is_dir() {
        return Err(CrabError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "tree hash root must be a directory",
        )));
    }

    let gitignore = if ignore_gitignore {
        load_gitignore_matchers(root)?
    } else {
        Vec::new()
    };

    let mut entries = Vec::new();
    walk(root, Path::new(""), &gitignore, &mut entries)?;

    // NFC-sort by the normalized path bytes so decomposed /
    // composed forms of the same filename land next to each other
    // deterministically.
    entries.sort_by(|a, b| {
        let a_bytes = path_to_nfc_string(&a.path).into_bytes();
        let b_bytes = path_to_nfc_string(&b.path).into_bytes();
        a_bytes.cmp(&b_bytes)
    });

    let digest = hash_tree_entries(&entries);

    Ok(DirectoryHash {
        hash: digest,
        manifest: entries,
    })
}

/// Hash an already-enumerated tree manifest using Crab's canonical tree format.
#[must_use]
pub fn hash_tree_entries(entries: &[TreeEntry]) -> [u8; 32] {
    let mut sorted = entries.to_vec();
    sorted.sort_by(|a, b| {
        let a_bytes = path_to_nfc_string(&a.path).into_bytes();
        let b_bytes = path_to_nfc_string(&b.path).into_bytes();
        a_bytes.cmp(&b_bytes)
    });

    let mut h = blake3::Hasher::new();
    h.update(V1_TREE_PREFIX);
    push_len(&mut h, sorted.len());
    for e in &sorted {
        let path_bytes = path_to_nfc_string(&e.path).into_bytes();
        push_bytes(&mut h, &path_bytes);
        h.update(&[0x00]);
        h.update(&[e.kind.tag()]);
        h.update(&[0x00]);
        h.update(&e.file_hash);
        h.update(&e.size.to_be_bytes());
        h.update(&e.mode.to_be_bytes());
    }
    h.finalize().into()
}

/// Recursive enumerator. `rel_prefix` is the path of `dir` relative to
/// the original root — empty when called on the root itself, then
/// extended with each directory component as we descend.
fn walk(
    dir: &Path,
    rel_prefix: &Path,
    gitignore: &[GitignoreRule],
    out: &mut Vec<TreeEntry>,
) -> Result<()> {
    // Collect entries first, then sort — sorting the raw
    // directory listing keeps enumeration deterministic even when
    // the filesystem's native order differs across platforms.
    let mut children: Vec<(std::ffi::OsString, std::fs::FileType, std::fs::Metadata)> = Vec::new();
    let reader = std::fs::read_dir(dir).map_err(CrabError::Io)?;
    for entry in reader {
        let entry = entry.map_err(CrabError::Io)?;
        let file_name = entry.file_name();
        let meta = entry.metadata().map_err(CrabError::Io)?;
        let ft = meta.file_type();
        children.push((file_name, ft, meta));
    }
    children.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, ft, meta) in children {
        let name_str = name.to_string_lossy().into_owned();

        // Top-level `.git` and `.crab` directories are hard-
        // excluded regardless of `.gitignore` state — the workflow
        // layer depends on these being invisible to content
        // hashing.
        if rel_prefix.as_os_str().is_empty() && (name_str == ".git" || name_str == ".crab") {
            continue;
        }

        // Sidecar tempfiles (R11) never contribute to a content
        // hash — they can appear at any depth, so check every
        // entry's basename.
        if name_str.contains(SIDECAR_MARKER) {
            continue;
        }

        let rel = if rel_prefix.as_os_str().is_empty() {
            PathBuf::from(&name)
        } else {
            rel_prefix.join(&name)
        };

        if !gitignore.is_empty() && gitignore_matches(gitignore, &rel, ft.is_dir()) {
            continue;
        }

        // Reject non-regular, non-directory entries. The stdlib
        // `file_type` groups FIFOs / sockets / devices under the
        // `!is_dir() && !is_file() && !is_symlink()` combinator on
        // unix; we use that to keep the check portable.
        if ft.is_symlink() {
            return Err(CrabError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("symlink entry at {}", rel.display()),
            )));
        }
        if !ft.is_dir() && !ft.is_file() {
            return Err(CrabError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("non-regular entry at {}", rel.display()),
            )));
        }

        if ft.is_dir() {
            let abs = dir.join(&name);
            // Record the directory itself as a zero-hash marker so
            // empty dirs and mid-tree renames affect the manifest.
            out.push(TreeEntry {
                path: rel.clone(),
                kind: TreeEntryKind::Directory,
                file_hash: [0; 32],
                size: 0,
                mode: entry_mode(&meta),
            });
            walk(&abs, &rel, gitignore, out)?;
        } else {
            let abs = dir.join(&name);
            let hash = hash_file_contents(&abs)?;
            out.push(TreeEntry {
                path: rel,
                kind: TreeEntryKind::File,
                file_hash: hash,
                size: meta.len(),
                mode: entry_mode(&meta),
            });
        }
    }
    Ok(())
}

fn hash_file_contents(path: &Path) -> Result<[u8; 32]> {
    let mut hasher = blake3::Hasher::new();
    let mut file = std::fs::File::open(path).map_err(CrabError::Io)?;
    std::io::copy(&mut file, &mut hasher).map_err(CrabError::Io)?;
    Ok(*hasher.finalize().as_bytes())
}

#[cfg(unix)]
fn entry_mode(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt;
    meta.mode() & 0o7777
}

#[cfg(not(unix))]
fn entry_mode(_meta: &std::fs::Metadata) -> u32 {
    // Windows builds have no permission bits to compare — stamp a
    // stable placeholder so the manifest still round-trips
    // deterministically on a single platform.
    0o644
}

fn path_to_nfc_string(p: &Path) -> String {
    // Use forward-slashes as the canonical separator — matches the
    // `.gitignore` matcher's view and decouples the manifest from
    // the running platform's native path separator.
    let mut s = String::new();
    let mut first = true;
    for comp in p.components() {
        if !first {
            s.push('/');
        }
        first = false;
        s.push_str(&comp.as_os_str().to_string_lossy());
    }
    s.nfc().collect()
}

/// Compiled `.gitignore` rule. `matcher` is the glob; `negation`
/// indicates a leading `!` (turns the rule into an allowlist entry);
/// `dir_only` indicates a trailing `/` (rule matches directories only).
struct GitignoreRule {
    matcher: GlobMatcher,
    negation: bool,
    dir_only: bool,
}

/// Load `.gitignore` at `root`, compile each pattern into a
/// [`GitignoreRule`], drop blank lines and comments. Returns an empty
/// vector if `.gitignore` doesn't exist.
///
/// This is a best-effort subset of git's own ignore engine: it honors
/// negation (`!`), dir-only (trailing `/`), and anchored patterns
/// (leading `/`). It doesn't consult parent directories or the user's
/// `core.excludesFile`. That's enough to let users opt out of noisy
/// files without us reinventing gitoxide's ignore walker.
fn load_gitignore_matchers(root: &Path) -> Result<Vec<GitignoreRule>> {
    let path = root.join(".gitignore");
    let contents = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(CrabError::Io(e)),
    };
    let mut rules = Vec::new();
    for raw in contents.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (negation, rest) = if let Some(tail) = line.strip_prefix('!') {
            (true, tail)
        } else {
            (false, line)
        };
        let (dir_only, pattern) = if let Some(stem) = rest.strip_suffix('/') {
            (true, stem)
        } else {
            (false, rest)
        };
        let anchored = pattern.starts_with('/');
        let pattern = pattern.trim_start_matches('/');
        // Anchored patterns match from the root only; un-anchored
        // patterns should match at any depth, so prepend `**/` when
        // the user didn't anchor.
        let effective = if anchored || pattern.contains('/') {
            pattern.to_owned()
        } else {
            format!("**/{pattern}")
        };
        let Ok(glob) = Glob::new(&effective) else {
            // Malformed patterns shouldn't break hashing — a user's
            // `.gitignore` has value beyond our use case. Skip.
            continue;
        };
        rules.push(GitignoreRule {
            matcher: glob.compile_matcher(),
            negation,
            dir_only,
        });
    }
    Ok(rules)
}

/// Apply the rules in declaration order, last-match-wins.
fn gitignore_matches(rules: &[GitignoreRule], rel: &Path, is_dir: bool) -> bool {
    let as_slash = path_to_nfc_string(rel);
    let mut ignored = false;
    for rule in rules {
        if rule.dir_only && !is_dir {
            continue;
        }
        if rule.matcher.is_match(as_slash.as_str()) {
            ignored = !rule.negation;
        }
    }
    ignored
}

#[cfg(test)]
#[path = "hasher_tests.rs"]
mod tests;
