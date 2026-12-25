// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Nemo.KeepAlive 1.2
import Nemo.DBus 2.0
import Lautta 1.0
import "transfers/Retry.js" as Retry

Item {
    id: root

    property var queue: []
    property var asked: ({})
    property bool dialogOpen
    property bool restoredShown

    function showTransfers() {
        __silica_applicationwindow_instance.activate()
        var top = pageStack.currentPage
        if (top && top.objectName === "transfersPage")
            return
        pages.push(Qt.resolvedUrl("../pages/TransfersPage.qml"), {})
    }

    function ask(transferId, item, conflict) {
        var key = transferId + ":" + item
        if (asked[key])
            return
        asked[key] = true
        queue.push({ "key": key, "props": { "transferId": transferId, "item": item, "conflict": conflict } })
        next()
    }

    function stillOpen(entry) {
        var open = JSON.parse(Transfers.questionsJson(entry.props.transferId))
        for (var i = 0; i < open.length; ++i) {
            if (open[i].item === entry.props.item)
                return open[i]
        }
        return null
    }

    function dropSettled() {
        var kept = []
        for (var i = 0; i < queue.length; ++i) {
            var fresh = stillOpen(queue[i])
            if (fresh) {
                queue[i].props.conflict = fresh
                kept.push(queue[i])
            } else {
                delete asked[queue[i].key]
            }
        }
        queue = kept
    }

    function next() {
        if (dialogOpen || queue.length === 0)
            return
        var entry = queue.shift()
        dialogOpen = true
        pages.push(Qt.resolvedUrl("../dialogs/ConflictDialog.qml"), entry.props, function (dialog) {
            var done = function () {
                delete asked[entry.key]
                dialogOpen = false
                dropSettled()
                next()
            }
            if (!dialog) {
                delete asked[entry.key]
                dialogOpen = false
                return
            }
            dialog.accepted.connect(done)
            dialog.rejected.connect(done)
        })
    }

    function askFirstOpen(transferId) {
        var open = JSON.parse(Transfers.questionsJson(transferId))
        if (open.length > 0)
            ask(transferId, open[0].item, open[0])
        else
            showTransfers()
    }

    function retry(transferId) {
        if (Retry.keptCount(transferId, Transfers) > 0) {
            showDetails(transferId)
            return
        }
        var summary = Transfers.summaryJson(transferId)
        if (summary !== "" && JSON.parse(summary).state === "failed")
            Transfers.retryFailed(transferId)
        showTransfers()
    }

    function showDetails(transferId) {
        if (Transfers.summaryJson(transferId) === "") {
            showTransfers()
            return
        }
        var top = pageStack.currentPage
        if (top && top.objectName === "transferDetailsPage" && top.transferId === transferId)
            return
        pages.push(Qt.resolvedUrl("../pages/TransferDetailsPage.qml"), { "transferId": transferId })
    }

    function openPage(page, transferId) {
        openFromNotification(page, parseInt(transferId, 10) || 0)
    }

    function openFromNotification(page, transferId) {
        if (page === "conflict") {
            askFirstOpen(transferId)
        } else if (page === "details") {
            showDetails(transferId)
        } else if (page === "retry") {
            retry(transferId)
        } else {
            showTransfers()
        }
        __silica_applicationwindow_instance.activate()
    }

    PageQueue {
        id: pages
    }

    KeepAlive {
        enabled: Transfers.busy
    }

    TransferNotifications {
        id: notifications
    }

    Loader {
        active: Qt.application.arguments.indexOf("--qml-check") < 0
        sourceComponent: DBusAdaptor {
            service: notifications.dbusService
            path: notifications.dbusPath
            iface: notifications.dbusIface
            xml: "  <interface name=\"" + notifications.dbusIface + "\">\n"
                 + "    <method name=\"openPage\">\n"
                 + "      <arg name=\"page\" type=\"s\" direction=\"in\"/>\n"
                 + "      <arg name=\"transferId\" type=\"s\" direction=\"in\"/>\n"
                 + "    </method>\n"
                 + "  </interface>\n"

            function openPage(page, transferId) {
                root.openPage(page, transferId)
            }
        }
    }

    Connections {
        target: Transfers

        onNeedsAnswer: root.ask(id, item, JSON.parse(conflictJson))
        onShowRequested: root.showTransfers()
        onChanged: {
            if (Transfers.pendingAtStart > 0 && !root.restoredShown) {
                root.restoredShown = true
                root.showTransfers()
            }
        }
    }

    Connections {
        target: Qt.application

        onAboutToQuit: {
            Transfers.noteClosing()
            notifications.publishPending()
        }
    }
}
