// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::app::Core;
use crate::db::Db;
use crate::error::{ErrorKind, Result};
use crate::locations::{ConnectionState, Location, LocationKind, LocationRegistry, LocationStatus};
use crate::provider::Provider;
use crate::transfer::scheduler::is_bridge_location;
use crate::transfer::LeftoverKeeper;
use crate::uri::Uri;
use async_trait::async_trait;
use std::sync::Arc;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

#[derive(Clone)]
pub(crate) struct Cleanup {
    db: Db,
    locations: LocationRegistry,
    requests: UnboundedSender<Request>,
}

type Part = (Uri, Option<String>);

pub(crate) enum Request {
    Added(Uri, Option<String>),
    Listed(String),
}

impl Cleanup {
    pub(crate) fn new(db: Db, locations: LocationRegistry) -> (Self, UnboundedReceiver<Request>) {
        let (requests, rx) = mpsc::unbounded_channel();
        let cleanup = Self {
            db,
            locations,
            requests,
        };
        (cleanup, rx)
    }

    pub(crate) fn listed(&self, dir: &Uri) {
        self.requests.send(Request::Listed(dir.location.clone())).ok();
    }
}

#[async_trait]
impl LeftoverKeeper for Cleanup {
    #[allow(clippy::significant_drop_tightening)]
    async fn keep(&self, part: Uri) {
        let location = self.locations.get(&part.location);
        let on_a_server = location.as_ref().map_or_else(
            || is_bridge_location(&part.location),
            |l| matches!(l.kind, LocationKind::Server { .. }),
        );
        if !on_a_server {
            return;
        }
        let address = location.and_then(|l| l.address);
        let (db, requests) = (self.db.clone(), self.requests.clone());
        let saved = tokio::task::spawn_blocking(move || {
            let conn = db.lock();
            let row = (part.to_string(), &address);
            let saved = conn.execute("INSERT INTO archive_parts(uri, address) VALUES (?, ?)", row);
            requests.send(Request::Added(part, address)).ok();
            saved
        })
        .await;
        if let Ok(Err(e)) = saved {
            log::warn!("could not save pending archive cleanup: {e}");
        }
    }
}

async fn remove(provider: &dyn Provider, part: &Uri) -> bool {
    match provider.remove_file(&part.path).await {
        Ok(()) => true,
        Err(e) => e.kind == ErrorKind::NotFound,
    }
}

#[allow(clippy::significant_drop_tightening)]
fn pending(db: &Db) -> Result<Vec<Part>> {
    let conn = db.lock();
    let mut query = conn.prepare("SELECT uri, address FROM archive_parts")?;
    let rows = query.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get(1)?)))?;
    rows.map(|row| {
        let (text, address) = row?;
        Ok((Uri::parse(&text)?, address))
    })
    .collect()
}

pub(crate) async fn follow(core: &Arc<Core>, mut requests: UnboundedReceiver<Request>) {
    let mut moves = core.locations.subscribe();
    let db = core.db.clone();
    let weak = Arc::downgrade(core);
    let mut parts = if let Ok(Ok(parts)) = tokio::task::spawn_blocking(move || pending(&db)).await {
        parts
    } else {
        log::warn!("could not read pending archive cleanup");
        Vec::new()
    };
    tokio::spawn(async move {
        let mut listed = None;
        loop {
            let Some(core) = weak.upgrade() else { return };
            let mut retained = Vec::new();
            for (part, address) in parts {
                if !retry(&core, &part, address.as_deref(), listed.as_deref()).await {
                    retained.push((part, address));
                }
            }
            parts = retained;
            drop(core);
            listed = None;
            tokio::select! {
                changed = moves.changed() => if changed.is_err() { return },
                request = requests.recv() => match request {
                    None => return,
                    Some(Request::Added(part, address)) => parts.push((part, address)),
                    Some(Request::Listed(id)) => listed = Some(id),
                }
            }
        }
    });
}

async fn retry(core: &Core, part: &Uri, address: Option<&str>, listed: Option<&str>) -> bool {
    let Some(server) = core.location(&part.location) else {
        return false;
    };
    if !reachable(&server, address, listed) {
        return false;
    }
    let Ok(provider) = core.provider(&part.location) else {
        return false;
    };
    if !remove(provider.as_ref(), part).await {
        return false;
    }
    if let Some(dir) = part.parent() {
        core.invalidate(&dir);
    }
    let db = core.db.clone();
    let key = part.to_string();
    let deleted = tokio::task::spawn_blocking(move || {
        db.lock()
            .execute("DELETE FROM archive_parts WHERE uri = ?", [key])
    })
    .await;
    if let Ok(Err(e)) = deleted {
        log::warn!("could not clear completed archive cleanup: {e}");
    }
    true
}

fn reachable(server: &Location, address: Option<&str>, listed: Option<&str>) -> bool {
    matches!(server.kind, LocationKind::Server { .. })
        && (address.is_none() || server.address.as_deref() == address)
        && server.status == LocationStatus::Ready
        && listed.map_or(server.connection == ConnectionState::Connected, |id| {
            id == server.id
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_parts_on_servers_are_noted() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("Documents")).unwrap();
        let locations = LocationRegistry::new(crate::paths::AppPaths::new(home.path()));
        locations.refresh();
        let server = LocationKind::Server {
            provider: "sftp".into(),
        };
        locations.register(
            Location::remote("nas", server, "NAS", None),
            Arc::new(crate::provider::memory::MemoryProvider::default()),
        );
        let db = Db::open_in_memory().unwrap();
        let (cleanup, _requests) = Cleanup::new(db.clone(), locations);
        for place in ["user-documents", "vol-gone", "nas", "nv-not-known-yet"] {
            cleanup.keep(Uri::root(place).join(b".f.partial").unwrap()).await;
        }
        let noted: Vec<String> = pending(&db)
            .unwrap()
            .into_iter()
            .map(|(uri, _)| uri.location)
            .collect();
        assert_eq!(noted, ["nas", "nv-not-known-yet"]);
    }

    #[test]
    fn only_a_reachable_server_at_the_original_address_can_clean_up() {
        let address = "sftp://example.org";
        let mut server = Location::remote(
            "nas",
            LocationKind::Server {
                provider: "sftp".into(),
            },
            "NAS",
            None,
        );
        server.address = Some(address.into());
        let ready = |s: &Location, listed| reachable(s, Some(address), listed);
        assert!(!ready(&server, None));
        assert!(ready(&server, Some("nas")));
        server.connection = ConnectionState::Connected;
        assert!(ready(&server, None));
        assert!(!ready(&server, Some("elsewhere")));
        assert!(!reachable(&server, Some("sftp://other.example.org"), None));
        assert!(
            reachable(&server, None, None),
            "noted before the servers were known"
        );
        server.status = LocationStatus::NeedsAttention;
        assert!(!ready(&server, Some("nas")));
        server.status = LocationStatus::Ready;
        server.kind = LocationKind::UserFolder;
        assert!(!ready(&server, None));
    }
}
