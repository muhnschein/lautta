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
    .union(WatchFlags::MOVED_TO);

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

    fn rearm(&mut self) {
        self.levels[1].wd = None;
        self.arm();
    }

    pub(super) async fn changed(&mut self) {
        loop {
            let Ok(mut ready) = self.fd.readable().await else {
                return std::future::pending().await;
            };
            let mut buf = [MaybeUninit::<u8>::uninit(); 4096];
            let mut reader = inotify::Reader::new(ready.get_inner(), &mut buf);
            let mut changed = false;
            loop {
                match reader.next() {
                    Ok(event) => {
                        let name = event.file_name().map(|n| n.to_bytes());
                        changed |= self
                            .levels
                            .iter()
                            .any(|l| l.wd == Some(event.wd()) && name == Some(l.child.as_slice()));
                    }
                    Err(Errno::INTR) => {}
                    Err(_) => break,
                }
            }
            ready.clear_ready();
            drop(ready);
            if changed {
                self.rearm();
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;

    #[tokio::test]
    async fn only_the_socket_appearing_counts_as_a_change_not_other_files() {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("run");
        std::fs::create_dir(&run).unwrap();
        let socket = run.join("bridge.sock");
        let mut watch = SocketWatch::new(&socket).unwrap();
        std::fs::write(run.join("other"), b"").unwrap();
        drop(watch.fd.readable().await.unwrap());
        assert!(watch.changed().now_or_never().is_none(), "another file");
        std::fs::write(&socket, b"").unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), watch.changed())
            .await
            .expect("the socket counts");
    }
}
