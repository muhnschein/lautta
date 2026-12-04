// SPDX-License-Identifier: LGPL-2.1-or-later

use std::sync::{Arc, OnceLock};

use lautta_core::provider::memory::MemoryProvider;
use lautta_core::provider::{read_all, Lane, Provider};
use lautta_core::VPath;
use tokio::runtime::Runtime;

pub const READ_LIMIT: u64 = 1024 * 1024;

pub fn app_panic_rules() {
    std::panic::set_hook(Box::new(|_| {}));
    lautta_core::panics::abort_outside_catch();
}

pub fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(4)
            .enable_all()
            .build()
            .expect("fuzz runtime starts")
    })
}

pub fn one_file(name: &str, data: &[u8]) -> (Arc<MemoryProvider>, VPath) {
    let mem = MemoryProvider::default();
    mem.add_file(name, data, 0);
    (
        Arc::new(mem),
        VPath::parse(format!("/{name}").as_bytes()).expect("fuzz file name is a plain name"),
    )
}

pub async fn read_whole(provider: &dyn Provider, path: &VPath) {
    if let Ok(handle) = provider.open_read(path, Lane::Interactive).await {
        let _ = read_all(handle.as_ref(), READ_LIMIT).await;
    }
}
