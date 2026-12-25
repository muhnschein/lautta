// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Sailfish.Share 1.0
import Lautta 1.0
import "ErrorText.js" as ErrorText

Item {
    id: handlers

    property bool shareEnabled: Qt.application.arguments.indexOf("--qml-check") < 0

    function show(text) {
        notice.text = text
        notice.verticalOffset = -pages.coveredHeight()
        notice.show()
    }

    function context(subject) {
        if (!subject)
            return {}
        return {
            "item": App.nameOf(subject),
            "location": App.locationName(subject)
        }
    }

    function receiveShare(resources) {
        __silica_applicationwindow_instance.activate()
        pages.push(Qt.resolvedUrl("../pages/ShareTargetPage.qml"), { "resources": resources })
    }

    function askPassword(uri, wrong) {
        pages.push(Qt.resolvedUrl("../dialogs/LockedFileDialog.qml"), { "wrong": wrong }, function (dialog) {
            dialog.accepted.connect(function () {
                Operations.extract(uri, dialog.password)
                dialog.forget()
            })
        })
    }

    function offerToDeleteForGood(urisJson) {
        pages.push(Qt.resolvedUrl("../dialogs/DeleteDialog.qml"), {
            "uris": JSON.parse(urisJson),
            "trashFull": true
        }, function (dialog) {
            dialog.accepted.connect(function () { Operations.removeForGood(urisJson) })
        })
    }

    Notice {
        id: notice
    }

    PageQueue {
        id: pages
    }

    Connections {
        target: Operations

        onNeedsSummary: pages.push(Qt.resolvedUrl("../dialogs/PlanSummaryDialog.qml"), {
            "planId": planId,
            "summary": JSON.parse(summaryJson)
        })
        onLocked: {
            if (action === "extract")
                handlers.askPassword(uri, wrong)
        }
        onTrashFull: handlers.offerToDeleteForGood(urisJson)
        onFailed: handlers.show(ErrorText.message(kind, handlers.context(subject)))
    }

    Loader {
        active: handlers.shareEnabled
        sourceComponent: ShareProvider {
            method: "files"
            registerName: true
            onTriggered: handlers.receiveShare(resources)
        }
    }
}
