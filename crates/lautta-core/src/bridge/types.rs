// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::locations::{strip_secrets, ConnectionState, COPY_SET};
use crate::paths::AppPaths;
use crate::uri::LocationId;
use crate::vpath::VPath;
pub use netvfs_bridge_proto::access::Level;
use netvfs_bridge_proto::{
    access, drive_info, location_state, value_bool, value_bytes, value_i64, value_str, WireDrive,
    WireLocation, WireNearby,
};
use percent_encoding::{percent_decode_str, percent_encode};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BridgeStatus {
    Absent,
    Connecting,
    ConsentUnknown,
    Ready,
    Reconnecting,
    Unavailable,
}

impl BridgeStatus {
    #[must_use]
    pub fn is_ready(self) -> bool {
        self == Self::Ready
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Consent {
    Unknown,
    Decided,
}

impl Consent {
    #[must_use]
    pub fn from_wire(s: &str) -> Self {
        match s {
            "decided" => Self::Decided,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Network {
    #[default]
    Unknown,
    Offline,
    Wifi,
    Ethernet,
    Mobile,
    Other,
}

impl Network {
    #[must_use]
    pub fn from_wire(s: &str) -> Self {
        match s {
            "wifi" => Self::Wifi,
            "ethernet" => Self::Ethernet,
            "mobile" => Self::Mobile,
            "other" => Self::Other,
            "none" => Self::Offline,
            _ => Self::Unknown,
        }
    }

    #[must_use]
    pub fn is_online(self) -> bool {
        !matches!(self, Self::Offline | Self::Unknown)
    }

    #[must_use]
    pub fn unmetered(self) -> bool {
        matches!(self, Self::Wifi | Self::Ethernet)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Attention {
    #[default]
    None,
    AuthFailed,
    ServerIdentityChanged,
}

impl Attention {
    #[must_use]
    pub fn from_wire(s: &str) -> Self {
        match s {
            "auth-failed" => Self::AuthFailed,
            "server-identity-changed" => Self::ServerIdentityChanged,
            _ => Self::None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteLocation {
    pub id: LocationId,
    pub bridge_id: String,
    pub provider: String,
    pub name: String,
    pub host: String,
    pub port: Option<u16>,
    pub user: Option<String>,
    pub account_id: Option<i64>,
    pub start_path: VPath,
    pub absolute_paths: bool,
    pub url: Option<String>,
    pub attention: Attention,
    pub connection: ConnectionState,
    pub access: Level,
}

fn connection_from_wire(state: Option<&str>, error: Option<String>) -> ConnectionState {
    match state {
        Some(location_state::DISCONNECTED) => ConnectionState::Disconnected,
        Some(location_state::CONNECTING) => ConnectionState::Connecting,
        Some(location_state::CONNECTED) => ConnectionState::Connected,
        Some(location_state::FAILED) => ConnectionState::Failed(error.unwrap_or_default()),
        _ => ConnectionState::Unknown,
    }
}

pub const LOCATION_PREFIX: &str = "nv-";

#[must_use]
pub fn location_id(bridge_id: &str) -> LocationId {
    format!("{LOCATION_PREFIX}{bridge_id}")
}

#[must_use]
pub fn bridge_id(location: &str) -> &str {
    location.strip_prefix(LOCATION_PREFIX).unwrap_or(location)
}

impl RemoteLocation {
    #[must_use]
    pub fn from_wire(w: &WireLocation) -> Self {
        let str_of = |k: &str| w.info.get(k).and_then(|v| value_str(v));
        let int_of = |k: &str| w.info.get(k).and_then(|v| value_i64(v));
        let path = w.info.get("path").and_then(|v| value_bytes(v));
        Self {
            id: location_id(&w.id),
            bridge_id: w.id.clone(),
            provider: w.provider.clone(),
            name: w.name.clone(),
            host: str_of("host").unwrap_or_default(),
            port: int_of("port").and_then(|p| u16::try_from(p).ok()),
            user: str_of("user"),
            account_id: int_of("accountId"),
            start_path: path
                .as_deref()
                .and_then(|b| VPath::parse(b).ok())
                .unwrap_or_default(),
            absolute_paths: path.as_deref().is_some_and(|b| b.first() == Some(&b'/')),
            url: str_of("url"),
            attention: str_of("attention").map_or(Attention::None, |a| Attention::from_wire(&a)),
            connection: connection_from_wire(
                str_of(location_state::KEY).as_deref(),
                str_of(location_state::ERROR_KEY),
            ),
            access: str_of(access::KEY)
                .and_then(|w| Level::parse(&w))
                .unwrap_or(Level::Read),
        }
    }
}

impl RemoteLocation {
    #[must_use]
    pub fn root_address(&self) -> Option<String> {
        let url = strip_secrets(self.url.as_deref()?);
        let (scheme, rest) = url.split_once("://")?;
        let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        if authority.is_empty() {
            return None;
        }
        let path: Vec<u8> = percent_decode_str(path).collect();
        let mut parts: Vec<&[u8]> = path.split(|b| *b == b'/').filter(|p| !p.is_empty()).collect();
        let start: Vec<&[u8]> = self
            .start_path
            .as_bytes()
            .split(|b| *b == b'/')
            .filter(|p| !p.is_empty())
            .collect();
        if !parts.is_empty() {
            if !parts.ends_with(&start) {
                return None;
            }
            parts.truncate(parts.len().saturating_sub(start.len()));
        }
        if self.provider == "sftp" && !self.absolute_paths {
            parts.push(b"~");
        }
        let mut out = format!("{scheme}://{authority}");
        for part in parts {
            out.push('/');
            out.extend(percent_encode(part, COPY_SET));
        }
        Some(out)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NearbyServer {
    pub name: String,
    pub provider: String,
    pub host: String,
    pub port: u16,
}

impl NearbyServer {
    #[must_use]
    pub fn from_wire(w: &WireNearby) -> Self {
        Self {
            name: w.name.clone(),
            provider: w.provider.clone(),
            host: w.host.clone(),
            port: w.port,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveKind {
    Card,
    Usb,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drive {
    pub id: String,
    pub label: String,
    pub uuid: String,
    pub mount_point: Option<PathBuf>,
    pub kind: DriveKind,
    pub size: i64,
    pub locked: bool,
}

impl Drive {
    #[must_use]
    pub fn from_wire(w: &WireDrive) -> Self {
        let text = |key: &str| w.info.get(key).and_then(|v| value_str(v)).unwrap_or_default();
        Self {
            id: w.id.clone(),
            label: w.label.clone(),
            uuid: text(drive_info::UUID),
            mount_point: (!w.mount_point.is_empty())
                .then(|| PathBuf::from(OsStr::from_bytes(&w.mount_point))),
            kind: if text(drive_info::KIND) == drive_info::KIND_SD {
                DriveKind::Card
            } else {
                DriveKind::Usb
            },
            size: w
                .info
                .get(drive_info::SIZE)
                .and_then(|v| value_i64(v))
                .unwrap_or(-1),
            locked: w
                .info
                .get(drive_info::LOCKED)
                .and_then(|v| value_bool(v))
                .unwrap_or(false),
        }
    }

    #[must_use]
    pub fn mount_name(&self) -> String {
        if !self.uuid.is_empty() {
            self.uuid.clone()
        } else if !self.label.is_empty() {
            self.label.replace('/', "_")
        } else {
            "disk".to_owned()
        }
    }
}

#[derive(Debug, Clone)]
pub struct BridgeConfig {
    pub socket: PathBuf,
    pub client_name: String,
    pub backoff: Vec<Duration>,
    pub handshake_timeout: Option<Duration>,
    pub foreground: bool,
    pub nearby_settle: Duration,
}

impl BridgeConfig {
    pub fn for_app(paths: &AppPaths) -> Self {
        Self {
            socket: paths.bridge_socket(),
            client_name: format!("lautta {}", env!("CARGO_PKG_VERSION")),
            backoff: [1, 2, 4, 8, 15].map(Duration::from_secs).to_vec(),
            handshake_timeout: Some(Duration::from_secs(10)),
            foreground: true,
            nearby_settle: Duration::from_secs(3),
        }
    }

    #[must_use]
    pub fn backoff_for(&self, attempt: usize) -> Option<Duration> {
        self.backoff.get(attempt).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use netvfs_bridge_proto::{OptsBuilder, WireLocation};

    #[test]
    fn only_a_known_network_counts_as_online() {
        assert!(Network::Wifi.is_online() && Network::Mobile.is_online() && Network::Ethernet.is_online());
        assert!(Network::Other.is_online());
        assert!(!Network::Offline.is_online() && !Network::Unknown.is_online());
    }

    fn wire(info: OptsBuilder) -> WireLocation {
        WireLocation {
            id: "account:7".into(),
            provider: "sftp".into(),
            name: "NAS".into(),
            info: info.build_owned(),
        }
    }

    fn root(provider: &str, url: Option<&str>, path: Option<&[u8]>) -> Option<String> {
        let mut info = OptsBuilder::new();
        if let Some(url) = url {
            info = info.str("url", url);
        }
        if let Some(path) = path {
            info = info.bytes("path", path);
        }
        let mut wire = wire(info);
        wire.provider = provider.into();
        RemoteLocation::from_wire(&wire).root_address()
    }

    #[test]
    fn root_address_leaves_out_the_start_folder() {
        assert_eq!(
            root("sftp", Some("sftp://me@nas.local/srv/media"), Some(b"/srv/media")).as_deref(),
            Some("sftp://me@nas.local")
        );
        assert_eq!(
            root(
                "ftps",
                Some("ftps://me@ftp.example.com:2121/pub/a"),
                Some(b"pub/a")
            )
            .as_deref(),
            Some("ftps://me@ftp.example.com:2121")
        );
        assert_eq!(
            root("smb", Some("smb://me@nas.local/photos/Summer"), Some(b"Summer")).as_deref(),
            Some("smb://me@nas.local/photos"),
            "a share named in the account stays"
        );
        assert_eq!(
            root("smb", Some("smb://me@nas.local"), None).as_deref(),
            Some("smb://me@nas.local"),
            "a whole server lists its shares"
        );
        assert_eq!(
            root("smb", Some("smb://me@nas.local"), Some(b"photos/Summer")).as_deref(),
            Some("smb://me@nas.local"),
            "a whole server's address names no start folder"
        );
        assert_eq!(
            root(
                "webdav",
                Some("davs://anna@cloud.example.com/remote.php/dav/files/anna/Photos/2024"),
                Some(b"Photos/2024")
            )
            .as_deref(),
            Some("davs://anna@cloud.example.com/remote.php/dav/files/anna"),
            "the server's WebDAV folder stays"
        );
    }

    #[test]
    fn root_address_of_a_home_relative_sftp_server_points_at_home() {
        assert_eq!(
            root("sftp", Some("sftp://me@nas.local/"), None).as_deref(),
            Some("sftp://me@nas.local/~")
        );
        assert_eq!(
            root("sftp", Some("sftp://me@nas.local/docs/x"), Some(b"docs/x")).as_deref(),
            Some("sftp://me@nas.local/~")
        );
        assert_eq!(
            root("ftps", Some("ftps://me@ftp.example.com/"), None).as_deref(),
            Some("ftps://me@ftp.example.com"),
            "FTP addresses already start at the login folder"
        );
    }

    #[test]
    fn root_address_matches_encoded_and_repeated_slashes() {
        assert_eq!(
            root(
                "webdav",
                Some("davs://cloud.example.com/dav%20root/My%20Photos//2024/"),
                Some(b"/My Photos/2024")
            )
            .as_deref(),
            Some("davs://cloud.example.com/dav%20root")
        );
        assert_eq!(
            root("smb", Some("smb://[fe80::1]:4445/a%23b/c"), Some(b"c")).as_deref(),
            Some("smb://[fe80::1]:4445/a%23b")
        );
        assert_eq!(
            root("smb", Some("smb://nas.local/a;b/c"), Some(b"c")).as_deref(),
            Some("smb://nas.local/a%3Bb")
        );
    }

    #[test]
    fn root_address_never_carries_secrets() {
        assert_eq!(
            root(
                "sftp",
                Some("sftp://me:hunter2@nas.local/srv?key=1#x"),
                Some(b"/srv")
            )
            .as_deref(),
            Some("sftp://me@nas.local")
        );
    }

    #[test]
    fn no_root_address_without_a_matching_url() {
        assert_eq!(root("sftp", None, Some(b"/srv")), None);
        assert_eq!(root("sftp", Some("sftp://nas.local/other"), Some(b"/srv")), None);
        assert_eq!(
            root("sftp", Some("sftp://nas.local/xsrv"), Some(b"/srv")),
            None,
            "only whole folder names match"
        );
        assert_eq!(root("sftp", Some("nas.local/srv"), Some(b"/srv")), None);
        assert_eq!(root("sftp", Some("sftp:///srv"), Some(b"/srv")), None);
    }

    #[test]
    fn location_ids_use_the_prefix() {
        assert_eq!(location_id("account:1"), "nv-account:1");
        assert_eq!(bridge_id("nv-account:3"), "account:3");
        assert_eq!(bridge_id("account:3"), "account:3");
    }

    #[test]
    fn account_info_is_read() {
        let loc = RemoteLocation::from_wire(&wire(
            OptsBuilder::new()
                .str("kind", "account")
                .str("host", "nas.local")
                .int("port", 22)
                .str("user", "me")
                .int("accountId", 7)
                .str("url", "sftp://nas.local/")
                .bytes("path", b"/docs//x")
                .str("attention", "auth-failed")
                .str("access", "read-add"),
        ));
        assert_eq!(loc.id, "nv-account:7");
        assert_eq!((loc.host.as_str(), loc.port), ("nas.local", Some(22)));
        assert_eq!(loc.user.as_deref(), Some("me"));
        assert_eq!(loc.account_id, Some(7));
        assert_eq!(loc.start_path.as_bytes(), b"docs/x");
        assert!(loc.absolute_paths);
        assert_eq!(loc.attention, Attention::AuthFailed);
        assert_eq!(loc.url.as_deref(), Some("sftp://nas.local/"));
        assert_eq!(loc.connection, ConnectionState::Unknown, "no state was sent");
        assert_eq!(loc.access, Level::ReadAdd);
    }

    #[test]
    fn connection_states_are_read() {
        let state = |info: OptsBuilder| RemoteLocation::from_wire(&wire(info)).connection;
        assert_eq!(
            state(OptsBuilder::new().str("state", "disconnected")),
            ConnectionState::Disconnected
        );
        assert_eq!(
            state(OptsBuilder::new().str("state", "connecting")),
            ConnectionState::Connecting
        );
        assert_eq!(
            state(
                OptsBuilder::new()
                    .str("state", "connected")
                    .str("stateError", "Timeout")
            ),
            ConnectionState::Connected,
            "only a failure has an error"
        );
        assert_eq!(
            state(
                OptsBuilder::new()
                    .str("state", "failed")
                    .str("stateError", "AuthFailed")
            ),
            ConnectionState::Failed("AuthFailed".into())
        );
        assert_eq!(
            state(OptsBuilder::new().str("state", "failed")),
            ConnectionState::Failed(String::new())
        );
        assert_eq!(state(OptsBuilder::new()), ConnectionState::Unknown);
        assert_eq!(
            state(OptsBuilder::new().str("state", "suspended")),
            ConnectionState::Unknown
        );
        assert_eq!(
            state(OptsBuilder::new().int("state", 1)),
            ConnectionState::Unknown
        );
    }

    #[test]
    fn sparse_info() {
        let loc = RemoteLocation::from_wire(&wire(OptsBuilder::new()));
        assert_eq!(loc.host, "");
        assert_eq!(loc.attention, Attention::None);
        assert!(loc.start_path.is_root());
        assert!(!loc.absolute_paths);
        let relative = RemoteLocation::from_wire(&wire(OptsBuilder::new().bytes("path", b"docs/x")));
        assert_eq!(
            (relative.start_path.as_bytes(), relative.absolute_paths),
            (&b"docs/x"[..], false)
        );
        let odd = RemoteLocation::from_wire(&wire(
            OptsBuilder::new().int("port", 70_000).str("attention", "mystery"),
        ));
        assert_eq!(odd.port, None);
        assert_eq!(odd.attention, Attention::None);
        assert_eq!(odd.access, Level::Read, "no level was sent");
        let future = RemoteLocation::from_wire(&wire(OptsBuilder::new().str("access", "write-only")));
        assert_eq!(future.access, Level::Read);
        let full = RemoteLocation::from_wire(&wire(OptsBuilder::new().str("access", "full")));
        assert_eq!(full.access, Level::Full);
    }

    #[test]
    fn attention_and_consent_strings() {
        assert_eq!(
            Attention::from_wire("server-identity-changed"),
            Attention::ServerIdentityChanged
        );
        assert_eq!(Attention::from_wire(""), Attention::None);
        assert_eq!(Consent::from_wire("decided"), Consent::Decided);
        assert_eq!(Consent::from_wire("granted"), Consent::Unknown);
        assert_eq!(Consent::from_wire("whatever"), Consent::Unknown);
    }

    #[test]
    fn status_helpers() {
        assert!(BridgeStatus::Ready.is_ready());
        assert!(!BridgeStatus::ConsentUnknown.is_ready());
    }

    #[test]
    fn backoff_is_1_2_4_8_15_then_none() {
        let c = BridgeConfig::for_app(&AppPaths::new("/h"));
        let secs: Vec<Option<u64>> = (0..7).map(|i| c.backoff_for(i).map(|d| d.as_secs())).collect();
        assert_eq!(
            secs,
            vec![Some(1), Some(2), Some(4), Some(8), Some(15), None, None]
        );
        assert!(c.client_name.starts_with("lautta "));
        assert!(c.socket.ends_with("netvfs/bridge.sock"));
    }

    #[test]
    fn nearby_from_wire() {
        let n = NearbyServer::from_wire(&WireNearby {
            name: "NAS".into(),
            provider: "smb".into(),
            host: "nas".into(),
            port: 445,
        });
        assert_eq!(
            (n.name.as_str(), n.provider.as_str(), n.host.as_str(), n.port),
            ("NAS", "smb", "nas", 445)
        );
    }

    fn wire_drive(label: &str, mount_point: &[u8], info: OptsBuilder) -> WireDrive {
        WireDrive {
            id: "sda1".into(),
            label: label.into(),
            mount_point: mount_point.to_vec(),
            info: info.build_owned(),
        }
    }

    #[test]
    fn drives_from_wire() {
        let card = Drive::from_wire(&wire_drive(
            "CARD",
            b"/run/media/defaultuser/CARD",
            OptsBuilder::new()
                .str("kind", "sd")
                .int("size", 64)
                .str("uuid", "1234-ABCD"),
        ));
        assert_eq!(card.kind, DriveKind::Card);
        assert_eq!(
            (card.id.as_str(), card.size, card.uuid.as_str()),
            ("sda1", 64, "1234-ABCD")
        );
        assert_eq!(
            card.mount_point,
            Some(PathBuf::from("/run/media/defaultuser/CARD"))
        );
        assert_eq!(card.mount_name(), "1234-ABCD", "Sailfish OS mounts under the id");
        assert!(!card.locked);
        let other = Drive::from_wire(&wire_drive("a/b", b"", OptsBuilder::new().str("kind", "nvme")));
        assert_eq!(
            (other.kind, other.size, other.mount_point.as_deref()),
            (DriveKind::Usb, -1, None)
        );
        assert_eq!(other.mount_name(), "a_b");
    }

    #[test]
    fn a_locked_drive_from_wire() {
        let locked = |info: OptsBuilder| Drive::from_wire(&wire_drive("VAULT", b"", info)).locked;
        assert!(locked(OptsBuilder::new().str("kind", "sd").bool("locked", true)));
        assert!(!locked(OptsBuilder::new().bool("locked", false)));
        assert!(!locked(OptsBuilder::new().str("locked", "yes")));
    }

    #[test]
    fn drives_are_mounted_by_uuid_or_as_disk() {
        let by_uuid = Drive::from_wire(&wire_drive("", b"", OptsBuilder::new().str("uuid", "1234-ABCD")));
        assert_eq!(by_uuid.mount_name(), "1234-ABCD");
        let bare = Drive::from_wire(&wire_drive("", b"", OptsBuilder::new()));
        assert_eq!(bare.mount_name(), "disk");
    }
}
