// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::error::{Error, ErrorKind, Result};
use crate::provider::local::copy::{copy_fd, Stop};
use crate::provider::{no_progress, ProgressSink};
use crate::sys;
use std::collections::HashMap;
use std::fs::{DirBuilder, File, OpenOptions, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

pub struct Watch {
    pub progress: ProgressSink,
    pub stop: Arc<Stop>,
}

crate::opaque_debug!(Watch);

impl Default for Watch {
    fn default() -> Self {
        Self {
            progress: no_progress(),
            stop: Arc::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Weight {
    pub bytes: u64,
    pub items: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Mark {
    ino: u64,
    written: Option<(u64, SystemTime)>,
}

#[derive(Default)]
struct Survey {
    weight: Weight,
    marks: HashMap<PathBuf, Mark>,
    missed: Option<Error>,
}

impl Survey {
    fn see(&mut self, path: PathBuf, waiting: &mut Vec<PathBuf>) -> io::Result<()> {
        let st = sys::stat(&path, false)?;
        let inside = st.is_dir().then(|| std::fs::read_dir(&path));
        let written = (!st.is_dir()).then_some((st.size, st.mtime));
        self.weight.items = self.weight.items.saturating_add(1);
        self.weight.bytes = self.weight.bytes.saturating_add(written.map_or(0, |w| w.0));
        self.marks.insert(path, Mark { ino: st.ino, written });
        if let Some(entries) = inside {
            for entry in entries? {
                waiting.push(entry?.path());
            }
        }
        Ok(())
    }
}

fn survey(path: &Path, stop: &Stop) -> Result<Survey> {
    let mut all = Survey::default();
    let mut waiting = vec![path.to_owned()];
    while let Some(path) = waiting.pop() {
        stop.check()?;
        if let Err(e) = all.see(path, &mut waiting) {
            all.missed.get_or_insert_with(|| e.into());
        }
    }
    Ok(all)
}

pub fn weigh(path: &Path, stop: &Stop) -> Result<Weight> {
    survey(path, stop).map(|all| all.weight)
}

#[derive(PartialEq, Eq)]
pub(super) struct Look {
    marks: HashMap<PathBuf, Mark>,
    pub bytes: u64,
}

pub(super) fn look(path: &Path, stop: &Stop) -> Result<Look> {
    let all = survey(path, stop)?;
    match all.missed {
        Some(e) => Err(e),
        None => Ok(Look {
            marks: all.marks,
            bytes: all.weight.bytes,
        }),
    }
}

pub fn copy_tree(from: &Path, to: &Path, total: u64, watch: &Watch) -> Result<()> {
    let mut copying = Copying {
        done: 0,
        total,
        watch,
    };
    copying.tree(from, to)
}

struct Copying<'a> {
    done: u64,
    total: u64,
    watch: &'a Watch,
}

impl Copying<'_> {
    fn tree(&mut self, from: &Path, to: &Path) -> Result<()> {
        self.watch.stop.check()?;
        let st = sys::stat(from, false)?;
        if st.is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(from)?, to)?;
            self.done = self.done.saturating_add(st.size);
            return Ok(());
        }
        if st.is_dir() {
            DirBuilder::new().mode(0o700).create(to)?;
            self.children(from, to)?;
        } else if st.is_file() {
            self.file(from, to)?;
        } else {
            return Err(Error::new(ErrorKind::Unsupported, "not a regular file"));
        }
        std::fs::set_permissions(to, Permissions::from_mode(st.permissions()))?;
        sys::set_mtime(to, st.mtime)?;
        Ok(())
    }

    fn children(&mut self, from: &Path, to: &Path) -> Result<()> {
        let mut entries = std::fs::read_dir(from)?.peekable();
        if entries.peek().is_some() && !sys::can_change(from) {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "a folder inside the item cannot be emptied",
            ));
        }
        for entry in entries {
            let entry = entry?;
            self.tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    }

    fn file(&mut self, from: &Path, to: &Path) -> Result<()> {
        let src = File::open(from)?;
        let dst = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(to)?;
        let sink = {
            let (outer, base, total) = (Arc::clone(&self.watch.progress), self.done, self.total);
            let sink: ProgressSink = Arc::new(move |done, _| outer(base.saturating_add(done), Some(total)));
            sink
        };
        self.done = self
            .done
            .saturating_add(copy_fd(&src, &dst, 0, None, true, &sink, &self.watch.stop)?);
        Ok(())
    }
}
