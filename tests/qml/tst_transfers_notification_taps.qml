// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/components"
import "../../qml/components/DeleteText.js" as DeleteText
import "../../qml/components/ErrorText.js" as ErrorText
import "wait.js" as Wait

ApplicationWindow {
    id: test
    property bool reachedEnd
    property int transferId: 0
    property var failedIds: []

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
        onFinished: {
            if (!ok)
                test.failedIds = test.failedIds.concat(id)
        }
    }

    Connections {
        target: Operations
        onRemoved: test.transferId = transferId
    }

    function expect(ok, what) {
        if (!ok)
            console.error("FAILED: " + what)
        return ok
    }

    function waitFor(done, what) {
        Wait.until(tools.pump, done)
        return expect(done(), "timed out waiting for " + (typeof what === "function" ? what() : what))
    }

    function failures() {
        return failedIds.filter(function (id) { return id === test.transferId }).length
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

    function checkRetryTap() {
        var depth = pageStack.depth
        var link = "lautta://user-documents/tap-retry"
        test.transferId = 0
        if (!expect(tools.installLink("nowhere", link), "a link to nothing"))
            return
        Transfers.queueCopy(JSON.stringify([link]), "lautta://user-downloads/")
        if (!waitFor(function () { return failures() === 1 }, "the copy of a link to nothing to fail"))
            return
        if (!tap("retry", test.transferId))
            return
        waitFor(function () { return failures() === 2 }, "the retry to run and to tell its end")
        waitFor(function () {
            return !pageStack.busy && pageStack.currentPage.objectName === "transfersPage"
        }, "Activity to open for a retry")
        backToStart(depth)
    }

    function find(item, pred, seen) {
        seen = seen || []
        if (!item || seen.indexOf(item) >= 0)
            return null
        seen.push(item)
        if (pred(item))
            return item
        var kids = item.children || []
        for (var i = 0; i < kids.length; ++i) {
            var found = find(kids[i], pred, seen)
            if (found)
                return found
        }
        return item.contentItem ? find(item.contentItem, pred, seen) : null
    }

    function stateOf(id) {
        var text = Transfers.summaryJson(id)
        return text === "" ? "" : JSON.parse(text).state
    }

    function onTop(name) {
        return !pageStack.busy && pageStack.currentPage.objectName === name
    }

    function askingCopy(name) {
        var source = "lautta://user-documents/" + name
        if (!expect(tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), source)
                    && tools.installFixture(Qt.resolvedUrl("host/fixtures/line.md"), "lautta://user-downloads/" + name),
                    "fixtures"))
            return 0
        var depth = pageStack.depth
        test.transferId = 0
        Transfers.queueCopy(JSON.stringify([source]), "lautta://user-downloads/")
        if (!waitFor(function () {
            return !pageStack.busy && test.transferId > 0 && pageStack.currentPage.transferId === test.transferId
        }, "the copy to ask about " + name))
            return 0
        pageStack.currentPage.reject()
        waitFor(function () { return !pageStack.busy && pageStack.depth === depth }, "the conflict screen to close")
        return test.transferId
    }

    function waitingDelete(names) {
        test.transferId = 0
        Operations.removeForGood(JSON.stringify(names.map(function (n) { return "lautta://user-documents/" + n })))
        waitFor(function () { return test.transferId > 0 && stateOf(test.transferId) === "waiting" },
                "the delete to wait for the copy")
        return test.transferId
    }

    function keptDelete(name) {
        var copy = askingCopy(name)
        if (copy === 0)
            return 0
        var id = waitingDelete([name])
        Transfers.cancel(copy)
        waitFor(function () { return stateOf(id) === "failed" }, "the delete to keep " + name)
        expect(Transfers.keptFiles(id) === JSON.stringify(["lautta://user-documents/" + name]),
               "the file is kept: " + Transfers.keptFiles(id))
        return id
    }

    function retryLabel(details) {
        return find(details, function (x) { return x.text === qsTrId("lautta-xfr-item-retry") && x.visible && x.height > 0 })
    }

    function retryInPulley(details) {
        var menu = find(details, function (x) { return x._isPullDownMenu === true })
        menu.active = true
        var shown = menuItem(details, "lautta-xfr-menu-retry").visible
        menu.active = false
        return shown
    }

    function checkACancelledDeleteOffersNoRetry() {
        var depth = pageStack.depth
        var first = askingCopy("tap-first.md")
        var second = askingCopy("tap-second.md")
        var id = waitingDelete(["tap-first.md", "tap-second.md"])
        Transfers.cancel(first)
        waitFor(function () { return JSON.parse(Transfers.summaryJson(id)).itemsFailed === 1 }, "one file to be kept")
        Transfers.cancel(id)
        waitFor(function () { return stateOf(id) === "canceled" }, "the delete to be cancelled")
        Transfers.cancel(second)
        tap("details", id)
        waitFor(function () { return onTop("transferDetailsPage") }, "the details of the cancelled delete")
        var details = pageStack.currentPage
        waitFor(function () {
            return find(details, function (x) { return x.text === ErrorText.message("NotCopied", {}) && x.visible }) !== null
        }, "the kept file in the details")
        expect(retryLabel(details) === null, "no Retry below a file of a cancelled delete")
        expect(!retryInPulley(details), "no Retry in the pulley of a cancelled delete")
        backToStart(depth)
    }

    function checkAsksBeforeDeleting(id, retry, what) {
        var page = pageStack.currentPage
        retry()
        if (!waitFor(function () { return !pageStack.busy && pageStack.currentPage.notCopied === true },
                     what + " to ask before deleting"))
            return
        var said = pageStack.currentPage.message()
        expect(said.indexOf(DeleteText.notCopied(1)) === 0, what + " says the file was not copied: " + said)
        expect(stateOf(id) === "failed", what + " deletes nothing while it asks")
        pageStack.currentPage.reject()
        waitFor(function () { return !pageStack.busy && pageStack.currentPage === page }, "the question to close")
        expect(stateOf(id) === "failed" && JSON.parse(Transfers.keptFiles(id)).length === 1, what + " keeps the file on Cancel")
    }

    function menuItem(root, id) {
        return find(root, function (x) { return x.hasOwnProperty("__silica_menuitem") && x.text === qsTrId(id) })
    }

    function checkTapsOnADeleteThatKeptAFile() {
        var depth = pageStack.depth
        var id = keptDelete("tap-kept.md")
        if (id === 0)
            return
        var taps = ["retry", "details"]
        for (var i = 0; i < taps.length; ++i) {
            if (!tap(taps[i], id))
                return
            waitFor(function () { return onTop("transferDetailsPage") && pageStack.currentPage.transferId === id },
                    "the details after a tap on " + taps[i])
            tap(taps[i], id)
            expect(pageStack.depth === depth + 1, "a second tap opens nothing more")
            expect(stateOf(id) === "failed", "the tap on " + taps[i] + " deletes nothing")
            backToStart(depth)
        }

        tap("details", id)
        waitFor(function () { return onTop("transferDetailsPage") }, "the details")
        var details = pageStack.currentPage
        var label
        waitFor(function () {
            label = retryLabel(details)
            return label !== null
        }, "Retry below the kept file")
        expect(retryInPulley(details), "Retry in the pulley of a failed delete")
        checkAsksBeforeDeleting(id, function () { label.children[0].clicked(null) }, "Retry below the file")
        checkAsksBeforeDeleting(id, function () { menuItem(details, "lautta-xfr-menu-retry").clicked() }, "Retry in the pulley")
        backToStart(depth)

        tap("transfers", 0)
        waitFor(function () { return onTop("transfersPage") }, "Activity")
        var row
        waitFor(function () {
            find(pageStack.currentPage, function (x) {
                return x.forceLayout !== undefined && x.cacheBuffer !== undefined
            }).forceLayout()
            row = find(pageStack.currentPage, function (x) {
                return x.openMenu !== undefined && x.titleParts !== undefined && x.row.transferId === id
            })
            return row !== null
        }, "the delete in Activity")
        var menu = row.openMenu()
        checkAsksBeforeDeleting(id, function () { menuItem(menu, "lautta-xfr-menu-retry").clicked() }, "Retry in the menu")

        menuItem(menu, "lautta-xfr-menu-retry").clicked()
        waitFor(function () { return !pageStack.busy && pageStack.currentPage.notCopied === true }, "the question")
        pageStack.currentPage.accept()
        waitFor(function () { return stateOf(id) === "completed" }, "the file to go after a yes")
        waitFor(function () { return onTop("transfersPage") }, "Activity again")
        backToStart(depth)
    }

    function checkTapOnAForgottenTask() {
        var depth = pageStack.depth
        tap("details", 987654)
        waitFor(function () { return onTop("transfersPage") }, "Activity for a task that is gone")
        backToStart(depth)
    }

    function checkStaleNotes() {
        var closed = []
        notes.closeStale(function (category) {
            return [{ "close": function () { closed.push(category) } }, { "close": function () { closed.push(category) } }]
        })
        var want = ["x-lautta.transfer.pending", "x-lautta.transfer.progress", "x-lautta.transfer.question"]
        expect(closed.length === 6 && want.every(function (c) { return closed.indexOf(c) >= 0 }),
               "notes of the last start about waiting, running and asking tasks are closed: " + closed)
    }

    Component.onCompleted: {
        checkStaleNotes()
        checkTransfersTap()
        checkConflictTap()
        checkRetryTap()
        checkTapsOnADeleteThatKeptAFile()
        checkACancelledDeleteOffersNoRetry()
        checkTapOnAForgottenTask()
        reachedEnd = true
    }
}
