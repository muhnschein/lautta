// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import "../../../qml/components/directory/PathFold.js" as PathFold
import "../../../qml/components/directory/PathNav.js" as PathNav
import "../check.js" as Check

Item {
    id: root
    property bool reachedEnd

    readonly property real sep: 20
    readonly property real house: 50

    readonly property string pictures: "lautta://user-pictures/"
    readonly property string uni: "lautta://user-pictures/Uni"
    readonly property string thesis: "lautta://user-pictures/Uni/Thesis"
    readonly property string plots: "lautta://user-pictures/Uni/Thesis/Plots"

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function folded(widths, room) {
        return PathFold.folded(widths, root.sep, room)
    }

    function homeFits(widths, room) {
        return PathFold.homeFits(widths, root.sep, root.house, room)
    }

    function testTailWidth() {
        Check.same(PathFold.tailWidth([100, 80, 120], sep, 0), 360, "all shown: each folder and the separator after it")
        Check.same(PathFold.tailWidth([100, 80, 120], sep, 1), 240, "one folded: the rest")
        Check.same(PathFold.tailWidth([100, 80, 120], sep, 3), 0, "all folded: nothing")
        Check.same(PathFold.tailWidth([], sep, 0), 0, "a place's top folder: nothing before its name")
    }

    function testHomeFits() {
        Check.same(homeFits([100, 80, 120], 430), true, "house, its separator and every folder fit exactly: house shows")
        Check.same(homeFits([100, 80, 120], 429), false, "one pixel short: no house")
        Check.same(homeFits([], 70), true, "a place's top folder: house and its separator fit exactly")
        Check.same(homeFits([], 69), false, "a place's top folder, one pixel short: no house")
        Check.same(homeFits([100], 0), false, "no room: no house")
    }

    function testFolded() {
        Check.same(folded([100, 80, 120], 360), 0, "all fit exactly: nothing folds")
        Check.same(folded([100, 80, 120], 359), 1, "one pixel short: the farthest folder folds")
        Check.same(folded([100, 80, 120], 240), 1, "the rest fits exactly")
        Check.same(folded([100, 80, 120], 239), 2, "still too wide: the next one folds")
        Check.same(folded([100, 80, 120], 139), 3, "the nearest alone does not fit: all fold")
        Check.same(folded([100, 80, 120], 0), 3, "no room at all: all fold")
        Check.same(folded([100, 80, 120, 90, 70], 280), 3, "a deep path keeps the nearest folders")
        Check.same(folded([], 100), 0, "a place's top folder: nothing to fold")
    }

    function testOffsets() {
        Check.same(PathFold.offsets([100, 80, 120], sep, 0), [0, 120, 220], "all shown: each folder starts after the one before and its separator")
        Check.same(PathFold.offsets([100, 80, 120], sep, 1), [0, 0, 100], "one folded: the first shown starts at the front")
        Check.same(PathFold.offsets([100, 80, 120], sep, 3), [0, 0, 0], "all folded: none takes room")
        Check.same(PathFold.offsets([], sep, 0), [], "no folders above: none")
    }

    function testMenuRows() {
        Check.same(PathFold.menuRows(3, 8), [2, 1, 0, -1], "folded folders nearest first, then the way home")
        Check.same(PathFold.menuRows(1, 8), [0, -1], "one folded folder: its row, then home")
        Check.same(PathFold.menuRows(0, 8), [-1], "nothing folded: only home")
        Check.same(PathFold.menuRows(5, 3), [4, 3, -1], "more than fit below: the nearest ones, home keeps its row")
        Check.same(PathFold.menuRows(3, 4), [2, 1, 0, -1], "exactly as many as fit: all")
        Check.same(PathFold.menuRows(3, 1), [-1], "room for one row: home")
        Check.same(PathFold.menuRows(3, 0), [], "no room below: no rows")
    }

    function testPlan() {
        var home = []
        var atPictures = [pictures]
        var atUni = [pictures, uni]
        var atThesis = [pictures, uni, thesis]
        var atPlots = [pictures, uni, thesis, plots]
        Check.same(PathNav.plan([atPlots, atThesis, atUni, atPictures, home], uni), { "pop": 2 },
             "walked down: back to that folder's own page")
        Check.same(PathNav.plan([atPlots, atThesis, atUni, atPictures, home], thesis), { "pop": 1 },
             "the parent: one page back")
        Check.same(PathNav.plan([atPlots, atThesis, atUni, atPictures, home], pictures), { "pop": 3 },
             "the place's top folder: its page")
        Check.same(PathNav.plan([atPlots, home], uni), { "replace": 0 },
             "entered deep from a favourite: no page of that folder, it takes this page's place")
        Check.same(PathNav.plan([atPlots, atThesis, home], uni), { "replace": 1 },
             "pages inside that folder all go: it takes the lowest one's place")
        Check.same(PathNav.plan([atPlots, home, atUni, atPictures, home], uni), { "replace": 0 },
             "a page of that folder behind another kind of page is left alone")
        Check.same(PathNav.plan([atPlots, atThesis, home, atThesis], uni), { "replace": 1 },
             "only the run of folder pages on top counts")
        Check.same(PathNav.plan([atPlots, ["lautta://user-documents/", "lautta://user-documents/Uni"], home], uni), { "replace": 0 },
             "a folder of another place below: stays")
        Check.same(PathNav.plan([atPlots], uni), { "replace": 0 }, "the only page: replaced")
        Check.same(PathNav.plan([home, atPlots], uni), { "replace": 0 }, "top page shows no folder: it is the one replaced")
    }

    Component.onCompleted: {
        testTailWidth()
        testHomeFits()
        testFolded()
        testOffsets()
        testMenuRows()
        testPlan()
        reachedEnd = true
    }
}
