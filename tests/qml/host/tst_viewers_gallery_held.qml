// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../wait.js" as Wait

Item {
    id: root
    property bool reachedEnd
    readonly property string dir: "lautta://user-pictures/"

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function until(cond) {
        return Wait.until(tools.pump, cond, 30)
    }

    function staysQuietFor(ms) {
        tools.pump(ms)
    }

    function addPhoto(name) {
        check(tools.installFixture(Qt.resolvedUrl("fixtures/photo.jpg"), dir + name), name + " installed")
    }

    ViewerTools { id: tools }
    GalleryListModel { id: gallery }
    GalleryListModel { id: free }

    Component.onCompleted: {
        addPhoto("a.jpg")
        gallery.folderUri = dir
        free.folderUri = dir
        check(until(function () { return gallery.count === 1 && free.count === 1 }), "both list the first photo")

        gallery.held = true
        addPhoto("b.jpg")
        gallery.reload()
        free.reload()
        check(until(function () { return free.count === 2 }), "the free list shows the second photo")
        staysQuietFor(500)
        check(gallery.count === 1 && gallery.loading, "a held list keeps its rows and says it loads: " + gallery.count + " " + gallery.loading)

        gallery.held = false
        check(until(function () { return !gallery.loading }), "a released list finishes")
        check(gallery.count === 2 && gallery.indexOf(dir + "b.jpg") === 1, "a released list shows the second photo: " + gallery.count)

        gallery.held = true
        gallery.folderUri = dir + "nope/"
        check(until(function () { return !gallery.loading }), "a failure shows while held")
        check(gallery.errorKind === "NotFound" && gallery.count === 2, "the failure is told: " + gallery.errorKind)
        reachedEnd = true
    }
}
