// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0

Dialog {
    id: dialog

    property int pages

    allowedOrientations: Orientation.All
    acceptDestinationAction: PageStackAction.Pop

    DialogHeader {
        acceptText: qsTrId("lautta-delete-permanent-accept")
        //% "Delete %n scanned pages?"
        title: qsTrId("lautta-scan-delete-title", dialog.pages)
    }
}
