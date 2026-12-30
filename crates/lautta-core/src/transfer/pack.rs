// SPDX-License-Identifier: LGPL-2.1-or-later

use super::exec::{
    cleanup_temp, commit, keep_both, keeps_room, remove_if_exists, stat_dst, temp_path, ItemEnv, ItemJob,
    Outcome,
};
use super::model::Packing;
use crate::compress::{compress, ArchiveKind, CompressOptions, Sink};
use crate::entry::cap;
use crate::error::{Error, ErrorKind, Result};
use crate::ops::PlanItem;
use crate::provider::{no_progress, Disposition, Lane, ProgressSink, RenameMode, WriteOptions};
use crate::room::{Guarded, Share};
use crate::vpath::VPath;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub(super) async fn run(env: &ItemEnv, job: &ItemJob) -> Result<Outcome> {
    let plan = &job.plan;
    let packing = env
        .options
        .packing
        .as_ref()
        .ok_or_else(|| Error::new(ErrorKind::Internal, "nothing to compress"))?;
    if packing.lost_its_password() {
        return Err(Error::kind(ErrorKind::PasswordRequired));
    }
    let uses_room = Arc::new(env.room.running(plan.size.unwrap_or(0), true));
    let part = temp_path(&plan.dst, &job.temp_name)?;
    if !job.fresh {
        remove_if_exists(&*env.dst, &part).await?;
    }
    match stat_dst(env, &plan.dst.path).await {
        Ok(None) => {}
        Ok(Some(_)) | Err(None) => return keep_both(env, plan).await,
        Err(Some(e)) => return Err(e),
    }
    write(env, packing, job, &part, uses_room).await?;
    commit(env, true)?;
    let placed = env.dst.rename(&part, &plan.dst.path, RenameMode::NoReplace).await;
    match placed {
        Err(e) if e.kind == ErrorKind::AlreadyExists => {
            cleanup_temp(&*env.dst, job).await;
            commit(env, false)?;
            keep_both(env, plan).await
        }
        placed => placed.map(|()| Outcome::Done),
    }
}

async fn write(
    env: &ItemEnv,
    packing: &Packing,
    job: &ItemJob,
    part: &VPath,
    uses_room: Arc<Share>,
) -> Result<()> {
    let size = job.plan.size.unwrap_or(0);
    let opts = CompressOptions {
        uses_room: Some(uses_room),
        ..options(env, packing, job)
    };
    let wire = WriteOptions {
        disposition: Disposition::Create,
        lane: Lane::Stream,
        ..WriteOptions::default()
    };
    if let Some(fd) = env.dst.open_local_write(part, &wire).await? {
        let (file, sources) = (File::from(fd), &packing.sources);
        let packed = if keeps_room(env) {
            env.room.fits_beside_the_trash(file.as_fd(), size).await?;
            compress(&*env.resolver, sources, env.room.guard(file, 0)?, &opts).await
        } else {
            compress(&*env.resolver, sources, file, &opts).await
        };
        return packed.map(|_| ());
    }
    let packed = match packed_first(env, packing, size).await {
        Some(file) => pack_then_upload(env, packing, &opts, part, wire, file).await?,
        None => upload_while_packing(env, packing, &opts, part, wire).await?,
    };
    arrived_whole(env, part, packed).await
}

async fn packed_first(env: &ItemEnv, packing: &Packing, need: u64) -> Option<Guarded<File>> {
    let only_whole = packing.kind == ArchiveKind::SevenZ;
    if !only_whole && env.dst.known_capabilities().await.has(cap::RESUME_UPLOAD) {
        return None;
    }
    let dir = env.scratch_dir.clone();
    let file = tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dir)?;
        tempfile::tempfile_in(dir)
    });
    let file = file.await.ok()?.ok()?;
    env.room.fits_beside_the_trash(file.as_fd(), need).await.ok()?;
    env.room.guard(file, if only_whole { 0 } else { need }).ok()
}

async fn pack_then_upload(
    env: &ItemEnv,
    packing: &Packing,
    opts: &CompressOptions,
    part: &VPath,
    wire: WriteOptions,
    file: Guarded<File>,
) -> Result<u64> {
    let total = opts.total_hint.unwrap_or(0);
    let report = Arc::clone(&env.progress);
    let opts = CompressOptions {
        progress: Arc::new(move |done, _| report(done / 2, Some(total))),
        ..opts.clone()
    };
    let packed = file.get_ref().try_clone()?;
    compress(&*env.resolver, &packing.sources, file, &opts).await?;
    let size = packed.metadata()?.len();
    let report = Arc::clone(&env.progress);
    let progress: ProgressSink = Arc::new(move |done, _| report(second_half(done, size, total), Some(total)));
    let wire = WriteOptions {
        size: Some(size),
        ..wire
    };
    env.dst.upload_from(packed.into(), part, wire, progress).await?;
    Ok(size)
}

fn second_half(done: u64, size: u64, total: u64) -> u64 {
    let half = total / 2;
    let share = u128::from(done)
        .saturating_mul(u128::from(total.saturating_sub(half)))
        .checked_div(u128::from(size.max(1)))
        .unwrap_or(0);
    half.saturating_add(
        u64::try_from(share)
            .unwrap_or(u64::MAX)
            .min(total.saturating_sub(half)),
    )
}

async fn upload_while_packing(
    env: &ItemEnv,
    packing: &Packing,
    opts: &CompressOptions,
    part: &VPath,
    wire: WriteOptions,
) -> Result<u64> {
    let (read_end, write_end) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?;
    let count = Arc::new(AtomicU64::new(0));
    let sink = Counted {
        inner: File::from(write_end),
        count: Arc::clone(&count),
    };
    let (packed, uploaded) = tokio::join!(
        compress(&*env.resolver, &packing.sources, sink, opts),
        env.dst.upload_from(read_end, part, wire, no_progress()),
    );
    uploaded.and(packed)?;
    Ok(count.load(Ordering::Acquire))
}

struct Counted {
    inner: File,
    count: Arc<AtomicU64>,
}

impl Write for Counted {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.count.fetch_add(n as u64, Ordering::AcqRel);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Sink for Counted {}

async fn arrived_whole(env: &ItemEnv, part: &VPath, packed: u64) -> Result<()> {
    match stat_dst(env, part).await {
        Err(None) => Ok(()),
        Err(Some(e)) => Err(e),
        Ok(found) if found.as_ref().and_then(|e| e.size) == Some(packed) => Ok(()),
        Ok(_) => Err(Error::new(
            ErrorKind::Io,
            "the server did not keep the whole archive",
        )),
    }
}

fn options(env: &ItemEnv, packing: &Packing, job: &ItemJob) -> CompressOptions {
    CompressOptions {
        total_hint: job.plan.size,
        spool_dir: Some(env.scratch_dir.clone()),
        room: env.room.clone(),
        progress: Arc::clone(&env.progress),
        password: packing.password.clone(),
        writing: being_written(&job.plan, &job.temp_name),
        ..CompressOptions::new(packing.kind)
    }
}

fn being_written(plan: &PlanItem, temp_name: &[u8]) -> Vec<Vec<u8>> {
    let name = plan.dst.name().unwrap_or_default();
    vec![name.to_vec(), temp_name.to_vec()]
}

#[cfg(test)]
mod tests {
    use super::super::exec::own_temp_name;
    use super::super::model::TransferOptions;
    use super::*;
    use crate::entry::{Capabilities, Kind};
    use crate::ops::OperationKind;
    use crate::provider::local::LocalProvider;
    use crate::provider::memory::MemoryProvider;
    use crate::provider::{Provider, StaticResolver};
    use crate::room::{Claim, Need, Room, PHONE};
    use crate::sys::VfsInfo;
    use crate::uri::Uri;
    use std::sync::Mutex;

    const STREAMS: &[&str] = &[cap::WRITE, cap::RESUME_UPLOAD];
    const ONLY_WHOLE: &[&str] = &[cap::WRITE];

    type Reports = Arc<Mutex<Vec<(u64, Option<u64>)>>>;

    struct Desk {
        env: ItemEnv,
        job: ItemJob,
        server: MemoryProvider,
        reports: Reports,
        dir: tempfile::TempDir,
    }

    fn free(bytes: u64) -> Room {
        Room::new(
            1,
            Arc::new(move |_| {
                Ok(VfsInfo {
                    free: bytes,
                    total: 1 << 40,
                    used: 0,
                    read_only: false,
                    name_max: 255,
                })
            }),
        )
    }

    fn noise(len: usize) -> Vec<u8> {
        let mut seed = 99u64;
        (0..len)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                ((seed >> 24) & 0xFF) as u8
            })
            .collect()
    }

    fn desk(kind: ArchiveKind, server: MemoryProvider, room: Room) -> Desk {
        let dir = tempfile::tempdir().unwrap();
        let phone = MemoryProvider::default();
        phone.add_file("f.bin", &noise(300_000), 0);
        let phone: Arc<dyn Provider> = Arc::new(phone);
        let nas: Arc<dyn Provider> = Arc::new(server.clone());
        let resolver = StaticResolver::default()
            .with("phone", Arc::clone(&phone))
            .with("nas", Arc::clone(&nas));
        let source = Uri::parse("lautta://phone/f.bin").unwrap();
        let name = format!("out{}", kind.extension());
        let reports = Reports::default();
        let seen = Arc::clone(&reports);
        let env = ItemEnv {
            src: phone,
            dst: nas,
            resolver: Arc::new(resolver),
            same_location: false,
            op: OperationKind::Compress,
            options: TransferOptions {
                packing: Some(Box::new(Packing::new(vec![source.clone()], kind, None))),
                ..TransferOptions::default()
            },
            scratch_dir: dir.path().join("scratch"),
            room,
            trasher: None,
            progress: Arc::new(move |done, total| seen.lock().unwrap().push((done, total))),
            commit: Arc::new(|_| true),
            waiting: Arc::new(|_| ()),
            placed: Arc::new(|_| {}),
            checked: Arc::new(|_| {}),
            server_copies: crate::transfer::exec::ServerCopies::default(),
        };
        let plan = PlanItem {
            src: source,
            dst: Uri::parse(&format!("lautta://nas/{name}")).unwrap(),
            kind: Kind::File,
            size: Some(300_000),
            mtime_ms: None,
            mode: None,
            link_target: None,
            conflict: None,
            proposed_name: None,
            resolution: None,
            keep_source: false,
            failure: None,
        };
        Desk {
            env,
            job: ItemJob {
                temp_name: own_temp_name(name.as_bytes()),
                plan,
                fresh: true,
                children_planned: false,
                placed: false,
            },
            server,
            reports,
            dir,
        }
    }

    fn server(caps: &[&str]) -> MemoryProvider {
        MemoryProvider::new(Capabilities::with(caps)).emptying_uploads_of_unknown_size()
    }

    #[tokio::test]
    async fn a_server_that_takes_only_whole_files_gets_the_archive_with_its_size() {
        for kind in [ArchiveKind::Zip, ArchiveKind::TarGz, ArchiveKind::SevenZ] {
            let d = desk(kind, server(ONLY_WHOLE), free(1 << 40));
            assert_eq!(run(&d.env, &d.job).await.unwrap(), Outcome::Done);
            let name = format!("out{}", kind.extension());
            assert_eq!(d.server.paths(), std::slice::from_ref(&name));
            let size = d.server.read_file(&name).unwrap().len();
            assert!(size > 300_000, "{name} is complete: {size}");
        }
    }

    #[tokio::test]
    async fn a_7z_goes_up_with_its_size_even_where_files_can_stream() {
        let d = desk(ArchiveKind::SevenZ, server(STREAMS), free(1 << 40));
        assert_eq!(run(&d.env, &d.job).await.unwrap(), Outcome::Done);
        assert!(d.server.read_file("out.7z").unwrap().len() > 300_000);
    }

    #[tokio::test]
    async fn an_archive_that_did_not_arrive_whole_fails() {
        let d = desk(ArchiveKind::Zip, server(STREAMS), free(1 << 40));
        assert_eq!(run(&d.env, &d.job).await.unwrap_err().kind, ErrorKind::Io);
        assert!(
            !d.server.exists("out.zip"),
            "no empty archive under the final name"
        );
    }

    #[tokio::test]
    async fn a_place_that_streams_gets_the_archive_without_a_copy_on_the_phone() {
        let d = desk(
            ArchiveKind::Zip,
            MemoryProvider::new(Capabilities::with(STREAMS)),
            free(1 << 40),
        );
        assert_eq!(run(&d.env, &d.job).await.unwrap(), Outcome::Done);
        assert!(d.server.read_file("out.zip").unwrap().len() > 300_000);
        assert!(!d.env.scratch_dir.exists());
    }

    #[tokio::test]
    async fn without_room_on_the_phone_a_zip_streams_and_a_7z_says_so() {
        let plain = || MemoryProvider::new(Capabilities::with(ONLY_WHOLE));
        let d = desk(ArchiveKind::Zip, plain(), free(299_999));
        assert_eq!(run(&d.env, &d.job).await.unwrap(), Outcome::Done);
        assert!(d.server.read_file("out.zip").unwrap().len() > 300_000);
        let d = desk(ArchiveKind::SevenZ, plain(), free(0));
        assert_eq!(run(&d.env, &d.job).await.unwrap_err().kind, ErrorKind::NoSpace);
    }

    #[tokio::test]
    async fn packing_is_the_first_half_of_the_progress_and_uploading_the_second() {
        let d = desk(ArchiveKind::Zip, server(ONLY_WHOLE), free(1 << 40));
        run(&d.env, &d.job).await.unwrap();
        let reports = d.reports.lock().unwrap().clone();
        assert!(reports.iter().all(|r| r.1 == Some(300_000)), "{reports:?}");
        let done: Vec<u64> = reports.iter().map(|r| r.0).collect();
        assert!(done.is_sorted(), "{done:?}");
        assert!(done.contains(&150_000), "{done:?}");
        assert_eq!(done.last(), Some(&300_000));
    }

    fn on_the_phone(kind: ArchiveKind, room: Room) -> Desk {
        let mut d = desk(kind, server(ONLY_WHOLE), room);
        d.env.dst = Arc::new(LocalProvider::new(d.dir.path().to_path_buf()).with_capability(cap::TRASH));
        d
    }

    async fn waiting<T>(mut it: std::pin::Pin<&mut impl std::future::Future<Output = T>>) -> bool {
        std::future::poll_fn(|cx| std::task::Poll::Ready(it.as_mut().poll(cx).is_pending())).await
    }

    async fn borrow(room: &Room, bytes: u64, free: u64) -> Result<Option<Arc<Claim>>> {
        let need = Need::until_the_original_goes(bytes);
        room.try_claim(PHONE, need, || async { Ok((free, 1 << 40)) })
            .await
    }

    #[tokio::test]
    async fn an_archive_on_the_phone_starts_beside_the_trash_when_both_fit() {
        let room = free(400_002);
        let d = on_the_phone(ArchiveKind::Zip, room.clone());
        let _trashing = borrow(&room, 100_001, 400_002).await.unwrap().unwrap();
        assert_eq!(run(&d.env, &d.job).await.unwrap(), Outcome::Done);
        assert!(d.dir.path().join("out.zip").exists());
    }

    #[tokio::test(start_paused = true)]
    async fn an_archive_waits_for_the_trash_only_where_it_needs_room_on_the_phone() {
        let room = || free(400_001);
        let to_a_server = |kind, room| desk(kind, server(ONLY_WHOLE), room);
        let (zip, scratch) = (room(), room());
        for (d, room) in [
            (on_the_phone(ArchiveKind::Zip, zip.clone()), zip),
            (to_a_server(ArchiveKind::SevenZ, scratch.clone()), scratch),
        ] {
            let trashing = borrow(&room, 100_001, 400_001).await.unwrap().unwrap();
            let mut packing = Box::pin(run(&d.env, &d.job));
            let ended = tokio::time::timeout(std::time::Duration::from_secs(1), packing.as_mut()).await;
            assert!(ended.is_err(), "{ended:?}");
            drop(trashing);
            assert_eq!(packing.await.unwrap(), Outcome::Done);
        }
        let room = room();
        let d = desk(
            ArchiveKind::Zip,
            MemoryProvider::new(Capabilities::with(STREAMS)),
            room.clone(),
        );
        let _trashing = borrow(&room, 100_001, 400_001).await.unwrap().unwrap();
        assert_eq!(run(&d.env, &d.job).await.unwrap(), Outcome::Done);
    }

    #[tokio::test]
    async fn a_canceled_archive_may_give_its_space_back_until_its_file_is_closed() {
        for to_the_phone in [true, false] {
            let (reached, parked) = std::sync::mpsc::channel();
            let (release, released) = std::sync::mpsc::channel();
            let park = Mutex::new(Some((reached, released)));
            let probe = move |fd: std::os::fd::BorrowedFd<'_>| {
                let file = File::from(fd.try_clone_to_owned().unwrap());
                let written = file.metadata().unwrap();
                let park = park.lock().unwrap().take_if(|_| written.len() >= 4 << 20);
                if let Some((reached, released)) = park {
                    reached.send(()).ok();
                    released.recv().ok();
                }
                Ok(VfsInfo {
                    free: 1 << 40,
                    total: 1 << 40,
                    used: 0,
                    read_only: false,
                    name_max: 255,
                })
            };
            let room = Room::new(1, Arc::new(probe));
            let mut d = if to_the_phone {
                on_the_phone(ArchiveKind::TarGz, room.clone())
            } else {
                desk(ArchiveKind::TarGz, server(ONLY_WHOLE), room.clone())
            };
            let phone = MemoryProvider::default();
            phone.add_file("f.bin", &noise(6 << 20), 0);
            d.env.resolver = Arc::new(StaticResolver::default().with("phone", Arc::new(phone)));
            let packing = tokio::spawn(async move { run(&d.env, &d.job).await.map(|_| ()) });
            tokio::task::spawn_blocking(move || parked.recv())
                .await
                .unwrap()
                .unwrap();
            packing.abort();
            assert!(packing.await.unwrap_err().is_cancelled());
            assert!(borrow(&room, 299_999, 0).await.unwrap().is_none());
            borrow(&room, 300_000, 0).await.unwrap_err();
            let need = Need::until_the_original_goes(1);
            let mut film = Box::pin(room.claim(PHONE, need, || async { Ok((0, 1 << 40)) }));
            assert!(waiting(film.as_mut()).await);
            release.send(()).unwrap();
            assert_eq!(film.await.err().map(|e| e.kind), Some(ErrorKind::NoSpace));
        }
    }

    #[test]
    fn uploading_covers_the_rest_of_the_progress() {
        assert_eq!(second_half(0, 10, 101), 50);
        assert_eq!(second_half(5, 10, 101), 75);
        assert_eq!(second_half(10, 10, 101), 101);
        assert_eq!(second_half(20, 10, 101), 101, "never past the end");
        assert_eq!(second_half(0, 0, 100), 50, "nothing to upload");
        assert_eq!(second_half(u64::MAX, u64::MAX, u64::MAX), u64::MAX);
    }
}
