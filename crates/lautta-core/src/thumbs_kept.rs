// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::entry::Entry;
use crate::mime::{category_of, FileCategory};
use crate::thumbs::{covers, shorter_side, thumb_key, ThumbnailCache, THUMB_SIZES};
use std::borrow::Cow;

const FILLED: &str = "filled:";

pub(crate) struct KeptTiles {
    uri: String,
    photo: bool,
    modified: Option<i64>,
    length: Option<u64>,
    etag: Option<Vec<u8>>,
}

pub(crate) fn file_key(uri: &str, size: u32, entry: &Entry) -> String {
    let uri = with_length(Cow::Borrowed(uri), entry.size);
    thumb_key(&uri, size, entry.modified_ms(), entry.etag.as_deref())
}

fn with_length(uri: Cow<'_, str>, length: Option<u64>) -> Cow<'_, str> {
    match length {
        Some(length) => Cow::Owned(format!("{length}:{uri}")),
        None => uri,
    }
}

impl KeptTiles {
    pub(crate) fn of(uri: &str, entry: &Entry, local: bool) -> KeptTiles {
        KeptTiles {
            uri: uri.to_owned(),
            photo: !local && category_of(entry) == FileCategory::Image,
            modified: entry.modified_ms(),
            length: entry.size,
            etag: entry.etag.clone(),
        }
    }

    pub(crate) fn key(&self, size: u32) -> String {
        let uri = if self.photo {
            Cow::Owned(format!("{FILLED}{}", self.uri))
        } else {
            Cow::Borrowed(self.uri.as_str())
        };
        self.key_for(with_length(uri, self.length), size)
    }

    fn key_for(&self, uri: Cow<'_, str>, size: u32) -> String {
        thumb_key(&uri, size, self.modified, self.etag.as_deref())
    }

    pub(crate) fn get(&self, cache: &ThumbnailCache, size: u32) -> Option<Vec<u8>> {
        let key = self.key(size);
        cache.get(&key).or_else(|| {
            self.take_over_without_length(cache);
            cache.get(&key)
        })
    }

    fn take_over_without_length(&self, cache: &ThumbnailCache) {
        for size in THUMB_SIZES {
            let (key, without_length) = (self.key(size), self.key_for(Cow::Borrowed(&self.uri), size));
            if key == without_length {
                continue;
            }
            let Some(tile) = cache.get(&without_length) else {
                continue;
            };
            let good = !self.photo || covers(&tile, size);
            if cache.contains(&key) || (good && cache.put(&key, &tile).is_ok()) {
                cache.remove(&without_length);
            }
        }
    }

    pub(crate) fn larger(&self, cache: &ThumbnailCache, size: u32) -> Option<Vec<u8>> {
        THUMB_SIZES
            .into_iter()
            .filter(|s| *s > size)
            .find_map(|s| self.get(cache, s))
    }

    pub(crate) fn stand_in(&self, cache: &ThumbnailCache, shorter: u32) -> Option<Vec<u8>> {
        let ours = THUMB_SIZES.into_iter().rev().map(|s| self.key(s));
        let without_length = THUMB_SIZES
            .into_iter()
            .rev()
            .map(|s| self.key_for(Cow::Borrowed(&self.uri), s));
        ours.chain(without_length)
            .filter_map(|key| cache.get(&key))
            .find(|tile| shorter_side(tile) >= shorter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::Kind;

    #[test]
    fn only_photos_of_servers_have_a_key_of_their_own() {
        let own_key = |name: &str, local: bool| {
            let entry = Entry::new(name.as_bytes(), Kind::File);
            KeptTiles::of(name, &entry, local).key(256) != thumb_key(name, 256, None, None)
        };
        assert!(own_key("a.jpg", false));
        assert!(!own_key("a.jpg", true));
        assert!(!own_key("a.pdf", false));
    }
}
