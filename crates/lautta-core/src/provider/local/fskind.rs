// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::entry::{cap, Capabilities};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FsKind {
    Vfat,
    Exfat,
    Ntfs,
    Ext,
    Btrfs,
    Xfs,
    F2fs,
    Tmpfs,
    Overlay,
    Other(u64),
}

impl FsKind {
    #[must_use]
    pub fn from_magic(magic: u64) -> Self {
        match magic {
            0x4d44 => Self::Vfat,
            0x2011_BAB0 => Self::Exfat,
            0x5346_544e | 0x7366_746e => Self::Ntfs,
            0xEF53 => Self::Ext,
            0x9123_683E => Self::Btrfs,
            0x5846_5342 => Self::Xfs,
            0xF2F5_2010 => Self::F2fs,
            0x0102_1994 => Self::Tmpfs,
            0x794c_7630 => Self::Overlay,
            other => Self::Other(other),
        }
    }

    #[must_use]
    pub fn is_fat_like(self) -> bool {
        matches!(self, Self::Vfat | Self::Exfat)
    }

    #[must_use]
    pub fn case_insensitive(self) -> bool {
        self.is_fat_like()
    }

    #[must_use]
    pub fn capabilities(self) -> Capabilities {
        let mut flags = vec![
            cap::WRITE,
            cap::RANDOM_READ,
            cap::CHECKSUMS,
            cap::SPACE_INFO,
            cap::SET_MTIME,
            cap::SERVER_COPY,
            cap::ATOMIC_RENAME_NOREPLACE,
            cap::RESUME_UPLOAD,
        ];
        if self.is_fat_like() {
            flags.extend([cap::CASE_INSENSITIVE, cap::RESTRICTED_NAMES]);
        } else {
            flags.extend([cap::SYMLINKS, cap::HARDLINKS, cap::PERMISSIONS]);
        }
        let mut caps = Capabilities::with(&flags);
        caps.checksum_algorithms = vec!["sha256".into(), "sha1".into(), "md5".into()];
        caps.max_name_bytes = Some(255);
        caps.max_file_bytes = (self == Self::Vfat).then_some(u64::from(u32::MAX));
        caps
    }
}

#[must_use]
pub fn fs_kind(path: &Path) -> FsKind {
    match crate::sys::fs_magic(path) {
        Ok(m) => FsKind::from_magic(m),
        Err(_) => FsKind::Other(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_numbers_map_to_kinds() {
        assert_eq!(FsKind::from_magic(0x4d44), FsKind::Vfat);
        assert_eq!(FsKind::from_magic(0x2011_BAB0), FsKind::Exfat);
        assert_eq!(FsKind::from_magic(0xEF53), FsKind::Ext);
        assert_eq!(FsKind::from_magic(0x0102_1994), FsKind::Tmpfs);
        assert_eq!(FsKind::from_magic(0x1234), FsKind::Other(0x1234));
    }

    #[test]
    fn fat_has_no_posix_features_but_case_rules() {
        for k in [FsKind::Vfat, FsKind::Exfat] {
            let c = k.capabilities();
            assert!(!c.has(cap::SYMLINKS) && !c.has(cap::HARDLINKS) && !c.has(cap::PERMISSIONS));
            assert!(c.has(cap::CASE_INSENSITIVE) && c.has(cap::RESTRICTED_NAMES));
            assert!(c.has(cap::WRITE) && c.has(cap::SET_MTIME) && c.has(cap::SERVER_COPY));
            assert!(k.case_insensitive());
        }
    }

    #[test]
    fn only_fat32_ends_files_just_below_four_gigabytes() {
        assert_eq!(FsKind::Vfat.capabilities().max_file_bytes, Some((4 << 30) - 1));
        for k in [FsKind::Exfat, FsKind::Ext, FsKind::Ntfs, FsKind::Other(7)] {
            assert_eq!(k.capabilities().max_file_bytes, None, "{k:?}");
        }
    }

    #[test]
    fn posix_filesystems_are_full_featured() {
        for k in [FsKind::Ext, FsKind::Btrfs, FsKind::F2fs, FsKind::Other(7)] {
            let c = k.capabilities();
            assert!(c.has(cap::SYMLINKS) && c.has(cap::HARDLINKS) && c.has(cap::PERMISSIONS));
            assert!(!c.has(cap::CASE_INSENSITIVE) && !c.has(cap::RESTRICTED_NAMES));
            for f in [cap::RANDOM_READ, cap::CHECKSUMS, cap::SPACE_INFO, cap::WRITE] {
                assert!(c.has(f), "{f}");
            }
            assert_eq!(c.checksum_algorithms, ["sha256", "sha1", "md5"]);
            assert!(!k.case_insensitive());
        }
    }

    #[test]
    fn fs_kind_of_real_dir_is_a_posix_kind() {
        let d = tempfile::tempdir().unwrap();
        assert!(!fs_kind(d.path()).is_fat_like());
        assert_eq!(fs_kind(&d.path().join("missing")), FsKind::Other(0));
    }
}
