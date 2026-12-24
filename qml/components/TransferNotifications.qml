// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Nemo.Notifications 1.0
import Lautta 1.0
import "DeleteText.js" as DeleteText
import "transfers/Retry.js" as Retry
import "transfers/TransferText.js" as TransferText

Item {
    id: root

    readonly property string dbusService: "org.netvfs.lautta"
    readonly property string dbusPath: "/org/netvfs/lautta"
    readonly property string dbusIface: "org.netvfs.lautta"

    readonly property bool inBackground: Qt.application.state !== Qt.ApplicationActive
    property int finishedCount
    property var questionNotes: ({})

    function remoteAction(page, transferId) {
        return [{
            "name": "default",
            "service": dbusService,
            "path": dbusPath,
            "iface": dbusIface,
            "method": "openPage",
            "arguments": [page, String(transferId)]
        }]
    }

    function summaryOf(id) {
        var text = Transfers.summaryJson(id)
        return text.length > 0 ? JSON.parse(text) : null
    }

    function titleOf(id) {
        var s = summaryOf(id)
        return s ? TransferText.title(s) : ""
    }

    function progressSummary() {
        var percent = TransferText.percent(Transfers.bytesDone, Transfers.bytesTotal)
        //% "%n tasks · %1%"
        var text = qsTrId("lautta-xfr-note-progress", Transfers.activeCount).arg(percent)
        return Transfers.eta >= 0 ? text + " · " + TransferText.duration(Transfers.eta) : text
    }

    function publishProgress() {
        progressNote.summary = progressSummary()
        progressNote.progress = Transfers.bytesTotal > 0 ? Transfers.bytesDone / Transfers.bytesTotal : -1
        progressNote.publish()
    }

    function publishPending() {
        progressNote.close()
        if (Transfers.pendingCount > 0) {
            //% "%n tasks stopped"
            pendingNote.summary = qsTrId("lautta-xfr-note-pending", Transfers.pendingCount)
            pendingNote.body = TransferText.pendingBody(App.setting("auto_resume") !== false)
            pendingNote.publish()
        }
    }

    function closeStale(inCategory) {
        var categories = [pendingNote.category, progressNote.category, "x-lautta.transfer.question"]
        for (var i = 0; i < categories.length; ++i) {
            var stale = inCategory(categories[i])
            for (var j = 0; j < stale.length; ++j)
                stale[j].close()
        }
    }

    function noteFinished(id, ok, failures) {
        if (!inBackground)
            return
        if (ok) {
            finishedCount += 1
            doneNote.publish()
            return
        }
        var kept = Retry.keptCount(id, Transfers)
        var failedNote = failedComponent.createObject(root, {
            "transferId": id,
            "opens": kept > 0 ? "details" : "retry",
            //% "%1 failed"
            "summary": qsTrId("lautta-xfr-note-failed").arg(titleOf(id)),
            "body": kept > 0
                //% "Tap for details."
                ? DeleteText.notCopied(kept) + " " + qsTrId("lautta-xfr-note-details")
                //% "%n items failed. Tap to retry."
                : qsTrId("lautta-xfr-note-failed-body", Math.max(1, failures))
        })
        failedNote.publish()
    }

    function noteQuestion(id) {
        if (!inBackground)
            return
        var count = JSON.parse(Transfers.questionsJson(id)).length
        var note = questionNotes[id]
        if (!note) {
            note = questionComponent.createObject(root, { "transferId": id })
            questionNotes[id] = note
        }
        //% "%n conflicts in %1"
        note.body = qsTrId("lautta-xfr-note-question-body", Math.max(1, count)).arg(titleOf(id))
        note.publish()
    }

    function waitsForAnswer(id) {
        var s = summaryOf(id)
        return s !== null && s.finishedMs === null && JSON.parse(Transfers.questionsJson(id)).length > 0
    }

    function closeAnswered() {
        for (var key in questionNotes) {
            var note = questionNotes[key]
            if (!waitsForAnswer(note.transferId)) {
                delete questionNotes[key]
                note.close()
                note.destroy()
            }
        }
    }

    Component.onCompleted: closeStale(function (category) { return pendingNote.notificationsByCategory(category) })

    Connections {
        target: Transfers
        onFinished: root.noteFinished(id, ok, failures)
        onNeedsAnswer: root.noteQuestion(id)
        onChanged: root.closeAnswered()
    }

    Timer {
        interval: 2000
        repeat: true
        running: root.inBackground && Transfers.busy
        triggeredOnStart: true
        onTriggered: root.publishProgress()
        onRunningChanged: {
            if (!running)
                progressNote.close()
        }
    }

    Notification {
        id: progressNote

        appName: "Lautta"
        category: "x-lautta.transfer.progress"
        resident: true
        isTransient: false
        remoteActions: root.remoteAction("transfers", 0)
    }

    Notification {
        id: doneNote

        appName: "Lautta"
        category: "x-lautta.transfer.finished"
        //% "Tasks finished"
        summary: qsTrId("lautta-xfr-note-finished")
        //% "%n tasks"
        body: qsTrId("lautta-xfr-note-finished-count", root.finishedCount)
        itemCount: root.finishedCount
        remoteActions: root.remoteAction("transfers", 0)
        onClosed: root.finishedCount = 0
    }

    Notification {
        id: pendingNote

        appName: "Lautta"
        category: "x-lautta.transfer.pending"
        remoteActions: root.remoteAction("transfers", 0)
    }

    Component {
        id: failedComponent

        Notification {
            property int transferId
            property string opens

            appName: "Lautta"
            category: "x-lautta.transfer.failed"
            remoteActions: root.remoteAction(opens, transferId)
            onClosed: destroy()
        }
    }

    Component {
        id: questionComponent

        Notification {
            property int transferId

            appName: "Lautta"
            category: "x-lautta.transfer.question"
            //% "Lautta needs an answer"
            summary: qsTrId("lautta-xfr-note-question")
            remoteActions: root.remoteAction("conflict", transferId)
            onClosed: {
                delete root.questionNotes[transferId]
                destroy()
            }
        }
    }
}
