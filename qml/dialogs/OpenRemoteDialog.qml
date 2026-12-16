// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Nemo.Configuration 1.0
import Lautta 1.0
import "../components/ErrorText.js" as ErrorText

Page {
    id: page

    property string uri
    property var uris: []
    property bool share
    property var fileUrls: []

    readonly property string fileName: App.nameOf(uri)
    property bool working: true
    property bool done
    property string errorKind
    property string errorMessage
    property int asked

    signal fetched(var fileUrls)

    function begin() {
        if (share) {
            fileUrls = []
            uri = uris[0]
        }
        start()
    }

    function start() {
        working = true
        errorKind = ""
        asked = App.prepareExternal(uri)
    }

    function finish(fileUrl) {
        if (share && fileUrls.length + 1 < uris.length) {
            fileUrls = fileUrls.concat([fileUrl])
            uri = uris[fileUrls.length]
            start()
            return
        }
        working = false
        hint.value = true
        if (share) {
            fetched(fileUrls.concat([fileUrl]))
        } else {
            tools.noteOpened(uri)
            Qt.openUrlExternally(fileUrl)
        }
        done = true
        leaveLater.restart()
    }

    onStatusChanged: if (done && status === PageStatus.Active) leaveLater.restart()

    Timer {
        id: leaveLater
        interval: 50
        onTriggered: {
            if (page.status !== PageStatus.Active || !page.done)
                return
            if (pageStack.busy)
                restart()
            else
                pageStack.pop()
        }
    }

    allowedOrientations: Orientation.All
    Component.onCompleted: begin()
    Component.onDestruction: if (asked !== 0) App.cancelExternal(asked)

    ViewerTools { id: tools }

    ConfigurationValue {
        id: hint
        key: "/apps/harbour-lautta/hints/open-remote-seen"
        defaultValue: false
    }

    Connections {
        target: App
        onExternalReady: {
            if (id !== 0 && id === page.asked) {
                page.asked = 0
                page.finish(fileUrl)
            }
        }
        onExternalFailed: {
            if (id !== 0 && id === page.asked) {
                page.asked = 0
                page.working = false
                page.errorKind = kind
                page.errorMessage = message
            }
        }
    }

    Column {
        anchors.centerIn: parent
        width: parent.width
        spacing: Theme.paddingLarge

        PageHeader {
            title: page.fileName
            description: App.locationName(page.uri)
        }

        BusyIndicator {
            anchors.horizontalCenter: parent.horizontalCenter
            size: BusyIndicatorSize.Large
            running: page.working
        }

        Label {
            x: Theme.horizontalPageMargin
            width: parent.width - 2 * Theme.horizontalPageMargin
            horizontalAlignment: Text.AlignHCenter
            wrapMode: Text.Wrap
            color: page.errorKind !== "" ? Theme.highlightColor : Theme.secondaryHighlightColor
            text: page.errorKind !== ""
                  ? ErrorText.message(page.errorKind, { "item": page.fileName, "location": App.locationName(page.uri), "open": true })
                  //% "Getting %1"
                  : qsTrId("lautta-viewers-getting").arg(page.fileName)
        }

        Button {
            anchors.horizontalCenter: parent.horizontalCenter
            visible: page.errorKind !== ""
            //% "Try again"
            text: qsTrId("lautta-viewers-retry")
            onClicked: page.start()
        }
    }

    InteractionHintLabel {
        anchors.bottom: parent.bottom
        opacity: hint.value ? 0 : 1
        visible: opacity > 0
        //% "A copy goes to Downloads/Lautta/Opened so other apps can read it. It's removed after 24 hours."
        text: qsTrId("lautta-viewers-open-remote-hint")
        Behavior on opacity { FadeAnimation { } }
    }
}
