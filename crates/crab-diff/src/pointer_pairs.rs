//! Pointer-map pairing for diff planning.

use std::collections::BTreeMap;

use crab_types::pointer::Pointer;

use crate::types::FileStatus;

/// Pair files from two ref maps by path.
///
/// Unchanged files with identical file hashes are skipped. Returned entries
/// are sorted by path.
pub fn pair_files(
    old_map: &BTreeMap<String, Pointer>,
    new_map: &BTreeMap<String, Pointer>,
) -> Vec<(String, FileStatus, Option<Pointer>, Option<Pointer>)> {
    let mut result = Vec::new();
    let mut old_iter = old_map.iter().peekable();
    let mut new_iter = new_map.iter().peekable();

    loop {
        match (old_iter.peek(), new_iter.peek()) {
            (Some((old_path, _)), Some((new_path, _))) => match old_path.cmp(new_path) {
                std::cmp::Ordering::Less => {
                    let Some((path, ptr)) = old_iter.next() else {
                        break;
                    };
                    result.push((path.clone(), FileStatus::Deleted, Some(ptr.clone()), None));
                }
                std::cmp::Ordering::Greater => {
                    let Some((path, ptr)) = new_iter.next() else {
                        break;
                    };
                    result.push((path.clone(), FileStatus::Added, None, Some(ptr.clone())));
                }
                std::cmp::Ordering::Equal => {
                    let (Some((path, old_ptr)), Some((_path, new_ptr))) =
                        (old_iter.next(), new_iter.next())
                    else {
                        break;
                    };

                    if old_ptr.file_hash != new_ptr.file_hash {
                        result.push((
                            path.clone(),
                            FileStatus::Modified,
                            Some(old_ptr.clone()),
                            Some(new_ptr.clone()),
                        ));
                    }
                }
            },
            (Some(_), None) => {
                let Some((path, ptr)) = old_iter.next() else {
                    break;
                };
                result.push((path.clone(), FileStatus::Deleted, Some(ptr.clone()), None));
            }
            (None, Some(_)) => {
                let Some((path, ptr)) = new_iter.next() else {
                    break;
                };
                result.push((path.clone(), FileStatus::Added, None, Some(ptr.clone())));
            }
            (None, None) => break,
        }
    }

    result
}

#[cfg(test)]
#[path = "pointer_pairs_tests.rs"]
mod tests;
