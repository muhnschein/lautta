// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::app::Core;
use crate::error::{Error, ErrorKind, Result};
use crate::locations::{Location, LocationKind, LocationRegistry};
use crate::password::Password;
use crate::provider::archive::{archive_location_id, ArchiveProvider};
use crate::provider::Lane;
use crate::room::Room;
use crate::transfer::{Engine, TransferId};
use crate::uri::Uri;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;
use tokio::runtime::Handle;

type Stamp = Option<(Option<u64>, Option<SystemTime>)>;

#[derive(Default)]
pub(crate) struct Opened {
    holds: HashMap<String, usize>,
    stamps: HashMap<String, Stamp>,
    waiting: HashSet<String>,
}

#[derive(Clone, Default)]
pub(crate) struct OpenArchives(Arc<Mutex<Opened>>);

impl OpenArchives {
    fn with<R>(&self, f: impl FnOnce(&mut Opened) -> R) -> R {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

#[derive(Clone, Default)]
pub struct ArchiveHold(Option<Arc<Held>>);

impl ArchiveHold {
    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }
}

impl fmt::Debug for ArchiveHold {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.0.is_some() {
            "ArchiveHold(held)"
        } else {
            "ArchiveHold(none)"
        })
    }
}

impl PartialEq for ArchiveHold {
    fn eq(&self, _: &ArchiveHold) -> bool {
        true
    }
}

impl Eq for ArchiveHold {}

struct Held {
    id: String,
    open: OpenArchives,
    engine: Engine,
    locations: LocationRegistry,
    runtime: Handle,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.open.with(|m| {
            if let Some(holds) = m.holds.get_mut(&self.id) {
                *holds = holds.saturating_sub(1);
            }
        });
        let _runtime = self.runtime.enter();
        close_idle(&self.open, &self.engine, &self.locations);
    }
}

fn readers(engine: &Engine, id: &str) -> Vec<TransferId> {
    engine
        .list()
        .into_iter()
        .filter(|s| engine.may_still_run(s.id))
        .filter(|s| engine.first_item(s.id).is_some_and(|p| p.src.location == id))
        .map(|s| s.id)
        .collect()
}

fn close_idle(open: &OpenArchives, engine: &Engine, locations: &LocationRegistry) {
    let idle: Vec<String> = open.with(|m| {
        m.holds
            .iter()
            .filter(|(_, holds)| **holds == 0)
            .map(|(id, _)| id.clone())
            .collect()
    });
    for id in idle {
        let busy = readers(engine, &id);
        if busy.is_empty() {
            open.with(|m| {
                if m.holds.get(&id) == Some(&0) {
                    m.holds.remove(&id);
                    m.stamps.remove(&id);
                    locations.unregister(&id);
                }
            });
            continue;
        }
        if !open.with(|m| m.waiting.insert(id.clone())) {
            continue;
        }
        let (open, engine, locations) = (open.clone(), engine.clone(), locations.clone());
        tokio::spawn(async move {
            for t in busy {
                let _ = engine.wait_for(t, |s| !engine.may_still_run(s.id)).await;
            }
            open.with(|m| m.waiting.remove(&id));
            close_idle(&open, &engine, &locations);
        });
    }
}

fn about(e: Error, archive: &Uri) -> Error {
    if e.kind == ErrorKind::NoSpace {
        return e;
    }
    e.about(archive)
}

impl Core {
    pub async fn open_archive(&self, uri: &Uri, password: Option<Password>) -> Result<(String, ArchiveHold)> {
        let id = archive_location_id(uri);
        let source = self.provider(&uri.location)?;
        let stamp = source
            .stat(&uri.path, true, Lane::Interactive)
            .await
            .ok()
            .map(|e| (e.size, e.modified));
        let held = self.hold_if_open(&id);
        if let Some(hold) = &held {
            if self.open_archives.with(|m| m.stamps.get(&id) == Some(&stamp)) {
                return Ok((id, hold.clone()));
            }
        }
        let cache = self.paths.cache_dir().join("archives");
        tokio::fs::create_dir_all(&cache).await?;
        let provider = ArchiveProvider::open(source, uri.path.clone(), cache, Room::default(), password)
            .await
            .map_err(|e| about(e, uri))?;
        let name = uri
            .path
            .name()
            .map(crate::vpath::display_name)
            .unwrap_or_default();
        let location = Location::remote(id.clone(), LocationKind::Archive, name, Some(uri.to_string()));
        let hold = match held {
            Some(hold) => hold,
            None => {
                self.open_archives
                    .with(|m| *m.holds.entry(id.clone()).or_insert(0) += 1);
                self.held(&id)
            }
        };
        self.open_archives.with(|m| {
            m.stamps.insert(id.clone(), stamp);
            self.locations.register(location, Arc::new(provider));
        });
        Ok((id, hold))
    }

    pub fn hold_archive(&self, id: &str) -> ArchiveHold {
        self.hold_if_open(id).unwrap_or_default()
    }

    fn hold_if_open(&self, id: &str) -> Option<ArchiveHold> {
        self.open_archives
            .with(|m| m.holds.get_mut(id).map(|holds| *holds += 1))
            .map(|()| self.held(id))
    }

    fn held(&self, id: &str) -> ArchiveHold {
        ArchiveHold(Some(Arc::new(Held {
            id: id.to_owned(),
            open: self.open_archives.clone(),
            engine: self.engine.clone(),
            locations: self.locations.clone(),
            runtime: Handle::current(),
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_phone_is_not_blamed_on_the_place_of_the_archive() {
        let archive = Uri::parse("lautta://nv-nas/a.7z").unwrap();
        let subject = |kind| about(Error::kind(kind), &archive).subject;
        assert_eq!(subject(ErrorKind::NoSpace), None);
        assert_eq!(subject(ErrorKind::ConnectionLost), Some(archive.clone()));
    }
}
