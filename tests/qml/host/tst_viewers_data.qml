// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../wait.js" as Wait

Item {
    id: root
    property bool reachedEnd

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function settle(model) {
        Wait.until(tools.pump, function () { return !model.loading })
    }

    ViewerTools { id: tools }
    ExifModel { id: exif }
    GalleryListModel { id: images }

    Repeater {
        id: imageRows
        model: images
        delegate: Item {
            property string rowUri: uri
            property string rowName: name
            property bool rowVideo: video
            property string rowMime: mimeType
        }
    }

    Component.onCompleted: {
        check(tools.installFixture(Qt.resolvedUrl("fixtures/data.bin"), "lautta://user-documents/data.bin"), "bin fixture")
        check(tools.installFixture(Qt.resolvedUrl("fixtures/photo.jpg"), "lautta://user-pictures/photo.jpg"), "jpeg fixture")

        exif.uri = "lautta://user-pictures/photo.jpg"
        check(exif.loading, "exif loading")
        settle(exif)
        var info = JSON.parse(exif.infoJson)
        check(exif.hasExif && info.hasExif, "has exif")
        check(info.make === "Jolla" && info.model === "Jolla C2", "camera " + exif.infoJson)
        check(info.iso === 50 && info.orientation === 6 && info.exposure === "1/640 s", "exposure fields " + exif.infoJson)
        check(info.aperture === "f/1.8" && info.dateTaken.indexOf("2026") >= 0, "aperture and date")
        check(Math.abs(info.latitude - 60.15) < 0.001 && Math.abs(info.longitude - 24.95) < 0.001, "gps")
        check(info.name === "photo.jpg" && info.size > 0, "file facts")
        exif.uri = "lautta://user-documents/data.bin"
        settle(exif)
        check(!exif.hasExif && JSON.parse(exif.infoJson).hasExif === false, "no exif in a binary file")
        exif.uri = "lautta://user-pictures/nope.jpg"
        settle(exif)
        check(exif.errorKind === "NotFound", "exif error")

        images.folderUri = "lautta://user-pictures/"
        settle(images)
        check(images.count === 1 && imageRows.count === 1, "one image in the folder " + images.count)
        check(imageRows.itemAt(0).rowUri === "lautta://user-pictures/photo.jpg" && imageRows.itemAt(0).rowName === "photo.jpg"
              && !imageRows.itemAt(0).rowVideo, "image row")
        check(images.indexOf("lautta://user-pictures/photo.jpg") === 0 && images.indexOf("lautta://user-pictures/other.jpg") === -1, "indexOf")
        check(tools.installFixture(Qt.resolvedUrl("fixtures/photo.jpg"), "lautta://user-pictures/a.jpg"), "second image")
        images.reload()
        settle(images)
        check(images.count === 2 && imageRows.itemAt(0).rowName === "a.jpg", "reload sees the new image, in name order")
        check(tools.installFixture(Qt.resolvedUrl("fixtures/data.bin"), "lautta://user-pictures/b.mp4"), "video")
        images.reload()
        settle(images)
        check(images.count === 3 && imageRows.itemAt(1).rowName === "b.mp4" && imageRows.itemAt(1).rowVideo
              && !imageRows.itemAt(2).rowVideo, "a video sits among the photos, marked as one")
        check(imageRows.itemAt(1).rowMime === "video/mp4" && imageRows.itemAt(0).rowMime === "image/jpeg",
              "rows carry their type: " + imageRows.itemAt(1).rowMime + " " + imageRows.itemAt(0).rowMime)
        images.folderUri = "lautta://user-pictures/nope/"
        settle(images)
        check(images.errorKind === "NotFound", "image list error " + images.errorKind)
        reachedEnd = true
    }
}
