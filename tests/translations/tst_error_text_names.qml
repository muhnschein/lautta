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
        same(ErrorText.message("TooMuchMemory", { "item": "big.xz" }),
             "Can't open big.xz. It needs more memory than Lautta allows.",
             "a viewer names its file")
        same(ErrorText.message("TooMuchMemory", {}),
             "Can't open this file. It needs more memory than Lautta allows.",
             "without a name")
        same(ErrorText.message("UnknownPacking", { "item": "a.txt", "location": "Documents" }),
             "Can't open a.txt. It's packed in a way Lautta can't read.",
             "an extract names the file it could not read")
        same(ErrorText.message("UnknownPacking", {}),
             "Can't open this file. It's packed in a way Lautta can't read.",
             "without a name")
        reachedEnd = true
    }
}
