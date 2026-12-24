// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::app::Core;
use crate::error::{Error, ErrorKind, Result};
use crate::locations::{Location, LocationKind, LocationRegistry};
use crate::password::Password;
use crate::provider::archive::{archive_location_id, ArchiveProvider};
use crate::provider::{Lane, ProviderResolver};
use crate::room::Room;
use crate::thumbs_stamp::Stamp;
use crate::transfer::{ArchiveOpener, ArchiveSource, Engine, TransferId};
use crate::uri::Uri;
use async_trait::async_trait;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::runtime::Handle;

#[derive(Default)]
pub(crate) struct Opened {
    holds: HashMap<String, usize>,
    stamps: HashMap<String, Option<Stamp>>,
    waiting: HashSet<String>,
}

#[derive(Clone)]
pub(crate) struct OpenArchives {
    opened: Arc<Mutex<Opened>>,
    locations: LocationRegistry,
    cache: PathBuf,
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
        self.open.close_idle(&self.engine);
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

fn about(e: Error, archive: &Uri) -> Error {
    if e.kind == ErrorKind::NoSpace {
        return e;
    }
    e.about(archive)
}

impl OpenArchives {
    pub(crate) fn new(locations: LocationRegistry, cache: PathBuf) -> OpenArchives {
        OpenArchives {
            opened: Arc::default(),
            locations,
            cache,
        }
    }

    fn with<R>(&self, f: impl FnOnce(&mut Opened) -> R) -> R {
        f(&mut self.opened.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn close_idle(&self, engine: &Engine) {
        let idle: Vec<String> = self.with(|m| {
            m.holds
                .iter()
                .filter(|(_, holds)| **holds == 0)
                .map(|(id, _)| id.clone())
                .collect()
        });
        for id in idle {
            let busy = readers(engine, &id);
            if busy.is_empty() {
                self.with(|m| {
                    if m.holds.get(&id) == Some(&0) {
                        m.holds.remove(&id);
                        m.stamps.remove(&id);
                        self.locations.unregister(&id);
                    }
                });
                continue;
            }
            if !self.with(|m| m.waiting.insert(id.clone())) {
                continue;
            }
            let (open, engine) = (self.clone(), engine.clone());
            tokio::spawn(async move {
                for t in busy {
                    let _ = engine.wait_for(t, |s| !engine.may_still_run(s.id)).await;
                }
                open.with(|m| m.waiting.remove(&id));
                open.close_idle(&engine);
            });
        }
    }

    async fn open(
        &self,
        engine: &Engine,
        uri: &Uri,
        password: Option<Password>,
        planned: Option<&Stamp>,
    ) -> Result<(String, ArchiveHold)> {
        let id = archive_location_id(uri);
        let source = self.locations.provider(&uri.location)?;
        let now = source.stat(&uri.path, true, Lane::Interactive).await;
        let stamp = now.as_ref().ok().map(Stamp::of);
        if let Some(planned) = planned {
            now.map_err(|e| about(e, uri))?;
            if stamp.as_ref() != Some(planned) {
                return Err(Error::kind(ErrorKind::SourceChanged).about(uri));
            }
        }
        let held = self.hold_if_open(engine, &id);
        if let Some(hold) = &held {
            if self.with(|m| m.stamps.get(&id) == Some(&stamp)) {
                return Ok((id, hold.clone()));
            }
        }
        tokio::fs::create_dir_all(&self.cache).await?;
        let provider = ArchiveProvider::open(
            source,
            uri.path.clone(),
            self.cache.clone(),
            Room::default(),
            password,
        )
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
                self.with(|m| *m.holds.entry(id.clone()).or_insert(0) += 1);
                self.held(engine, &id)
            }
        };
        self.with(|m| {
            m.stamps.insert(id.clone(), stamp);
            self.locations.register(location, Arc::new(provider));
        });
        Ok((id, hold))
    }

    fn hold_if_open(&self, engine: &Engine, id: &str) -> Option<ArchiveHold> {
        self.with(|m| m.holds.get_mut(id).map(|holds| *holds += 1))
            .map(|()| self.held(engine, id))
    }

    fn held(&self, engine: &Engine, id: &str) -> ArchiveHold {
        ArchiveHold(Some(Arc::new(Held {
            id: id.to_owned(),
            open: self.clone(),
            engine: engine.clone(),
            runtime: Handle::current(),
        })))
    }

    pub(crate) fn source_of(&self, item: &Uri) -> Option<ArchiveSource> {
        let place = self.locations.get(&item.location)?;
        let file = (place.kind == LocationKind::Archive).then_some(place.url)??;
        let file = Uri::parse(&file).ok()?;
        Some(ArchiveSource {
            version: self.with(|m| m.stamps.get(&place.id).cloned()).flatten(),
            inside: self.source_of(&file).map(Box::new),
            location: place.id,
            file,
        })
    }
}

#[async_trait]
impl ArchiveOpener for OpenArchives {
    fn is_open(&self, archive: &ArchiveSource) -> bool {
        let as_planned = |version: &Stamp| {
            self.with(|m| m.stamps.get(&archive.location).cloned())
                .flatten()
                .as_ref()
                == Some(version)
        };
        self.locations.provider(&archive.location).is_ok() && archive.version.as_ref().is_none_or(as_planned)
    }

    async fn reopen(&self, engine: &Engine, archive: &ArchiveSource) -> Result<ArchiveHold> {
        let _outer = match &archive.inside {
            Some(outer) => Some(self.reopen(engine, outer).await?),
            None => None,
        };
        let version = archive.version.as_ref();
        let (_, hold) = self.open(engine, &archive.file, None, version).await?;
        Ok(hold)
    }
}

impl Core {
    pub async fn open_archive(&self, uri: &Uri, password: Option<Password>) -> Result<(String, ArchiveHold)> {
        self.open_archives.open(&self.engine, uri, password, None).await
    }

    pub fn hold_archive(&self, id: &str) -> ArchiveHold {
        self.open_archives
            .hold_if_open(&self.engine, id)
            .unwrap_or_default()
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
