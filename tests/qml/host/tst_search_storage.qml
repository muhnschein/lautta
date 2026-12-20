// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../wait.js" as Wait

Item {
    id: root
    property bool reachedEnd

    property real freed: -1
    property string failure: ""
    property int recentsCleared: 0

    SearchTestSupport { id: support }
    CacheInfo {
        id: cache
        onCacheCleared: root.freed = freedBytes
        onFailed: root.failure = kind
        onRecentsCleared: root.recentsCleared += 1
    }
    ViewerNotes { id: notes }
    RecentsModel { id: recents }

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function until(cond, ms) {
        return Wait.until(support.spin, cond, ms / 1000)
    }

    Component.onCompleted: {
        support.prepare()
        var dir = ".cache/org.netvfs/lautta/"
        support.write(dir + "thumbs/a.thumb", new Array(1001).join("x"), 0)
        support.write(dir + "archives/x/file", new Array(501).join("y"), 0)
        support.write(dir + "other/keep.txt", "other", 0)
        support.write("Documents/srch_storage_keep.txt", "mine", 0)

        cache.refresh()
        check(until(function () { return cache.thumbnailBytes >= 1000 }, 30000), "thumbnail size known: " + cache.thumbnailBytes)
        check(cache.archiveBytes >= 500, "archive size " + cache.archiveBytes)
        check(cache.cacheBytes >= 1500, "total " + cache.cacheBytes)

        cache.clearCache()
        check(cache.busy, "clearing shows busy at once")
        check(until(function () { return root.freed >= 0 }, 30000), "cache cleared: " + root.failure)
        check(root.freed >= 1500, "freed bytes " + root.freed)
        check(!support.exists(dir + "thumbs/a.thumb"), "thumbnails removed")
        check(!support.exists(dir + "archives/x/file"), "archive cache removed")
        check(support.exists(dir + "other/keep.txt"), "other cache files are kept")
        check(support.exists("Documents/srch_storage_keep.txt"), "user files are kept")
        check(until(function () { return cache.thumbnailBytes === 0 && !cache.busy }, 30000), "sizes refreshed after clearing")

        notes.noteOpened("lautta://user-documents/srch_storage_keep.txt")
        recents.reload()
        check(until(function () { return recents.count === 1 }, 30000), "an opened file is recent: " + recents.count)
        support.write("Documents/srch_storage_seen.txt", "seen", 0)
        notes.noteViewed("lautta://user-documents/srch_storage_seen.txt")
        recents.reload()
        check(until(function () { return recents.count === 2 }, 30000), "a previewed file is recent: " + recents.count)
        cache.clearRecents()
        check(until(function () { return root.recentsCleared === 1 }, 30000), "recents cleared: " + root.failure)
        recents.reload()
        check(until(function () { return recents.count === 0 }, 30000), "no recents after clearing: " + recents.count)
        check(root.failure === "", "nothing failed: " + root.failure)
        reachedEnd = true
    }
}
