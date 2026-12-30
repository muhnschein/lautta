// SPDX-License-Identifier: LGPL-2.1-or-later

use super::{descendant_prefix, location_prefix, now_ms, parse_uri, rewrite_uris_and_location};
use crate::db::Db;
use crate::error::{Error, ErrorKind, Result};
use crate::provider::archive::{is_archive_location, ARCHIVE_PREFIX};
use crate::uri::Uri;
use crate::vpath::display_name;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const MAX_RECENTS: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecentKind {
    Opened,
    Previewed,
    Transferred,
}

impl RecentKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Opened => "opened",
            Self::Previewed => "previewed",
            Self::Transferred => "transferred",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "opened" => Self::Opened,
            "previewed" => Self::Previewed,
            "transferred" => Self::Transferred,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recent {
    pub id: i64,
    pub uri: Uri,
    pub name: String,
    pub kind: RecentKind,
    pub location: String,
    pub at_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecentsFilter {
    pub kinds: Vec<RecentKind>,
    pub text: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Clone)]
pub struct Recents {
    db: Db,
    enabled: Arc<AtomicBool>,
    cap: usize,
}

crate::opaque_debug!(Recents);

impl Recents {
    #[must_use]
    pub fn new(db: Db) -> Self {
        Self::with_cap(db, MAX_RECENTS)
    }

    #[must_use]
    pub fn with_cap(db: Db, cap: usize) -> Self {
        Self {
            db,
            enabled: Arc::new(AtomicBool::new(true)),
            cap: cap.max(1),
        }
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn record(&self, uri: &Uri, name: &str, kind: RecentKind) -> Result<()> {
        self.record_at(uri, name, kind, now_ms())
    }

    pub fn record_at(&self, uri: &Uri, name: &str, kind: RecentKind, at_ms: i64) -> Result<()> {
        if !self.is_enabled() || is_archive_location(&uri.location) {
            return Ok(());
        }
        let conn = self.db.lock();
        conn.execute(
            "INSERT INTO recents(uri, name, kind, location_id, at_ms) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(uri, kind) DO UPDATE SET at_ms = excluded.at_ms, name = excluded.name",
            (uri.to_string(), name, kind.as_str(), &uri.location, at_ms),
        )?;
        conn.execute(
            "DELETE FROM recents WHERE id NOT IN
             (SELECT id FROM recents ORDER BY at_ms DESC, id DESC LIMIT ?1)",
            [i64::try_from(self.cap).unwrap_or(i64::MAX)],
        )?;
        drop(conn);
        Ok(())
    }

    pub fn list(&self, filter: &RecentsFilter) -> Result<Vec<Recent>> {
        let all = self.load_all()?;
        let needle = filter.text.as_ref().map(|t| t.to_lowercase());
        let mut out: Vec<Recent> = all
            .into_iter()
            .filter(|r| filter.kinds.is_empty() || filter.kinds.contains(&r.kind))
            .filter(|r| needle.as_ref().is_none_or(|n| r.name.to_lowercase().contains(n)))
            .collect();
        if let Some(limit) = filter.limit {
            out.truncate(limit);
        }
        Ok(out)
    }

    #[allow(clippy::significant_drop_tightening)]
    fn load_all(&self) -> Result<Vec<Recent>> {
        let conn = self.db.lock();
        let mut stmt = conn.prepare(
            "SELECT id, uri, name, kind, location_id, at_ms FROM recents
             ORDER BY at_ms DESC, id DESC",
        )?;
        let raw = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        raw.into_iter()
            .map(|(id, uri, name, kind, location, at_ms)| {
                Ok(Recent {
                    id,
                    uri: parse_uri(&uri)?,
                    name,
                    kind: RecentKind::parse(&kind)
                        .ok_or_else(|| Error::new(ErrorKind::Internal, "unknown recent kind"))?,
                    location,
                    at_ms,
                })
            })
            .collect()
    }

    pub fn remove(&self, id: i64) -> Result<bool> {
        Ok(self.db.lock().execute(
            "DELETE FROM recents WHERE uri = (SELECT uri FROM recents WHERE id = ?1)",
            [id],
        )? > 0)
    }

    pub fn clear(&self) -> Result<usize> {
        let conn = self.db.lock();
        conn.execute("DELETE FROM reading_positions", [])?;
        Ok(conn.execute("DELETE FROM recents", [])?)
    }

    pub fn drop_archives(&self) -> Result<usize> {
        Ok(self.db.lock().execute(
            "DELETE FROM recents WHERE substr(location_id, 1, length(?1)) = ?1",
            [ARCHIVE_PREFIX],
        )?)
    }

    #[allow(clippy::significant_drop_tightening)]
    pub fn on_moved(&self, old: &Uri, new: &Uri) -> Result<usize> {
        let conn = self.db.lock();
        let n = rewrite_uris_and_location(&conn, "recents", old, new)?;
        if let Some(name) = new.name() {
            conn.execute(
                "UPDATE recents SET name = ?1 WHERE uri = ?2",
                (display_name(name), new.to_string()),
            )?;
        }
        rewrite_uris_and_location(&conn, "reading_positions", old, new)?;
        Ok(n)
    }

    pub fn forget(&self, uri: &Uri) -> Result<usize> {
        let conn = self.db.lock();
        let (exact, below) = (uri.to_string(), descendant_prefix(uri));
        conn.execute(
            "DELETE FROM reading_positions WHERE uri = ?1 OR substr(uri, 1, length(?2)) = ?2",
            (&exact, &below),
        )?;
        Ok(conn.execute(
            "DELETE FROM recents WHERE uri = ?1 OR substr(uri, 1, length(?2)) = ?2",
            (&exact, &below),
        )?)
    }

    pub fn purge_location(&self, location: &str) -> Result<usize> {
        let conn = self.db.lock();
        let prefix = location_prefix(location);
        conn.execute(
            "DELETE FROM reading_positions WHERE location_id = ?1 OR substr(uri, 1, length(?2)) = ?2",
            (location, &prefix),
        )?;
        let n = conn.execute(
            "DELETE FROM recents WHERE location_id = ?1 OR substr(uri, 1, length(?2)) = ?2",
            (location, &prefix),
        )?;
        drop(conn);
        Ok(n)
    }

    pub fn set_page(&self, uri: &Uri, page: u32) -> Result<()> {
        if !self.is_enabled() {
            return Ok(());
        }
        let conn = self.db.lock();
        conn.execute(
            "INSERT INTO reading_positions(uri, location_id, page, at_ms) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(uri) DO UPDATE SET page = excluded.page, at_ms = excluded.at_ms",
            (uri.to_string(), &uri.location, page, now_ms()),
        )?;
        conn.execute(
            "DELETE FROM reading_positions WHERE uri NOT IN
             (SELECT uri FROM reading_positions ORDER BY at_ms DESC, rowid DESC LIMIT ?1)",
            [i64::try_from(self.cap).unwrap_or(i64::MAX)],
        )?;
        drop(conn);
        Ok(())
    }

    #[allow(clippy::significant_drop_tightening)]
    pub fn page(&self, uri: &Uri) -> Result<Option<u32>> {
        if !self.is_enabled() {
            return Ok(None);
        }
        let conn = self.db.lock();
        let mut stmt = conn.prepare("SELECT page FROM reading_positions WHERE uri = ?1")?;
        let mut rows = stmt.query_map([uri.to_string()], |r| r.get::<_, u32>(0))?;
        Ok(rows.next().transpose()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::num::Num as _;

    fn u(s: &str) -> Uri {
        Uri::parse(s).unwrap()
    }

    fn store() -> Recents {
        Recents::new(Db::open_in_memory().unwrap())
    }

    #[test]
    fn newest_first_and_dedupe_by_uri_and_kind() {
        let r = store();
        let a = u("lautta://x/a.txt");
        r.record_at(&a, "a.txt", RecentKind::Opened, 100).unwrap();
        r.record_at(&u("lautta://x/b.txt"), "b.txt", RecentKind::Opened, 200)
            .unwrap();
        r.record_at(&a, "a.txt", RecentKind::Opened, 300).unwrap();
        r.record_at(&a, "a.txt", RecentKind::Previewed, 150).unwrap();
        let list = r.list(&RecentsFilter::default()).unwrap();
        let seen: Vec<(String, RecentKind, i64)> =
            list.iter().map(|x| (x.name.clone(), x.kind, x.at_ms)).collect();
        assert_eq!(
            seen,
            [
                ("a.txt".to_owned(), RecentKind::Opened, 300),
                ("b.txt".to_owned(), RecentKind::Opened, 200),
                ("a.txt".to_owned(), RecentKind::Previewed, 150),
            ]
        );
        assert_eq!(list[0].location, "x");
    }

    #[test]
    fn filter_by_kind_text_and_limit() {
        let r = store();
        r.record_at(
            &u("lautta://x/Report.pdf"),
            "Report.pdf",
            RecentKind::Previewed,
            1,
        )
        .unwrap();
        r.record_at(&u("lautta://x/notes.txt"), "notes.txt", RecentKind::Opened, 2)
            .unwrap();
        r.record_at(
            &u("lautta://x/photo.jpg"),
            "photo.jpg",
            RecentKind::Transferred,
            3,
        )
        .unwrap();
        let by_kind = RecentsFilter {
            kinds: vec![RecentKind::Opened, RecentKind::Transferred],
            ..RecentsFilter::default()
        };
        assert_eq!(r.list(&by_kind).unwrap().len(), 2);
        let by_text = RecentsFilter {
            text: Some("REPORT".into()),
            ..RecentsFilter::default()
        };
        let got = r.list(&by_text).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name, "Report.pdf");
        let limited = RecentsFilter {
            limit: Some(1),
            ..RecentsFilter::default()
        };
        assert_eq!(r.list(&limited).unwrap()[0].name, "photo.jpg");
    }

    #[test]
    fn disabled_record_is_a_no_op() {
        let r = store();
        r.set_enabled(false);
        assert!(!r.is_enabled());
        r.record(&u("lautta://x/a"), "a", RecentKind::Opened).unwrap();
        assert!(r.list(&RecentsFilter::default()).unwrap().is_empty());
        r.set_enabled(true);
        r.record(&u("lautta://x/a"), "a", RecentKind::Opened).unwrap();
        assert_eq!(r.list(&RecentsFilter::default()).unwrap().len(), 1);
    }

    #[test]
    fn items_inside_archives_are_not_kept() {
        let r = store();
        let inside = u("lautta://arc-0011223344556677/photo.jpg");
        r.record_at(&inside, "photo.jpg", RecentKind::Previewed, 1)
            .unwrap();
        assert!(r.list(&RecentsFilter::default()).unwrap().is_empty());
        for (location, name) in [
            ("arc-0011223344556677", "old"),
            ("arcade", "kept"),
            ("arc", "short"),
        ] {
            r.db.lock()
                .execute(
                    "INSERT INTO recents (location_id, uri, name, kind, at_ms) VALUES (?1, ?2, ?3, 'opened', 5)",
                    [location, &format!("lautta://{location}/{name}"), name],
                )
                .unwrap();
        }
        assert_eq!(r.drop_archives().unwrap(), 1);
        let mut left: Vec<String> = r
            .list(&RecentsFilter::default())
            .unwrap()
            .into_iter()
            .map(|x| x.name)
            .collect();
        left.sort();
        assert_eq!(left, ["kept", "short"]);
    }

    #[test]
    fn cap_drops_the_oldest() {
        let r = Recents::with_cap(Db::open_in_memory().unwrap(), 3);
        for i in 0..5 {
            let name = format!("f{i}");
            r.record_at(&u(&format!("lautta://x/{name}")), &name, RecentKind::Opened, i)
                .unwrap();
        }
        let names: Vec<String> = r
            .list(&RecentsFilter::default())
            .unwrap()
            .into_iter()
            .map(|x| x.name)
            .collect();
        assert_eq!(names, ["f4", "f3", "f2"]);
    }

    #[test]
    fn remove_clear_and_purge() {
        let r = store();
        r.record_at(&u("lautta://x/a"), "a", RecentKind::Opened, 1)
            .unwrap();
        r.record_at(&u("lautta://xy/a"), "b", RecentKind::Opened, 2)
            .unwrap();
        r.record_at(&u("lautta://x/c"), "c", RecentKind::Opened, 3)
            .unwrap();
        assert_eq!(r.purge_location("x").unwrap(), 2);
        let left = r.list(&RecentsFilter::default()).unwrap();
        assert_eq!(left.len(), 1);
        assert!(r.remove(left[0].id).unwrap());
        assert!(!r.remove(left[0].id).unwrap());
        r.record_at(&u("lautta://x/a"), "a", RecentKind::Opened, 1)
            .unwrap();
        assert_eq!(r.clear().unwrap(), 1);
    }

    fn uris_and_names(r: &Recents) -> Vec<(String, String)> {
        r.list(&RecentsFilter::default())
            .unwrap()
            .into_iter()
            .map(|x| (x.uri.to_string(), x.name))
            .collect()
    }

    fn pair(uri: &str, name: &str) -> (String, String) {
        (uri.to_owned(), name.to_owned())
    }

    #[test]
    fn forget_drops_an_item_and_what_is_under_it_only() {
        let r = store();
        for (i, path) in ["a", "a/b.txt", "ab", "c"].iter().enumerate() {
            r.record_at(
                &u(&format!("lautta://x/{path}")),
                path,
                RecentKind::Opened,
                i.to_i64(),
            )
            .unwrap();
        }
        r.record_at(&u("lautta://x/a"), "a", RecentKind::Previewed, 9)
            .unwrap();
        assert_eq!(r.forget(&u("lautta://x/a")).unwrap(), 3);
        assert_eq!(
            uris_and_names(&r),
            [pair("lautta://x/c", "c"), pair("lautta://x/ab", "ab")]
        );
    }

    #[test]
    fn a_move_renames_the_item_and_moves_what_is_under_it() {
        let r = store();
        r.record_at(&u("lautta://x/a"), "a", RecentKind::Opened, 3)
            .unwrap();
        r.record_at(&u("lautta://x/a/b.txt"), "b.txt", RecentKind::Opened, 2)
            .unwrap();
        r.record_at(&u("lautta://x/ab"), "ab", RecentKind::Opened, 1)
            .unwrap();
        assert_eq!(r.on_moved(&u("lautta://x/a"), &u("lautta://x/d/z")).unwrap(), 2);
        assert_eq!(
            uris_and_names(&r),
            [
                pair("lautta://x/d/z", "z"),
                pair("lautta://x/d/z/b.txt", "b.txt"),
                pair("lautta://x/ab", "ab")
            ]
        );
    }

    #[test]
    fn a_reading_position_follows_its_pdf_when_it_moves() {
        let r = store();
        let (a, inside, other) = (
            u("lautta://x/a.pdf"),
            u("lautta://x/d/b.pdf"),
            u("lautta://x/ab.pdf"),
        );
        r.set_page(&a, 5).unwrap();
        r.set_page(&inside, 2).unwrap();
        r.set_page(&other, 9).unwrap();
        r.on_moved(&a, &u("lautta://x/sub/a.pdf")).unwrap();
        r.on_moved(&u("lautta://x/d"), &u("lautta://x/e")).unwrap();
        assert_eq!(r.page(&u("lautta://x/sub/a.pdf")).unwrap(), Some(5));
        assert_eq!(
            r.page(&u("lautta://x/e/b.pdf")).unwrap(),
            Some(2),
            "under a moved folder"
        );
        assert_eq!((r.page(&a).unwrap(), r.page(&inside).unwrap()), (None, None));
        assert_eq!(r.page(&other).unwrap(), Some(9));
    }

    #[test]
    fn a_reading_position_goes_with_a_forgotten_pdf() {
        let r = store();
        let (a, inside, other) = (
            u("lautta://x/a.pdf"),
            u("lautta://x/d/b.pdf"),
            u("lautta://x/dd.pdf"),
        );
        for (uri, page) in [(&a, 5), (&inside, 2), (&other, 9)] {
            r.set_page(uri, page).unwrap();
        }
        r.forget(&a).unwrap();
        r.forget(&u("lautta://x/d")).unwrap();
        assert_eq!((r.page(&a).unwrap(), r.page(&inside).unwrap()), (None, None));
        assert_eq!(r.page(&other).unwrap(), Some(9));
    }

    #[test]
    fn kind_names_round_trip() {
        for k in [RecentKind::Opened, RecentKind::Previewed, RecentKind::Transferred] {
            assert_eq!(RecentKind::parse(k.as_str()), Some(k));
        }
        assert_eq!(RecentKind::parse("nope"), None);
    }

    #[test]
    fn reading_positions_follow_recents() {
        let r = Recents::with_cap(Db::open_in_memory().unwrap(), 2);
        let (a, b, c) = (
            u("lautta://x/a.pdf"),
            u("lautta://x/b.pdf"),
            u("lautta://y/c.pdf"),
        );
        assert_eq!(r.page(&a).unwrap(), None);
        r.set_page(&a, 3).unwrap();
        r.set_page(&a, 7).unwrap();
        assert_eq!(r.page(&a).unwrap(), Some(7), "updated, not added");
        r.set_page(&b, 1).unwrap();
        r.set_page(&c, 2).unwrap();
        assert_eq!(r.page(&a).unwrap(), None, "the oldest beyond the cap goes");
        assert_eq!((r.page(&b).unwrap(), r.page(&c).unwrap()), (Some(1), Some(2)));

        r.set_enabled(false);
        assert_eq!(r.page(&b).unwrap(), None, "not read while off");
        r.set_page(&a, 5).unwrap();
        r.set_enabled(true);
        assert_eq!(r.page(&a).unwrap(), None, "not written while off");

        assert_eq!(r.purge_location("x").unwrap(), 0);
        assert_eq!(r.page(&b).unwrap(), None, "purged with its location");
        assert_eq!(r.page(&c).unwrap(), Some(2));
        r.clear().unwrap();
        assert_eq!(r.page(&c).unwrap(), None, "cleared with recents");
    }
}
