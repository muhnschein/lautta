// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "ViewerImage.js" as ViewerImage

Image {
    id: prefetch

    objectName: "viewerPrefetch"
    visible: false
    autoTransform: true
    cache: true
    sourceSize.width: Screen.width
    sourceSize.height: Screen.height

    property ServerWait serverWait: ServerWait {
        onErrorKindChanged: if (errorKind !== "") prefetch.stop()
    }

    function start(uri, mimeType) {
        serverWait.uri = uri
        source = App.viewerFor(uri, mimeType || "") === "image" ? ViewerImage.source(uri) : ""
    }

    function stop() {
        source = ""
    }

    onStatusChanged: {
        if (status !== Image.Loading)
            source = ""
    }
}
