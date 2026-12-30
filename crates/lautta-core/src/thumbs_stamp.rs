// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::entry::{ms_to_system_time, system_time_to_ms, Entry, Kind};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub modified: Option<i64>,
    pub size: Option<u64>,
    pub etag: Option<Vec<u8>>,
}

impl Stamp {
    #[must_use]
    pub fn of(entry: &Entry) -> Self {
        Self {
            modified: entry.modified_ms(),
            size: entry.size,
            etag: entry.etag.clone(),
        }
    }

    pub fn of_file(path: &Path) -> Self {
        let Ok(meta) = std::fs::metadata(path) else {
            return Self::default();
        };
        Self {
            modified: meta.modified().ok().map(system_time_to_ms),
            size: Some(meta.len()),
            etag: None,
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.splitn(3, '.');
        let mut part = || Some(parts.next()?).map(|p| Some(p).filter(|p| !p.is_empty()));
        let (modified, size, etag) = (part()?, part()?, part()?);
        Some(Self {
            modified: modified.map(str::parse).transpose().ok()?,
            size: size.map(str::parse).transpose().ok()?,
            etag: etag.map(hex::decode).transpose().ok()?,
        })
    }

    pub fn entry(&self, name: &[u8]) -> Entry {
        Entry {
            modified: self.modified.map(ms_to_system_time),
            size: self.size,
            etag: self.etag.clone(),
            ..Entry::new(name, Kind::File)
        }
    }

    #[must_use]
    pub fn on(&self, address: String) -> String {
        if *self == Self::default() {
            address
        } else {
            format!("{address}#{self}")
        }
    }
}

impl fmt::Display for Stamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = |part: Option<String>| part.unwrap_or_default();
        write!(
            f,
            "{}.{}.{}",
            text(self.modified.map(|m| m.to_string())),
            text(self.size.map(|s| s.to_string())),
            text(self.etag.as_ref().map(hex::encode))
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(modified: Option<i64>, size: Option<u64>, etag: Option<&[u8]>) -> Stamp {
        Stamp {
            modified,
            size,
            etag: etag.map(<[u8]>::to_vec),
        }
    }

    #[test]
    fn a_stamp_reads_back_from_an_address() {
        for (s, text) in [
            (stamp(Some(-5), Some(10), Some(b"\"a.b\"")), "-5.10.22612e6222"),
            (stamp(Some(7), None, None), "7.."),
            (stamp(None, Some(3), None), ".3."),
        ] {
            assert_eq!(s.on("image://x/a".into()), format!("image://x/a#{text}"));
            assert_eq!(Stamp::parse(text), Some(s));
        }
        for bad in ["", "5", "5.6", "x.1.", "1.x.", "1.1.zz", "@5"] {
            assert_eq!(Stamp::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_file_nothing_is_known_of_keeps_its_plain_address() {
        let unknown = Stamp::of(&Entry::new(b"a.jpg", Kind::File));
        assert_eq!(unknown.on("image://x/a.jpg".into()), "image://x/a.jpg");
        assert_eq!(Stamp::of_file(Path::new("/nowhere/a.jpg")), Stamp::default());
    }

    #[test]
    fn an_entry_and_its_stamp_say_the_same() {
        let s = stamp(Some(1_500), Some(9), Some(b"e"));
        let entry = s.entry(b"a.jpg");
        assert_eq!((entry.name.as_slice(), entry.kind), (&b"a.jpg"[..], Kind::File));
        assert_eq!(Stamp::of(&entry), s);
    }

    #[test]
    fn a_files_stamp_has_its_date_and_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        std::fs::write(&path, b"abc").unwrap();
        let file = std::fs::File::open(&path).unwrap();
        file.set_modified(ms_to_system_time(5_000)).unwrap();
        assert_eq!(Stamp::of_file(&path), stamp(Some(5_000), Some(3), None));
    }
}
