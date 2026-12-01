// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/components"

ApplicationWindow {
    id: test
    property bool reachedEnd
    property int transferId: 0

    ViewerTools { id: tools }

    initialPage: Component { Page { } }

    TransfersHandlers {
        id: handlers
    }

    TransferNotifications {
        id: notes
    }

    Connections {
        target: Transfers
        onQueued: test.transferId = id
    }

    function expect(ok, what) {
        if (!ok)
            console.error("FAILED: " + what)
        return ok
    }

    function waitFor(done, what) {
        for (var i = 0; i < 200 && !done(); ++i)
            tools.pump(50)
        return expect(done(), "timed out waiting for " + (typeof what === "function" ? what() : what))
    }

    function tap(page, transferId) {
        var action = notes.remoteAction(page, transferId)[0]
        if (!expect(action.name === "default", "the tap is the default action"))
            return false
        if (!expect(typeof handlers[action.method] === "function", "the app answers " + action.method))
            return false
        handlers[action.method].apply(handlers, action.arguments)
        return true
    }

    function backToStart(depth) {
        pageStack.pop(null, PageStackAction.Immediate)
        waitFor(function () { return !pageStack.busy && pageStack.depth === depth }, "the stack back at its start")
    }

    function checkTransfersTap() {
        var depth = pageStack.depth
        if (!tap("transfers", 0))
            return
        waitFor(function () {
            return !pageStack.busy && pageStack.currentPage.objectName === "transfersPage"
        }, function () { return "Activity to open, current page " + pageStack.currentPage })
        backToStart(depth)
    }

    function checkConflictTap() {
        var depth = pageStack.depth
        var name = "tap-conflict.md"
        if (!expect(tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), "lautta://user-documents/" + name)
                    && tools.installFixture(Qt.resolvedUrl("host/fixtures/line.md"), "lautta://user-downloads/" + name),
                    "fixtures"))
            return
        Transfers.queueCopy(JSON.stringify(["lautta://user-documents/" + name]), "lautta://user-downloads/")
        if (!waitFor(function () {
            return test.transferId > 0 && JSON.parse(Transfers.questionsJson(test.transferId)).length === 1
                   && !pageStack.busy
        }, "the copy to ask about " + name))
            return
        if (pageStack.depth > depth) {
            pageStack.currentPage.reject()
            waitFor(function () { return !pageStack.busy && pageStack.depth === depth }, "the first conflict screen to close")
        }
        if (!tap("conflict", test.transferId))
            return
        if (!waitFor(function () {
            return !pageStack.busy && pageStack.currentPage.transferId === test.transferId
        }, function () { return "the conflict screen to open, current page " + pageStack.currentPage }))
            return
        expect(pageStack.currentPage.name === name, "the screen asks about " + name + ", not " + pageStack.currentPage.name)
        pageStack.currentPage.reject()
        waitFor(function () { return !pageStack.busy && pageStack.depth === depth }, "the conflict screen to close")
        Transfers.cancel(test.transferId)
    }

    Component.onCompleted: {
        checkTransfersTap()
        checkConflictTap()
        reachedEnd = true
    }
}
