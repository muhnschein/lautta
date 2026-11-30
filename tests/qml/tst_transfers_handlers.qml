// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/components"

ApplicationWindow {
    id: test
    property bool reachedEnd

    ViewerTools { id: tools }

    initialPage: Component { Page { } }

    property int transferId: 0
    property bool transferFailed

    TransfersHandlers {
        id: handlers
    }

    Connections {
        target: Transfers
        onQueued: test.transferId = id
        onFailed: test.transferFailed = true
    }

    Component {
        id: plainDialog

        Dialog { }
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

    function findAll(item, pred, out, seen) {
        seen = seen || []
        if (!item || seen.indexOf(item) >= 0)
            return out
        seen.push(item)
        if (pred(item))
            out.push(item)
        var kids = item.children || []
        for (var i = 0; i < kids.length; ++i)
            findAll(kids[i], pred, out, seen)
        if (item.contentItem)
            findAll(item.contentItem, pred, out, seen)
        return out
    }

    function one(item, name) {
        var all = findAll(item, function (x) { return x.objectName === name }, [])
        expect(all.length === 1, "one " + name + ", not " + all.length)
        return all[0]
    }

    function conflictJson(name) {
        return JSON.stringify({ "name": name, "kind": "copy", "choices": [ "Skip", "Replace", "KeepBoth" ], "open": 1 })
    }

    function checkConflictWhileDialogCloses() {
        var depth = pageStack.depth
        var dialog = pageStack.push(plainDialog)
        if (!waitFor(function () { return !pageStack.busy }, "the dialog to open"))
            return
        dialog.accept()
        if (!expect(pageStack.busy, "the dialog closes"))
            return
        Transfers.needsAnswer(41, 0, conflictJson("big.bin"))
        if (!waitFor(function () {
            return !pageStack.busy && pageStack.currentPage.transferId === 41
        }, "the conflict screen to open, current page: " + pageStack.currentPage))
            return
        var conflict = pageStack.currentPage
        expect(pageStack.depth === depth + 1 && conflict.name === "big.bin",
               "conflict screen once: depth " + pageStack.depth)
        conflict.reject()
        waitFor(function () { return !pageStack.busy && pageStack.depth === depth }, "the conflict screen to close")
    }

    function checkConflictWhenIdle() {
        var depth = pageStack.depth
        if (!expect(!pageStack.busy, "the stack is idle"))
            return
        Transfers.needsAnswer(42, 3, conflictJson("notes.txt"))
        if (!waitFor(function () {
            return !pageStack.busy && pageStack.currentPage.transferId === 42
        }, "the conflict screen to open on an idle stack"))
            return
        expect(pageStack.depth === depth + 1 && pageStack.currentPage.item === 3,
               "conflict screen once on an idle stack: depth " + pageStack.depth)
        pageStack.currentPage.reject()
        waitFor(function () { return !pageStack.busy && pageStack.depth === depth }, "the conflict screen to close")
    }

    function openQuestions() {
        return test.transferId > 0 ? JSON.parse(Transfers.questionsJson(test.transferId)).length : -1
    }

    function checkAnswerForAllClosesQueuedQuestions() {
        var depth = pageStack.depth
        var names = ["settled-a.md", "settled-b.md"]
        for (var i = 0; i < names.length; ++i) {
            if (!expect(tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), "lautta://user-documents/" + names[i])
                        && tools.installFixture(Qt.resolvedUrl("host/fixtures/line.md"), "lautta://user-downloads/" + names[i]),
                        "fixtures " + names[i]))
                return
        }
        Transfers.queueCopy(JSON.stringify(names.map(function (n) { return "lautta://user-documents/" + n })),
                            "lautta://user-downloads/")
        if (!waitFor(function () {
            return openQuestions() === 2 && handlers.queue.length === 1 && !pageStack.busy
                   && pageStack.currentPage.transferId === test.transferId
        }, function () {
            return "two questions, one on screen and one queued: open " + openQuestions() + ", queued " + handlers.queue.length
        }))
            return
        var conflict = pageStack.currentPage
        conflict.choice = "KeepBoth"
        one(conflict, "applyAll").checked = true
        conflict.accept()
        waitFor(function () {
            return openQuestions() === 0 && !pageStack.busy && pageStack.depth === depth
                   && !handlers.dialogOpen && handlers.queue.length === 0
        }, function () {
            return "no screen for a question already answered: open " + openQuestions() + ", depth " + pageStack.depth
                   + " of " + depth + ", dialog open " + handlers.dialogOpen
        })
        expect(!test.transferFailed, "no answer was rejected")
    }

    Component.onCompleted: {
        checkConflictWhileDialogCloses()
        checkConflictWhenIdle()
        checkAnswerForAllClosesQueuedQuestions()
        reachedEnd = true
    }
}
