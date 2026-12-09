//! Bounded immutable snapshots for accepted-output pagination.

use anyhow::{Context, Result, bail, ensure};
use gewu_graph::validation::{ArtifactReceipt, open_confined};
use gewu_tools::workflow::script::sha256;
use std::{
    collections::VecDeque,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

const MAX_BYTES: usize = 128 * 1024 * 1024;
const MAX_ENTRIES: usize = 128;

#[derive(Debug, PartialEq, Eq)]
struct Identity {
    len: u64,
    #[cfg(unix)]
    stat: (u64, u64, i64, i64, i64, i64),
}

fn identity(file: &File) -> std::io::Result<Identity> {
    let metadata = file.metadata()?;
    Ok(Identity {
        len: metadata.len(),
        #[cfg(unix)]
        stat: {
            use std::os::unix::fs::MetadataExt;
            (
                metadata.dev(),
                metadata.ino(),
                metadata.mtime(),
                metadata.mtime_nsec(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            )
        },
    })
}

struct Snapshot {
    // The private root includes run, activation, attempt number and token.
    root: PathBuf,
    port: String,
    receipt: ArtifactReceipt,
    identity: Identity,
    bytes: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Snapshots {
    entries: VecDeque<Snapshot>,
    bytes: usize,
    #[cfg(test)]
    fills: u64,
    #[cfg(test)]
    filled_bytes: u64,
    #[cfg(test)]
    peak_bytes: usize,
}

impl Snapshots {
    fn remove(&mut self, index: usize) {
        self.bytes -= self.entries.remove(index).unwrap().bytes.len();
    }

    /// Caller holds the host cache mutex on a blocking worker through fill/slice.
    pub(super) fn read(
        &mut self,
        root: &Path,
        port: &str,
        receipt: &ArtifactReceipt,
        cursor: u64,
        limit: u32,
    ) -> Result<Vec<u8>> {
        ensure!(
            (1..=262144).contains(&limit),
            "Output chunk limit must be 1..262144 bytes"
        );
        ensure!(
            receipt.bytes <= MAX_BYTES as u64,
            "Artifact exceeds snapshot byte limit"
        );
        ensure!(cursor <= receipt.bytes, "Cursor exceeds output size");
        let index = self.entries.iter().position(|entry| {
            entry.root == root && entry.port == port && entry.receipt == *receipt
        });
        let opened = open_confined(root, &receipt.path)
            .and_then(|file| identity(&file).map(|id| (file, id)));
        let (mut file, before) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                if let Some(index) = index {
                    self.remove(index);
                }
                return Err(error).context("Accepted artifact unavailable");
            }
        };
        let end = (cursor + limit as u64).min(receipt.bytes) as usize;
        if let Some(index) = index {
            if self.entries[index].identity != before || !cfg!(unix) {
                self.remove(index);
                bail!("Accepted artifact changed; snapshot invalidated");
            }
            // Metadata only invalidates; replies always come from verified private bytes.
            let window = self.entries[index].bytes[cursor as usize..end].to_vec();
            if identity(&file).ok().as_ref() != Some(&before) {
                self.remove(index);
                bail!("Accepted artifact changed while reading");
            }
            return Ok(window);
        }
        ensure!(
            before.len == receipt.bytes,
            "Accepted artifact size mismatch"
        );
        let size = receipt.bytes as usize;
        while self.entries.len() >= MAX_ENTRIES || self.bytes + size > MAX_BYTES {
            self.remove(0);
        }
        #[cfg(test)]
        {
            self.peak_bytes = self.peak_bytes.max(self.bytes + size);
        }
        let mut bytes = vec![0; size];
        file.read_exact(&mut bytes)?;
        ensure!(
            file.read(&mut [0; 1])? == 0,
            "Accepted artifact grew while reading"
        );
        ensure!(
            sha256(&bytes) == receipt.sha256,
            "Accepted artifact digest mismatch"
        );
        ensure!(
            identity(&file)? == before,
            "Accepted artifact changed while verifying"
        );
        #[cfg(test)]
        {
            self.fills += 1;
            self.filled_bytes += receipt.bytes;
        }
        let window = bytes[cursor as usize..end].to_vec();
        self.bytes += size;
        self.entries.push_back(Snapshot {
            root: root.into(),
            port: port.into(),
            receipt: receipt.clone(),
            identity: before,
            bytes,
        });
        Ok(window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gewu_graph::validation::ArtifactReceipt;
    use gewu_tools::workflow::script::sha256;
    use std::{
        fs,
        sync::{Arc, Barrier, Mutex},
    };

    fn receipt(path: &str, bytes: &[u8]) -> ArtifactReceipt {
        ArtifactReceipt {
            path: path.into(),
            bytes: bytes.len() as u64,
            sha256: sha256(bytes),
        }
    }

    fn large_file(root: &std::path::Path) -> ArtifactReceipt {
        fs::File::create(root.join("large"))
            .unwrap()
            .set_len(128 * 1024 * 1024)
            .unwrap();
        ArtifactReceipt {
            path: "large".into(),
            bytes: 128 * 1024 * 1024,
            sha256: "254bcc3fc4f27172636df4bf32de9f107f620d559b20d760197e452b97453917".into(),
        }
    }

    #[test]
    fn a_complete_128_mib_download_reads_and_hashes_the_file_once_per_cache() {
        use sha2::{Digest, Sha256};
        let root = tempfile::tempdir().unwrap();
        let receipt = large_file(root.path());
        for page in [65536, 262144] {
            let mut cache = Snapshots::default();
            let mut digest = Sha256::new();
            for cursor in (0..receipt.bytes).step_by(page as usize) {
                let bytes = cache
                    .read(root.path(), "file", &receipt, cursor, page)
                    .unwrap();
                assert_eq!(bytes.len(), page as usize);
                digest.update(bytes);
            }
            assert_eq!(format!("{:x}", digest.finalize()), receipt.sha256);
            assert_eq!(cache.fills, 1);
            assert_eq!(cache.filled_bytes, receipt.bytes);
            assert_eq!(cache.bytes, 128 * 1024 * 1024);
            assert_eq!(cache.peak_bytes, cache.bytes);
            assert_eq!(cache.entries.len(), 1);
            assert!(
                cache
                    .read(root.path(), "file", &receipt, receipt.bytes, page)
                    .unwrap()
                    .is_empty()
            );
            assert!(
                cache
                    .read(root.path(), "file", &receipt, receipt.bytes + 1, page)
                    .is_err()
            );
        }
    }

    #[test]
    fn failed_fills_are_not_cached_and_ports_have_independent_receipt_keys() {
        let root = tempfile::tempdir().unwrap();
        let receipt = receipt("file", b"good");
        let mut cache = Snapshots::default();
        for bytes in [b"bad!".as_slice(), b"too long", b"x"] {
            fs::write(root.path().join("file"), bytes).unwrap();
            assert!(cache.read(root.path(), "file", &receipt, 0, 100).is_err());
            assert_eq!(cache.bytes, 0);
            assert!(cache.entries.is_empty());
        }
        fs::write(root.path().join("file"), b"good").unwrap();
        assert_eq!(
            cache.read(root.path(), "first", &receipt, 2, 100).unwrap(),
            b"od"
        );
        let mut wrong = receipt.clone();
        wrong.sha256 = sha256(b"fake");
        assert!(cache.read(root.path(), "first", &wrong, 0, 100).is_err());
        assert_eq!(
            cache.read(root.path(), "other", &receipt, 0, 100).unwrap(),
            b"good"
        );
        let mut oversized = receipt.clone();
        oversized.bytes = 128 * 1024 * 1024 + 1;
        assert!(cache.read(root.path(), "file", &oversized, 0, 100).is_err());
        assert!(
            cache
                .read(root.path(), "file", &receipt, 0, 262145)
                .is_err()
        );
        fs::write(root.path().join("empty"), b"").unwrap();
        assert!(
            cache
                .read(root.path(), "empty", &self::receipt("empty", b""), 0, 1)
                .unwrap()
                .is_empty()
        );
    }

    #[cfg(unix)]
    #[test]
    fn changes_replacements_missing_files_and_symlinks_invalidate_snapshots() {
        for change in [
            "edit",
            "replace",
            "missing",
            "symlink",
            "parent_symlink",
            "directory",
        ] {
            let root = tempfile::tempdir().unwrap();
            fs::create_dir(root.path().join("dir")).unwrap();
            let path = root.path().join("dir/file");
            fs::write(&path, b"good").unwrap();
            let receipt = receipt("dir/file", b"good");
            let mut cache = Snapshots::default();
            cache.read(root.path(), "file", &receipt, 0, 100).unwrap();
            match change {
                "edit" => {
                    fs::write(&path, b"evil").unwrap();
                    fs::File::open(&path)
                        .unwrap()
                        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
                        .unwrap();
                }
                "replace" => {
                    fs::write(root.path().join("new"), b"good").unwrap();
                    fs::rename(root.path().join("new"), &path).unwrap();
                }
                "missing" => fs::remove_file(&path).unwrap(),
                "symlink" => {
                    fs::remove_file(&path).unwrap();
                    std::os::unix::fs::symlink("../real", &path).unwrap();
                }
                "parent_symlink" => {
                    fs::rename(root.path().join("dir"), root.path().join("real")).unwrap();
                    std::os::unix::fs::symlink("real", root.path().join("dir")).unwrap();
                }
                "directory" => {
                    fs::remove_file(&path).unwrap();
                    fs::create_dir(&path).unwrap();
                }
                _ => unreachable!(),
            }
            assert!(
                cache.read(root.path(), "file", &receipt, 0, 100).is_err(),
                "{change}"
            );
            assert!(cache.entries.is_empty(), "{change}");
            assert_eq!(cache.bytes, 0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn even_a_metadata_collision_cannot_return_new_unverified_disk_bytes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        fs::write(&path, b"good").unwrap();
        let receipt = receipt("file", b"good");
        let mut cache = Snapshots::default();
        cache.read(root.path(), "file", &receipt, 0, 100).unwrap();
        fs::write(&path, b"evil").unwrap();
        // Model a coarse-timestamp fingerprint collision without trusting new bytes.
        cache.entries[0].identity = identity(&fs::File::open(path).unwrap()).unwrap();
        assert_eq!(
            cache.read(root.path(), "file", &receipt, 0, 100).unwrap(),
            b"good"
        );
        assert_eq!(cache.fills, 1);
    }

    #[test]
    fn entry_count_and_simultaneous_full_size_fills_stay_within_the_hard_budget() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("small"), b"x").unwrap();
        let small = receipt("small", b"x");
        let mut cache = Snapshots::default();
        for port in 0..129 {
            cache
                .read(root.path(), &port.to_string(), &small, 0, 1)
                .unwrap();
        }
        assert_eq!(cache.entries.len(), 128);
        assert_eq!(cache.bytes, 128);
        assert_eq!(cache.fills, 129);
        cache.read(root.path(), "0", &small, 0, 1).unwrap();
        assert_eq!(cache.fills, 130, "An evicted entry must be re-verified");

        let receipt = large_file(root.path());
        let cache = Arc::new(Mutex::new(Snapshots::default()));
        let barrier = Barrier::new(2);
        std::thread::scope(|scope| {
            for port in ["first", "second"] {
                let (cache, receipt, barrier, root) = (&cache, &receipt, &barrier, root.path());
                scope.spawn(move || {
                    barrier.wait();
                    assert_eq!(
                        cache
                            .lock()
                            .unwrap()
                            .read(root, port, receipt, 0, 1)
                            .unwrap(),
                        [0]
                    );
                });
            }
        });
        let cache = cache.lock().unwrap();
        assert_eq!(cache.fills, 2);
        assert_eq!(cache.peak_bytes, 128 * 1024 * 1024);
        assert_eq!(cache.bytes, cache.peak_bytes);
        assert_eq!(cache.entries.len(), 1);
    }
}
