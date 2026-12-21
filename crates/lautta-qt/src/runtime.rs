// SPDX-License-Identifier: LGPL-2.1-or-later

use lautta_core::app::Core;
use lautta_core::paths::AppPaths;
use lautta_core::Result;
use std::future::Future;
use std::sync::{Arc, OnceLock};
use tokio::runtime::{Handle, Runtime};
use tokio::task::AbortHandle;

static RUNTIME: OnceLock<Runtime> = OnceLock::new();
static CORE: OnceLock<Arc<Core>> = OnceLock::new();
static START_ERROR: OnceLock<String> = OnceLock::new();

fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("lautta-rt")
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                log::error!("cannot start the runtime: {e}");
                std::process::abort()
            }
        }
    })
}

pub fn handle() -> Handle {
    runtime().handle().clone()
}

pub fn init(paths: AppPaths) -> Result<Arc<Core>> {
    if let Some(core) = CORE.get() {
        return Ok(core.clone());
    }
    match runtime().block_on(Core::open(paths)) {
        Ok(core) => Ok(CORE.get_or_init(|| core).clone()),
        Err(e) => {
            let _ = START_ERROR.set(format!("{e}"));
            Err(e)
        }
    }
}

pub fn start_error() -> String {
    START_ERROR.get().cloned().unwrap_or_default()
}

pub fn core() -> Option<Arc<Core>> {
    CORE.get().cloned()
}

pub const FLUSH_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);

pub fn flush_transfers() {
    if let Some(core) = core() {
        runtime().block_on(async move {
            let _ = tokio::time::timeout(FLUSH_LIMIT, core.prepare_exit()).await;
        });
    }
}

pub fn spawn_then<T, F, D>(fut: F, done: D) -> AbortHandle
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
    D: FnOnce(T) + 'static,
{
    let mut done = Some(done);
    let callback = qmetaobject::queued_callback(move |value: T| {
        if let Some(d) = done.take() {
            d(value);
        }
    });
    runtime()
        .spawn(async move {
            callback(fut.await);
        })
        .abort_handle()
}

pub fn blocking_then<T, F, D>(work: F, done: D)
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
    D: FnOnce(T) + 'static,
{
    spawn_then(
        async move {
            match tokio::task::spawn_blocking(work).await {
                Ok(v) => Some(v),
                Err(e) => {
                    log::error!("blocking task failed: {e}");
                    None
                }
            }
        },
        move |v| {
            if let Some(v) = v {
                done(v);
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_start_says_why() {
        own_process!();
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("not-a-folder");
        std::fs::write(&file, "x").unwrap();
        assert_eq!(start_error(), "");
        let e = init(AppPaths::new(&file)).err().expect("no app data in a file");
        assert_eq!(start_error(), format!("{e}"));
        assert!(!start_error().is_empty());
    }

    #[test]
    fn a_copy_added_after_closing_never_starts() {
        own_process!();
        let home = tempfile::tempdir().unwrap();
        for d in ["Documents", "Downloads"] {
            std::fs::create_dir_all(home.path().join(d)).unwrap();
        }
        std::fs::write(home.path().join("Documents/a.txt"), "a").unwrap();
        let core = init(AppPaths::new(home.path())).unwrap();
        runtime().block_on(core.start_transfers(false)).unwrap();
        flush_transfers();
        let uri = |s: &str| lautta_core::Uri::parse(s).unwrap();
        let id = runtime().block_on(async {
            let plan = core
                .plan(
                    lautta_core::ops::OperationKind::Copy,
                    vec![uri("lautta://user-documents/a.txt")],
                    uri("lautta://user-downloads/"),
                )
                .await
                .unwrap();
            core.engine
                .add(plan, "t", lautta_core::transfer::TransferOptions::default())
                .await
                .unwrap()
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(
            core.engine.get(id).map(|s| s.state),
            Some(lautta_core::transfer::TransferState::Queued)
        );
        assert!(!home.path().join("Downloads/a.txt").exists());
    }
}
