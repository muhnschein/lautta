// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import "../../qml/components/ErrorText.js" as ErrorText

QtObject {
    property bool reachedEnd

    function same(got, want, what) {
        if (got !== want)
            console.error("FAILED: " + what + ": \"" + got + "\", not \"" + want + "\"")
    }

    Component.onCompleted: {
        same(qsTrId("lautta-app-name"), "Lautta", "the catalogue is installed")
        same(ErrorText.message("TooMuchMemory", { "item": "Documents › t412 › big.xz", "name": "big.xz" }),
             "Can't open big.xz. It needs more memory than Lautta allows.",
             "a file action names the file, not its path")
        same(ErrorText.message("TooMuchMemory", { "item": "big.xz" }),
             "Can't open big.xz. It needs more memory than Lautta allows.",
             "a viewer names its file")
        same(ErrorText.message("TooMuchMemory", {}),
             "Can't open this file. It needs more memory than Lautta allows.",
             "without a name")
        reachedEnd = true
    }
}
