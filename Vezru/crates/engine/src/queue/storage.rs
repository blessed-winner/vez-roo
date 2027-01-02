use super::{File, Path, PathBuf, QueueError, Result, fs, identity, open_directory, platform};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

const HEADROOM: u64 = 4 * 1024 * 1024;
const FAT32_MAX: u64 = u32::MAX as u64;

#[derive(Clone, Default)]
pub(super) struct Reservations(Arc<Mutex<HashMap<u64, (String, u64)>>>);

pub(super) struct Reservation {
    all: Reservations,
    id: u64,
}

impl Reservations {
    pub(super) fn reserve(
        &self,
        id: u64,
        volume: &str,
        path: &Path,
        bytes: u64,
    ) -> Result<Reservation> {
        let mut reservations = self.0.lock().map_err(|_| QueueError::Stopped)?;
        // A reservation is a lease owned by one active transfer. Replacing a
        // live lease with the same job id would make its remaining capacity
        // disappear from aggregate accounting while the first writer is
        // still active.
        if reservations.contains_key(&id) {
            return Err(QueueError::Stopped);
        }
        let pending = reservations
            .values()
            .filter(|(other, _)| other == volume)
            .fold(bytes, |sum, (_, bytes)| sum.saturating_add(*bytes));
        check_free(path, pending)?;
        reservations.insert(id, (volume.to_owned(), bytes));
        Ok(Reservation {
            all: self.clone(),
            id,
        })
    }
}

impl Reservation {
    pub(super) fn written(&self, bytes: u64) -> Result<()> {
        let mut reservations = self.all.0.lock().map_err(|_| QueueError::Stopped)?;
        let (_, pending) = reservations.get_mut(&self.id).ok_or(QueueError::Stopped)?;
        *pending = pending.saturating_sub(bytes);
        Ok(())
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Ok(mut reservations) = self.all.0.lock() {
            reservations.remove(&self.id);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FileSystem {
    Ntfs,
    ExFat,
    Fat32,
}

impl FileSystem {
    pub(super) fn inspect(handle: &File) -> Result<Self> {
        match platform::filesystem(handle)?.as_str() {
            "NTFS" => Ok(Self::Ntfs),
            "exFAT" | "EXFAT" => Ok(Self::ExFat),
            "FAT32" => Ok(Self::Fat32),
            _ => Err(QueueError::UnsupportedVolume),
        }
    }

    pub(super) fn check_size(self, size: u64) -> Result<()> {
        if self == Self::Fat32 && size > FAT32_MAX {
            return Err(QueueError::FileSizeLimit);
        }
        Ok(())
    }
}

pub(super) struct Storage {
    state: PathBuf,
    external: Option<PathBuf>,
    namespace: String,
}

impl Storage {
    pub(super) fn new(state: PathBuf, external: Option<PathBuf>, namespace: String) -> Self {
        Self {
            state,
            external,
            namespace,
        }
    }

    pub(super) fn state(&self) -> &Path {
        &self.state
    }

    pub(super) fn prepare<'a>(
        &self,
        root: &Path,
        root_handle: &File,
        destinations: impl Iterator<Item = &'a Path>,
    ) -> Result<PathBuf> {
        if !platform::local_drive(root) {
            return Err(QueueError::UnsupportedVolume);
        }
        let filesystem = FileSystem::inspect(root_handle)?;
        if contains(root, &self.state) {
            return Err(QueueError::StorageOverlap);
        }
        let volume = identity(root_handle)?;
        let state = open_directory(&self.state)?;
        let state_volume = identity(&state)?;
        let (parent, name) = if volume[..8] == state_volume[..8] && same_drive(root, &self.state) {
            (self.state.as_path(), "staging".to_owned())
        } else {
            let parent = self
                .external
                .as_deref()
                .ok_or(QueueError::StagingRequired)?;
            (parent, format!(".vezru-staging-{}", self.namespace))
        };
        let staging = parent.join(name);
        if contains(root, &staging)
            || contains(&staging, root)
            || !same_drive(root, parent)
            || destinations.into_iter().any(|destination| {
                contains(destination, &staging) || contains(&staging, destination)
            })
        {
            return Err(QueueError::StorageOverlap);
        }
        let _parent = crate::anchor_existing(parent)?;
        let parent_handle = _parent.last().ok_or(QueueError::Destination)?;
        if identity(parent_handle)?[..8] != volume[..8]
            || FileSystem::inspect(parent_handle)? != filesystem
        {
            return Err(QueueError::StagingRequired);
        }
        platform::private_directory(&staging, filesystem == FileSystem::Ntfs)?;
        let _stage = open_directory(&staging)?;
        check_free(&self.state, 0)?;
        check_free(&staging, 0)?;
        Ok(staging)
    }
}

pub(super) fn check_free(path: &Path, remaining: u64) -> Result<()> {
    if platform::free_space(path)? < remaining.saturating_add(HEADROOM) {
        return Err(QueueError::StorageFull);
    }
    Ok(())
}

pub(super) fn contains(parent: &Path, child: &Path) -> bool {
    fn normalized(path: &Path) -> String {
        let text = path.as_os_str().to_string_lossy().replace('/', "\\");
        text.strip_prefix("\\\\?\\")
            .unwrap_or(&text)
            .trim_end_matches('\\')
            .to_uppercase()
    }
    let parent = normalized(parent);
    let child = normalized(child);
    child == parent
        || child
            .strip_prefix(&parent)
            .is_some_and(|tail| tail.starts_with('\\'))
}

pub(super) fn overlaps_identity(parent: &Path, child: &Path) -> Result<bool> {
    if !parent.try_exists()? {
        return Ok(false);
    }
    let parent_id = identity(&open_directory(parent)?)?;
    for ancestor in child.ancestors() {
        if ancestor.try_exists()? && identity(&open_directory(ancestor)?)? == parent_id {
            return Ok(true);
        }
    }
    Ok(false)
}

fn same_drive(left: &Path, right: &Path) -> bool {
    use std::path::{Component, Prefix};
    let drive = |path: &Path| match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                Some(letter.to_ascii_uppercase())
            }
            _ => None,
        },
        _ => None,
    };
    drive(left).is_some_and(|letter| Some(letter) == drive(right))
}

pub(super) fn create_job(parent: &Path, filesystem: FileSystem) -> Result<(String, String)> {
    let name = format!(".vezru-queue-{}", platform::random_token()?);
    let path = parent.join(&name);
    platform::create_private_directory(&path, filesystem == FileSystem::Ntfs)?;
    let id = identity(&open_directory(&path)?)?;
    Ok((name, id))
}

pub(super) fn inventory(parent: &Path) -> Result<Vec<PathBuf>> {
    let _root = crate::anchor_existing(parent)?;
    fs::read_dir(parent)?
        .filter_map(|entry| match entry {
            Ok(entry)
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".vezru-queue-") =>
            {
                let path = entry.path();
                open_directory(&path).is_ok().then_some(Ok(path))
            }
            Ok(_) => None,
            Err(error) => Some(Err(error.into())),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn fat32_limit_includes_the_largest_legal_file() {
        assert!(FileSystem::Fat32.check_size(FAT32_MAX - 1).is_ok());
        assert!(FileSystem::Fat32.check_size(FAT32_MAX).is_ok());
        assert!(matches!(
            FileSystem::Fat32.check_size(FAT32_MAX + 1),
            Err(QueueError::FileSizeLimit)
        ));
        assert!(FileSystem::ExFat.check_size(FAT32_MAX + 1).is_ok());
    }

    #[test]
    fn duplicate_live_reservation_id_cannot_replace_capacity() {
        let root = std::env::temp_dir();
        let reservations = Reservations::default();
        let first = reservations.reserve(41, "volume-a", &root, 128).unwrap();
        assert!(matches!(
            reservations.reserve(41, "volume-a", &root, 1),
            Err(QueueError::Stopped)
        ));
        // The rejected duplicate did not mutate the original lease.
        first.written(128).unwrap();
        drop(first);
        assert!(
            reservations
                .reserve(41, "volume-a", &PathBuf::from(&root), 1)
                .is_ok()
        );
    }
}
