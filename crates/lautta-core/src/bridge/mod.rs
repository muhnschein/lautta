// SPDX-License-Identifier: LGPL-2.1-or-later

mod client;
pub(crate) mod convert;
pub(crate) mod link;
mod nearby;
mod registry;
mod session;
mod socket_watch;
mod types;

pub use client::BridgeClient;
pub use link::JobOutcome;
pub use netvfs_bridge_proto::methods::{
    FEATURE_CHECK, FEATURE_DRIVES, FEATURE_NETWORK, FEATURE_SEARCH, FEATURE_STORAGE_SETTINGS,
};
pub use types::{
    bridge_id, location_id, Attention, BridgeConfig, BridgeStatus, Consent, Drive, DriveKind, Level,
    NearbyServer, Network, RemoteLocation, LOCATION_PREFIX,
};
