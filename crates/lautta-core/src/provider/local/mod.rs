// SPDX-License-Identifier: LGPL-2.1-or-later

pub(crate) mod copy;
mod entries;
mod fskind;
mod leftovers;
mod names;

pub use entries::{is_readonly, lexical_normalize};
pub use fskind::{fs_kind, FsKind};
pub use names::Names;

use super::{
    AttributeChanges, CopyOptions, Disposition, FileId, Lane, ProgressSink, Provider, ReadHandle,
    ReadOptions, RenameMode, SpaceInfo, WriteOptions,
};
use crate::entry::{cap, Capabilities, Entry};
use crate::error::{Error, ErrorKind, Result};
use crate::num::Num as _;
use crate::sys;
use crate::vpath::VPath;
use async_trait::async_trait;
use copy::{Stop, StopOnDrop};
use entries::EntryBuilder;
use leftovers::Leftover;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};

pub const LIST_BATCH: usize = 256;
pub const IO_PERMITS: usize = 4;

#[must_use]
pub fn new_io_semaphore() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(IO_PERMITS))
}

#[derive(Clone)]
pub struct LocalProvider {
    root: PathBuf,
    sem: Arc<Semaphore>,
    caps: Capabilities,
    builder: Arc<EntryBuilder>,
    batch: usize,
}

crate::opaque_debug!(LocalProvider);

impl LocalProvider {
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        let mut caps = fs_kind(&root).capabilities();
        if sys::statvfs(&root).is_ok_and(|v| v.read_only) {
            caps.raw.remove(cap::WRITE);
        }
        let builder = Arc::new(EntryBuilder::new(root.clone(), Arc::new(Names::default())));
        Self {
            root,
            sem: new_io_semaphore(),
            caps,
            builder,
            batch: LIST_BATCH,
        }
    }

    #[must_use]
    pub fn with_semaphore(mut self, sem: Arc<Semaphore>) -> Self {
        self.sem = sem;
        self
    }

    #[must_use]
    pub fn with_capability(mut self, flag: &str) -> Self {
        self.caps.raw.insert(flag.to_owned());
        self
    }

    #[must_use]
    pub fn with_capabilities(mut self, caps: Capabilities) -> Self {
        self.caps = caps;
        self
    }

    #[must_use]
    pub fn with_names(mut self, names: Arc<Names>) -> Self {
        self.builder = Arc::new(EntryBuilder::new(self.root.clone(), names));
        self
    }

    #[must_use]
    pub fn with_batch(mut self, batch: usize) -> Self {
        self.batch = batch.max(1);
        self
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn real_path(&self, path: &VPath) -> PathBuf {
        if path.is_root() {
            self.root.clone()
        } else {
            self.root.join(OsStr::from_bytes(path.as_bytes()))
        }
    }

    fn require_write(&self) -> Result<()> {
        if self.caps.writable() {
            Ok(())
        } else {
            Err(Error::new(ErrorKind::ReadOnlyFilesystem, "read-only location"))
        }
    }

    fn require_cap(&self, flag: &str) -> Result<()> {
        if self.caps.has(flag) {
            Ok(())
        } else {
            Err(Error::new(
                ErrorKind::Unsupported,
                format!("{flag} is not available here"),
            ))
        }
    }

    async fn permit(&self) -> Result<OwnedSemaphorePermit> {
        Arc::clone(&self.sem)
            .acquire_owned()
            .await
            .map_err(|_cause| Error::new(ErrorKind::Internal, "io semaphore closed"))
    }
}

async fn blocking<T, F>(f: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| Error::new(ErrorKind::Internal, format!("blocking task failed: {e}")))?
}

async fn stoppable<T, F>(f: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce(&Stop) -> Result<T> + Send + 'static,
{
    let stop = Arc::new(Stop::default());
    let _on_drop = StopOnDrop(Arc::clone(&stop));
    blocking(move || f(&stop)).await
}

fn list_blocking(
    real: &Path,
    builder: &EntryBuilder,
    batch: usize,
    case_insensitive: bool,
    out: &mpsc::Sender<Vec<Entry>>,
) -> Result<()> {
    let mut buf = Vec::with_capacity(batch);
    let mut leftover = false;
    for item in std::fs::read_dir(real)? {
        let item = item?;
        leftover |= leftovers::is_leftover_name(item.file_name().as_bytes());
        if let Some(entry) = builder.entry_from_dirent(&item) {
            buf.push(entry);
        }
        if buf.len() >= batch {
            send_batch(out, std::mem::take(&mut buf))?;
        }
    }
    if !buf.is_empty() {
        send_batch(out, buf)?;
    }
    if leftover {
        leftovers::sweep_once(real, case_insensitive);
    }
    Ok(())
}

pub(crate) fn restoring_sibling(path: &Path) -> PathBuf {
    leftovers::sibling(path, Leftover::Restore)
}

fn send_batch(out: &mpsc::Sender<Vec<Entry>>, batch: Vec<Entry>) -> Result<()> {
    out.blocking_send(batch)
        .map_err(|_cause| Error::kind(ErrorKind::Canceled))
}

fn fold_case(name: &OsStr) -> Vec<u8> {
    match name.to_str() {
        Some(s) => s.to_lowercase().into_bytes(),
        None => name.as_bytes().to_ascii_lowercase(),
    }
}

fn is_case_only_change(from: &Path, to: &Path) -> bool {
    match (from.file_name(), to.file_name()) {
        (Some(a), Some(b)) => from.parent() == to.parent() && a != b && fold_case(a) == fold_case(b),
        _ => false,
    }
}

type PathPair = fn(&Path, &Path) -> std::io::Result<()>;

struct Renames {
    noreplace: PathPair,
    link: PathPair,
    plain: PathPair,
}

const DISK_RENAMES: Renames = Renames {
    noreplace: sys::rename_noreplace,
    link: |from, to| std::fs::hard_link(from, to),
    plain: |from, to| std::fs::rename(from, to),
};

fn rename_noreplace_compat(from: &Path, to: &Path) -> Result<()> {
    rename_noreplace_with(from, to, &DISK_RENAMES)
}

fn rename_noreplace_with(from: &Path, to: &Path, ops: &Renames) -> Result<()> {
    match (ops.noreplace)(from, to) {
        Ok(()) => Ok(()),
        Err(e) if sys::is_flag_unsupported(&e) => rename_noreplace_fallback(from, to, ops),
        Err(e) => Err(e.into()),
    }
}

fn rename_noreplace_fallback(from: &Path, to: &Path, ops: &Renames) -> Result<()> {
    if !sys::stat(from, false)?.is_dir() {
        match (ops.link)(from, to) {
            Ok(()) => return unlink_source(from, to),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(e.into()),
            Err(_) => {}
        }
    }
    if sys::stat(to, false).is_ok() {
        return Err(Error::kind(ErrorKind::AlreadyExists));
    }
    (ops.plain)(from, to).map_err(Into::into)
}

fn unlink_source(from: &Path, to: &Path) -> Result<()> {
    if let Err(e) = std::fs::remove_file(from) {
        std::fs::remove_file(to).ok();
        return Err(e.into());
    }
    Ok(())
}

fn rename_case_only(from: &Path, to: &Path, mode: RenameMode) -> Result<()> {
    if let Ok(existing) = sys::stat(to, false) {
        let me = sys::stat(from, false)?;
        if (existing.dev, existing.ino) != (me.dev, me.ino) {
            return match mode {
                RenameMode::NoReplace => Err(Error::kind(ErrorKind::AlreadyExists)),
                RenameMode::Replace => std::fs::rename(from, to).map_err(Into::into),
            };
        }
    }
    let Some(name) = from.file_name() else {
        return Err(Error::kind(ErrorKind::InvalidArgument));
    };
    let held = leftovers::sibling(from, Leftover::Case);
    std::fs::create_dir(&held)?;
    let tmp = held.join(name);
    if let Err(e) = rename_noreplace_compat(from, &tmp) {
        std::fs::remove_dir(&held).ok(); // NOSONAR
        return Err(e);
    }
    let moved = rename_noreplace_compat(&tmp, to);
    if moved.is_err() {
        std::fs::rename(&tmp, from).ok(); // NOSONAR
    }
    std::fs::remove_dir(&held).ok(); // NOSONAR
    moved
}

fn rename_blocking(from: &Path, to: &Path, mode: RenameMode, case_insensitive: bool) -> Result<()> {
    if let Some(dir) = to.parent() {
        leftovers::sweep_once(dir, case_insensitive);
    }
    if case_insensitive && is_case_only_change(from, to) {
        return rename_case_only(from, to, mode);
    }
    match mode {
        RenameMode::Replace => std::fs::rename(from, to).map_err(Into::into),
        RenameMode::NoReplace => rename_noreplace_compat(from, to),
    }
}

fn open_for_upload(dst: &Path, opts: &WriteOptions) -> std::io::Result<File> {
    let mut oo = OpenOptions::new();
    oo.write(true).mode(opts.mode.map_or(0o644, |m| m & 0o7777));
    match opts.disposition {
        Disposition::Create => oo.create_new(true),
        Disposition::Truncate => oo.create(true).truncate(true),
        Disposition::Resume => oo.create(true),
    };
    oo.open(dst)
}

fn position_for_resume(dst: &mut File, offset: u64) -> Result<()> {
    if dst.metadata()?.len() < offset {
        return Err(Error::new(
            ErrorKind::InvalidArgument,
            "partial file is shorter than the resume offset",
        ));
    }
    dst.set_len(offset)?;
    dst.seek(SeekFrom::Start(offset))?;
    Ok(())
}

fn upload_blocking(
    src: OwnedFd,
    dst: &Path,
    opts: &WriteOptions,
    progress: &ProgressSink,
    stop: &Stop,
) -> Result<()> {
    let mut srcf = File::from(src);
    let mut dstf = stop.commit(|| open_for_upload(dst, opts))?;
    let base = if opts.disposition == Disposition::Resume {
        position_for_resume(&mut dstf, opts.offset)?;
        opts.offset
    } else {
        0
    };
    if is_regular(&srcf) || opts.offset > 0 {
        srcf.seek(SeekFrom::Start(opts.offset))?;
    }
    let total = opts.size.or_else(|| {
        let meta = srcf.metadata().ok()?;
        meta.is_file()
            .then(|| meta.len().saturating_sub(opts.offset).saturating_add(base))
    });
    let whole = copy::from_the_start(base, opts.offset);
    copy::copy_fd(&srcf, &dstf, base, total, whole, progress, stop)?;
    if let Some(t) = opts.modified {
        dstf.set_modified(t)?;
    }
    Ok(())
}

#[must_use]
pub fn is_special_file(path: &Path) -> bool {
    sys::stat(path, true).is_ok_and(|st| !st.is_dir() && !st.is_file())
}

fn refuse_unless_file(is_dir: bool, is_file: bool) -> Result<()> {
    if is_dir {
        Err(Error::kind(ErrorKind::IsADirectory))
    } else if is_file {
        Ok(())
    } else {
        Err(Error::new(ErrorKind::NotAFile, "not a regular file"))
    }
}

fn open_file(path: &Path) -> Result<(File, std::fs::Metadata)> {
    let st = sys::stat(path, true)?;
    refuse_unless_file(st.is_dir(), st.is_file())?;
    let nonblock = rustix::fs::OFlags::NONBLOCK;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nonblock.bits().to_i32())
        .open(path)?; // NOSONAR
    let meta = file.metadata()?;
    refuse_unless_file(meta.is_dir(), meta.is_file())?;
    let flags = rustix::fs::fcntl_getfl(&file).map_err(std::io::Error::from)?;
    rustix::fs::fcntl_setfl(&file, flags.difference(nonblock)).map_err(std::io::Error::from)?;
    Ok((file, meta))
}

fn is_regular(f: &File) -> bool {
    f.metadata().is_ok_and(|m| m.is_file())
}

fn download_blocking(
    src: &Path,
    dst: OwnedFd,
    offset: u64,
    progress: &ProgressSink,
    stop: &Stop,
) -> Result<()> {
    let (mut srcf, meta) = open_file(src)?;
    let mut dstf = File::from(dst);
    if offset > 0 {
        srcf.seek(SeekFrom::Start(offset))?;
    }
    if is_regular(&dstf) || offset > 0 {
        dstf.seek(SeekFrom::Start(offset))?;
    }
    copy::copy_fd(
        &srcf,
        &dstf,
        offset,
        Some(meta.len()),
        copy::from_the_start(offset, offset),
        progress,
        stop,
    )?;
    Ok(())
}

fn copy_blocking(
    from: &Path,
    to: &Path,
    opts: &CopyOptions,
    progress: &ProgressSink,
    stop: &Stop,
    case_insensitive: bool,
) -> Result<()> {
    if let Some(dir) = to.parent() {
        leftovers::sweep_once(dir, case_insensitive);
    }
    let st = sys::stat(from, false)?;
    if st.is_dir() {
        return Err(Error::kind(ErrorKind::IsADirectory));
    }
    if !st.is_file() && !st.is_symlink() {
        return Err(Error::new(ErrorKind::NotAFile, "not a regular file"));
    }
    if !opts.replace && sys::stat(to, false).is_ok() {
        return Err(Error::kind(ErrorKind::AlreadyExists));
    }
    let tmp = leftovers::sibling(to, Leftover::Copy);
    let result = write_copy(from, &tmp, &st, opts, progress, stop).and_then(|()| {
        stop.commit(|| {
            if opts.replace {
                std::fs::rename(&tmp, to).map_err(Into::into)
            } else {
                rename_noreplace_compat(&tmp, to)
            }
        })
    });
    if result.is_err() {
        std::fs::remove_file(&tmp).ok();
    }
    result
}

fn write_copy(
    from: &Path,
    tmp: &Path,
    st: &sys::FileStat,
    opts: &CopyOptions,
    progress: &ProgressSink,
    stop: &Stop,
) -> Result<()> {
    if st.is_symlink() {
        std::os::unix::fs::symlink(std::fs::read_link(from)?, tmp)?;
        return Ok(());
    }
    let (src, _) = open_file(from)?;
    let dst = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(st.permissions() & 0o777)
        .open(tmp)?;
    copy::copy_fd(&src, &dst, 0, Some(st.size), true, progress, stop)?;
    if opts.preserve_mtime {
        dst.set_modified(st.mtime)?;
    }
    Ok(())
}

fn hash_file(path: &Path, algorithm: &str, stop: &Stop) -> Result<Vec<u8>> {
    let (file, _) = open_file(path)?;
    match algorithm {
        "sha256" => Ok(hash_reader::<sha2::Sha256>(file, stop)?),
        "sha1" => Ok(hash_reader::<sha1::Sha1>(file, stop)?),
        "md5" => Ok(hash_reader::<md5::Md5>(file, stop)?),
        _ => Err(Error::kind(ErrorKind::Unsupported)),
    }
}

fn hash_reader<D: sha2::Digest>(mut file: impl Read, stop: &Stop) -> std::io::Result<Vec<u8>> {
    let mut hasher = D::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        stop.check()?;
        match file.read(&mut buf) {
            Ok(0) => return Ok(hasher.finalize().to_vec()),
            Ok(n) => hasher.update(buf.get(..n).unwrap_or_default()),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

fn normalise_algorithm(name: &str) -> String {
    name.chars()
        .filter(|c| *c != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

fn read_retrying(
    max: usize,
    mut read: impl FnMut(&mut [u8]) -> std::io::Result<usize>,
) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; max.min(16 << 20)];
    loop {
        match read(&mut buf) {
            Ok(n) => {
                buf.truncate(n);
                return Ok(buf);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

struct LocalReader {
    file: Arc<File>,
    size: u64,
}

#[async_trait]
impl ReadHandle for LocalReader {
    fn size(&self) -> Option<u64> {
        Some(self.size)
    }

    async fn read_at(&self, offset: u64, max: usize) -> Result<Vec<u8>> {
        let file = Arc::clone(&self.file);
        blocking(move || read_retrying(max, |buf| file.read_at(buf, offset)).map_err(Into::into)).await
    }

    async fn read_ahead(&self, offset: u64, bytes: u64) -> Result<()> {
        sys::advise_willneed(&self.file, offset, bytes);
        Ok(())
    }
}

async fn read_file(path: PathBuf) -> Result<Box<dyn ReadHandle>> {
    blocking(move || {
        let (file, meta) = open_file(&path)?; // NOSONAR
        Ok(LocalReader {
            file: Arc::new(file),
            size: meta.len(),
        })
    })
    .await
    .map(|reader| -> Box<dyn ReadHandle> { Box::new(reader) })
}

#[async_trait]
impl Provider for LocalProvider {
    fn capabilities(&self) -> Capabilities {
        self.caps.clone()
    }

    async fn list(&self, dir: &VPath, _lane: Lane, out: mpsc::Sender<Vec<Entry>>) -> Result<()> {
        let real = self.real_path(dir);
        let permit = self.permit().await?;
        let (builder, batch) = (Arc::clone(&self.builder), self.batch);
        let ci = self.caps.has(cap::CASE_INSENSITIVE);
        blocking(move || {
            let _permit = permit;
            list_blocking(&real, &builder, batch, ci, &out)
        })
        .await
    }

    async fn stat(&self, path: &VPath, follow: bool, _lane: Lane) -> Result<Entry> {
        let real = self.real_path(path);
        let name = path.name().unwrap_or(b"").to_vec();
        let builder = Arc::clone(&self.builder);
        blocking(move || Ok(builder.stat_entry(&real, &name, follow)?)).await
    }

    async fn file_id(&self, path: &VPath) -> Option<FileId> {
        let real = self.real_path(path);
        let meta = blocking(move || Ok(std::fs::metadata(real)?)).await.ok()?; // NOSONAR
        Some(FileId {
            device: meta.dev(),
            inode: meta.ino(),
        })
    }

    async fn read_link(&self, path: &VPath) -> Result<Vec<u8>> {
        let real = self.real_path(path);
        let target = blocking(move || Ok(std::fs::read_link(real)?)).await?; // NOSONAR
        Ok(target.into_os_string().into_vec())
    }

    async fn make_dir(&self, path: &VPath, exclusive: bool) -> Result<()> {
        self.require_write()?;
        let real = self.real_path(path);
        blocking(move || {
            let made = std::fs::create_dir(&real); // NOSONAR
            match made {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && !exclusive && real.is_dir() => {
                    Ok(())
                }
                other => Ok(other?),
            }
        })
        .await
    }

    async fn make_file(&self, path: &VPath) -> Result<()> {
        self.require_write()?;
        let real = self.real_path(path);
        blocking(move || {
            OpenOptions::new().write(true).create_new(true).open(real)?; // NOSONAR
            Ok(())
        })
        .await
    }

    async fn remove_file(&self, path: &VPath) -> Result<()> {
        self.require_write()?;
        if path.is_root() {
            return Err(Error::kind(ErrorKind::IsADirectory));
        }
        let real = self.real_path(path);
        blocking(move || Ok(std::fs::remove_file(real)?)).await // NOSONAR
    }

    async fn remove_dir(&self, path: &VPath) -> Result<()> {
        self.require_write()?;
        if path.is_root() {
            return Err(Error::kind(ErrorKind::PermissionDenied));
        }
        let real = self.real_path(path);
        blocking(move || Ok(std::fs::remove_dir(real)?)).await // NOSONAR
    }

    async fn rename(&self, from: &VPath, to: &VPath, mode: RenameMode) -> Result<()> {
        self.require_write()?;
        if from.is_root() || to.is_root() {
            return Err(Error::kind(ErrorKind::InvalidArgument));
        }
        let (a, b) = (self.real_path(from), self.real_path(to));
        let ci = self.caps.has(cap::CASE_INSENSITIVE);
        blocking(move || rename_blocking(&a, &b, mode, ci)).await
    }

    async fn set_attributes(&self, path: &VPath, changes: AttributeChanges) -> Result<()> {
        self.require_write()?;
        if changes.mode.is_some() {
            self.require_cap(cap::PERMISSIONS)?;
        }
        if changes.modified.is_some() {
            self.require_cap(cap::SET_MTIME)?;
        }
        let real = self.real_path(path);
        blocking(move || {
            if sys::stat(&real, false)?.is_symlink() {
                return Err(Error::kind(ErrorKind::Unsupported));
            }
            if let Some(mode) = changes.mode {
                let permissions = std::fs::Permissions::from_mode(mode & 0o7777);
                std::fs::set_permissions(&real, permissions)?; // NOSONAR
            }
            if let Some(t) = changes.modified {
                sys::set_mtime(&real, t)?;
            }
            Ok(())
        })
        .await
    }

    async fn make_symlink(&self, target: &[u8], link: &VPath) -> Result<()> {
        self.require_write()?;
        self.require_cap(cap::SYMLINKS)?;
        if target.is_empty() {
            return Err(Error::kind(ErrorKind::InvalidArgument));
        }
        let target = OsStr::from_bytes(target).to_owned();
        let real = self.real_path(link);
        blocking(move || Ok(std::os::unix::fs::symlink(target, real)?)).await
    }

    async fn make_hardlink(&self, existing: &VPath, new_path: &VPath) -> Result<()> {
        self.require_write()?;
        self.require_cap(cap::HARDLINKS)?;
        let (a, b) = (self.real_path(existing), self.real_path(new_path));
        blocking(move || Ok(std::fs::hard_link(a, b)?)).await // NOSONAR
    }

    async fn open_read(&self, path: &VPath, _lane: Lane) -> Result<Box<dyn ReadHandle>> {
        read_file(self.real_path(path)).await
    }

    async fn open_local(&self, path: &VPath) -> Result<Option<OwnedFd>> {
        let real = self.real_path(path);
        blocking(move || {
            let (file, _) = open_file(&real)?; // NOSONAR
            Ok(Some(OwnedFd::from(file)))
        })
        .await
    }

    async fn open_local_write(&self, path: &VPath, opts: &WriteOptions) -> Result<Option<OwnedFd>> {
        self.require_write()?;
        let real = self.real_path(path);
        let opts = opts.clone();
        stoppable(move |stop| {
            let mut file = stop.commit(|| open_for_upload(&real, &opts))?;
            if opts.disposition == Disposition::Resume {
                position_for_resume(&mut file, opts.offset)?;
            }
            Ok(Some(OwnedFd::from(file)))
        })
        .await
    }

    async fn upload_from(
        &self,
        src: OwnedFd,
        dst: &VPath,
        opts: WriteOptions,
        progress: ProgressSink,
    ) -> Result<()> {
        self.require_write()?;
        let real = self.real_path(dst);
        let permit = self.permit().await?;
        stoppable(move |stop| {
            let _permit = permit;
            upload_blocking(src, &real, &opts, &progress, stop)
        })
        .await
    }

    async fn download_into(
        &self,
        src: &VPath,
        dst: OwnedFd,
        opts: ReadOptions,
        progress: ProgressSink,
    ) -> Result<()> {
        let real = self.real_path(src);
        let permit = self.permit().await?;
        stoppable(move |stop| {
            let _permit = permit;
            download_blocking(&real, dst, opts.offset, &progress, stop)
        })
        .await
    }

    async fn server_copy(
        &self,
        from: &VPath,
        to: &VPath,
        opts: CopyOptions,
        progress: ProgressSink,
    ) -> Result<()> {
        self.require_write()?;
        if from == to || from.is_root() || to.is_root() {
            return Err(Error::kind(ErrorKind::InvalidArgument));
        }
        let (a, b) = (self.real_path(from), self.real_path(to));
        let ci = self.caps.has(cap::CASE_INSENSITIVE);
        let permit = self.permit().await?;
        stoppable(move |stop| {
            let _permit = permit;
            copy_blocking(&a, &b, &opts, &progress, stop, ci)
        })
        .await
    }

    async fn checksum(&self, path: &VPath, algorithm: &str) -> Result<Vec<u8>> {
        let algorithm = normalise_algorithm(algorithm);
        if !matches!(algorithm.as_str(), "sha256" | "sha1" | "md5") {
            return Err(Error::kind(ErrorKind::Unsupported));
        }
        let real = self.real_path(path);
        let permit = self.permit().await?;
        stoppable(move |stop| {
            let _permit = permit;
            hash_file(&real, &algorithm, stop)
        })
        .await
    }

    async fn space(&self, dir: &VPath) -> Result<SpaceInfo> {
        let real = self.real_path(dir);
        blocking(move || {
            let v = sys::statvfs(&real)?;
            Ok(SpaceInfo {
                free: v.free,
                total: v.total,
                used: v.used,
            })
        })
        .await
    }

    async fn sync(&self, path: &VPath) -> Result<()> {
        let real = self.real_path(path);
        blocking(move || Ok(sys::sync_entry(&real)?)).await
    }
}

#[cfg(test)]
mod tests;
