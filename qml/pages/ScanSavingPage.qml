// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0

Page {
    id: page

    property string parentUri
    property Item camera
    property QtObject scan
    property string name
    property bool started

    function failed(kind) {
        pageStack.replace(Qt.resolvedUrl("../dialogs/ScanSaveDialog.qml"), {
            "parentUri": parentUri, "camera": camera, "scan": scan, "name": name, "failure": kind
        })
    }

    allowedOrientations: Orientation.All
    backNavigation: false

    onStatusChanged: {
        if (status === PageStatus.Active && !started && scan) {
            started = true
            scan.save(parentUri, name)
        }
    }

    Connections {
        target: page.started ? page.scan : null
        onSaved: page.camera.savedAs(uri)
        onFailed: page.failed(kind)
    }

    ProgressBar {
        objectName: "saveProgress"
        anchors.verticalCenter: parent.verticalCenter
        width: parent.width
        minimumValue: 0
        maximumValue: 1
        value: page.scan ? page.scan.progress : 0
        //% "Saving %1"
        label: qsTrId("lautta-scan-saving").arg(page.name)
    }
}
