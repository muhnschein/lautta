// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::uri::Uri;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Departure {
    pub from: Uri,
    pub to: Option<Uri>,
}

impl Departure {
    #[must_use]
    pub fn renamed_to(&self) -> Option<&Uri> {
        self.to.as_ref().filter(|to| to.parent() == self.from.parent())
    }
}

#[derive(Clone, Default)]
pub struct Departures(Arc<Mutex<Vec<UnboundedSender<Departure>>>>);

crate::opaque_debug!(Departures);

impl Departures {
    pub fn follow(&self) -> UnboundedReceiver<Departure> {
        let (tx, rx) = unbounded_channel();
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(tx);
        rx
    }

    pub fn tell(&self, from: &Uri, to: Option<&Uri>) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|follower| {
                let departure = Departure {
                    from: from.clone(),
                    to: to.cloned(),
                };
                follower.send(departure).is_ok()
            });
    }
}
