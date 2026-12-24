// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::entry::Entry;
use crate::mime::{category_of, FileCategory};
use crate::thumbs::{covers, thumb_key, ThumbnailCache, THUMB_SIZES};
use std::borrow::Cow;

const SHARP: &str = "sharp:";

pub(crate) struct KeptTiles {
    uri: String,
    photo: bool,
    modified: Option<i64>,
    etag: Option<Vec<u8>>,
}

impl KeptTiles {
    pub(crate) fn of(uri: &str, entry: &Entry, local: bool) -> KeptTiles {
        KeptTiles {
            uri: uri.to_owned(),
            photo: !local && category_of(entry) == FileCategory::Image,
            modified: entry.modified_ms(),
            etag: entry.etag.clone(),
        }
    }

    pub(crate) fn key(&self, size: u32) -> String {
        if self.photo {
            self.key_for(Cow::Owned(format!("{SHARP}{}", self.uri)), size)
        } else {
            self.key_for(Cow::Borrowed(&self.uri), size)
        }
    }

    fn key_for(&self, uri: Cow<'_, str>, size: u32) -> String {
        thumb_key(&uri, size, self.modified, self.etag.as_deref())
    }

    pub(crate) fn get(&self, cache: &ThumbnailCache, kept: u32, wanted: u32) -> Option<Vec<u8>> {
        cache.get(&self.key(kept)).or_else(|| {
            let maybe_blurry = cache.get(&self.key_for(Cow::Borrowed(&self.uri), kept))?;
            covers(&maybe_blurry, wanted).then_some(maybe_blurry)
        })
    }

    pub(crate) fn larger(&self, cache: &ThumbnailCache, size: u32) -> Option<Vec<u8>> {
        THUMB_SIZES
            .into_iter()
            .filter(|s| *s > size)
            .find_map(|s| self.get(cache, s, size))
    }

    pub(crate) fn smaller(&self, cache: &ThumbnailCache, size: u32) -> Option<Vec<u8>> {
        THUMB_SIZES
            .into_iter()
            .rev()
            .filter(|s| *s < size)
            .find_map(|s| self.get(cache, s, s))
    }
}
