// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Sailfish.Share 1.0
import Lautta 1.0

Item {
    id: root

    property string uri
    readonly property bool busy: asked !== 0
    property int asked
    property string pending

    signal failed(string kind, string message)

    function openWith() {
        run("open")
    }

    function share() {
        run("share")
    }

    function run(what) {
        if (App.isLocal(uri)) {
            deliver(what, App.localUrl(uri))
        } else if (!busy) {
            pending = what
            asked = App.prepareExternal(uri)
        }
    }

    function stop() {
        if (asked !== 0) {
            App.cancelExternal(asked)
            asked = 0
        }
    }

    onUriChanged: stop()
    Component.onDestruction: stop()

    function deliver(what, fileUrl) {
        if (what === "share") {
            shareAction.resources = [fileUrl]
            shareAction.mimeType = mimeForViewer(App.viewerFor(uri, ""))
            shareAction.trigger()
        } else {
            tools.noteOpened(uri)
            Qt.openUrlExternally(fileUrl)
        }
    }

    function mimeForViewer(viewer) {
        switch (viewer) {
        case "image": return "image/*"
        case "text":
        case "prose": return "text/plain"
        case "markdown": return "text/markdown"
        case "audio": return "audio/*"
        case "video": return "video/*"
        case "pdf": return "application/pdf"
        default: return "application/octet-stream"
        }
    }

    Connections {
        target: App
        onExternalReady: {
            if (id !== 0 && id === root.asked) {
                root.asked = 0
                root.deliver(root.pending, fileUrl)
            }
        }
        onExternalFailed: {
            if (id !== 0 && id === root.asked) {
                root.asked = 0
                root.failed(kind, message)
            }
        }
    }

    ShareAction { id: shareAction }

    ViewerTools { id: tools }
}
