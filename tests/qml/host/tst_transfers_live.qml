// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../wait.js" as Wait

Item {
    id: root
    property bool reachedEnd
    property int queuedId: 0
    property int firstId: 0
    property int secondId: 0
    property var finishedOk: ({})
    property var finishedTimes: ({})
    property var landed: []
    property var asked: []

    readonly property string docs: "lautta://user-documents/live/"
    readonly property string downloads: "lautta://user-downloads/"

    SearchTestSupport { id: support }
    TransfersModel { id: list }
    TransferItemsModel { id: items }

    Repeater {
        id: listRows
        model: list
        delegate: Item {
            readonly property int tid: transferId
            readonly property string st: model.state
            property bool marked: false
        }
    }

    Repeater {
        id: itemRows
        model: items
        delegate: Item {
            readonly property string st: model.state
            readonly property string nm: name
        }
    }

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function until(cond) {
        return Wait.until(support.spin, cond, 30)
    }

    function staysQuietFor(ms) {
        support.spin(ms)
    }

    function listRow(id) {
        for (var i = 0; i < listRows.count; ++i) {
            if (listRows.itemAt(i).tid === id)
                return listRows.itemAt(i)
        }
        return null
    }

    function queue(name) {
        var before = root.queuedId
        Transfers.queueCopy(JSON.stringify([root.docs + name]), root.downloads)
        check(until(function () { return root.queuedId !== before }), "the copy of " + name + " is queued")
        return root.queuedId
    }

    function ended(id) {
        return until(function () {
            var s = Transfers.summaryJson(id)
            return s !== "" && ["completed", "failed", "canceled"].indexOf(JSON.parse(s).state) >= 0
        })
    }

    function testFinishedCopyLandsAndItsBarFlashEnds() {
        var id = queue("b.txt")
        root.firstId = id
        check(until(function () { return root.finishedTimes[id] === 1 }), "the copy finishes")
        check(root.finishedOk[id] === true, "the copy finished ok")
        check(JSON.stringify(root.landed) === JSON.stringify([root.downloads + "b.txt"]),
              "the copied file is said to have landed: " + JSON.stringify(root.landed))
        check(Transfers.barMode === "done" && Transfers.barTransferId === id, "the bar shows the copy done: " + Transfers.barMode)
        check(until(function () { return Transfers.barMode !== "done" }), "the done bar goes by itself")
    }

    function testDismissedBarStaysHidden() {
        var id = queue("c.txt")
        root.secondId = id
        check(until(function () { return root.finishedTimes[id] === 1 }), "the copy finishes")
        check(Transfers.barMode === "done" && Transfers.barTransferId === id, "the bar shows the copy done: " + Transfers.barMode)
        Transfers.dismissBar()
        check(Transfers.barMode === "hidden", "a swipe hides the bar: " + Transfers.barMode)
        var rows = list.count
        check(Transfers.removeFromHistory(root.firstId), "an older copy is removed")
        check(until(function () { return list.count === rows - 1 }), "the list follows the removal")
        check(Transfers.barMode === "hidden", "a swiped bar stays hidden when transfers change: " + Transfers.barMode)
    }

    function testAnsweredRowsUpdateInPlace() {
        var id = queue("a.txt")
        check(until(function () { return root.asked.indexOf(id) >= 0 }), "the copy asks about a.txt")
        check(Transfers.questionCountFor(id) === 1, "one open question")
        var question = JSON.parse(Transfers.questionJson(id, 0))
        check(question.name === "a.txt" && question.open === 1 && question.item === 0, "the current question")
        items.transferId = id
        check(until(function () { return itemRows.count === 1 && listRow(id) !== null }), "the item and the transfer are listed")
        var before = itemRows.itemAt(0).st
        check(before !== "skipped", "the item waits: " + before)
        listRow(id).marked = true
        check(Transfers.answer(id, 0, "Skip", false), "skip is accepted")
        check(ended(id), "the copy ends")
        check(Transfers.questionCountFor(id) === 0 && Transfers.questionJson(id, 0) === "null", "answered question disappears")
        check(until(function () { return itemRows.itemAt(0).st === "skipped" }), "the item row shows it was skipped: " + itemRows.itemAt(0).st)
        check(until(function () { return listRow(id).st === "completed" }), "the transfer row shows it ended: " + listRow(id).st)
        check(listRow(id).marked, "the transfer row was updated, not made again")
        check(root.finishedTimes[id] === 1 && root.finishedOk[id] === true, "a skipped item still ends ok")
    }

    function testCanceledCopyIsNotSaidToFinish() {
        var id = queue("a.txt")
        check(until(function () { return root.asked.indexOf(id) >= 0 }), "the copy asks about a.txt again")
        check(until(function () { return Transfers.barMode !== "hidden" }), "the bar shows the waiting copy")
        Transfers.dismissBar()
        check(Transfers.barMode === "hidden", "a swipe hides the bar of a waiting copy: " + Transfers.barMode)
        var rows = list.count
        check(Transfers.removeFromHistory(root.secondId), "a finished copy is removed")
        check(until(function () { return list.count === rows - 1 }), "the list follows the removal")
        check(Transfers.barMode === "hidden", "the swiped bar of a waiting copy stays hidden: " + Transfers.barMode)
        check(Transfers.cancel(id), "cancel is accepted")
        check(until(function () { return listRow(id) !== null && listRow(id).st === "canceled" }), "the copy is canceled")
        staysQuietFor(300)
        check(root.finishedTimes[id] === undefined, "a canceled copy is not said to finish")
    }

    Component.onCompleted: {
        check(support.write("Documents/live/a.txt", "a", 0) && support.write("Documents/live/b.txt", "b", 0)
              && support.write("Documents/live/c.txt", "c", 0) && support.write("Downloads/a.txt", "old", 0),
              "files written")
        Transfers.queued.connect(function (id) { root.queuedId = id })
        Transfers.finished.connect(function (id, ok) {
            root.finishedOk[id] = ok
            root.finishedTimes[id] = (root.finishedTimes[id] || 0) + 1
        })
        Transfers.landed.connect(function (json) { root.landed = root.landed.concat(JSON.parse(json)) })
        Transfers.needsAnswer.connect(function (id) { root.asked.push(id) })
        Transfers.start()
        testFinishedCopyLandsAndItsBarFlashEnds()
        testDismissedBarStaysHidden()
        testAnsweredRowsUpdateInPlace()
        testCanceledCopyIsNotSaidToFinish()
        reachedEnd = true
    }
}
