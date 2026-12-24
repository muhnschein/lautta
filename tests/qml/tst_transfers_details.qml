// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"
import "../../qml/components/ErrorText.js" as ErrorText
import "wait.js" as Wait

ApplicationWindow {
    id: test
    property bool reachedEnd
    property int task: -1
    property bool ended

    ViewerTools { id: tools }

    initialPage: Component {
        TransferDetailsPage {
            transferId: 1
        }
    }

    Component {
        id: details

        TransferDetailsPage { }
    }

    Connections {
        target: Operations
        onStarted: test.task = transferId
    }

    Connections {
        target: Transfers
        onFinished: test.ended = true
    }

    function waitFor(done, what) {
        if (!Wait.until(tools.pump, done))
            console.error("FAILED: timed out waiting for " + what)
    }

    function texts(item) {
        var found = item.text !== undefined && item.visible ? [item.text] : []
        for (var i = 0; i < item.children.length; ++i)
            found = found.concat(texts(item.children[i]))
        return found
    }

    function checkAFailedCompressNamesTheFileItCouldNotRead() {
        Operations.compress(JSON.stringify(["lautta://user-documents/gone.txt"]), "lautta://user-documents/", "packed", "zip", "")
        waitFor(function () { return test.ended }, "the compress to fail")
        var page = pageStack.push(details, { "transferId": test.task }, PageStackAction.Immediate)
        var message = ErrorText.message("NotFound", { "item": "gone.txt", "open": true })
        waitFor(function () { return texts(page).indexOf(message) >= 0 }, message + " among " + JSON.stringify(texts(page)))
    }

    Component.onCompleted: {
        checkAFailedCompressNamesTheFileItCouldNotRead()
        reachedEnd = true
    }
}
