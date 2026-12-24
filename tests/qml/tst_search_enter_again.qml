// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "wait.js" as Wait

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

    function findAll(item, pred, out, seen) {
        seen = seen || []
        if (!item || seen.indexOf(item) >= 0)
            return out
        seen.push(item)
        if (pred(item))
            out.push(item)
        var kids = item.children || []
        for (var i = 0; i < kids.length; ++i)
            findAll(kids[i], pred, out, seen)
        if (item.contentItem)
            findAll(item.contentItem, pred, out, seen)
        return out
    }

    function run() {
        support.prepare()
        var page = pageStack.push(Qt.resolvedUrl("../../qml/pages/SearchPage.qml"),
                                  { "rootUri": "lautta://user-documents/srch_later" }, PageStackAction.Immediate)
        var field = findAll(page, function (x) { return x.objectName === "searchField" }, [])[0]
        var list = findAll(page, function (x) { return x.objectName === "searchList" }, [])[0]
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
