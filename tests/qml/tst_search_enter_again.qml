// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "wait.js" as Wait
import "find.js" as Find

ApplicationWindow {
    id: win

    property bool reachedEnd

    initialPage: Component { Page { } }

    SearchTestSupport { id: support }

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
        return cond
    }

    function until(cond, what) {
        return check(Wait.until(support.spin, cond), "timed out waiting for " + what)
    }

    function run() {
        support.prepare()
        var page = pageStack.push(Qt.resolvedUrl("../../qml/pages/SearchPage.qml"),
                                  { "rootUri": "lautta://user-documents/srch_later" }, PageStackAction.Immediate)
        var field = Find.named(page, "searchField")[0]
        var list = Find.named(page, "searchList")[0]
        field.text = "report"
        until(function () { return page.searched && page.groups.length === 1 && page.groups[0].state === "failed" },
              "the missing folder to fail")
        check(support.write("Documents/srch_later/report.txt", "r", 0), "the folder is there now")
        page.submit()
        until(function () { return list.count === 1 }, "the file, after Enter")
        reachedEnd = true
    }

    Component.onCompleted: run()
}
