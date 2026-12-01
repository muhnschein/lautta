// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0

Item {
    property bool reachedEnd

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    ViewerTools { id: tools }
    Image { id: picture }

    function opens(uri, name) {
        check(tools.installFixture(Qt.resolvedUrl("fixtures/camera.jpg"), uri), "fixture " + name)
        picture.source = ""
        picture.source = App.localUrl(uri)
        check(picture.status === Image.Ready, "a file named " + name + " opens from its local URL " + picture.source)
    }

    Component.onCompleted: {
        opens("lautta://user-documents/Invoice%20%2312.jpg", "Invoice #12.jpg")
        opens("lautta://user-documents/My%2520Doc.jpg", "My%20Doc.jpg")
        opens("lautta://user-documents/why%3F.jpg", "why?.jpg")
        reachedEnd = true
    }
}
