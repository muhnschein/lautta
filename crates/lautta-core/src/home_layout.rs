// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::db::Db;
use crate::error::Result;
use crate::num::Num as _;
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet};

pub const DELETED_ITEM: &str = "deleted";
pub const NEARBY_ITEM: &str = "nearby";
pub const SECTION_ITEM: &str = "section";
pub const SWITCHED_SECTIONS: [&str; 3] = ["recents", "volumes", "servers"];

#[must_use]
pub fn layout_item(kind: &str, item_id: &str) -> Option<String> {
    match kind {
        "deleted" => Some(DELETED_ITEM.to_owned()),
        "nearby" => Some(NEARBY_ITEM.to_owned()),
        "folder" | "volume" | "account" => Some(item_id.to_owned()),
        _ => None,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Layout {
    hidden: BTreeSet<(String, String)>,
    positions: BTreeMap<(String, String), i64>,
}

impl Layout {
    #[must_use]
    pub fn is_hidden(&self, section: &str, item: &str) -> bool {
        self.hidden.contains(&(section.to_owned(), item.to_owned()))
    }

    #[must_use]
    pub fn section_shown(&self, section: &str) -> bool {
        !SWITCHED_SECTIONS.contains(&section) || !self.is_hidden(section, SECTION_ITEM)
    }

    #[must_use]
    pub fn position(&self, section: &str, item: &str) -> Option<i64> {
        self.positions
            .get(&(section.to_owned(), item.to_owned()))
            .copied()
    }

    pub fn arrange<T>(&self, rows: Vec<T>, key: impl Fn(&T) -> (String, Option<String>)) -> Vec<T> {
        let mut out: Vec<T> = Vec::with_capacity(rows.len());
        let mut group: Vec<(Slot, usize, T)> = Vec::new();
        let mut current: Option<String> = None;
        for row in rows {
            let (section, item) = key(&row);
            if current.as_deref() != Some(section.as_str()) {
                flush(&mut group, &mut out);
                current = Some(section.clone());
            }
            let slot = match item {
                None => Slot::Pinned,
                Some(i) => self.position(&section, &i).map_or(Slot::Unplaced, Slot::Placed),
            };
            let index = group.len();
            group.push((slot, index, row));
        }
        flush(&mut group, &mut out);
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Slot {
    Pinned,
    Placed(i64),
    Unplaced,
}

fn flush<T>(group: &mut Vec<(Slot, usize, T)>, out: &mut Vec<T>) {
    group.sort_by_key(|(slot, index, _)| (*slot, *index));
    out.extend(group.drain(..).map(|(_, _, row)| row));
}

#[derive(Clone)]
pub struct HomeLayout {
    db: Db,
}

crate::opaque_debug!(HomeLayout);

impl HomeLayout {
    #[must_use]
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    #[allow(clippy::significant_drop_tightening)]
    pub fn load(&self) -> Result<Layout> {
        let conn = self.db.lock();
        let mut stmt = conn.prepare("SELECT section, item, hidden, position FROM home_layout")?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut layout = Layout::default();
        for (section, item, hidden, position) in rows {
            let key = (section, item);
            if hidden != 0 {
                layout.hidden.insert(key.clone());
            }
            if let Some(p) = position {
                layout.positions.insert(key, p);
            }
        }
        Ok(layout)
    }

    #[allow(clippy::significant_drop_tightening)]
    pub fn set_hidden(&self, section: &str, item: &str, hidden: bool) -> Result<()> {
        let conn = self.db.lock();
        conn.execute(
            "INSERT INTO home_layout(section, item, hidden) VALUES (?1, ?2, ?3) \
             ON CONFLICT(section, item) DO UPDATE SET hidden = excluded.hidden",
            params![section, item, i64::from(hidden)],
        )?;
        tidy(&conn)
    }

    #[allow(clippy::significant_drop_tightening)]
    pub fn set_order(&self, section: &str, items: &[String]) -> Result<()> {
        let mut conn = self.db.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE home_layout SET position = NULL WHERE section = ?1",
            [section],
        )?;
        for (position, item) in items.iter().enumerate() {
            tx.execute(
                "INSERT INTO home_layout(section, item, position) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(section, item) DO UPDATE SET position = excluded.position",
                params![section, item, position.to_i64()],
            )?;
        }
        tidy(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn reset(&self) -> Result<()> {
        self.db.lock().execute("DELETE FROM home_layout", [])?;
        Ok(())
    }

    pub fn forget(&self, item: &str) -> Result<()> {
        self.db
            .lock()
            .execute("DELETE FROM home_layout WHERE item = ?1", [item])?;
        Ok(())
    }
}

fn tidy(conn: &rusqlite::Connection) -> Result<()> {
    conn.execute(
        "DELETE FROM home_layout WHERE hidden = 0 AND position IS NULL",
        [],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> HomeLayout {
        HomeLayout::new(Db::open_in_memory().unwrap())
    }

    fn rows(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(s, i)| (s.to_string(), i.to_string())).collect()
    }

    fn arranged(layout: &Layout, list: &[(&str, &str)]) -> Vec<String> {
        layout
            .arrange(rows(list), |(s, i)| {
                (s.clone(), (!i.is_empty()).then(|| i.clone()))
            })
            .into_iter()
            .map(|(_, i)| i)
            .collect()
    }

    fn count(s: &HomeLayout) -> i64 {
        s.db.lock()
            .query_row("SELECT count(*) FROM home_layout", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn items_of_rows() {
        assert_eq!(layout_item("deleted", "").as_deref(), Some("deleted"));
        assert_eq!(layout_item("nearby", "3").as_deref(), Some("nearby"));
        for kind in ["folder", "volume", "account"] {
            assert_eq!(layout_item(kind, "x").as_deref(), Some("x"), "{kind}");
        }
        for kind in ["favourite", "recent-strip", "consent", "unavailable", ""] {
            assert_eq!(layout_item(kind, "x"), None, "{kind}");
        }
    }

    #[test]
    fn hiding_and_showing_again() {
        let s = store();
        assert!(!s.load().unwrap().is_hidden("device", "user-music"));
        s.set_hidden("device", "user-music", true).unwrap();
        s.set_hidden("android", "android-dcim", true).unwrap();
        let l = s.load().unwrap();
        assert!(l.is_hidden("device", "user-music"));
        assert!(!l.is_hidden("android", "user-music"), "per section");
        assert!(l.is_hidden("android", "android-dcim"));
        s.set_hidden("device", "user-music", false).unwrap();
        assert!(!s.load().unwrap().is_hidden("device", "user-music"));
        assert_eq!(count(&s), 1, "a shown row without a place is not kept");
    }

    #[test]
    fn order_is_stored_per_section() {
        let s = store();
        let order: Vec<String> = ["c", "a", "b"].iter().map(ToString::to_string).collect();
        s.set_order("device", &order).unwrap();
        s.set_hidden("device", "a", true).unwrap();
        let l = s.load().unwrap();
        assert_eq!(
            (
                l.position("device", "c"),
                l.position("device", "a"),
                l.position("device", "b")
            ),
            (Some(0), Some(1), Some(2))
        );
        assert_eq!(l.position("servers", "c"), None);
        s.set_order("device", &["b".to_owned()]).unwrap();
        let l = s.load().unwrap();
        assert_eq!(
            (l.position("device", "b"), l.position("device", "c")),
            (Some(0), None)
        );
        assert!(l.is_hidden("device", "a") && l.position("device", "a").is_none());
        assert_eq!(count(&s), 2);
    }

    #[test]
    fn arrange_sorts_within_sections_only() {
        let s = store();
        s.set_order("device", &["b".to_owned(), "a".to_owned()]).unwrap();
        s.set_order("servers", &["y".to_owned()]).unwrap();
        let l = s.load().unwrap();
        let list = [
            ("favourites", ""),
            ("favourites", ""),
            ("device", "a"),
            ("device", "new"),
            ("device", "b"),
            ("device", "other"),
            ("servers", "x"),
            ("servers", "y"),
            ("nearby", "nearby"),
        ];
        assert_eq!(
            arranged(&l, &list),
            ["", "", "b", "a", "new", "other", "y", "x", "nearby"]
        );
        assert_eq!(
            arranged(&Layout::default(), &list[2..6]),
            ["a", "new", "b", "other"]
        );
    }

    #[test]
    fn rows_without_a_layout_item_stay_first_in_their_section() {
        let s = store();
        s.set_order("servers", &["y".to_owned(), "x".to_owned()]).unwrap();
        let l = s.load().unwrap();
        let list = [
            ("servers", ""),
            ("servers", "x"),
            ("servers", "new"),
            ("servers", "y"),
        ];
        assert_eq!(arranged(&l, &list), ["", "y", "x", "new"]);
    }

    #[test]
    fn a_section_switch_keeps_the_choices_of_its_rows() {
        let s = store();
        s.set_hidden("servers", "nv-account:2", true).unwrap();
        s.set_order("servers", &["nv-account:2".to_owned(), "nv-account:1".to_owned()])
            .unwrap();
        s.set_hidden("servers", SECTION_ITEM, true).unwrap();
        let off = s.load().unwrap();
        assert!(!off.section_shown("servers"));
        assert!(off.section_shown("volumes"), "per section");
        assert!(off.is_hidden("servers", "nv-account:2"));
        assert_eq!(off.position("servers", "nv-account:1"), Some(1));
        assert_eq!(count(&s), 3);
        s.set_hidden("servers", SECTION_ITEM, false).unwrap();
        let on = s.load().unwrap();
        assert!(on.section_shown("servers"));
        assert!(on.is_hidden("servers", "nv-account:2"), "the row stays hidden");
        assert_eq!(
            on.position("servers", "nv-account:2"),
            Some(0),
            "and in its place"
        );
        assert_eq!(count(&s), 2, "a section that is on is not kept");
    }

    #[test]
    fn only_recents_volumes_and_servers_have_a_switch() {
        let s = store();
        let others = ["device", "android", "favourites", "nearby"];
        for section in others {
            s.set_hidden(section, SECTION_ITEM, true).unwrap();
        }
        let l = s.load().unwrap();
        for section in others {
            assert!(l.section_shown(section), "{section}");
        }
        s.reset().unwrap();
        for section in SWITCHED_SECTIONS {
            s.set_hidden(section, SECTION_ITEM, true).unwrap();
        }
        let l = s.load().unwrap();
        assert!(!l.section_shown("recents") && !l.section_shown("volumes") && !l.section_shown("servers"));
        s.reset().unwrap();
        let l = s.load().unwrap();
        assert!(
            l.section_shown("recents") && l.section_shown("volumes") && l.section_shown("servers"),
            "defaults: on"
        );
    }

    #[test]
    fn reset_and_forget() {
        let s = store();
        s.set_hidden("servers", "nv-account:1", true).unwrap();
        s.set_order("device", &["a".to_owned(), "nv-account:1".to_owned()])
            .unwrap();
        assert_eq!(count(&s), 3);
        s.forget("nv-account:1").unwrap();
        let l = s.load().unwrap();
        assert_eq!(count(&s), 1);
        assert_eq!(l.position("device", "a"), Some(0));
        s.set_hidden("device", "b", true).unwrap();
        s.reset().unwrap();
        assert_eq!(s.load().unwrap(), Layout::default());
        assert_eq!(count(&s), 0);
    }
}
