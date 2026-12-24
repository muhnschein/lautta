// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/components"
import "../../qml/pages"
import "check.js" as Check

ApplicationWindow {
    id: test
    property bool reachedEnd

    ViewerTools { id: tools }

    initialPage: Component { HomePage { } }

    HomeHandlers { }

    Component {
        id: plainDialog

        Dialog { }
    }

    function closeDialog() {
        var dialog = pageStack.push(plainDialog)
        if (!Check.waitFor(tools.pump, function () { return !pageStack.busy }, "the dialog to open"))
            return false
        dialog.accept()
        return Check.that(pageStack.busy, "the dialog closes")
    }

    function checkFolderWhileDialogCloses() {
        var dest = "lautta://user-documents/"
        if (!closeDialog())
            return
        Bridge.mounted(dest)
        Check.waitFor(tools.pump, function () {
            return !pageStack.busy && pageStack.currentPage.uri === dest
        }, "the drive's folder to open, current page: " + pageStack.currentPage)
        Check.that(pageStack.depth === 2, "folder opened once: depth " + pageStack.depth)
    }

    Component.onCompleted: {
        checkFolderWhileDialogCloses()
        reachedEnd = true
    }
}
