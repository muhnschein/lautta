// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import "../../../qml/components/directory/Selection.js" as Selection
import "../../../qml/components/directory/ContextActions.js" as Actions
import "../check.js" as Check

Item {
    property bool reachedEnd
    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function ids(list) {
        return list.map(function (a) { return a.id })
    }

    function testSelectionStartEnd() {
        Check.same(Selection.start(0), { "selecting": true, "waiting": true }, "pulley Select waits for the first item")
        Check.same(Selection.start(2), { "selecting": true, "waiting": false }, "started with items picked")
        var idle = { "selecting": false, "waiting": false }
        Check.same(Selection.afterCount(idle, 1), { "selecting": true, "waiting": false }, "first item starts it")
        Check.same(Selection.afterCount({ "selecting": true, "waiting": false }, 0), idle,
             "dropping the last item ends it")
        Check.same(Selection.afterCount({ "selecting": true, "waiting": true }, 0), { "selecting": true, "waiting": true },
             "an empty start keeps waiting")
        var picked = Selection.afterCount(Selection.start(0), 1)
        Check.same(Selection.afterCount(picked, 0), idle, "after the first pick, dropping it ends selection")
        Check.same(Selection.afterCount(idle, 0), idle, "nothing selected stays idle")
        Check.same(Selection.afterCount({ "selecting": false, "waiting": true }, 0), idle, "waiting needs selecting")
    }

    function testSelectionActions() {
        var ending = ["copy", "cut", "share", "extract", "compress", "rename", "favourite", "moveToNewFolder", "checksums",
                      "verify"]
        for (var i = 0; i < ending.length; ++i)
            check(Selection.endsSelection(ending[i]), ending[i] + " ends selection")
        check(!Selection.endsSelection("delete"), "delete ends it only after the remorse timer")
        check(!Selection.endsSelection("copy_to") && !Selection.endsSelection(""), "other ids keep it")
    }

    function testPanel() {
        var full = { "changeable": true, "readable": true, "writable": true }
        var keeps = { "changeable": false, "readable": true, "writable": true }
        var readOnly = { "changeable": false, "readable": true, "writable": false }
        Check.same(ids(Selection.panelButtons(3, full)), ["share", "copy", "cut", "delete", "more", "done"],
             "the menu's order, then More actions, then leaving")
        Check.same(ids(Selection.panelButtons(1, full)), ["share", "copy", "cut", "delete", "more", "done"],
             "one item: the same buttons, no push-up menu")
        Check.same(ids(Selection.panelButtons(3, keeps)), ["share", "copy", "more", "done"],
             "read and add: nothing that changes items, Compress stays")
        Check.same(ids(Selection.panelButtons(1, keeps)), ["share", "copy", "more", "done"],
             "read and add, one item: Add to favourites and Compress stay")
        Check.same(ids(Selection.panelButtons(3, readOnly)), ["share", "copy", "done"],
             "read only, several: no More actions, nothing on it")
        Check.same(ids(Selection.panelButtons(1, readOnly)), ["share", "copy", "more", "done"],
             "read only, one item: Add to favourites stays")
        Check.same(ids(Selection.panelButtons(2, { "changeable": false, "readable": false })), ["done"],
             "add only: nothing to read or change")
        Check.same(ids(Selection.panelButtons(0, full)), ["done"], "waiting for the first item")
        Check.same(Selection.context({ "changeable": false, "readable": true, "writable": true }),
             { "isDir": false, "changeable": false, "readable": true, "writable": true }, "the folder's level")
        Check.same(Selection.context({ "changeable": true, "readable": true, "writable": false, "inFolder": false }),
             { "isDir": false, "changeable": true, "readable": true, "writable": false, "inFolder": false },
             "search results say they are not in one folder")
        Check.same(ids(Selection.panelButtons(2, Selection.context({ "changeable": true, "readable": true, "writable": false,
                                                                  "inFolder": false }))),
             ["share", "copy", "cut", "delete", "done"], "results from several folders: nothing on More actions")
        Check.same(ids(Selection.moreRows(2, { "isDir": false, "changeable": true, "readable": true, "writable": true,
                                         "inFolder": false })),
             ["compress"], "results from one folder: Compress, no Move to new folder")
        Check.same(ids(Selection.moreRows(1, { "isDir": false, "changeable": true, "readable": true, "writable": true,
                                         "inFolder": false })),
             ["showFolder", "rename", "favourite", "compress", "checksums"], "one result: Show in folder first")
        Check.same(Selection.moreRows(1, { "isDir": false, "readable": true, "inFolder": false })[0].icon, "file-folder",
             "Show in folder shows a folder glyph")
        Check.same(ids(Selection.panelButtons(1, Selection.context({ "changeable": false, "readable": true, "writable": false,
                                                                  "inFolder": false }))),
             ["share", "copy", "more", "done"], "one read-only result: More actions for Show in folder")
        Check.same(Selection.context({ "changeable": true, "readable": true, "writable": true, "selectedFolders": 1 }).isDir,
             true, "a picked folder makes the selection count as folders")
        Check.same(Selection.context({ "changeable": true, "readable": true, "writable": true, "selectedFolders": 0 }).isDir,
             false, "only files picked")
        Check.same(ids(Selection.panelButtons(1, Selection.context({ "changeable": true, "readable": true, "writable": true,
                                                                  "selectedFolders": 1 }))),
             ["copy", "cut", "delete", "more", "done"], "one folder: no Share")
        Check.same(ids(Selection.panelButtons(3, Selection.context({ "changeable": true, "readable": true, "writable": true,
                                                                  "selectedFolders": 1 }))),
             ["copy", "cut", "delete", "more", "done"], "files and a folder: no Share")
        Check.same(ids(Selection.moreRows(1, { "isDir": false, "changeable": true, "readable": true, "writable": true,
                                         "inFolder": true })),
             ["rename", "favourite", "compress", "checksums", "moveToNewFolder"], "in a folder: no Show in folder")
        var buttons = Selection.panelButtons(1, full)
        Check.same(buttons.map(function (b) { return b.icon }),
             ["image://theme/icon-m-share", "dir-copy", "dir-cut", "image://theme/icon-m-delete",
              "more", "image://theme/icon-m-dismiss"], "icons")
        check(buttons[4].text === Actions.text("more") && buttons[0].text === Actions.text("share")
              && buttons[5].text === qsTrId("lautta-dir-sel-done"), "spoken names")
        check(Selection.panelMore === undefined, "no push-up menu")
    }

    function testMoreRows() {
        var file = { "isDir": false, "changeable": true, "readable": true, "writable": true }
        Check.same(ids(Selection.moreRows(1, file)), ["rename", "favourite", "compress", "checksums", "moveToNewFolder"],
             "one item: Rename, then its own More actions page")
        Check.same(ids(Selection.moreRows(1, { "isDir": true, "changeable": true, "readable": true, "writable": true })),
             ["rename", "favourite", "compress", "moveToNewFolder"], "one folder")
        Check.same(ids(Selection.moreRows(1, { "isDir": false, "changeable": false, "readable": true, "writable": true })),
             ["favourite", "compress", "checksums"], "no Rename in a read-and-add folder")
        Check.same(ids(Selection.moreRows(1, { "isDir": false, "changeable": false, "readable": true, "writable": false })),
             ["favourite", "checksums"], "no Compress in a read-only folder")
        Check.same(ids(Selection.moreRows(1, { "isDir": false, "changeable": true, "readable": true, "writable": true, "archive": true })),
             ["rename", "favourite", "extract", "compress", "checksums", "moveToNewFolder"], "one compressed file: Extract")
        Check.same(ids(Selection.moreRows(1, { "isDir": false, "changeable": false, "readable": true, "checksumList": true })),
             ["verify", "favourite", "checksums"], "one checksum list: Verify files")
        Check.same(ids(Selection.moreRows(2, { "isDir": false, "changeable": true, "readable": true, "checksumList": true })),
             ["moveToNewFolder"], "several: no Checksums or Verify files")
        Check.same(ids(Selection.moreRows(2, file)), ["compress", "moveToNewFolder"],
             "several items: only what works on several")
        Check.same(ids(Selection.moreRows(2, { "isDir": false, "changeable": true, "readable": true, "writable": true, "archive": true })),
             ["compress", "moveToNewFolder"], "several: no Extract")
        Check.same(ids(Selection.moreRows(5, { "isDir": false, "changeable": false, "readable": true, "writable": true })), ["compress"],
             "several, read and add: no Move to new folder")
        Check.same(Selection.moreRows(0, file), [], "nothing selected")
        Check.same(Selection.moreRows(1, file).map(function (r) { return r.icon }),
             ["image://theme/icon-m-edit", "image://theme/icon-m-favorite", "file-archive", "checksum", "file-folder"], "icons")
        Check.same(Selection.moreRows(2, file).map(function (r) { return r.icon }), ["file-archive", "file-folder"],
             "Compress shows the glyph compressed files show")
        check(Selection.moreRows(1, file)[0].text === Actions.text("rename"), "menu texts")
        check(Selection.moreRows(1, file)[2].text === Actions.text("compress"), "menu texts, second")
        check(Selection.moreRows(1, file)[3].text === Actions.text("checksums"), "menu texts, third")
        check(Selection.moreRows(1, file)[4].text === Actions.text("moveToNewFolder"), "menu texts, fourth")
        check(Selection.endsSelection("extract") && Selection.endsSelection("compress"), "Extract and Compress end selecting")
    }

    function testPanelParity() {
        var contexts = [{ "isDir": false, "changeable": true, "readable": true, "writable": true },
                        { "isDir": true, "changeable": true, "readable": true, "writable": true },
                        { "isDir": false, "changeable": false, "readable": true, "writable": true },
                        { "isDir": true, "changeable": false, "readable": true, "writable": false },
                        { "isDir": false, "changeable": true, "readable": true, "writable": true, "archive": true },
                        { "isDir": false, "changeable": true, "readable": true, "writable": true, "checksumList": true }]
        for (var c = 0; c < contexts.length; ++c) {
            var ctx = contexts[c]
            var offered = ids(Selection.panelButtons(1, ctx)).concat(ids(Selection.moreRows(1, ctx)))
            var menu = ids(Actions.menu(ctx)).concat(ids(Actions.more(ctx)))
            for (var i = 0; i < menu.length; ++i)
                check(menu[i] === "more" || offered.indexOf(menu[i]) >= 0,
                      menu[i] + " of the long-press menu is on the panel or its page for " + JSON.stringify(ctx))
            Check.same(ids(Selection.moreRows(1, ctx)).filter(function (id) { return id !== "rename" }), ids(Actions.more(ctx)),
                 "the page holds the item's own More actions rows: " + JSON.stringify(ctx))
        }
    }

    function dragOver(states, path) {
        var now = states.slice()
        var before = function (i) { return states[i] }
        var drag = Selection.dragStart(path[0], states[path[0]])
        for (var p = 0; p < path.length; ++p) {
            var step = Selection.dragTo(drag, path[p], before)
            drag = step.drag
            for (var f = 0; f < step.flips.length; ++f)
                now[step.flips[f]] = !now[step.flips[f]]
        }
        return now
    }

    function testDragRange() {
        var none = [false, false, false, false, false, false, false, false]
        Check.same(dragOver(none, [3]), [false, false, false, true, false, false, false, false], "holding selects the item")
        Check.same(dragOver(none, [3, 4, 6]), [false, false, false, true, true, true, true, false],
             "the range follows the finger, reading order")
        Check.same(dragOver(none, [3, 6, 4]), [false, false, false, true, true, false, false, false],
             "moving back shrinks the range")
        Check.same(dragOver(none, [3, 6, 1]), [false, true, true, true, false, false, false, false],
             "passing the held item turns the range round")
        Check.same(dragOver(none, [3, 7, 3]), [false, false, false, true, false, false, false, false],
             "back on the held item: only it")
        var some = [true, false, true, false, false, true, false, false]
        Check.same(dragOver(some, [3, 6]), [true, false, true, true, true, true, true, false],
             "a range adds to what was selected")
        Check.same(dragOver(some, [3, 6, 3]), some.map(function (s, i) { return s || i === 3 }),
             "items the range leaves get their earlier state back")
        Check.same(dragOver(some, [2, 0]), [false, false, false, false, false, true, false, false],
             "started on a selected item, the range deselects")
        Check.same(dragOver(some, [2, 0, 1, 7, 2]), [true, false, false, false, false, true, false, false],
             "a deselecting range restores what it leaves")
    }

    function testDragSteps() {
        var before = function (i) { return i === 5 }
        var drag = Selection.dragStart(2, false)
        Check.same(drag, { "anchor": 2, "target": true, "from": 2, "to": 1 }, "covers nothing at first")
        var step = Selection.dragTo(drag, 2, before)
        Check.same(step.flips, [2], "the first step flips the held item")
        step = Selection.dragTo(step.drag, 6, before)
        Check.same(step.flips, [3, 4, 6], "only items entering the range, without the one already selected")
        Check.same(step.drag, { "anchor": 2, "target": true, "from": 2, "to": 6 }, "range after the step")
        step = Selection.dragTo(step.drag, 6, before)
        Check.same(step.flips, [], "the same item again changes nothing")
        step = Selection.dragTo(step.drag, 0, before)
        Check.same(step.flips, [0, 1, 3, 4, 6], "a jump across the held item flips both ends")
    }

    function testAutoScroll() {
        check(Selection.autoScroll(500, 0, 1000, 100, 20) === 0, "no scrolling in the middle")
        check(Selection.autoScroll(100, 0, 1000, 100, 20) === 0 && Selection.autoScroll(900, 0, 1000, 100, 20) === 0,
              "zones end at their edge")
        check(Selection.autoScroll(50, 0, 1000, 100, 20) === -10, "half way into the top zone: half speed up")
        check(Selection.autoScroll(0, 0, 1000, 100, 20) === -20, "at the top edge: full speed up")
        check(Selection.autoScroll(-30, 0, 1000, 100, 20) === -20, "above the view: no faster")
        check(Selection.autoScroll(975, 0, 1000, 100, 20) === 15, "near the bottom: down")
        check(Selection.autoScroll(1200, 0, 1000, 100, 20) === 20, "over the panel below: full speed down")
        check(Selection.autoScroll(850, 0, 900, 100, 20) === 10, "the bottom is where the items end")
    }

    Component.onCompleted: {
        testSelectionStartEnd()
        testSelectionActions()
        testPanel()
        testMoreRows()
        testPanelParity()
        testDragRange()
        testDragSteps()
        testAutoScroll()
        reachedEnd = true
    }
}
