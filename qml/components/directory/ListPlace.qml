// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6

Item {
    id: place

    property Item listView
    property QtObject listModel
    property bool active: true
    property bool keepTop: true
    property string heldUri
    property real heldShift

    function restart() {
        keepTop = true
        heldUri = ""
    }

    function note() {
        heldUri = ""
        if (!active || !listModel.loading || keepTop)
            return
        var top = listView.itemAt(listView.width / 2, listView.contentY)
        if (!top)
            return
        heldUri = listModel.uriAt(listView.indexAt(listView.width / 2, listView.contentY))
        heldShift = listView.contentY - top.y
    }

    function hold() {
        if (!active || listView.moving)
            return
        if (heldUri.length > 0) {
            var row = listModel.indexOf(heldUri)
            heldUri = ""
            if (row >= 0) {
                listView.positionViewAtIndex(row, ListView.Beginning)
                listView.contentY += heldShift
            }
        } else if (listModel.loading && keepTop) {
            listView.positionViewAtBeginning()
        }
        if (!listModel.loading)
            keepTop = false
    }

    Connections {
        target: place.listView
        onMovementEnded: place.keepTop = place.listView.atYBeginning
    }

    Connections {
        target: place.listModel
        onModelAboutToBeReset: place.note()
        onCountChanged: place.hold()
    }
}
