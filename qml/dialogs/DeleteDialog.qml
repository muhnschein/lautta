// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../components/DeleteText.js" as DeleteText

Dialog {
    id: dialog

    property var uris: []
    property bool trashFull
    property bool notCopied

    readonly property int count: uris ? uris.length : 0

    function message() {
        var lost = DeleteText.message(JSON.parse(Operations.deleteSummary(JSON.stringify(uris), trashFull || notCopied)))
        if (notCopied)
            return DeleteText.notCopied(count) + " " + lost
        return trashFull ? DeleteText.trashFull(count) + " " + lost : lost
    }

    allowedOrientations: Orientation.All
    canAccept: count > 0

    SilicaFlickable {
        anchors.fill: parent
        contentHeight: column.height

        Column {
            id: column

            width: parent.width
            spacing: Theme.paddingLarge

            DialogHeader {
                //% "Delete"
                acceptText: qsTrId("lautta-delete-permanent-accept")
                //% "Delete permanently?"
                title: qsTrId("lautta-delete-permanent-title")
            }

            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * Theme.horizontalPageMargin
                wrapMode: Text.Wrap
                color: Theme.highlightColor
                text: dialog.message()
            }
        }
    }
}
