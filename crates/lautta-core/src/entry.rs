// SPDX-License-Identifier: LGPL-2.1-or-later

use std::collections::BTreeSet;
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Kind {
    #[default]
    Unknown,
    File,
    Dir,
    Symlink,
    Special,
}

impl Kind {
    #[must_use]
    pub fn from_wire(v: u8) -> Self {
        match v {
            1 => Self::File,
            2 => Self::Dir,
            3 => Self::Symlink,
            4 => Self::Special,
            _ => Self::Unknown,
        }
    }

    #[must_use]
    pub fn to_wire(self) -> u8 {
        match self {
            Self::Unknown => 0,
            Self::File => 1,
            Self::Dir => 2,
            Self::Symlink => 3,
            Self::Special => 4,
        }
    }
}

bitflags::bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct EntryFlags: u16 {
        const HIDDEN = 0x1;
        const READONLY = 0x2;
        const SYSTEM = 0x4;
        const NAME_NOT_UTF8 = 0x8;
        const TARGET_UNKNOWN = 0x10;
        const NOT_ACCESSIBLE = 0x100;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Entry {
    pub name: Vec<u8>,
    pub kind: Kind,
    pub target_kind: Kind,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub mode: Option<u32>,
    pub owner: Option<String>,
    pub group: Option<String>,
    pub flags: EntryFlags,
    pub etag: Option<Vec<u8>>,
    pub content_type: Option<String>,
}

impl Entry {
    #[must_use]
    pub fn is_special(&self) -> bool {
        self.kind == Kind::Special || (self.kind == Kind::Symlink && self.target_kind == Kind::Special)
    }

    #[must_use]
    pub fn new(name: &[u8], kind: Kind) -> Self {
        let mut flags = EntryFlags::empty();
        if std::str::from_utf8(name).is_err() {
            flags |= EntryFlags::NAME_NOT_UTF8;
        }
        if name.first() == Some(&b'.') {
            flags |= EntryFlags::HIDDEN;
        }
        Self {
            name: name.to_vec(),
            kind,
            target_kind: kind,
            flags,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn is_dir(&self) -> bool {
        self.kind == Kind::Dir || (self.kind == Kind::Symlink && self.target_kind == Kind::Dir)
    }

    #[must_use]
    pub fn is_symlink(&self) -> bool {
        self.kind == Kind::Symlink
    }

    #[must_use]
    pub fn is_hidden(&self) -> bool {
        self.flags.contains(EntryFlags::HIDDEN) || self.name.first() == Some(&b'.')
    }

    #[must_use]
    pub fn display_name(&self) -> String {
        String::from_utf8_lossy(&self.name).into_owned()
    }

    #[must_use]
    pub fn name_is_lossy(&self) -> bool {
        self.flags.contains(EntryFlags::NAME_NOT_UTF8) || std::str::from_utf8(&self.name).is_err()
    }

    pub fn modified_ms(&self) -> Option<i64> {
        self.modified.map(system_time_to_ms)
    }
}

#[must_use]
pub fn system_time_to_ms(t: SystemTime) -> i64 {
    match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(e) => i64::try_from(e.duration().as_millis())
            .unwrap_or(i64::MAX)
            .saturating_neg(),
    }
}

#[must_use]
pub fn ms_to_system_time(ms: i64) -> SystemTime {
    let gap = std::time::Duration::from_millis(ms.unsigned_abs());
    let time = if ms >= 0 {
        SystemTime::UNIX_EPOCH.checked_add(gap)
    } else {
        SystemTime::UNIX_EPOCH.checked_sub(gap)
    };
    time.unwrap_or(SystemTime::UNIX_EPOCH)
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Capabilities {
    pub raw: BTreeSet<String>,
    pub checksum_algorithms: Vec<String>,
    pub max_name_bytes: Option<u64>,
    pub max_file_bytes: Option<u64>,
}

pub mod cap {
    pub const WRITE: &str = "Write";
    pub const SYMLINKS: &str = "Symlinks";
    pub const HARDLINKS: &str = "Hardlinks";
    pub const PERMISSIONS: &str = "Permissions";
    pub const SET_MTIME: &str = "SetMtime";
    pub const SERVER_COPY: &str = "ServerCopy";
    pub const RESUME_UPLOAD: &str = "ResumeUpload";
    pub const ATOMIC_PUT: &str = "AtomicPut";
    pub const CASE_INSENSITIVE: &str = "CaseInsensitive";
    pub const RANDOM_READ: &str = "RandomRead";
    pub const CHECKSUMS: &str = "Checksums";
    pub const SPACE_INFO: &str = "SpaceInfo";
    pub const ATOMIC_RENAME_NOREPLACE: &str = "RenameNoReplace";
    pub const TRASH: &str = "Trash";
    pub const READ_ONLY: &str = "ReadOnly";
    pub const RESTRICTED_NAMES: &str = "RestrictedNames";
    pub const NO_CHANGE: &str = "NoChange";
    pub const NO_READ: &str = "NoRead";
    pub const DEEP_ETAGS: &str = "DeepETags";
    pub const SEARCH: &str = "Search";
    pub const RECURSIVE_DELETE: &str = "RecursiveDelete";
}

impl Capabilities {
    #[must_use]
    pub fn with(flags: &[&str]) -> Self {
        Self {
            raw: flags.iter().map(|s| (*s).to_owned()).collect(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn has(&self, flag: &str) -> bool {
        self.raw.contains(flag)
    }

    #[must_use]
    pub fn writable(&self) -> bool {
        self.has(cap::WRITE) && !self.has(cap::READ_ONLY)
    }

    #[must_use]
    pub fn changeable(&self) -> bool {
        self.writable() && !self.has(cap::NO_CHANGE)
    }

    #[must_use]
    pub fn readable(&self) -> bool {
        !self.has(cap::NO_READ)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_kinds_round_trip() {
        for k in [Kind::Unknown, Kind::File, Kind::Dir, Kind::Symlink, Kind::Special] {
            assert_eq!(Kind::from_wire(k.to_wire()), k);
        }
        assert_eq!(Kind::from_wire(99), Kind::Unknown);
    }

    #[test]
    fn new_entry_flags() {
        let e = Entry::new(b".hidden", Kind::File);
        assert!(e.is_hidden());
        let e = Entry::new(b"bad\xff", Kind::File);
        assert!(e.name_is_lossy());
        assert!(!e.is_hidden());
    }

    #[test]
    fn a_name_is_lossy_by_its_flag_or_by_its_bytes_alone() {
        let mut flagged = Entry::new(b"converted", Kind::File);
        assert!(!flagged.name_is_lossy());
        flagged.flags |= EntryFlags::NAME_NOT_UTF8;
        assert!(flagged.name_is_lossy());
        let unflagged = Entry {
            name: b"bad\xff".to_vec(),
            ..Entry::default()
        };
        assert!(unflagged.name_is_lossy());
    }

    #[test]
    fn only_links_are_links() {
        assert!(!Entry::new(b"f", Kind::File).is_symlink());
        assert!(!Entry::new(b"d", Kind::Dir).is_symlink());
    }

    #[test]
    fn symlink_to_dir_is_dir() {
        let mut e = Entry::new(b"l", Kind::Symlink);
        assert!(!e.is_dir());
        e.target_kind = Kind::Dir;
        assert!(e.is_dir());
        assert!(e.is_symlink());
    }

    #[test]
    fn time_conversion() {
        let t = ms_to_system_time(1_700_000_000_123);
        assert_eq!(system_time_to_ms(t), 1_700_000_000_123);
        let t = ms_to_system_time(-5000);
        assert_eq!(system_time_to_ms(t), -5000);
    }

    #[test]
    fn capabilities() {
        let c = Capabilities::with(&[cap::WRITE, cap::SYMLINKS]);
        assert!(c.writable());
        assert!(c.has(cap::SYMLINKS));
        assert!(!c.has(cap::PERMISSIONS));
        assert!(c.changeable() && c.readable());
        let c = Capabilities::with(&[cap::WRITE, cap::READ_ONLY]);
        assert!(!c.writable());
        assert!(!c.changeable() && c.readable());
        let c = Capabilities::with(&[cap::WRITE, cap::NO_CHANGE]);
        assert!(c.writable() && !c.changeable() && c.readable());
        let c = Capabilities::with(&[cap::WRITE, cap::NO_CHANGE, cap::NO_READ]);
        assert!(c.writable() && !c.changeable() && !c.readable());
    }
}
