// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import "../../../qml/components/Args.js" as Args

QtObject {
    property bool reachedEnd
    function same(got, want, what) {
        if (got !== want)
            console.error("FAILED: " + what + ": " + JSON.stringify(got) + ", not " + JSON.stringify(want))
    }

    Component.onCompleted: {
        same(Args.fill("“%1” will be deleted from %2. This can't be undone.", "C%2B%2B Primer.pdf", "Documents"),
             "“C%2B%2B Primer.pdf” will be deleted from Documents. This can't be undone.",
             "a placeholder inside a name stays as it is")
        same(Args.fill("Copy %1 to %2", "50%1.txt", "Documents"), "Copy 50%1.txt to Documents",
             "a later name never fills an earlier one")
        same(Args.fill("Uploading to %1 · %2%", "a%2Fb", 40), "Uploading to a%2Fb · 40%", "numbers and a literal percent sign")
        same(Args.fill("%2 before %1", "one", "two"), "two before one", "placeholders in any order")
        same(Args.fill("Not enough space on %1 (needs %2, %3 free).", "%3", "2 MB", "1 MB"),
             "Not enough space on %3 (needs 2 MB, 1 MB free).", "three arguments")
        same(Args.fill("%1 and %2", "only"), "only and %2", "a placeholder without an argument stays")
        same(Args.fill("Download %1", "a.txt", undefined), "Download a.txt", "an argument left out is not filled")
        same(Args.fill("%0 %1", "one"), "%0 one", "no placeholder zero")
        reachedEnd = true
    }
}
