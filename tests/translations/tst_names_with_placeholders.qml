// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import "../../qml/components/transfers/TransferText.js" as TransferText
import "../../qml/components/directory/DirFormat.js" as DirFormat

QtObject {
    property bool reachedEnd

    function same(got, want, what) {
        if (got !== want)
            console.error("FAILED: " + what + ": \"" + got + "\", not \"" + want + "\"")
    }

    Component.onCompleted: {
        same(qsTrId("lautta-app-name"), "Lautta", "the catalogue is installed")
        var copy = { "kind": "copy", "itemsTotal": 1, "direction": "", "title": "50%1.txt", "destName": "Documents" }
        same(TransferText.forms(copy).join(" | "),
             "Copy 50%1.txt to Documents | Copying 50%1.txt to Documents | Copied 50%1.txt to Documents",
             "a transfer title keeps a name with %1")
        var move = { "kind": "move", "itemsTotal": 1, "title": "C%2B%2B Primer.pdf", "destName": "Books" }
        same(TransferText.forms(move)[0], "Move C%2B%2B Primer.pdf to Books", "a transfer title keeps a name with %2")
        same(DirFormat.transferText("uploading:40", "Team%201"), "Uploading to Team%201 · 40%",
             "a place name with %2 keeps it")
        reachedEnd = true
    }
}
