// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "TransferText.js" as TransferText

Item {
    id: bar

    property bool allowed: true
    property string mode: "hidden"
    property string look: "running"
    property string words
    property real fraction
    property bool landing
    property bool ready
    readonly property bool shown: allowed && mode !== "hidden" && mode !== "done"
    readonly property real space: shown ? height : 0
    readonly property color dull: {
        var c = Theme.highlightBackgroundColor
        var grey = 0.3 * c.r + 0.59 * c.g + 0.11 * c.b
        var keep = 0.15
        return Qt.rgba(grey + keep * (c.r - grey), grey + keep * (c.g - grey), grey + keep * (c.b - grey), 1)
    }
    readonly property color glow: {
        switch (look) {
        case "question": return "#e2b028"
        case "failed": return Theme.errorColor
        case "waiting":
        case "paused": return dull
        }
        return Theme.highlightBackgroundColor
    }

    function reload() {
        var next = Transfers.barMode
        landing = next === "done"
        if (next !== "hidden") {
            fraction = Transfers.barFraction
            var text = landing && look === "running" ? "" : Transfers.summaryJson(Transfers.barTransferId)
            if (text.length > 0) {
                look = landing ? "running" : next
                words = TransferText.barText(look, JSON.parse(text), Transfers.barCount, Transfers.barReason,
                                             Transfers.barEta)
            }
        }
        mode = next
    }

    function activate() {
        var id = Transfers.barTransferId
        if (mode === "question") {
            var asked = JSON.parse(Transfers.questionsJson(id))
            if (asked.length > 0) {
                pageStack.push(Qt.resolvedUrl("../../dialogs/ConflictDialog.qml"), {
                    "transferId": id, "item": asked[0].item, "conflict": asked[0]
                })
                return
            }
        }
        pageStack.push(Qt.resolvedUrl("../../pages/TransfersPage.qml"))
    }

    objectName: "activityBar"
    width: parent ? parent.width : 0
    height: Theme.itemSizeSmall
    visible: opacity > 0
    opacity: shown ? 1 : 0
    anchors.bottom: parent ? parent.bottom : undefined

    Behavior on opacity {
        enabled: bar.ready
        SequentialAnimation {
            PauseAnimation { duration: bar.landing ? 400 : 0 }
            FadeAnimation { }
        }
    }

    onShownChanged: if (shown) handle.x = 0
    onVisibleChanged: if (!visible) handle.x = 0

    Component.onCompleted: {
        reload()
        ready = true
    }

    Connections {
        target: Transfers
        onBarChanged: bar.reload()
    }

    Item {
        id: handle
    }

    BackgroundItem {
        id: body

        width: parent.width
        height: parent.height
        opacity: 1 - Math.min(1, Math.abs(handle.x) / width)
        preventStealing: drag.active
        highlightedColor: Theme.rgba(Theme.highlightBackgroundColor, Theme.highlightBackgroundOpacity)
        drag {
            target: handle
            axis: Drag.XAxis
            minimumX: -width
            maximumX: width
        }
        onClicked: bar.activate()
        onReleased: {
            if (Math.abs(handle.x) > width / 3)
                Transfers.dismissBar()
            else
                handle.x = 0
        }
        onCanceled: handle.x = 0
        Accessible.role: Accessible.Button
        Accessible.name: title.text

        transform: Translate { x: handle.x }

        Rectangle {
            readonly property color ground: Theme.highlightDimmerColor

            objectName: "barBackground"
            anchors.fill: parent
            z: -1
            color: Qt.rgba(ground.r, ground.g, ground.b, 1)

            Rectangle {
                objectName: "activityBarFill"
                width: parent.width * bar.fraction
                height: parent.height
                gradient: Gradient {
                    GradientStop { position: 0; color: Theme.rgba(bar.glow, Theme.opacityHigh) }
                    GradientStop { position: 1; color: Theme.rgba(bar.glow, 0) }
                }

                Behavior on width {
                    enabled: bar.visible && Qt.application.state === Qt.ApplicationActive
                    SmoothedAnimation { velocity: 480; duration: 200 }
                }
            }
        }

        Label {
            id: title

            objectName: "activityBarText"
            anchors.centerIn: parent
            width: Math.min(implicitWidth, parent.width - 2 * Theme.horizontalPageMargin)
            text: bar.words
            textFormat: Text.PlainText
            truncationMode: TruncationMode.Fade
            font.pixelSize: Theme.fontSizeSmall
            color: body.highlighted ? Theme.highlightColor : Theme.primaryColor
        }
    }
}
