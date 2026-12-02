// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0

Item {
    property bool reachedEnd
    property var win

    function expect(ok, what) {
        if (!ok)
            console.error(what)
    }

    Component.onCompleted: {
        var docs = "lautta://user-documents/"
        var name = qsTrId("lautta-folder-documents")
        expect(name !== "Documents", "the test needs a name other than the folder's own: " + name)
        var component = Qt.createComponent(Qt.resolvedUrl("../../qml/harbour-lautta.qml"))
        expect(component.status === Component.Ready, "the app's window: " + component.errorString())
        win = component.createObject(null)
        expect(App.locationName(docs) === name, "Documents shows the translated name, not " + App.locationName(docs))
        reachedEnd = true
    }
}
