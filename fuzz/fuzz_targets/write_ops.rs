// SPDX-License-Identifier: LGPL-2.1-or-later
#![no_main]

use std::collections::{HashMap, HashSet};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use lautta_core::app::{Core, Started};
use lautta_core::app_operations::StartOptions;
use lautta_core::app_transfers::choice_name;
use lautta_core::bridge::BridgeConfig;
use lautta_core::compress::{ArchiveKind, CompressOptions};
use lautta_core::entry::Kind;
use lautta_core::locations::{LocationRegistry, LocationStatus};
use lautta_core::ops::{Conflict, ConflictChoice, OperationKind, Plan};
use lautta_core::paths::AppPaths;
use lautta_core::provider::{list_all, Lane};
use lautta_core::settings::Settings;
use lautta_core::transfer::{ItemState, TransferId, TransferItem, TransferState, WaitReason};
use lautta_core::trash::now_secs;
use lautta_core::Uri;
use libfuzzer_sys::arbitrary::{self, Arbitrary, Unstructured};
use libfuzzer_sys::fuzz_target;
use netvfs_bridge_proto::fake::{FakeBridge, JobFailure, Listener};
use tempfile::TempDir;
use tokio::signal::unix::{signal, SignalKind};
use tokio::task::JoinHandle;

const GUARD: Duration = Duration::from_secs(20);
const MAX_OPS: usize = 32;
const OP_BYTES: usize = 4;
const MAX_CALLS: u8 = 8;
const SUMMARY_ROUNDS: usize = 3;
const FAIL_STEP: u64 = 256;
const DOCUMENTS: &str = "user-documents";
const DOWNLOADS: &str = "user-downloads";
const SERVER: &str = "nv-account:1";
const ON_BRIDGE: &str = "account:1";
const ROOTS: [&str; 3] = [DOCUMENTS, DOWNLOADS, SERVER];
const CHUNK: usize = 512;
const NEW_NAMES: [&[u8]; 5] = [b"r.txt", b"a.txt", b"d", b"n e w", b"b.bin"];
const ARCHIVES: [ArchiveKind; 4] = [
    ArchiveKind::Zip,
    ArchiveKind::TarGz,
    ArchiveKind::SevenZ,
    ArchiveKind::TarXz,
];
const SEED: [(&str, &str, usize); 10] = [
    (DOCUMENTS, "a.txt", 5),
    (DOCUMENTS, "b.bin", 48_000),
    (DOCUMENTS, "empty", 0),
    (DOCUMENTS, "d/c.txt", 700),
    (DOCUMENTS, "d/e/f.txt", 9_000),
    (DOWNLOADS, "a.txt", 11),
    (DOWNLOADS, "d/c.txt", 300),
    (SERVER, "a.txt", 17),
    (SERVER, "s.txt", 6_000),
    (SERVER, "d/t.bin", 40_000),
];

#[derive(Debug)]
enum Op {
    Copy {
        from: u8,
        to: u8,
        stall: bool,
        answer: u8,
    },
    Move {
        from: u8,
        to: u8,
        stall: bool,
        answer: u8,
    },
    Rename {
        item: u8,
        name: u8,
    },
    Delete {
        item: u8,
    },
    Restore {
        item: u8,
    },
    Compress {
        from: u8,
        kind: u8,
    },
    Extract {
        archive: u8,
        answer: u8,
    },
    Pause(u8),
    Resume(u8),
    Cancel(u8),
    Retry(u8),
    Answer {
        job: u8,
        choice: u8,
        all: bool,
    },
    Wait(u8),
    Calls(u8),
    Fail {
        what: u8,
        after: u8,
    },
    Hold,
    Release,
    Settings {
        summaries: bool,
        verify: bool,
        trash: bool,
    },
}

impl Op {
    fn decode(code: u8, a: u8, b: u8, c: u8) -> Op {
        let on = |byte: u8| byte & 1 == 1;
        match code % 18 {
            0 => Op::Copy {
                from: a,
                to: b,
                stall: on(c),
                answer: c >> 1,
            },
            1 => Op::Move {
                from: a,
                to: b,
                stall: on(c),
                answer: c >> 1,
            },
            2 => Op::Rename { item: a, name: b },
            3 => Op::Delete { item: a },
            4 => Op::Restore { item: a },
            5 => Op::Compress { from: a, kind: b },
            6 => Op::Extract {
                archive: a,
                answer: b,
            },
            7 => Op::Pause(a),
            8 => Op::Resume(a),
            9 => Op::Cancel(a),
            10 => Op::Retry(a),
            11 => Op::Answer {
                job: a,
                choice: b,
                all: on(c),
            },
            12 => Op::Wait(a),
            13 => Op::Calls(a),
            14 => Op::Hold,
            15 => Op::Release,
            16 => Op::Fail { what: a, after: b },
            _ => Op::Settings {
                summaries: on(a),
                verify: on(b),
                trash: on(c),
            },
        }
    }
}

#[derive(Debug)]
struct Ops(Vec<Op>);

impl<'a> Arbitrary<'a> for Ops {
    fn arbitrary(u: &mut Unstructured<'a>) -> arbitrary::Result<Self> {
        let bytes = u.bytes(u.len())?;
        Ok(Self(
            bytes
                .chunks_exact(OP_BYTES)
                .take(MAX_OPS)
                .map(|op| Op::decode(op[0], op[1], op[2], op[3]))
                .collect(),
        ))
    }
}

enum Work {
    Transfer(TransferId),
    Compress {
        task: Option<JoinHandle<lautta_core::Result<Uri>>>,
        made: Option<lautta_core::Result<Uri>>,
        cancel: Arc<AtomicBool>,
    },
}

struct Job {
    work: Work,
    kind: OperationKind,
    reads: Vec<Uri>,
    writes: Vec<Uri>,
    before: Vec<(Uri, Vec<u8>)>,
    open: bool,
    settled: HashSet<u32>,
}

struct World {
    core: Arc<Core>,
    fake: FakeBridge,
    jobs: Vec<Job>,
    floor: HashMap<Vec<u8>, usize>,
    known: HashMap<Vec<u8>, String>,
    archives: u32,
    held: bool,
    raced: Vec<(Vec<u8>, usize)>,
    _listener: Listener,
    _home: TempDir,
}

async fn guard<F: std::future::Future>(what: &str, f: F) -> F::Output {
    tokio::time::timeout(GUARD, f)
        .await
        .unwrap_or_else(|_| panic!("HUNG: {what} for {GUARD:?}"))
}

fn pick<T: Clone>(from: &[T], i: u8) -> Option<T> {
    (!from.is_empty()).then(|| from[usize::from(i) % from.len()].clone())
}

fn bytes(tag: &str, len: usize) -> Vec<u8> {
    let mut out = tag.as_bytes().to_vec();
    out.truncate(len);
    let salt = tag.len();
    out.extend((out.len()..len).map(|i| (i.wrapping_mul(31).wrapping_add(salt) % 251) as u8));
    out
}

fn is_temporary(name: &[u8]) -> bool {
    name.starts_with(b".lautta-")
        || (name.starts_with(b".") && (name.ends_with(b".partial") || name.ends_with(b".lautta-part")))
}

fn is_archive(name: &[u8]) -> bool {
    ARCHIVES
        .iter()
        .any(|kind| name.ends_with(kind.extension().as_bytes()))
}

fn without_keep_both_numbers(name: &[u8]) -> Vec<u8> {
    let mut plain = Vec::with_capacity(name.len());
    let mut at = 0;
    while at < name.len() {
        let digits = name[at + 1..].iter().take_while(|b| b.is_ascii_digit()).count();
        let after = at + 1 + digits;
        if name[at] == b' ' && digits > 0 && name.get(after).is_none_or(|b| *b == b'.') {
            at = after;
        } else {
            plain.push(name[at]);
            at += 1;
        }
    }
    plain
}

fn lifted(uri: &Uri, depth: usize) -> Uri {
    let mut lifted = uri.clone();
    while lifted.path.depth() > depth {
        match lifted.parent() {
            Some(parent) => lifted = parent,
            None => break,
        }
    }
    lifted
}

fn same_or_keep_both_twin(x: &Uri, y: &Uri) -> bool {
    let depth = x.path.depth().min(y.path.depth());
    let (x, y) = (lifted(x, depth), lifted(y, depth));
    match (x.name(), y.name()) {
        (Some(a), Some(b)) => {
            x.parent() == y.parent() && without_keep_both_numbers(a) == without_keep_both_numbers(b)
        }
        _ => x == y,
    }
}

fn touches(a: &[Uri], b: &[Uri]) -> bool {
    a.iter().any(|x| b.iter().any(|y| same_or_keep_both_twin(x, y)))
}

fn loses_what_it_replaces(choice: ConflictChoice) -> bool {
    !matches!(
        choice,
        ConflictChoice::Skip | ConflictChoice::KeepBoth | ConflictChoice::Merge
    )
}

fn offered(conflict: &Conflict) -> Vec<ConflictChoice> {
    conflict
        .choices
        .iter()
        .copied()
        .filter(|c| *c != ConflictChoice::Resume)
        .collect()
}

fn keeping_everything(conflict: &Conflict) -> ConflictChoice {
    [
        ConflictChoice::KeepBoth,
        ConflictChoice::Skip,
        ConflictChoice::Merge,
    ]
    .into_iter()
    .find(|c| conflict.choices.contains(c))
    .unwrap_or_else(|| panic!("a question offers no way to keep both sides: {conflict:?}"))
}

fn where_it_went(items: &[TransferItem], uri: &Uri) -> Option<(Uri, ItemState, u32)> {
    let item = items
        .iter()
        .filter(|i| uri.is_inside(&i.plan.src))
        .max_by_key(|i| i.plan.src.path.depth())?;
    let rest = uri.path.strip_prefix(&item.plan.src.path)?;
    let dst = Uri::new(
        item.plan.dst.location.clone(),
        item.plan.dst.path.join_path(&rest),
    );
    Some((dst, item.state, item.seq))
}

fn walk_disk(dir: &Path, out: &mut Vec<(Vec<u8>, std::path::PathBuf)>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            walk_disk(&path, out);
        } else {
            out.push((entry.file_name().as_bytes().to_vec(), path));
        }
    }
}

impl World {
    async fn start() -> World {
        let home = match std::fs::metadata("/dev/shm") {
            Ok(m) if m.is_dir() => tempfile::tempdir_in("/dev/shm"),
            _ => tempfile::tempdir(),
        }
        .expect("a home folder");
        let fake = FakeBridge::new();
        fake.add_account(1, "sftp", "NAS", "nas.example").await;
        fake.set_chunk_size(CHUNK);
        let mut known = HashMap::new();
        let mut floor = HashMap::new();
        for folder in ["Documents", "Downloads"] {
            std::fs::create_dir_all(home.path().join(folder)).expect("a user folder");
        }
        for (root, path, len) in SEED {
            let data = bytes(&format!("{root}/{path}"), len);
            match root {
                SERVER => fake.put_file(ON_BRIDGE, path.as_bytes(), &data),
                _ => {
                    let folder = if root == DOCUMENTS {
                        "Documents"
                    } else {
                        "Downloads"
                    };
                    let file = home.path().join(folder).join(path);
                    std::fs::create_dir_all(file.parent().expect("a parent")).expect("a seeded folder");
                    std::fs::write(&file, &data).expect("a seeded file");
                }
            }
            known.insert(data.clone(), format!("{root}/{path}"));
            *floor.entry(data).or_insert(0) += 1;
        }
        let paths = AppPaths::new(home.path());
        let listener = fake.listen(&paths.bridge_socket()).expect("the bridge socket");
        let registry = LocationRegistry::with_media_root(paths.clone(), home.path().join("media"));
        let config = BridgeConfig {
            handshake_timeout: None,
            ..BridgeConfig::for_app(&paths)
        };
        let core = Core::open_full(paths, registry, Some(config))
            .await
            .expect("the app starts");
        let mut changed = core.locations.subscribe();
        guard("the server location", async {
            while !core
                .location(SERVER)
                .is_some_and(|l| l.status == LocationStatus::Ready)
            {
                changed.changed().await.expect("the registry lives");
            }
        })
        .await;
        World {
            core,
            fake,
            jobs: Vec::new(),
            floor,
            known,
            archives: 0,
            held: false,
            raced: Vec::new(),
            _listener: listener,
            _home: home,
        }
    }

    fn hold(&mut self, on: bool) {
        self.held = on;
        self.fake.hold_calls(on);
    }

    fn at_work(&self) -> bool {
        self.jobs.iter().filter(|j| j.open).any(|j| match &j.work {
            Work::Transfer(id) => self.core.engine.get(*id).is_some_and(|s| s.state.is_runnable()),
            Work::Compress { task, .. } => task.as_ref().is_some_and(|t| !t.is_finished()),
        })
    }

    async fn calls(&self, more: u8) {
        let wanted = self.fake.calls().len() + usize::from(more % MAX_CALLS) + 1;
        while !self.held && self.at_work() && self.fake.calls().len() < wanted {
            tokio::task::yield_now().await;
        }
    }

    fn fail(&self, what: u8, after: u8) {
        let after = u64::from(after) * FAIL_STEP;
        match what % 3 {
            0 => self.fake.fail_next("Rename", "PermissionDenied", "fuzz"),
            1 => self
                .fake
                .fail_job(JobFailure::new("Upload", after, "NoSpace", "fuzz")),
            _ => self
                .fake
                .fail_job(JobFailure::new("Download", after, "PermissionDenied", "fuzz")),
        }
    }

    fn read(&self, uri: &Uri) -> Option<Vec<u8>> {
        if uri.location == SERVER {
            return self.fake.file(ON_BRIDGE, uri.path.as_bytes());
        }
        let path = self.core.locations.to_local_path(uri)?;
        std::fs::symlink_metadata(&path).ok()?.is_file().then_some(())?;
        std::fs::read(path).ok()
    }

    fn present(&self, uri: &Uri) -> bool {
        if uri.location == SERVER {
            return self.fake.exists(ON_BRIDGE, uri.path.as_bytes());
        }
        self.core
            .locations
            .to_local_path(uri)
            .is_some_and(|path| std::fs::symlink_metadata(path).is_ok())
    }

    fn is_dir(&self, uri: &Uri) -> bool {
        if uri.location == SERVER {
            return self.present(uri) && self.read(uri).is_none();
        }
        self.core
            .locations
            .to_local_path(uri)
            .is_some_and(|path| std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()))
    }

    async fn children(&self, dir: &Uri) -> Vec<(Uri, bool)> {
        let mut out = Vec::new();
        if dir.location == SERVER {
            let provider = self.core.provider(SERVER).expect("the server location");
            let listed = guard(
                "a listing",
                list_all(provider.as_ref(), &dir.path, Lane::Interactive),
            )
            .await;
            for entry in listed.unwrap_or_default() {
                if let Ok(uri) = dir.join(&entry.name) {
                    out.push((uri, entry.kind == Kind::Dir));
                }
            }
        } else if let Some(read) = self
            .core
            .locations
            .to_local_path(dir)
            .and_then(|path| std::fs::read_dir(path).ok())
        {
            for entry in read.flatten() {
                if let Ok(uri) = dir.join(entry.file_name().as_bytes()) {
                    out.push((uri, entry.file_type().is_ok_and(|t| t.is_dir())));
                }
            }
        }
        out.sort();
        out
    }

    async fn below(&self, top: &Uri) -> Vec<(Uri, bool)> {
        let mut out = Vec::new();
        let mut todo = vec![top.clone()];
        while let Some(dir) = todo.pop() {
            for (uri, is_dir) in self.children(&dir).await {
                if is_dir {
                    todo.push(uri.clone());
                }
                out.push((uri, is_dir));
            }
        }
        out.sort();
        out
    }

    async fn files(&self, top: &Uri) -> Vec<(Uri, Vec<u8>)> {
        if let Some(data) = self.read(top) {
            return vec![(top.clone(), data)];
        }
        let mut out = Vec::new();
        for (uri, is_dir) in self.below(top).await {
            if !is_dir {
                if let Some(data) = self.read(&uri) {
                    out.push((uri, data));
                }
            }
        }
        out
    }

    async fn entries(&self) -> (Vec<Uri>, Vec<Uri>) {
        let mut items = Vec::new();
        let mut dirs = Vec::new();
        for root in ROOTS {
            let root = Uri::root(root);
            for (uri, is_dir) in self.below(&root).await {
                if uri.name().is_some_and(is_temporary) {
                    continue;
                }
                if is_dir {
                    dirs.push(uri.clone());
                }
                items.push(uri);
            }
            dirs.push(root);
        }
        (items, dirs)
    }

    fn free(&self, reads: &[Uri], writes: &[Uri]) -> bool {
        !self
            .jobs
            .iter()
            .filter(|j| j.open)
            .any(|j| touches(writes, &j.writes) || touches(writes, &j.reads) || touches(reads, &j.writes))
    }

    async fn may_lose(&mut self, uri: &Uri) {
        for (_, data) in self.files(uri).await {
            if let Some(n) = self.floor.get_mut(&data) {
                *n = n.saturating_sub(1);
            }
        }
    }

    fn must_keep(&mut self, uri: &Uri, data: Vec<u8>) {
        self.known.entry(data.clone()).or_insert_with(|| uri.to_string());
        *self.floor.entry(data).or_insert(0) += 1;
    }

    fn transfer_of(&self, job: u8) -> Option<(usize, TransferId)> {
        let j = usize::from(job) % self.jobs.len().max(1);
        match self.jobs.get(j)?.work {
            Work::Transfer(id) => Some((j, id)),
            Work::Compress { .. } => None,
        }
    }

    async fn settle_summary(&mut self, plan: &mut Plan, answer: u8) {
        let Some(mut answers) = answer.checked_sub(1) else {
            return;
        };
        for _ in 0..SUMMARY_ROUNDS {
            let unresolved = self.core.unresolved_conflicts(plan);
            let Some(first) = unresolved.first() else {
                return;
            };
            let Some(choice) = pick(&offered(&first.conflict), answers & 3) else {
                return;
            };
            answers >>= 2;
            if loses_what_it_replaces(choice) {
                for entry in &unresolved {
                    if let Ok(dst) = Uri::parse(&entry.destination) {
                        self.may_lose(&dst).await;
                    }
                }
            }
            let index = first.index;
            let _ = guard(
                "a summary answer",
                self.core.resolve_plan_conflict(plan, index, choice, true),
            )
            .await;
        }
    }

    async fn begin(&mut self, started: lautta_core::Result<Started>, answer: u8, mut job: Job) {
        let id = match started {
            Ok(Started::Transfer(id)) => id,
            Ok(Started::NeedsSummary(mut plan)) => {
                self.settle_summary(&mut plan, answer).await;
                let options = StartOptions::from_settings(&self.core.settings());
                match guard("a start", self.core.start_plan_with(*plan, options)).await {
                    Ok(id) => id,
                    Err(_) => return,
                }
            }
            Err(_) => return,
        };
        job.work = Work::Transfer(id);
        self.jobs.push(job);
    }

    async fn copy_or_move(&mut self, kind: OperationKind, from: u8, to: u8, stall: bool, answer: u8) {
        let (items, dirs) = self.entries().await;
        let (Some(src), Some(dst)) = (pick(&items, from), pick(&dirs, to)) else {
            return;
        };
        let Some(Ok(target)) = src.name().map(|name| dst.join(name)) else {
            return;
        };
        let reads = vec![src.clone()];
        let writes = match kind {
            OperationKind::Move => vec![src.clone(), target],
            _ => vec![target],
        };
        if !self.free(&reads, &writes) {
            return;
        }
        let job = Job {
            work: Work::Transfer(0),
            kind,
            before: self.files(&src).await,
            reads,
            writes,
            open: true,
            settled: HashSet::new(),
        };
        let started = if stall {
            match guard("a plan", self.core.plan(kind, vec![src], dst)).await {
                Ok(plan) if plan.needs_summary => Ok(Started::NeedsSummary(Box::new(plan))),
                Ok(plan) => {
                    self.hold(true);
                    guard("a start", self.core.start_plan(plan))
                        .await
                        .map(Started::Transfer)
                }
                Err(e) => Err(e),
            }
        } else {
            guard("a copy or move", self.core.copy_or_move(kind, vec![src], dst)).await
        };
        self.begin(started, answer, job).await;
    }

    async fn rename(&mut self, item: u8, name: u8) {
        let (items, _) = self.entries().await;
        let (Some(src), Some(name)) = (pick(&items, item), pick(&NEW_NAMES, name)) else {
            return;
        };
        let Some(Ok(target)) = src.parent().map(|p| p.join(name)) else {
            return;
        };
        let writes = [src.clone(), target];
        if !self.free(&[], &writes) {
            return;
        }
        let before = self.files(&src).await;
        let renamed = guard("a rename", self.core.rename(&src, name)).await;
        let now = renamed.as_ref().unwrap_or(&src);
        if renamed.is_ok() && *now != src {
            assert!(
                !self.present(&src),
                "DISHONEST: {src} was renamed and is still there"
            );
        }
        for (uri, data) in before {
            let rest = uri.path.strip_prefix(&src.path).expect("a file below its top");
            let moved = Uri::new(now.location.clone(), now.path.join_path(&rest));
            assert!(
                self.read(&moved).as_ref() == Some(&data),
                "LOST: {uri} is not at {moved} after a rename ({renamed:?})"
            );
        }
    }

    async fn delete(&mut self, item: u8) {
        let (items, _) = self.entries().await;
        let Some(src) = pick(&items, item) else {
            return;
        };
        let writes = vec![src.clone()];
        if !self.free(&[], &writes) {
            return;
        }
        let for_good = !self.core.deletes_to_trash(&src);
        if for_good {
            self.may_lose(&src).await;
        }
        match guard("a delete", self.core.delete(std::slice::from_ref(&src))).await {
            Ok(Some(id)) => self.jobs.push(Job {
                work: Work::Transfer(id),
                kind: OperationKind::Delete,
                reads: Vec::new(),
                writes,
                before: Vec::new(),
                open: true,
                settled: HashSet::new(),
            }),
            Ok(None) => assert!(
                !self.present(&src),
                "DISHONEST: {src} was deleted and is still there"
            ),
            Err(_) => {}
        }
    }

    async fn restore(&mut self, item: u8) {
        let Ok(trashed) = self.core.trash_entries(now_secs()) else {
            return;
        };
        let Some(entry) = pick(&trashed, item) else {
            return;
        };
        let Ok(original) = Uri::parse(&entry.original_uri) else {
            return;
        };
        if !self.free(&[], std::slice::from_ref(&original)) {
            return;
        }
        if let Ok(back) = guard("a restore", self.core.restore(entry.id)).await {
            assert!(
                self.present(&back),
                "DISHONEST: {original} was restored as {back} and is not there"
            );
        }
    }

    async fn compress(&mut self, from: u8, kind: u8) {
        let (items, _) = self.entries().await;
        let (Some(src), Some(kind)) = (pick(&items, from), pick(&ARCHIVES, kind)) else {
            return;
        };
        let Some(dst) = src.parent() else {
            return;
        };
        self.archives += 1;
        let name = format!("pack{}", self.archives);
        let Ok(target) = dst.join(format!("{name}{}", kind.extension()).as_bytes()) else {
            return;
        };
        let (reads, writes) = (vec![src.clone()], vec![target]);
        if !self.free(&reads, &writes) {
            return;
        }
        let options = CompressOptions::new(kind);
        let cancel = options.cancel.clone();
        let core = self.core.clone();
        let task = tokio::spawn(async move { core.compress_to(&[src], &dst, &name, options).await });
        self.jobs.push(Job {
            work: Work::Compress {
                task: Some(task),
                made: None,
                cancel,
            },
            kind: OperationKind::Compress,
            reads,
            writes,
            before: Vec::new(),
            open: true,
            settled: HashSet::new(),
        });
    }

    async fn extract(&mut self, archive: u8, answer: u8) {
        let (items, _) = self.entries().await;
        let archives: Vec<Uri> = items
            .into_iter()
            .filter(|uri| uri.name().is_some_and(is_archive) && self.read(uri).is_some())
            .collect();
        let Some(archive) = pick(&archives, archive) else {
            return;
        };
        let Some(folder) = archive.parent() else {
            return;
        };
        let (reads, writes) = (vec![archive.clone()], vec![folder]);
        if !self.free(&reads, &writes) {
            return;
        }
        let job = Job {
            work: Work::Transfer(0),
            kind: OperationKind::Extract,
            reads,
            writes,
            before: Vec::new(),
            open: true,
            settled: HashSet::new(),
        };
        let started = guard("an extract", self.core.extract(&archive, None)).await;
        self.begin(started, answer, job).await;
    }

    async fn retry(&mut self, job: u8) {
        let Some((j, id)) = self.transfer_of(job) else {
            return;
        };
        let failed = self
            .core
            .engine
            .get(id)
            .is_some_and(|s| s.state == TransferState::Failed);
        if self.jobs[j].open || !failed || !self.free(&self.jobs[j].reads, &self.jobs[j].writes) {
            return;
        }
        let before: Vec<(Uri, Vec<u8>)> = self.jobs[j]
            .before
            .iter()
            .filter(|(uri, data)| self.read(uri).as_ref() == Some(data))
            .cloned()
            .collect();
        if self.jobs[j].kind == OperationKind::Delete {
            for top in self.jobs[j].writes.clone() {
                if !self.core.deletes_to_trash(&top) {
                    self.may_lose(&top).await;
                }
            }
        }
        if self.core.engine.retry_failed(id).is_ok() {
            self.jobs[j].before = before;
            self.jobs[j].open = true;
        }
    }

    async fn answer(&mut self, id: TransferId, choice: Option<u8>, all: bool) {
        let Ok(questions) = self.core.engine.questions(id) else {
            return;
        };
        let Some((seq, conflict)) = questions.into_iter().next() else {
            return;
        };
        let choice = match choice {
            Some(i) => pick(&offered(&conflict), i).unwrap_or(ConflictChoice::Skip),
            None => keeping_everything(&conflict),
        };
        if loses_what_it_replaces(choice) {
            let items = self.core.engine.items(id).unwrap_or_default();
            for item in items
                .iter()
                .filter(|i| i.state != ItemState::Done && (all || i.seq == seq))
            {
                self.may_lose(&item.plan.dst).await;
            }
        }
        let _ = self.core.answer_question(id, seq, choice_name(choice), all);
    }

    async fn wait(&mut self, j: usize) {
        self.hold(false);
        match &mut self.jobs[j].work {
            Work::Transfer(id) => {
                let id = *id;
                let stopped = |s: &lautta_core::transfer::TransferSummary| {
                    s.state.is_finished()
                        || matches!(
                            s.state,
                            TransferState::Paused | TransferState::Waiting(WaitReason::Question)
                        )
                };
                guard("a transfer", self.core.engine.wait_for(id, stopped))
                    .await
                    .expect("a started transfer is known");
            }
            Work::Compress { task, made, .. } => {
                if let Some(running) = task.take() {
                    *made = Some(
                        guard("a compress", running)
                            .await
                            .expect("compress does not panic"),
                    );
                }
            }
        }
    }

    async fn finish_all(&mut self) {
        self.hold(false);
        self.fake.clear_failures();
        let mut events = self.core.engine.subscribe();
        loop {
            let mut running = false;
            for j in 0..self.jobs.len() {
                let Work::Transfer(id) = self.jobs[j].work else {
                    continue;
                };
                match self.core.engine.get(id).map(|s| s.state) {
                    Some(TransferState::Paused) => {
                        self.core.engine.resume(id).expect("a paused transfer resumes");
                        running = true;
                    }
                    Some(TransferState::Waiting(WaitReason::Question)) => {
                        self.answer(id, None, true).await;
                        running = true;
                    }
                    Some(state) => running |= !state.is_finished(),
                    None => {}
                }
            }
            if !running {
                break;
            }
            let _ = guard("the transfers", events.recv()).await;
        }
        for j in 0..self.jobs.len() {
            self.wait(j).await;
        }
    }

    async fn reap(&mut self) {
        for j in 0..self.jobs.len() {
            if !self.jobs[j].open {
                continue;
            }
            match &mut self.jobs[j].work {
                Work::Transfer(id) => {
                    let id = *id;
                    let summary = self.core.engine.get(id).expect("a started transfer is known");
                    if summary.state.is_finished() {
                        self.check_transfer(j, id, summary.state, summary.items_failed);
                        self.jobs[j].open = false;
                    }
                }
                Work::Compress { task, made, .. } => {
                    if let Some(done) = task.take_if(|t| t.is_finished()) {
                        *made = Some(guard("a compress", done).await.expect("compress does not panic"));
                    }
                    if let Some(made) = made.take() {
                        self.check_archive(made);
                        self.jobs[j].open = false;
                    }
                }
            }
        }
    }

    fn check_archive(&mut self, made: lautta_core::Result<Uri>) {
        let Ok(archive) = made else {
            return;
        };
        let data = self
            .read(&archive)
            .unwrap_or_else(|| panic!("DISHONEST: compress made {archive} and it is not there"));
        self.must_keep(&archive, data);
    }

    fn check_transfer(&mut self, j: usize, id: TransferId, state: TransferState, failed: u64) {
        let kind = self.jobs[j].kind;
        let completed = state == TransferState::Completed;
        let items = self
            .core
            .engine
            .items(id)
            .expect("a finished transfer keeps its items");
        if completed {
            assert_eq!(failed, 0, "DISHONEST: {kind:?} {id} completed with failed items");
        }
        let earlier = self.jobs[j].settled.clone();
        for item in items.iter().filter(|i| !earlier.contains(&i.seq)) {
            let (src, dst) = (&item.plan.src, &item.plan.dst);
            if item.state == ItemState::Done {
                self.jobs[j].settled.insert(item.seq);
            }
            match item.state {
                ItemState::Done if kind == OperationKind::Delete => {
                    assert!(
                        !self.present(src),
                        "DISHONEST: {src} was deleted and is still there"
                    );
                }
                ItemState::Done if item.plan.kind == Kind::Dir => {
                    assert!(self.is_dir(dst), "DISHONEST: folder {dst} is done and not there");
                }
                ItemState::Done if item.plan.kind == Kind::File => {
                    let data = self
                        .read(dst)
                        .unwrap_or_else(|| panic!("DISHONEST: {dst} is done and not there"));
                    if kind == OperationKind::Extract {
                        assert!(
                            self.known.contains_key(&data),
                            "CHANGED: {dst} came out of an archive with bytes no file had"
                        );
                    }
                    if kind == OperationKind::Move {
                        assert!(
                            src == dst || item.plan.keep_source || !self.present(src),
                            "LEFTOVER: {src} was moved to {dst} and is still there"
                        );
                    } else {
                        self.must_keep(dst, data);
                    }
                }
                ItemState::Done | ItemState::Skipped => {}
                other => assert!(
                    !completed,
                    "DISHONEST: {kind:?} {id} completed with {src} {other:?}"
                ),
            }
        }
        for (uri, data) in &self.jobs[j].before {
            let at_source = self.read(uri).as_ref() == Some(data);
            if kind == OperationKind::Copy {
                assert!(
                    at_source,
                    "LOST: {uri} changed or went away during a copy ({state:?})"
                );
            }
            let landed = where_it_went(&items, uri);
            if landed.as_ref().is_some_and(|(_, _, seq)| earlier.contains(seq)) {
                continue;
            }
            let at_destination = landed
                .as_ref()
                .is_some_and(|(dst, _, _)| self.read(dst).as_ref() == Some(data));
            assert!(
                at_source || at_destination,
                "LOST: {uri} is neither there nor at {landed:?} after {kind:?} {id} ({state:?})"
            );
            if let Some((dst, ItemState::Done, _)) = &landed {
                assert!(
                    at_destination,
                    "CHANGED: {dst} is done and does not hold the bytes of {uri}"
                );
            }
        }
    }

    fn cancel(&mut self, id: TransferId) {
        let removes = self.fake.calls_of("RemoveFile").len();
        let uploading = self
            .core
            .engine
            .items(id)
            .unwrap_or_default()
            .into_iter()
            .filter(|item| item.state == ItemState::Running && item.plan.dst.location == SERVER);
        self.raced.extend(
            uploading
                .filter_map(|item| item.temp_name)
                .map(|name| (name, removes)),
        );
        let _ = self.core.engine.cancel(id);
    }

    fn stays(&self, name: &[u8]) -> bool {
        is_temporary(name)
            && !self
                .raced
                .iter()
                .any(|(raced, removes)| raced == name && self.fake.calls_of("RemoveFile").len() > *removes)
    }

    async fn quiet(&self) {
        self.core.locations.local_io_idle().await;
        while self.fake.running_jobs() > 0 || self.fake.active_requests() > 0 {
            tokio::task::yield_now().await;
        }
    }

    async fn everything(&self) -> Vec<(String, Vec<u8>, Option<Vec<u8>>)> {
        let mut all = Vec::new();
        for root in ROOTS {
            for (uri, is_dir) in self.below(&Uri::root(root)).await {
                let name = uri.name().unwrap_or_default().to_vec();
                let data = if is_dir { None } else { self.read(&uri) };
                all.push((uri.to_string(), name, data));
            }
        }
        let mut trashed = Vec::new();
        walk_disk(self.core.trash.dir(), &mut trashed);
        for (name, path) in trashed {
            let data = std::fs::read(&path).ok();
            all.push((path.display().to_string(), name, data));
        }
        all
    }

    async fn audit(&self) {
        guard("the bridge and the disk to go quiet", self.quiet()).await;
        let cleaned = async {
            loop {
                let all = self.everything().await;
                match all.iter().find(|(_, name, _)| self.stays(name)) {
                    Some(_) => tokio::task::yield_now().await,
                    None => return all,
                }
            }
        };
        let all = match tokio::time::timeout(GUARD, cleaned).await {
            Ok(all) => all,
            Err(_) => {
                let all = self.everything().await;
                let left: Vec<&String> = all
                    .iter()
                    .filter(|(_, name, _)| self.stays(name))
                    .map(|(place, _, _)| place)
                    .collect();
                panic!("LEFTOVER: temporary files stay: {left:?}");
            }
        };
        let mut have: HashMap<Vec<u8>, usize> = HashMap::new();
        for (_, _, data) in all {
            if let Some(data) = data {
                *have.entry(data).or_insert(0) += 1;
            }
        }
        for (data, need) in &self.floor {
            let found = have.get(data).copied().unwrap_or(0);
            assert!(
                found >= *need,
                "LOST: {found} of {need} copies of {} ({} bytes) are left",
                self.known[data],
                data.len()
            );
        }
    }

    async fn step(&mut self, op: Op) {
        self.reap().await;
        match op {
            Op::Copy {
                from,
                to,
                stall,
                answer,
            } => {
                self.hold(false);
                self.copy_or_move(OperationKind::Copy, from, to, stall, answer)
                    .await;
            }
            Op::Move {
                from,
                to,
                stall,
                answer,
            } => {
                self.hold(false);
                self.copy_or_move(OperationKind::Move, from, to, stall, answer)
                    .await;
            }
            Op::Rename { item, name } => {
                self.hold(false);
                self.rename(item, name).await;
            }
            Op::Delete { item } => {
                self.hold(false);
                self.delete(item).await;
            }
            Op::Restore { item } => self.restore(item).await,
            Op::Compress { from, kind } => {
                self.hold(false);
                self.compress(from, kind).await;
            }
            Op::Extract { archive, answer } => {
                self.hold(false);
                self.extract(archive, answer).await;
            }
            Op::Pause(job) => {
                if let Some((_, id)) = self.transfer_of(job) {
                    let _ = self.core.engine.pause(id);
                }
            }
            Op::Resume(job) => {
                if let Some((_, id)) = self.transfer_of(job) {
                    let _ = self.core.engine.resume(id);
                }
            }
            Op::Cancel(job) => match self.jobs.get(usize::from(job) % self.jobs.len().max(1)) {
                Some(Job {
                    work: Work::Transfer(id),
                    ..
                }) => {
                    let id = *id;
                    self.cancel(id);
                }
                Some(Job {
                    work: Work::Compress { cancel, .. },
                    ..
                }) => cancel.store(true, Ordering::Relaxed),
                None => {}
            },
            Op::Retry(job) => self.retry(job).await,
            Op::Answer { job, choice, all } => {
                if let Some((j, id)) = self.transfer_of(job) {
                    self.wait(j).await;
                    self.answer(id, Some(choice), all).await;
                }
            }
            Op::Wait(job) => {
                if !self.jobs.is_empty() {
                    self.wait(usize::from(job) % self.jobs.len()).await;
                }
            }
            Op::Calls(more) => guard("the next bridge calls", self.calls(more)).await,
            Op::Fail { what, after } => self.fail(what, after),
            Op::Hold => self.hold(true),
            Op::Release => self.hold(false),
            Op::Settings {
                summaries,
                verify,
                trash,
            } => self.core.apply_settings(Settings {
                large_op_items: if summaries { 1 } else { 1_000 },
                verify_checksums: verify,
                recently_deleted: trash,
                ..self.core.settings()
            }),
        }
    }

    async fn end(mut self) {
        self.finish_all().await;
        self.reap().await;
        assert!(
            self.jobs.iter().all(|j| !j.open),
            "HUNG: work is still open after every transfer finished"
        );
        assert_eq!(
            self.core.pending_at_close(),
            0,
            "DISHONEST: the app still counts unfinished transfers"
        );
        self.audit().await;
        self.core.prepare_exit().await;
    }
}

fn report_panics() {
    std::panic::set_hook(Box::new(|info| eprintln!("{info}")));
    lautta_core::panics::abort_outside_catch();
}

fuzz_target!(init: report_panics(), |ops: Ops| {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime");
    runtime.block_on(async {
        let _broken_pipes_are_errors = signal(SignalKind::pipe()).expect("a listener for SIGPIPE");
        let mut world = World::start().await;
        for op in ops.0 {
            world.step(op).await;
        }
        world.end().await;
    });
});
