// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import "../../../qml/components/ErrorText.js" as ErrorText

Item {
    property bool reachedEnd

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    Component.onCompleted: {
        var named = ErrorText.message("TooMuchMemory", { "item": "big.xz", "location": "Documents" })
        check(named === "lautta-err-too-much-memory", "names the file and says why: " + named)
        var unnamed = ErrorText.message("TooMuchMemory", {})
        check(unnamed === "lautta-err-too-much-memory-unnamed", "says why without a name: " + unnamed)
        reachedEnd = true
    }
}
