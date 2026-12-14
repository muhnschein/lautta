// SPDX-License-Identifier: LGPL-2.1-or-later

use rustix::fd::OwnedFd;
use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
use rustix::io::Errno;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use tokio::io::unix::AsyncFd;

const MASK: WatchFlags = WatchFlags::CREATE
    .union(WatchFlags::DELETE)
    .union(WatchFlags::MOVED_TO)
    .union(WatchFlags::MOVED_FROM);

struct Level {
    dir: PathBuf,
    child: Vec<u8>,
    wd: Option<i32>,
}

pub(super) struct SocketWatch {
    fd: AsyncFd<OwnedFd>,
    levels: [Level; 2],
}

fn level(path: &Path) -> Option<Level> {
    Some(Level {
        dir: path.parent()?.to_path_buf(),
        child: path.file_name()?.as_bytes().to_vec(),
        wd: None,
    })
}

impl SocketWatch {
    pub(super) fn new(socket: &Path) -> Option<SocketWatch> {
        let near = level(socket)?;
        let far = level(&near.dir)?;
        let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)
            .map_err(|e| log::warn!("bridge socket not watched: {e}"))
            .ok()?;
        let fd = crate::sys::readable_fd(fd)
            .map_err(|e| log::warn!("bridge socket not watched: {e}"))
            .ok()?;
        let mut watch = SocketWatch {
            fd,
            levels: [far, near],
        };
        watch.arm();
        Some(watch)
    }

    fn arm(&mut self) {
        let fd = self.fd.get_ref();
        for level in &mut self.levels {
            if level.wd.is_none() {
                level.wd = inotify::add_watch(fd, &level.dir, MASK).ok();
            }
        }
    }

    fn rearm_below(&mut self, level: usize) {
        for deeper in self.levels.iter_mut().skip(level + 1) {
            deeper.wd = None;
        }
        self.arm();
    }

    pub(super) async fn changed(&mut self) {
        loop {
            let Ok(mut ready) = self.fd.readable().await else {
                return std::future::pending().await;
            };
            let mut buf = [MaybeUninit::<u8>::uninit(); 4096];
            let mut reader = inotify::Reader::new(ready.get_inner(), &mut buf);
            let mut changed = None;
            loop {
                match reader.next() {
                    Ok(event) => {
                        let name = event.file_name().map(|n| n.to_bytes());
                        let hit = self
                            .levels
                            .iter()
                            .position(|l| l.wd == Some(event.wd()) && name == Some(l.child.as_slice()));
                        changed = changed.into_iter().chain(hit).min();
                    }
                    Err(Errno::INTR) => {}
                    Err(_) => break,
                }
            }
            ready.clear_ready();
            drop(ready);
            if let Some(level) = changed {
                self.rearm_below(level);
                return;
            }
        }
    }
}
