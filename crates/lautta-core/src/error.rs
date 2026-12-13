// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::uri::Uri;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    NotFound,
    AlreadyExists,
    PermissionDenied,
    NoSpace,
    Unsupported,
    InvalidArgument,
    Canceled,
    TimedOut,
    NetworkUnreachable,
    ConnectionLost,
    AuthFailed,
    ServerIdentityUnknown,
    ServerIdentityChanged,
    SecurityPolicy,
    ProtocolError,
    NotADirectory,
    IsADirectory,
    NotAFile,
    DirectoryNotEmpty,
    InvalidName,
    ReadOnlyFilesystem,
    Locked,
    TooManyConnections,
    RateLimited,
    BridgeUnavailable,
    Sandbox,
    LocationGone,
    CrossesDevice,
    PasswordRequired,
    WrongPassword,
    TooMuchMemory,
    UnknownPacking,
    LinkLoop,
    LinkOutside,
    SourceChanged,
    Io,
    Internal,
}

impl ErrorKind {
    pub const ALL: [ErrorKind; 37] = [
        ErrorKind::NotFound,
        ErrorKind::AlreadyExists,
        ErrorKind::PermissionDenied,
        ErrorKind::NoSpace,
        ErrorKind::Unsupported,
        ErrorKind::InvalidArgument,
        ErrorKind::Canceled,
        ErrorKind::TimedOut,
        ErrorKind::NetworkUnreachable,
        ErrorKind::ConnectionLost,
        ErrorKind::AuthFailed,
        ErrorKind::ServerIdentityUnknown,
        ErrorKind::ServerIdentityChanged,
        ErrorKind::SecurityPolicy,
        ErrorKind::ProtocolError,
        ErrorKind::NotADirectory,
        ErrorKind::IsADirectory,
        ErrorKind::NotAFile,
        ErrorKind::DirectoryNotEmpty,
        ErrorKind::InvalidName,
        ErrorKind::ReadOnlyFilesystem,
        ErrorKind::Locked,
        ErrorKind::TooManyConnections,
        ErrorKind::RateLimited,
        ErrorKind::BridgeUnavailable,
        ErrorKind::Sandbox,
        ErrorKind::LocationGone,
        ErrorKind::CrossesDevice,
        ErrorKind::PasswordRequired,
        ErrorKind::WrongPassword,
        ErrorKind::TooMuchMemory,
        ErrorKind::UnknownPacking,
        ErrorKind::LinkLoop,
        ErrorKind::LinkOutside,
        ErrorKind::SourceChanged,
        ErrorKind::Io,
        ErrorKind::Internal,
    ];

    pub fn name(self) -> &'static str {
        match self {
            ErrorKind::NotFound => "NotFound",
            ErrorKind::AlreadyExists => "AlreadyExists",
            ErrorKind::PermissionDenied => "PermissionDenied",
            ErrorKind::NoSpace => "NoSpace",
            ErrorKind::Unsupported => "Unsupported",
            ErrorKind::InvalidArgument => "InvalidArgument",
            ErrorKind::Canceled => "Canceled",
            ErrorKind::TimedOut => "TimedOut",
            ErrorKind::NetworkUnreachable => "NetworkUnreachable",
            ErrorKind::ConnectionLost => "ConnectionLost",
            ErrorKind::AuthFailed => "AuthFailed",
            ErrorKind::ServerIdentityUnknown => "ServerIdentityUnknown",
            ErrorKind::ServerIdentityChanged => "ServerIdentityChanged",
            ErrorKind::SecurityPolicy => "SecurityPolicy",
            ErrorKind::ProtocolError => "ProtocolError",
            ErrorKind::NotADirectory => "NotADirectory",
            ErrorKind::IsADirectory => "IsADirectory",
            ErrorKind::NotAFile => "NotAFile",
            ErrorKind::DirectoryNotEmpty => "DirectoryNotEmpty",
            ErrorKind::InvalidName => "InvalidName",
            ErrorKind::ReadOnlyFilesystem => "ReadOnlyFilesystem",
            ErrorKind::Locked => "Locked",
            ErrorKind::TooManyConnections => "TooManyConnections",
            ErrorKind::RateLimited => "RateLimited",
            ErrorKind::BridgeUnavailable => "BridgeUnavailable",
            ErrorKind::Sandbox => "Sandbox",
            ErrorKind::LocationGone => "LocationGone",
            ErrorKind::CrossesDevice => "CrossesDevice",
            ErrorKind::PasswordRequired => "PasswordRequired",
            ErrorKind::WrongPassword => "WrongPassword",
            ErrorKind::TooMuchMemory => "TooMuchMemory",
            ErrorKind::UnknownPacking => "UnknownPacking",
            ErrorKind::LinkLoop => "LinkLoop",
            ErrorKind::LinkOutside => "LinkOutside",
            ErrorKind::SourceChanged => "SourceChanged",
            ErrorKind::Io => "Io",
            ErrorKind::Internal => "Internal",
        }
    }

    pub fn from_name(name: &str) -> ErrorKind {
        let bare = name.strip_prefix("org.netvfs.Error.").unwrap_or(name);
        if bare == "Timeout" {
            return ErrorKind::TimedOut;
        }
        ErrorKind::ALL
            .iter()
            .copied()
            .find(|k| k.name() == bare)
            .unwrap_or(ErrorKind::ProtocolError)
    }

    pub fn is_transient(self) -> bool {
        matches!(
            self,
            ErrorKind::TimedOut
                | ErrorKind::NetworkUnreachable
                | ErrorKind::ConnectionLost
                | ErrorKind::TooManyConnections
                | ErrorKind::RateLimited
                | ErrorKind::Locked
                | ErrorKind::BridgeUnavailable
        )
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
    pub detail: Option<String>,
    pub retry_after_ms: Option<u64>,
    pub subject: Option<Uri>,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Error {
        Error {
            kind,
            message: message.into(),
            detail: None,
            retry_after_ms: None,
            subject: None,
        }
    }

    pub fn about(mut self, uri: &Uri) -> Error {
        if self.subject.is_none() {
            self.subject = Some(uri.clone());
        }
        self
    }

    pub fn kind(kind: ErrorKind) -> Error {
        Error::new(kind, String::new())
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Error {
        self.detail = Some(detail.into());
        self
    }

    pub fn is(&self, kind: ErrorKind) -> bool {
        self.kind == kind
    }

    pub fn from_io(err: &std::io::Error) -> Error {
        Error::new(io_kind(err), err.to_string())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.message.is_empty() {
            write!(f, "{}", self.kind)
        } else {
            write!(f, "{}: {}", self.kind, self.message)
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(err: std::io::Error) -> Error {
        Error::from_io(&err)
    }
}

impl From<rustix::io::Errno> for Error {
    fn from(err: rustix::io::Errno) -> Error {
        Error::from(std::io::Error::from(err))
    }
}

impl From<rusqlite::Error> for Error {
    fn from(err: rusqlite::Error) -> Error {
        use rusqlite::ErrorCode as C;
        let kind = match err.sqlite_error_code() {
            Some(C::DiskFull) => ErrorKind::NoSpace,
            Some(C::ReadOnly) => ErrorKind::ReadOnlyFilesystem,
            Some(C::SystemIoFailure) => ErrorKind::Io,
            _ => ErrorKind::Internal,
        };
        Error::new(kind, err.to_string())
    }
}

fn io_kind(err: &std::io::Error) -> ErrorKind {
    use std::io::ErrorKind as K;
    if let Some(code) = err.raw_os_error() {
        if let Some(kind) = errno_kind(code) {
            return kind;
        }
    }
    match err.kind() {
        K::NotFound => ErrorKind::NotFound,
        K::PermissionDenied => ErrorKind::PermissionDenied,
        K::AlreadyExists => ErrorKind::AlreadyExists,
        K::InvalidInput | K::InvalidData => ErrorKind::InvalidArgument,
        K::TimedOut => ErrorKind::TimedOut,
        K::Unsupported => ErrorKind::Unsupported,
        K::Interrupted => ErrorKind::Canceled,
        K::StorageFull => ErrorKind::NoSpace,
        _ => ErrorKind::Io,
    }
}

fn errno_kind(code: i32) -> Option<ErrorKind> {
    use rustix::io::Errno;
    let e = Errno::from_raw_os_error(code);
    Some(if e == Errno::NOSPC || e == Errno::DQUOT {
        ErrorKind::NoSpace
    } else if e == Errno::ROFS {
        ErrorKind::ReadOnlyFilesystem
    } else if e == Errno::NOTDIR {
        ErrorKind::NotADirectory
    } else if e == Errno::ISDIR {
        ErrorKind::IsADirectory
    } else if e == Errno::NOTEMPTY {
        ErrorKind::DirectoryNotEmpty
    } else if e == Errno::NAMETOOLONG || e == Errno::ILSEQ {
        ErrorKind::InvalidName
    } else if e == Errno::XDEV {
        ErrorKind::CrossesDevice
    } else if e == Errno::ACCESS || e == Errno::PERM {
        ErrorKind::PermissionDenied
    } else if e == Errno::NOENT {
        ErrorKind::NotFound
    } else if e == Errno::EXIST {
        ErrorKind::AlreadyExists
    } else if e == Errno::OPNOTSUPP || e == Errno::NOSYS {
        ErrorKind::Unsupported
    } else if e == Errno::BUSY || e == Errno::TXTBSY {
        ErrorKind::Locked
    } else {
        return None;
    })
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_storage_without_an_errno_is_no_space() {
        let err = std::io::Error::new(std::io::ErrorKind::StorageFull, "reserve reached");
        assert_eq!(Error::from_io(&err).kind, ErrorKind::NoSpace);
    }

    #[test]
    fn names_round_trip() {
        for kind in ErrorKind::ALL {
            assert_eq!(ErrorKind::from_name(kind.name()), kind);
            assert_eq!(
                ErrorKind::from_name(&format!("org.netvfs.Error.{}", kind.name())),
                kind
            );
        }
    }

    #[test]
    fn the_bridge_timeout_is_a_timeout() {
        assert_eq!(
            ErrorKind::from_name("org.netvfs.Error.Timeout"),
            ErrorKind::TimedOut
        );
        assert_eq!(ErrorKind::from_name("Timeout"), ErrorKind::TimedOut);
    }

    #[test]
    fn unknown_bridge_error_is_protocol_error() {
        assert_eq!(
            ErrorKind::from_name("org.netvfs.Error.Brandnew"),
            ErrorKind::ProtocolError
        );
    }

    #[test]
    fn the_first_subject_named_stays() {
        let inner = Uri::parse("lautta://nas/a/b").unwrap();
        let outer = Uri::parse("lautta://nas/a").unwrap();
        let e = Error::kind(ErrorKind::NotFound).about(&inner).about(&outer);
        assert_eq!(e.subject, Some(inner));
        assert_eq!(Error::kind(ErrorKind::NotFound).subject, None);
    }

    #[test]
    fn errno_mapping() {
        let e = Error::from(std::io::Error::from_raw_os_error(
            rustix::io::Errno::NOSPC.raw_os_error(),
        ));
        assert_eq!(e.kind, ErrorKind::NoSpace);
        let e = Error::from(std::io::Error::from_raw_os_error(
            rustix::io::Errno::XDEV.raw_os_error(),
        ));
        assert_eq!(e.kind, ErrorKind::CrossesDevice);
        let e = Error::from(std::io::Error::from_raw_os_error(
            rustix::io::Errno::NOTEMPTY.raw_os_error(),
        ));
        assert_eq!(e.kind, ErrorKind::DirectoryNotEmpty);
        let e = Error::from(std::io::Error::new(std::io::ErrorKind::NotFound, "x"));
        assert_eq!(e.kind, ErrorKind::NotFound);
    }

    #[test]
    fn transient() {
        assert!(ErrorKind::ConnectionLost.is_transient());
        assert!(!ErrorKind::NotFound.is_transient());
        assert!(!ErrorKind::AuthFailed.is_transient());
    }

    #[test]
    fn database_errors_keep_what_the_storage_said() {
        let sqlite = |code: i32| {
            Error::from(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(code),
                None,
            ))
            .kind
        };
        assert_eq!(sqlite(rusqlite::ffi::SQLITE_FULL), ErrorKind::NoSpace);
        assert_eq!(
            sqlite(rusqlite::ffi::SQLITE_READONLY),
            ErrorKind::ReadOnlyFilesystem
        );
        assert_eq!(sqlite(rusqlite::ffi::SQLITE_IOERR), ErrorKind::Io);
        assert_eq!(sqlite(rusqlite::ffi::SQLITE_CORRUPT), ErrorKind::Internal);
        assert_eq!(
            Error::from(rusqlite::Error::QueryReturnedNoRows).kind,
            ErrorKind::Internal
        );
    }

    #[test]
    fn a_database_that_can_grow_no_more_is_no_space() {
        let dir = tempfile::tempdir().unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("t.db")).unwrap();
        conn.execute_batch("CREATE TABLE t(x BLOB); PRAGMA max_page_count = 2;")
            .unwrap();
        let err = conn
            .execute("INSERT INTO t VALUES (zeroblob(65536))", [])
            .map_err(Error::from)
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NoSpace, "{err}");
    }
}
