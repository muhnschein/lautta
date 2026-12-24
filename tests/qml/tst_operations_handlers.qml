// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/components"
import "check.js" as Check

ApplicationWindow {
    id: window
    property bool reachedEnd

    ViewerTools { id: tools }

    initialPage: Component {
        Page { }
    }

    OperationsHandlers {
        id: handlers

        shareEnabled: false
    }

    Component {
        id: plainPage

        Page { }
    }

    Component {
        id: plainDialog

        Dialog { }
    }

    function checkSummaryWhileDialogCloses() {
        var depth = pageStack.depth
        var dialog = pageStack.push(plainDialog)
        if (!Check.waitFor(tools.pump, function () { return !pageStack.busy }, "the dialog to open"))
            return
        dialog.accept()
        if (!Check.that(pageStack.busy, "the dialog closes"))
            return
        Operations.needsSummary(7, JSON.stringify({ "kind": "copy", "files": 1500 }))
        Check.waitFor(tools.pump, function () {
            return !pageStack.busy && pageStack.currentPage.planId === 7
        }, "the plan summary to open, current page: " + pageStack.currentPage)
        Check.that(pageStack.depth === depth + 1, "summary once: depth " + pageStack.depth)
    }

    function checkSummaryWhenIdle() {
        if (!Check.that(!pageStack.busy, "the stack is idle"))
            return
        Operations.needsSummary(8, JSON.stringify({ "kind": "copy", "files": 1500 }))
        Check.waitFor(tools.pump, function () {
            return !pageStack.busy && pageStack.currentPage.planId === 8
        }, "the plan summary to open on an idle stack")
    }

    function checkShareWhileDialogCloses() {
        var depth = pageStack.depth
        var dialog = pageStack.push(plainDialog)
        if (!Check.waitFor(tools.pump, function () { return !pageStack.busy }, "the dialog to open"))
            return
        dialog.accept()
        if (!Check.that(pageStack.busy, "the dialog closes"))
            return
        handlers.receiveShare([ "file:///home/user/Downloads/shared.jpg" ])
        Check.waitFor(tools.pump, function () {
            return !pageStack.busy && pageStack.currentPage.resources !== undefined
        }, "the share target to open, current page: " + pageStack.currentPage)
        Check.that(pageStack.depth === depth + 1 && pageStack.currentPage.resources.length === 1,
               "share target once: depth " + pageStack.depth)
    }

    function checkFailureNamesTheItemNotItsPath() {
        var c = handlers.context("lautta://user-documents/t505/deep/inside/four.txt")
        Check.that(c.item === "four.txt", "a failure names the item, not the folders above it: " + c.item)
    }

    function checkLockedWhileDialogCloses() {
        var depth = pageStack.depth
        var dialog = pageStack.push(plainDialog)
        if (!Check.waitFor(tools.pump, function () { return !pageStack.busy }, "the dialog to open"))
            return
        dialog.accept()
        if (!Check.that(pageStack.busy, "the dialog closes"))
            return
        Operations.locked("lautta://user-documents/missing.zip", "extract", true)
        if (!Check.waitFor(tools.pump, function () {
            return !pageStack.busy && pageStack.currentPage.wrong !== undefined
        }, "the Locked file page to open, current page: " + pageStack.currentPage))
            return
        var locked = pageStack.currentPage
        Check.that(pageStack.depth === depth + 1 && locked.wrong, "asked once, saying the last one was wrong")
        var failed = ""
        var record = function (kind) { failed = kind }
        Operations.failed.connect(record)
        var fields = []
        var seen = []
        var find = function (item) {
            if (!item || seen.indexOf(item) >= 0)
                return
            seen.push(item)
            if (item.echoMode !== undefined && item.label !== undefined)
                fields.push(item)
            var kids = item.children || []
            for (var i = 0; i < kids.length; ++i)
                find(kids[i])
            find(item.contentItem)
        }
        find(locked)
        fields[0].text = "secret"
        locked.accept()
        Check.that(locked.password === "", "accepted: the page forgets the password")
        Check.waitFor(tools.pump, function () { return failed.length > 0 }, "the open to be tried")
        Operations.failed.disconnect(record)
        Check.that(failed === "NotFound", "tried with the password: " + failed)
        Check.waitFor(tools.pump, function () { return !pageStack.busy }, "the page to close")
    }

    function checkAFullTrashOffersToDeleteForGood() {
        var folder = "lautta://user-documents/"
        var film = folder + "too-big.md"
        if (!Check.that(tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), film), "the file"))
            return
        var gone = ""
        var record = function (uris) { gone = uris }
        Operations.removed.connect(record)
        Operations.trashFull(JSON.stringify([film]))
        if (!Check.waitFor(tools.pump, function () {
            return !pageStack.busy && pageStack.currentPage.trashFull === true
        }, "the question to open, current page: " + pageStack.currentPage))
            return
        Check.that(pageStack.currentPage.uris.length === 1 && pageStack.currentPage.uris[0] === film, "it is about the file")
        Check.that(gone === "", "nothing is deleted before the answer")
        pageStack.currentPage.accept()
        Check.waitFor(tools.pump, function () { return gone.length > 0 }, "the file to be deleted for good")
        Check.that(gone === JSON.stringify([film]), "only that file: " + gone)
        Operations.removed.disconnect(record)
        Check.waitFor(tools.pump, function () { return !pageStack.busy }, "the question to close")
    }

    function noticeOf(item) {
        var parts = item.resources
        for (var i = 0; i < parts.length; ++i) {
            if (parts[i].show !== undefined && parts[i].text !== undefined)
                return parts[i]
        }
        return null
    }

    function checkAStartedTaskShowsNoNotice() {
        var notice = noticeOf(handlers)
        if (!Check.that(notice !== null && notice.text === "", "the handlers hold one notice, still empty"))
            return
        Operations.started(41)
        Check.that(notice.text === "", "a started task shows a notice: " + notice.text)
        Operations.failed("NotFound", "", "lautta://user-documents/t152/gone.txt")
        Check.that(notice.text !== "", "a failed task shows no notice")
    }

    Component.onCompleted: {
        checkAStartedTaskShowsNoNotice()
        checkFailureNamesTheItemNotItsPath()
        checkLockedWhileDialogCloses()
        checkAFullTrashOffersToDeleteForGood()
        checkSummaryWhileDialogCloses()
        checkSummaryWhenIdle()
        checkShareWhileDialogCloses()
        reachedEnd = true
    }
}
