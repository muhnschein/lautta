// SPDX-License-Identifier: LGPL-2.1-or-later
.pragma library

var viewerPages = {
    "image": "../viewers/ImageViewer.qml",
    "text": "../viewers/TextViewer.qml",
    "markdown": "../viewers/MarkdownViewer.qml",
    "prose": "../viewers/MarkdownViewer.qml",
    "audio": "../viewers/MediaPlayer.qml",
    "video": "../viewers/ImageViewer.qml",
    "pdf": "../viewers/PdfViewer.qml"
}

function open(pageStack, app, uri, isDir, mimeType, folderUri, tileSize) {
    if (isDir) {
        pageStack.push(Qt.resolvedUrl("../pages/DirectoryPage.qml"), { "uri": uri })
        return "folder"
    }
    var viewer = app.viewerFor(uri, mimeType || "")
    if (viewer === "archive") {
        app.noteOpened(uri)
        pageStack.push(Qt.resolvedUrl("../pages/DirectoryPage.qml"), { "archiveSource": uri })
        return viewer
    }
    var page = viewerPages[viewer]
    if (page) {
        var props = { "uri": uri }
        if (viewer === "image" || viewer === "video") {
            props.folderUri = folderUri || app.parentUri(uri)
            props.tileSize = tileSize || 0
            props.video = viewer === "video"
            props.mimeType = mimeType || ""
        }
        pageStack.push(Qt.resolvedUrl(page), props)
        return viewer
    }
    openWith(pageStack, app, uri)
    return "external"
}

function openWith(pageStack, app, uri) {
    if (app.isLocal(uri)) {
        app.noteOpened(uri)
        Qt.openUrlExternally(app.localUrl(uri))
    } else {
        pageStack.push(Qt.resolvedUrl("../dialogs/OpenRemoteDialog.qml"), { "uri": uri })
    }
}
