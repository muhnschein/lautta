// SPDX-License-Identifier: LGPL-2.1-or-later
.pragma library

var SAME_DATE_WITHIN_MS = 2000

function known(ms) {
    return typeof ms === "number"
}

function isNewer(mine, theirs) {
    return known(mine) && known(theirs) && mine - theirs >= SAME_DATE_WITHIN_MS
}

function newerHint(incoming, existing) {
    if (!known(incoming) || !known(existing))
        return ""
    if (isNewer(incoming, existing))
        //% "The incoming item is newer"
        return qsTrId("lautta-conflict-src-newer")
    if (isNewer(existing, incoming))
        //% "The existing item is newer"
        return qsTrId("lautta-conflict-dst-newer")
    //% "Both have the same date"
    return qsTrId("lautta-conflict-same-date")
}
