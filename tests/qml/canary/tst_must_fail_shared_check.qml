// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import "../check.js" as Check

QtObject {
    property bool reachedEnd
    Component.onCompleted: {
        Check.that(false, "the canary reports a failure through the shared check")
        reachedEnd = true
    }
}
