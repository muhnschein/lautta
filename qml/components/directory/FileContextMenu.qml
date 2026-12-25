// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "ContextActions.js" as Actions

ContextMenu {
    id: self

    property var owner
    property Item listItem
    property var info: ({})
    property var access: owner ? owner.model : ({})

    VerticalAutoScroll.bottomMargin: owner && owner.coveredHeight || 0

    Repeater {
        model: Actions.menu({
            "isDir": self.info.isDir,
            "changeable": self.access.changeable === true,
            "readable": self.access.readable === true,
            "inFolder": self.access.inFolder,
            "inArchive": Operations.isArchive(self.info.uri || "")
        })

        MenuItem {
            text: modelData.text
            onClicked: {
                if (self.owner)
                    self.owner.runAction(modelData.id, [self.info.uri], self.info, self.listItem)
            }
        }
    }
}
