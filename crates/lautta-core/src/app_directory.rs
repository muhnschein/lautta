// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::app::Core;
use crate::entry::Entry;
use crate::error::Result;
use crate::foldercount::{count_entries, FolderCount, COUNT_CAP};
use crate::locations::Location;
use crate::provider::Lane;
use crate::sys;
use crate::uri::Uri;
use crate::vpath::display_name;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::time::Instant;

#[derive(Debug)]
pub enum ListEvent {
    Cached { entries: Vec<Entry>, fetched_ms: i64 },
    Batch(Vec<Entry>),
    Done(Result<()>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathStep {
    pub uri: Uri,
    pub name: String,
}

const BATCH_QUEUE: usize = 8;

pub const WINDOW_GROWS_EVERY: usize = 10_000;

fn window(every: Duration, sent: usize) -> Duration {
    every.saturating_mul(u32::try_from((sent / WINDOW_GROWS_EVERY).saturating_add(1)).unwrap_or(u32::MAX))
}

pub async fn forward_coalesced(
    mut rx: UnboundedReceiver<ListEvent>,
    every: Duration,
    mut emit: impl FnMut(ListEvent),
) {
    let mut next_flush = Instant::now();
    let mut held: Option<Vec<Entry>> = None;
    let mut sent = 0usize;
    let mut deliver = |ev: ListEvent, sent: &mut usize| {
        if let ListEvent::Batch(batch) = &ev {
            *sent = (*sent).saturating_add(batch.len());
        }
        emit(ev);
        sys::later_tick(Instant::now(), window(every, *sent))
    };
    loop {
        let ev = match held {
            None => rx.recv().await,
            Some(_) => {
                if let Ok(ev) = tokio::time::timeout_at(next_flush, rx.recv()).await {
                    ev
                } else {
                    next_flush = deliver(ListEvent::Batch(held.take().unwrap_or_default()), &mut sent);
                    continue;
                }
            }
        };
        match ev {
            Some(ListEvent::Batch(batch)) if held.is_none() && Instant::now() >= next_flush => {
                next_flush = deliver(ListEvent::Batch(batch), &mut sent);
            }
            Some(ListEvent::Batch(batch)) => held.get_or_insert_with(Vec::new).extend(batch),
            other => {
                if let Some(batch) = held.take() {
                    deliver(ListEvent::Batch(batch), &mut sent);
                }
                match other {
                    Some(ev) => {
                        deliver(ev, &mut sent);
                    }
                    None => return,
                }
            }
        }
    }
}

impl Core {
    pub async fn list_stream(&self, dir: &Uri, use_cache: bool, out: UnboundedSender<ListEvent>) {
        let result = self.stream_listing(dir, use_cache, &out).await;
        out.send(ListEvent::Done(result)).ok();
    }

    async fn stream_listing(
        &self,
        dir: &Uri,
        use_cache: bool,
        out: &UnboundedSender<ListEvent>,
    ) -> Result<()> {
        if use_cache {
            if let Ok(Some(hit)) = self.dircache.get(dir) {
                out.send(ListEvent::Cached {
                    entries: hit.entries,
                    fetched_ms: hit.fetched_ms,
                })
                .ok();
            }
        }
        let provider = self.provider(&dir.location)?;
        provider.reach().await?;
        let (tx, mut rx) = mpsc::channel::<Vec<Entry>>(BATCH_QUEUE);
        let collect = async {
            let mut all = Vec::new();
            while let Some(batch) = rx.recv().await {
                out.send(ListEvent::Batch(batch.clone())).ok();
                all.extend(batch);
            }
            all
        };
        let (res, all) = tokio::join!(provider.list(&dir.path, Lane::Interactive, tx), collect);
        res?;
        self.listed(&*provider, dir, &all);
        Ok(())
    }

    pub fn capability_flags(&self, location: &str) -> Vec<String> {
        match self.provider(location) {
            Ok(p) => p.capabilities().raw.into_iter().collect(),
            Err(_) => Vec::new(),
        }
    }

    pub fn may_add_to(&self, dir: &Uri) -> bool {
        self.provider(&dir.location)
            .is_ok_and(|p| p.capabilities().writable())
            && self
                .locations
                .to_local_path(dir)
                .is_none_or(|path| sys::can_change(&path))
    }

    pub fn path_steps(&self, uri: &Uri) -> Vec<PathStep> {
        let root_name = self.location(&uri.location).map(|l| l.name).unwrap_or_default();
        let mut steps = vec![PathStep {
            uri: Uri::root(uri.location.clone()),
            name: root_name,
        }];
        let mut current = Uri::root(uri.location.clone());
        for comp in uri.path.components() {
            let Ok(next) = current.join(comp) else { break };
            steps.push(PathStep {
                uri: next.clone(),
                name: display_name(comp),
            });
            current = next;
        }
        steps
    }

    pub async fn count_folder(&self, uri: &Uri, show_hidden: bool) -> Option<FolderCount> {
        let path = self.locations.to_local_path(uri)?;
        let permit = self.locations.io_semaphore().acquire_owned().await.ok()?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            count_entries(&path, show_hidden, COUNT_CAP).ok()
        })
        .await
        .ok()
        .flatten()
    }

    pub fn picker_locations(&self) -> Vec<Location> {
        self.locations.locations()
    }
}

const URL_SET: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

#[must_use]
pub fn file_url(path: &Path) -> String {
    format!(
        "file://{}",
        percent_encoding::percent_encode(path.as_os_str().as_bytes(), URL_SET)
    )
}
