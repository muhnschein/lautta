// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import "../../../qml/components/transfers/CancelUndo.js" as CancelUndo

Item {
    id: root
    property bool reachedEnd
    property var calls: []

    function same(got, want, what) {
        if (got !== want)
            console.error("FAILED: " + what + ": " + got + ", not " + want)
    }

    QtObject {
        id: transfers
        function setCancelPending(id, pending) {
            root.calls.push(id + ":" + pending)
            return true
        }
    }

    QtObject {
        id: remorse
        signal canceled
        signal triggered
    }

    Component.onCompleted: {
        CancelUndo.clearOnUndo(remorse, 7, transfers)
        remorse.canceled()
        same(calls.join(","), "7:false", "undo clears the pending cancel")
        remorse.canceled()
        same(calls.join(","), "7:false", "a second undo on the same remorse is not this cancel's")

        calls = []
        CancelUndo.clearOnUndo(remorse, 8, transfers)
        remorse.triggered()
        remorse.canceled()
        same(calls.join(","), "", "after the countdown ran out an undo of a later remorse leaves it")

        CancelUndo.clearOnUndo(null, 9, transfers)
        same(calls.join(","), "", "no remorse, nothing to follow")
        reachedEnd = true
    }
}
