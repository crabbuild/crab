//! Identity-verified pointer inspection of bounded immutable Git closures.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::path::Path;
use std::process::Stdio;

use crab_git::{PointerKind, classify, incoming_pack::BaseObject};
use crab_types::pointer::Pointer;
use gix_hash::ObjectId;
use gix_object::Kind;

use crate::error::{AuthServerError, Result};

const MAX_SCAN_BYTES: usize = 2 * 1024 * 1024 * 1024;

#[derive(Debug, Default)]
pub(crate) struct ReachablePointerScan {
    pub crab_pointers: Vec<Pointer>,
    pub lfs_pointers: Vec<crab_git::lfs_pointer::LfsPointer>,
    /// All reachable native-shaped blobs, including symlink-only bodies.
    pub native_blobs: BTreeMap<String, (u64, Pointer)>,
    pub managed_blobs: BTreeSet<ObjectId>,
    regular_native: BTreeSet<ObjectId>,
}

impl ReachablePointerScan {
    pub(crate) fn verified_native(&self) -> Result<BTreeMap<ObjectId, u64>> {
        self.native_blobs
            .iter()
            .map(|(oid, (size, _))| Ok((parse_oid(oid)?, *size)))
            .collect()
    }

    pub(crate) fn select_literals(&mut self, literals: &BTreeMap<String, u64>) -> Result<()> {
        if self
            .managed_blobs
            .iter()
            .any(|oid| literals.contains_key(&oid.to_string()))
        {
            return Err(AuthServerError::invalid(
                "literal Git blob cannot be reused as managed native content",
            ));
        }
        for (oid, (size, _)) in &self.native_blobs {
            if literals.get(oid).is_some_and(|expected| expected != size) {
                return Err(AuthServerError::invalid(
                    "literal length differs from verified Git bytes",
                ));
            }
        }
        self.crab_pointers.clear();
        for (oid, (_, pointer)) in &self.native_blobs {
            if !literals.contains_key(oid) && self.regular_native.contains(&parse_oid(oid)?) {
                self.crab_pointers.push(pointer.clone());
            }
        }
        Ok(())
    }
}

fn parse_oid(oid: &str) -> Result<ObjectId> {
    ObjectId::from_hex(oid.as_bytes())
        .map_err(|_| AuthServerError::invalid("Git object identity is invalid"))
}

pub(crate) fn scan_reachable_pointers(git_dir: &Path) -> Result<ReachablePointerScan> {
    let refs = crate::view::list_view_refs(git_dir)?
        .into_iter()
        .collect::<Vec<_>>();
    scan_reachable_pointers_from_refs(git_dir, &refs)
}

pub(crate) fn scan_reachable_pointers_from_refs(
    git_dir: &Path,
    refs: &[(String, String)],
) -> Result<ReachablePointerScan> {
    let maximum = usize::try_from(crab_metadata::git_visibility::MAX_GIT_VISIBILITY_OBJECTS)
        .map_err(|_| AuthServerError::invalid("Git visibility limit does not fit usize"))?;
    let canonical = crab_git::walk::scan_pointers(
        git_dir,
        refs,
        crab_git::walk::PointerScanLimits {
            objects: maximum,
            lookups: maximum.saturating_mul(10),
            allocation_bytes: MAX_SCAN_BYTES,
        },
        &|| false,
    )
    .map_err(|source| AuthServerError::GitVisibilityWalk { source })?;
    // The regular-file scanner intentionally excludes symlinks. Use the canonical
    // closure inventory to verify their raw bytes too, without hydrating targets.
    let closures =
        crab_git::walk_reachable_by_ref_bounded(git_dir, refs, &BTreeMap::new(), maximum)
            .map_err(|source| AuthServerError::GitVisibilityWalk { source })?;
    let blobs = closures
        .values()
        .flat_map(|objects| objects.blobs.iter().copied())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|oid| ObjectId::Sha1(oid).to_string())
        .collect::<Vec<_>>();
    let mut input = tempfile::tempfile()?;
    for oid in &blobs {
        writeln!(input, "{oid}")?;
    }
    input.rewind()?;
    let mut child = crab_git::raw_object_command(git_dir)
        .args(["cat-file", "--batch"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .stdin(Stdio::from(input))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut native_blobs = BTreeMap::new();
    let operation = (|| -> Result<()> {
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AuthServerError::invalid("Git scanner has no stdout"))?;
        crab_git::batch::visit_small_blobs(
            stdout,
            blobs.iter().map(String::as_str),
            crab_git::MAX_LFS_POINTER_SIZE - 1,
            &|| false,
            |index, bytes| {
                if let PointerKind::Crab(pointer) = classify(bytes) {
                    native_blobs.insert(blobs[index].clone(), (bytes.len() as u64, pointer));
                }
                Ok(())
            },
        )?;
        if !child.wait()?.success() {
            return Err(AuthServerError::invalid(
                "Git scanner exited unsuccessfully",
            ));
        }
        Ok(())
    })();
    if operation.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    operation?;
    let roots = refs
        .iter()
        .map(|(_, oid)| {
            ObjectId::from_hex(oid.as_bytes())
                .map_err(|_| AuthServerError::invalid("Git ref identity is invalid"))
        })
        .collect::<Result<Vec<_>>>()?;
    let candidates = native_blobs
        .keys()
        .map(|oid| parse_oid(oid))
        .collect::<Result<_>>()?;
    let mut reader = VerifiedObjectReader::new(git_dir)?;
    let managed_blobs = crab_git::pointer_intent::managed_blobs(
        &roots,
        &candidates,
        crab_git::receive_plan::GraphLimits {
            max_ref_updates: refs.len(),
            max_graph_steps: maximum.saturating_mul(10),
            max_object_bytes: MAX_SCAN_BYTES,
            max_read_bytes: MAX_SCAN_BYTES as u64,
        },
        &mut |oid| reader.read(oid),
        &mut |_, _| Ok(false),
        || false,
    )
    .map_err(AuthServerError::PointerIntent)?;
    let regular_native = canonical
        .pointers
        .into_iter()
        .map(|pointer| ObjectId::Sha1(pointer.oid))
        .collect();
    let mut scan = ReachablePointerScan {
        crab_pointers: Vec::new(),
        lfs_pointers: canonical
            .lfs_pointers
            .into_iter()
            .filter(|pointer| pointer.pointer.size > 0)
            .map(|pointer| pointer.pointer)
            .collect(),
        native_blobs,
        managed_blobs,
        regular_native,
    };
    scan.select_literals(&BTreeMap::new())?;
    Ok(scan)
}

struct VerifiedObjectReader {
    child: std::process::Child,
    input: std::process::ChildStdin,
    output: BufReader<std::process::ChildStdout>,
}

impl VerifiedObjectReader {
    fn new(git_dir: &Path) -> Result<Self> {
        let mut child = crab_git::raw_object_command(git_dir)
            .args(["cat-file", "--batch"])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env_remove("GIT_OBJECT_DIRECTORY")
            .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let streams = child.stdin.take().zip(child.stdout.take());
        let Some((input, output)) = streams else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AuthServerError::invalid("Git intent reader has no pipes"));
        };
        Ok(Self {
            child,
            input,
            output: BufReader::new(output),
        })
    }

    fn read(
        &mut self,
        oid: &ObjectId,
    ) -> std::result::Result<Option<BaseObject>, Box<dyn std::error::Error + Send + Sync>> {
        writeln!(self.input, "{oid}")?;
        self.input.flush()?;
        let invalid = || std::io::Error::other("Git intent object response is invalid");
        let mut header = Vec::new();
        (&mut self.output)
            .take(256)
            .read_until(b'\n', &mut header)?;
        let header = header.strip_suffix(b"\n").ok_or_else(invalid)?;
        let fields = header.split(|byte| *byte == b' ').collect::<Vec<_>>();
        if fields.len() != 3 || fields[0] != oid.to_string().as_bytes() {
            return Err(invalid().into());
        }
        let kind = match fields[1] {
            b"blob" => Kind::Blob,
            b"tree" => Kind::Tree,
            b"commit" => Kind::Commit,
            b"tag" => Kind::Tag,
            _ => return Err(invalid().into()),
        };
        let size = std::str::from_utf8(fields[2])?.parse::<usize>()?;
        if size > MAX_SCAN_BYTES {
            return Err(std::io::Error::other("Git intent object exceeds byte limit").into());
        }
        let mut bytes = vec![0; size];
        self.output.read_exact(&mut bytes)?;
        let mut lf = [0];
        self.output.read_exact(&mut lf)?;
        if lf != [b'\n'] {
            return Err(invalid().into());
        }
        let actual = gix_object::compute_hash(gix_hash::Kind::Sha1, kind, &bytes)?;
        if actual != *oid {
            return Err(
                std::io::Error::other("Git intent object identity differs from its bytes").into(),
            );
        }
        Ok(Some(BaseObject { kind, data: bytes }))
    }
}

impl Drop for VerifiedObjectReader {
    fn drop(&mut self) {
        // This helper owns the only request stream. No cat-file process or ODB
        // reader may outlive the temporary workspace, including failed scans.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
