// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../../../qml/components/FolderNames.js" as FolderNames

QtObject {
    property bool reachedEnd
    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    Component.onCompleted: {
        var docs = "lautta://user-documents/"
        check(App.locationName(docs) === "Documents", "the folder's own name first: " + App.locationName(docs))
        var names = FolderNames.standard()
        check(names["user-documents"] !== "Documents", "the name differs from the folder's")
        App.setFolderNames(JSON.stringify(names))
        check(App.locationName(docs) === names["user-documents"], "the given name: " + App.locationName(docs))
        App.setFolderNames("not json")
        check(App.locationName(docs) === names["user-documents"], "bad input changes nothing")
        App.setFolderNames(JSON.stringify({}))
        check(App.locationName(docs) === "Documents", "no names, folder's own again")
        reachedEnd = true
    }
}
