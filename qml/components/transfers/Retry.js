// SPDX-License-Identifier: LGPL-2.1-or-later
.pragma library

function keptCount(transferId, transfers) {
    return JSON.parse(transfers.keptFiles(transferId)).length
}

function start(transferId, transfers, pageStack, dialogUrl) {
    var kept = transfers.keptFiles(transferId)
    var uris = JSON.parse(kept)
    if (uris.length === 0) {
        transfers.retryFailed(transferId)
        return
    }
    var dialog = pageStack.push(dialogUrl, { "uris": uris, "notCopied": true })
    dialog.accepted.connect(function () { transfers.retryAndDelete(transferId, kept) })
}
