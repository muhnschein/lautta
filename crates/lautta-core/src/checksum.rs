// SPDX-License-Identifier: LGPL-2.1-or-later

pub mod list;

use crate::error::{Error, ErrorKind, Result};
use crate::provider::{ProgressSink, ReadHandle};
use sha2::Digest;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

pub const CHUNK: usize = 1 << 20;
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Algorithm {
    Sha256,
    Md5,
    Sha1,
    Sha512,
    Sha224,
    Sha384,
    Sha3_256,
    Sha3_512,
    Blake2b,
    Blake3,
    Crc32,
    Xxh64,
    Xxh128,
}

impl Algorithm {
    pub const COMMON: [Self; 4] = [Self::Sha256, Self::Md5, Self::Sha1, Self::Sha512];
    pub const MORE: [Self; 9] = [
        Self::Sha224,
        Self::Sha384,
        Self::Sha3_256,
        Self::Sha3_512,
        Self::Blake2b,
        Self::Blake3,
        Self::Crc32,
        Self::Xxh64,
        Self::Xxh128,
    ];

    pub fn all() -> impl Iterator<Item = Self> {
        Self::COMMON.into_iter().chain(Self::MORE)
    }

    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Sha256 => "sha256",
            Self::Md5 => "md5",
            Self::Sha1 => "sha1",
            Self::Sha512 => "sha512",
            Self::Sha224 => "sha224",
            Self::Sha384 => "sha384",
            Self::Sha3_256 => "sha3-256",
            Self::Sha3_512 => "sha3-512",
            Self::Blake2b => "blake2b",
            Self::Blake3 => "blake3",
            Self::Crc32 => "crc32",
            Self::Xxh64 => "xxh64",
            Self::Xxh128 => "xxh128",
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Sha256 => "SHA-256",
            Self::Md5 => "MD5",
            Self::Sha1 => "SHA-1",
            Self::Sha512 => "SHA-512",
            Self::Sha224 => "SHA-224",
            Self::Sha384 => "SHA-384",
            Self::Sha3_256 => "SHA3-256",
            Self::Sha3_512 => "SHA3-512",
            Self::Blake2b => "BLAKE2b",
            Self::Blake3 => "BLAKE3",
            Self::Crc32 => "CRC32",
            Self::Xxh64 => "XXH64",
            Self::Xxh128 => "XXH128",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        let key: String = name
            .chars()
            .filter(|c| *c != '-' && *c != '_')
            .flat_map(char::to_lowercase)
            .collect();
        Self::all().find(|a| a.id().replace('-', "") == key)
    }

    #[must_use]
    pub fn digest_len(self) -> usize {
        match self {
            Self::Crc32 => 4,
            Self::Xxh64 => 8,
            Self::Md5 | Self::Xxh128 => 16,
            Self::Sha1 => 20,
            Self::Sha224 => 28,
            Self::Sha256 | Self::Sha3_256 | Self::Blake3 => 32,
            Self::Sha384 => 48,
            Self::Sha512 | Self::Sha3_512 | Self::Blake2b => 64,
        }
    }

    #[must_use]
    pub fn hasher(self) -> Hasher {
        Hasher(match self {
            Self::Sha256 => State::Sha256(sha2::Sha256::new()),
            Self::Md5 => State::Md5(md5::Md5::new()),     // NOSONAR
            Self::Sha1 => State::Sha1(sha1::Sha1::new()), // NOSONAR
            Self::Sha512 => State::Sha512(sha2::Sha512::new()),
            Self::Sha224 => State::Sha224(sha2::Sha224::new()),
            Self::Sha384 => State::Sha384(sha2::Sha384::new()),
            Self::Sha3_256 => State::Sha3_256(sha3::Sha3_256::new()),
            Self::Sha3_512 => State::Sha3_512(sha3::Sha3_512::new()),
            Self::Blake2b => State::Blake2b(blake2::Blake2b512::new()),
            Self::Blake3 => State::Blake3(Box::default()),
            Self::Crc32 => State::Crc32(crc32fast::Hasher::new()),
            Self::Xxh64 => State::Xxh64(xxhash_rust::xxh64::Xxh64::new(0)),
            Self::Xxh128 => State::Xxh128(Box::default()),
        })
    }
}

enum State {
    Sha256(sha2::Sha256),
    Md5(md5::Md5),
    Sha1(sha1::Sha1),
    Sha512(sha2::Sha512),
    Sha224(sha2::Sha224),
    Sha384(sha2::Sha384),
    Sha3_256(sha3::Sha3_256),
    Sha3_512(sha3::Sha3_512),
    Blake2b(blake2::Blake2b512),
    Blake3(Box<blake3::Hasher>),
    Crc32(crc32fast::Hasher),
    Xxh64(xxhash_rust::xxh64::Xxh64),
    Xxh128(Box<xxhash_rust::xxh3::Xxh3>),
}

pub struct Hasher(State);

crate::opaque_debug!(Hasher);

impl Hasher {
    pub fn update(&mut self, data: &[u8]) {
        match &mut self.0 {
            State::Sha256(h) => h.update(data),
            State::Md5(h) => h.update(data),
            State::Sha1(h) => h.update(data),
            State::Sha512(h) => h.update(data),
            State::Sha224(h) => h.update(data),
            State::Sha384(h) => h.update(data),
            State::Sha3_256(h) => h.update(data),
            State::Sha3_512(h) => h.update(data),
            State::Blake2b(h) => h.update(data),
            State::Blake3(h) => {
                h.update(data);
            }
            State::Crc32(h) => h.update(data),
            State::Xxh64(h) => h.update(data),
            State::Xxh128(h) => h.update(data),
        }
    }

    #[must_use]
    pub fn finish(self) -> Vec<u8> {
        match self.0 {
            State::Sha256(h) => h.finalize().to_vec(),
            State::Md5(h) => h.finalize().to_vec(),
            State::Sha1(h) => h.finalize().to_vec(),
            State::Sha512(h) => h.finalize().to_vec(),
            State::Sha224(h) => h.finalize().to_vec(),
            State::Sha384(h) => h.finalize().to_vec(),
            State::Sha3_256(h) => h.finalize().to_vec(),
            State::Sha3_512(h) => h.finalize().to_vec(),
            State::Blake2b(h) => h.finalize().to_vec(),
            State::Blake3(h) => h.finalize().as_bytes().to_vec(),
            State::Crc32(h) => h.finalize().to_be_bytes().to_vec(),
            State::Xxh64(h) => h.digest().to_be_bytes().to_vec(),
            State::Xxh128(h) => h.digest128().to_be_bytes().to_vec(),
        }
    }
}

#[must_use]
pub fn to_hex(digest: &[u8]) -> String {
    hex::encode(digest)
}

#[derive(Clone, Default)]
pub struct Cancel(Arc<CancelInner>);

crate::opaque_debug!(Cancel);

#[derive(Default)]
struct CancelInner {
    set: AtomicBool,
    notify: Notify,
}

impl Cancel {
    pub fn cancel(&self) {
        self.0.set.store(true, Ordering::Release);
        self.0.notify.notify_waiters();
    }

    #[must_use]
    pub fn is_canceled(&self) -> bool {
        self.0.set.load(Ordering::Acquire)
    }

    pub fn check(&self) -> Result<()> {
        if self.is_canceled() {
            Err(Error::kind(ErrorKind::Canceled))
        } else {
            Ok(())
        }
    }

    pub async fn canceled(&self) {
        loop {
            let woken = self.0.notify.notified();
            if self.is_canceled() {
                return;
            }
            woken.await;
        }
    }

    pub async fn run<T>(&self, work: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        tokio::select! {
            res = work => res,
            () = self.canceled() => Err(Error::kind(ErrorKind::Canceled)),
        }
    }
}

struct Throttle {
    sink: ProgressSink,
    total: Option<u64>,
    last: Option<Instant>,
}

impl Throttle {
    fn new(sink: ProgressSink, total: Option<u64>) -> Self {
        Self {
            sink,
            total,
            last: None,
        }
    }

    fn due(&mut self, now: Instant) -> bool {
        match self.last {
            Some(last) if now.duration_since(last) < PROGRESS_EVERY => false,
            _ => {
                self.last = Some(now);
                true
            }
        }
    }

    fn tick(&mut self, done: u64) {
        if self.due(Instant::now()) {
            (self.sink)(done, self.total);
        }
    }

    fn end(&self, done: u64) -> Result<()> {
        if self.total.is_some_and(|size| size != done) {
            return Err(Error::kind(ErrorKind::SourceChanged));
        }
        (self.sink)(done, self.total.or(Some(done)));
        Ok(())
    }
}

pub fn digest_reader(
    mut reader: impl Read,
    algorithm: Algorithm,
    total: Option<u64>,
    progress: ProgressSink,
    cancel: &Cancel,
) -> Result<Vec<u8>> {
    let mut hasher = algorithm.hasher();
    let mut throttle = Throttle::new(progress, total);
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    loop {
        cancel.check()?;
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        hasher.update(buf.get(..n).unwrap_or_default());
        done = done.saturating_add(n as u64);
        throttle.tick(done);
    }
    throttle.end(done)?;
    Ok(hasher.finish())
}

pub async fn digest_handle(
    handle: Box<dyn ReadHandle>,
    algorithm: Algorithm,
    progress: ProgressSink,
    cancel: &Cancel,
) -> Result<Vec<u8>> {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(2);
    let hashing = tokio::task::spawn_blocking(move || {
        let mut hasher = algorithm.hasher();
        while let Some(chunk) = rx.blocking_recv() {
            hasher.update(&chunk);
        }
        hasher.finish()
    });
    let mut throttle = Throttle::new(progress, handle.size());
    let mut done = 0u64;
    loop {
        cancel.check()?;
        let chunk = handle.read_at(done, CHUNK).await?;
        if chunk.is_empty() {
            break;
        }
        done = done.saturating_add(chunk.len() as u64);
        tx.send(chunk)
            .await
            .map_err(|_cause| Error::new(ErrorKind::Internal, "checksum thread ended"))?;
        throttle.tick(done);
    }
    drop(tx);
    let digest = hashing
        .await
        .map_err(|e| Error::new(ErrorKind::Internal, format!("checksum thread: {e}")))?;
    throttle.end(done)?;
    Ok(digest)
}

#[cfg(test)]
mod tests;
