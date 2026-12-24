// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import "../../../qml/components/operations/ConflictText.js" as ConflictText

QtObject {
    property bool reachedEnd

    function same(got, want, what) {
        if (got !== want)
            console.error("FAILED: " + what + ": " + got + ", not " + want)
    }

    Component.onCompleted: {
        var phone = 1790000000987
        same(ConflictText.newerHint(phone, 1790000000000), "lautta-conflict-same-date", "a server keeps whole seconds")
        same(ConflictText.newerHint(phone, 1789999999000), "lautta-conflict-same-date", "a card keeps steps of two seconds")
        same(ConflictText.newerHint(phone, phone), "lautta-conflict-same-date", "equal dates")
        same(ConflictText.newerHint(phone, phone - 2000), "lautta-conflict-src-newer", "the incoming one is newer")
        same(ConflictText.newerHint(phone - 2000, phone), "lautta-conflict-dst-newer", "the existing one is newer")
        same(ConflictText.newerHint(phone, null), "", "an unknown date says nothing")
        same(ConflictText.newerHint(undefined, phone), "", "an unknown incoming date says nothing")
        same(ConflictText.isNewer(phone, phone - 2000), true, "newer from two seconds on")
        same(ConflictText.isNewer(phone, phone - 1999), false, "a rounded date is not newer")
        reachedEnd = true
    }
}
