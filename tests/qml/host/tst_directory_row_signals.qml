// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../wait.js" as Wait

Item {
    id: root
    property bool reachedEnd
    property var ranges: []
    property int resets: 0
    property int inserts: 0
    readonly property string folder: "lautta://user-documents/rowsig/"

    SearchTestSupport { id: support }
    DirectoryModel { id: dir }

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function until(cond) {
        return Wait.until(support.spin, cond, 30)
    }

    function changed(act) {
        root.ranges = []
        act()
        return JSON.stringify(root.ranges)
    }

    Component.onCompleted: {
        var names = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"]
        for (var i = 0; i < names.length; ++i)
            check(support.write("Documents/rowsig/" + names[i], names[i], 0), "wrote " + names[i])
        dir.uri = root.folder
        check(until(function () { return !dir.loading && dir.count === 5 }), "folder listed: " + dir.count)

        dir.dataChanged.connect(function (top, bottom) { root.ranges.push([top.row, bottom.row]) })
        dir.modelReset.connect(function () { root.resets += 1 })
        dir.rowsInserted.connect(function () { root.inserts += 1 })

        var all = changed(function () { dir.selectAll() })
        check(all === "[[0,4]]", "rows next to each other change as one run: " + all)
        changed(function () { dir.clearSelection() })

        dir.select(root.folder + "a.txt")
        dir.select(root.folder + "c.txt")
        var apart = changed(function () { dir.clearSelection() })
        check(apart === "[[0,0],[2,2]]", "rows apart change one by one: " + apart)

        dir.select(root.folder + "b.txt")
        dir.select(root.folder + "c.txt")
        var pair = changed(function () { dir.clearSelection() })
        check(pair === "[[1,2]]", "two neighbours change as one run: " + pair)

        root.resets = 0
        root.inserts = 0
        check(support.write("Documents/rowsig/bb.txt", "bb", 0), "wrote bb.txt")
        check(until(function () { return dir.count === 6 && !dir.loading }), "new file listed: " + dir.count)
        check(root.inserts === 1 && root.resets === 0,
              "a new file goes in as one row, the list is not rebuilt: " + root.inserts + " inserts, " + root.resets + " resets")
        reachedEnd = true
    }
}
