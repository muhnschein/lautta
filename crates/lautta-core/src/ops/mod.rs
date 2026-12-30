// SPDX-License-Identifier: LGPL-2.1-or-later

pub mod conflict;
pub mod names;
pub mod plan;

use crate::entry::Kind;
use crate::uri::Uri;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OperationKind {
    Copy,
    Move,
    Delete,
    Compress,
    Extract,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConflictChoice {
    Replace,
    Skip,
    KeepBoth,
    Merge,
    ReplaceIfNewer,
    Resume,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct Conflict {
    pub dst_is_dir: bool,
    pub src_is_dir: bool,
    pub src_size: Option<u64>,
    pub dst_size: Option<u64>,
    pub src_mtime_ms: Option<i64>,
    pub dst_mtime_ms: Option<i64>,
    pub resumable: bool,
    pub choices: Vec<ConflictChoice>,
    #[serde(default)]
    pub add_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanItem {
    #[serde(with = "uri_serde")]
    pub src: Uri,
    #[serde(with = "uri_serde")]
    pub dst: Uri,
    #[serde(with = "kind_serde")]
    pub kind: Kind,
    pub size: Option<u64>,
    pub mtime_ms: Option<i64>,
    pub mode: Option<u32>,
    pub link_target: Option<Vec<u8>>,
    pub conflict: Option<Conflict>,
    pub proposed_name: Option<Vec<u8>>,
    pub resolution: Option<ConflictChoice>,
    #[serde(default)]
    pub keep_source: bool,
    #[serde(default)]
    pub failure: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanTotals {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
    pub conflicts: u64,
    pub renamed: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub kind: OperationKind,
    #[serde(with = "uri_serde")]
    pub destination: Uri,
    pub items: Vec<PlanItem>,
    pub totals: PlanTotals,
    pub needs_summary: bool,
    #[serde(skip)]
    pub hold: PlanHold,
}

#[derive(Clone, Default)]
pub struct PlanHold {
    pub archive: crate::app_archives::ArchiveHold,
    pub reading: Option<std::sync::Arc<crate::transfer::Reading>>,
}

impl std::fmt::Debug for PlanHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.archive.fmt(f)
    }
}

impl PartialEq for PlanHold {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for PlanHold {}

pub mod uri_serde {
    use crate::uri::Uri;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(u: &Uri, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&u.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Uri, D::Error> {
        let s = String::deserialize(d)?;
        Uri::parse(&s).map_err(serde::de::Error::custom)
    }
}

pub mod uris_serde {
    use crate::uri::Uri;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(uris: &[Uri], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(uris.iter().map(Uri::to_string))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Uri>, D::Error> {
        Vec::<String>::deserialize(d)?
            .iter()
            .map(|s| Uri::parse(s).map_err(serde::de::Error::custom))
            .collect()
    }
}

pub mod kind_serde {
    use crate::entry::Kind;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(k: &Kind, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u8(k.to_wire())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Kind, D::Error> {
        Ok(Kind::from_wire(u8::deserialize(d)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vpath::VPath;

    #[test]
    fn a_plan_item_keeps_its_kind_through_json() {
        for kind in [Kind::File, Kind::Dir, Kind::Symlink, Kind::Special] {
            let item = PlanItem {
                src: Uri::new("a", VPath::parse(b"x").unwrap()),
                dst: Uri::new("b", VPath::parse(b"y").unwrap()),
                kind,
                size: Some(3),
                mtime_ms: None,
                mode: None,
                link_target: None,
                conflict: None,
                proposed_name: None,
                resolution: None,
                keep_source: false,
                failure: None,
            };
            let back: PlanItem = serde_json::from_str(&serde_json::to_string(&item).unwrap()).unwrap();
            assert_eq!(back, item);
        }
    }
}
