// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import "../../../qml/components/Open.js" as Open
import "../check.js" as Check

QtObject {
    id: root

    property bool reachedEnd
    property var pushed: []
    property var noted: []

    property QtObject stack: QtObject {
        function push(url, props) {
            root.pushed.push({ "page": String(url).replace(/^.*\/qml\//, ""), "props": props })
        }
    }

    property QtObject app: QtObject {
        function viewerFor(uri, mimeType) {
            return { "mp4": "video", "jpg": "image", "mp3": "audio", "bz2": "archive", "docx": "external" }[uri.replace(/^.*\./, "")]
        }
        function noteOpened(uri) {
            root.noted.push(uri)
        }
        function isLocal(uri) {
            return uri.indexOf("lautta://user-") === 0
        }
        function localUrl(uri) {
            return ""
        }
        function parentUri(uri) {
            return uri.replace(/[^\/]*$/, "")
        }
    }

    function open(uri, folderUri, tileSize, mime) {
        pushed = []
        var viewer = Open.open(stack, app, uri, false, mime, folderUri, tileSize)
        return { "viewer": viewer, "pushed": pushed }
    }

    Component.onCompleted: {
        Check.same(open("lautta://user-videos/a.mp4", "", 120, "video/mp4"), { "viewer": "video", "pushed": [{ "page": "viewers/ImageViewer.qml",
             "props": { "uri": "lautta://user-videos/a.mp4", "folderUri": "lautta://user-videos/", "tileSize": 120, "video": true, "mimeType": "video/mp4" } }] },
             "a video opens in the photos' viewer, on its folder, marked as a video")
        Check.same(open("lautta://user-pictures/b.jpg", "lautta://search/", 0), { "viewer": "image", "pushed": [{ "page": "viewers/ImageViewer.qml",
             "props": { "uri": "lautta://user-pictures/b.jpg", "folderUri": "lautta://search/", "tileSize": 0, "video": false, "mimeType": "" } }] },
             "a photo opens there as a photo, in the folder given")
        Check.same(open("lautta://user-music/c.mp3", "", 0), { "viewer": "audio", "pushed": [{ "page": "viewers/MediaPlayer.qml",
             "props": { "uri": "lautta://user-music/c.mp3" } }] },
             "audio keeps its own player")
        Check.same(open("lautta://user-documents/d.tar.bz2", "", 0), { "viewer": "archive", "pushed": [{ "page": "pages/DirectoryPage.qml",
             "props": { "archiveSource": "lautta://user-documents/d.tar.bz2" } }] },
             "an archive's folder page opens at once and opens the archive itself")
        Check.same(noted, ["lautta://user-documents/d.tar.bz2"], "the viewers note their files, an archive is noted on opening")
        noted = []
        Check.same(open("lautta://user-documents/e.docx", "", 0), { "viewer": "external", "pushed": [] },
             "a document opens in another app")
        Check.same(noted, ["lautta://user-documents/e.docx"], "and shows up in recents")
        noted = []
        Check.same(open("lautta://nv-nas/e.docx", "", 0), { "viewer": "external", "pushed": [{ "page": "dialogs/OpenRemoteDialog.qml",
             "props": { "uri": "lautta://nv-nas/e.docx" } }] },
             "a document on a server is fetched first")
        Check.same(noted, [], "and noted once it is there")
        reachedEnd = true
    }
}
