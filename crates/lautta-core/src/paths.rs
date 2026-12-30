// SPDX-License-Identifier: LGPL-2.1-or-later

use std::path::{Path, PathBuf};

pub const ORGANIZATION: &str = "org.netvfs";
pub const APPLICATION: &str = "lautta";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub home: PathBuf,
}

impl AppPaths {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    pub fn from_env() -> Self {
        Self::new(std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from))
    }

    #[must_use]
    pub fn data_dir(&self) -> PathBuf {
        self.home
            .join(".local/share")
            .join(ORGANIZATION)
            .join(APPLICATION)
    }

    #[must_use]
    pub fn cache_dir(&self) -> PathBuf {
        self.home.join(".cache").join(ORGANIZATION).join(APPLICATION)
    }

    #[must_use]
    pub fn database(&self) -> PathBuf {
        self.data_dir().join("lautta.db")
    }

    #[must_use]
    pub fn trash_dir(&self) -> PathBuf {
        self.data_dir().join("trash")
    }

    #[must_use]
    pub fn bridge_socket(&self) -> PathBuf {
        self.data_dir().join("netvfs/bridge.sock")
    }

    #[must_use]
    pub fn thumbs_dir(&self) -> PathBuf {
        self.cache_dir().join("thumbs")
    }

    #[must_use]
    pub fn index_database(&self) -> PathBuf {
        self.cache_dir().join("names.db")
    }

    #[must_use]
    pub fn scan_dir(&self) -> PathBuf {
        self.cache_dir().join("scan")
    }

    #[must_use]
    pub fn opened_dir(&self) -> PathBuf {
        self.home.join("Downloads/Lautta/Opened")
    }

    #[must_use]
    pub fn media_root(&self, user: &str) -> PathBuf {
        Path::new("/run/media").join(user)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_matches_spec() {
        let p = AppPaths::new("/home/defaultuser");
        assert_eq!(
            p.database(),
            Path::new("/home/defaultuser/.local/share/org.netvfs/lautta/lautta.db")
        );
        assert_eq!(
            p.bridge_socket(),
            Path::new("/home/defaultuser/.local/share/org.netvfs/lautta/netvfs/bridge.sock")
        );
        assert_eq!(
            p.trash_dir(),
            Path::new("/home/defaultuser/.local/share/org.netvfs/lautta/trash")
        );
        assert_eq!(
            p.thumbs_dir(),
            Path::new("/home/defaultuser/.cache/org.netvfs/lautta/thumbs")
        );
        assert_eq!(
            p.scan_dir(),
            Path::new("/home/defaultuser/.cache/org.netvfs/lautta/scan")
        );
        assert_eq!(
            p.opened_dir(),
            Path::new("/home/defaultuser/Downloads/Lautta/Opened")
        );
        assert_eq!(p.media_root("defaultuser"), Path::new("/run/media/defaultuser"));
    }
}
