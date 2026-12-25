// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::runtime::{core, handle, spawn_then};
use lautta_core::Uri;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::task::AbortHandle;

pub(crate) struct TextAsk {
    id: u64,
    task: AbortHandle,
}

impl TextAsk {
    pub(crate) fn of(uri: Uri, told: impl FnOnce(u64, Option<String>) + 'static) -> Option<TextAsk> {
        static ASKED: AtomicU64 = AtomicU64::new(0);
        let core = core()?;
        let previews = core.previews(&handle()).ok()?;
        let id = ASKED.fetch_add(1, Ordering::Relaxed);
        let task = spawn_then(async move { previews.text(&core, &uri).await }, move |text| {
            told(id, text)
        });
        Some(TextAsk { id, task })
    }

    pub(crate) fn is(&self, id: u64) -> bool {
        self.id == id
    }

    #[cfg(test)]
    pub(crate) fn unanswered(id: u64) -> TextAsk {
        let task = handle().spawn(std::future::pending::<()>()).abort_handle();
        TextAsk { id, task }
    }
}

impl Drop for TextAsk {
    fn drop(&mut self) {
        self.task.abort();
    }
}
