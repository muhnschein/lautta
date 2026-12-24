// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/components/search"

ApplicationWindow {
    id: win

    property bool reachedEnd
    property var forgotten: []

    function expect(wanted, what) {
        if (JSON.stringify(forgotten) !== JSON.stringify(wanted))
            console.error("FAILED: " + what + ": " + JSON.stringify(forgotten))
    }

    QtObject {
        id: found

        property int selectedCount
        property int selectedFolders

        signal selectionChanged()

        function selectedUris() { return [] }
        function clearSelection() { }
        function forget(urisJson) { win.forgotten = win.forgotten.concat([urisJson]) }
    }

    initialPage: Component {
        Page {
            ResultActions { results: found }

            Component.onCompleted: {
                Operations.removed("[1]", -1)
                win.expect(["[1]"], "what is gone at once goes at once")
                Operations.removed("[2]", 5)
                Operations.removed("[3]", 6)
                Operations.removed("[4]", 7)
                win.expect(["[1]"], "a task has not deleted anything yet")
                Transfers.finished(5, true, 0)
                Transfers.finished(6, false, 1)
                Transfers.finished(9, true, 0)
                win.expect(["[1]", "[2]"], "gone when its task is done, and only then")
                win.reachedEnd = true
            }
        }
    }
}
