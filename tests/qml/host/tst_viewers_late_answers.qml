// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../wait.js" as Wait

Item {
    id: root
    property bool reachedEnd
    readonly property string dir: "lautta://user-documents/"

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

    function install(fixture, name) {
        check(tools.installFixture(Qt.resolvedUrl("fixtures/" + fixture), root.dir + name), fixture + " installed")
    }

    ViewerTools { id: tools }
    TextDocument { id: text }
    TextDocument { id: textShown }
    MarkdownDocument { id: md }
    MarkdownDocument { id: mdShown }
    ExifModel { id: exif }
    ExifModel { id: exifShown }
    AudioInfo { id: audio }
    AudioInfo { id: audioShown }
    GalleryListModel { id: gallery }
    GalleryListModel { id: galleryShown }

    Component.onCompleted: {
        install("notes-crlf.txt", "notes.txt")
        install("doc.md", "doc.md")
        install("camera.jpg", "camera.jpg")
        install("tagged.mp3", "tagged.mp3")

        text.uri = root.dir + "notes.txt"
        text.uri = ""
        md.uri = root.dir + "doc.md"
        md.uri = ""
        exif.uri = root.dir + "camera.jpg"
        exif.uri = ""
        audio.uri = root.dir + "tagged.mp3"
        audio.uri = ""
        gallery.folderUri = root.dir
        gallery.folderUri = "not a folder"

        textShown.uri = root.dir + "notes.txt"
        mdShown.uri = root.dir + "doc.md"
        exifShown.uri = root.dir + "camera.jpg"
        audioShown.uri = root.dir + "tagged.mp3"
        galleryShown.folderUri = root.dir
        check(until(function () {
            return textShown.loaded && mdShown.blockCount > 0 && exifShown.hasExif && audioShown.title !== ""
                && galleryShown.count > 0
        }), "the same files show where they are still wanted")
        staysQuietFor(500)

        check(!text.loaded && text.text === "", "a text no longer wanted stays empty: " + text.text)
        check(md.blockCount === 0, "a markdown file no longer wanted stays empty: " + md.blockCount)
        check(!exif.hasExif && exif.infoJson === "", "photo details no longer wanted stay empty")
        check(audio.title === "", "song details no longer wanted stay empty: " + audio.title)
        check(gallery.count === 0, "a gallery no longer wanted stays empty: " + gallery.count)

        check(galleryShown.indexOf("not an address") === -1, "a bad address is in no gallery")

        text.uri = root.dir + "missing.txt"
        check(until(function () { return !text.loading && text.errorKind !== "" }), "missing file fails")
        check(text.size === -1 && !text.loaded, "a failed text has no size: " + text.size)
        text.uri = root.dir + "notes.txt"
        check(text.errorKind === "" && text.errorMessage === "", "a new load drops the old error at once")
        check(until(function () { return text.loaded }), "the next file loads")
        reachedEnd = true
    }
}
