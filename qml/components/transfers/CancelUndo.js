// SPDX-License-Identifier: LGPL-2.1-or-later
.pragma library

function clearOnUndo(remorse, id, transfers) {
    if (!remorse)
        return
    var done = function () {
        remorse.canceled.disconnect(undone)
        remorse.triggered.disconnect(done)
    }
    var undone = function () {
        done()
        transfers.setCancelPending(id, false)
    }
    remorse.canceled.connect(undone)
    remorse.triggered.connect(done)
}
