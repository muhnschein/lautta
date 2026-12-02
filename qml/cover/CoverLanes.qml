// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0

Item {
    id: root

    property real room

    objectName: "coverLanes"
    clip: true

    Item {
        id: layers

        objectName: "lanesLayers"
        anchors.fill: parent

        HighlightImage {
            objectName: "lanesFaint"
            anchors.fill: parent
            source: Qt.resolvedUrl("lanes-faint.svg")
            sourceSize.width: width
            sourceSize.height: height
            fillMode: Image.PreserveAspectCrop
            color: Theme.primaryColor
        }

        HighlightImage {
            objectName: "lanesLit"
            anchors.fill: parent
            source: Qt.resolvedUrl("lanes-lit.svg")
            sourceSize.width: width
            sourceSize.height: height
            fillMode: Image.PreserveAspectCrop
            color: Theme.highlightColor
        }
    }

    OpacityRampEffect {
        objectName: "lanesFade"
        sourceItem: layers
        direction: OpacityRamp.TopToBottom
        offset: 1 - 2 * root.room / root.height
        slope: root.height / Math.max(1, root.room)
    }
}
