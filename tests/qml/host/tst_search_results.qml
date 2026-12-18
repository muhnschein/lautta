// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../wait.js" as Wait

Item {
    id: root

    readonly property string base: "lautta://user-documents/srch_r1/"
    property bool reachedEnd
    property int selectionSignals

    SearchTestSupport { id: support }
    SearchModel {
        id: model

        rootUri: "lautta://user-documents/srch_r1"
        onSelectionChanged: root.selectionSignals++
    }
    Repeater {
        id: rows

        model: model
        delegate: Item {
            property string rowName: name
            property string rowUri: uri
            property bool rowSelected: selected
            property string rowRanges: matchRanges
            property string rowMime: mimeType
        }
    }

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function waitIdle() {
        Wait.until(support.spin, function () { return !model.running })
        check(!model.running, "search finished")
    }

    function run(query) {
        model.query = query
        check(model.start(), "search starts: " + query)
        waitIdle()
    }

    function rowOf(uri) {
        for (var i = 0; i < rows.count; ++i) {
            if (rows.itemAt(i).rowUri === uri)
                return rows.itemAt(i)
        }
        return null
    }

    function selectedNames() {
        var out = []
        for (var i = 0; i < rows.count; ++i) {
            if (rows.itemAt(i).rowSelected)
                out.push(rows.itemAt(i).rowName)
        }
        return out.sort().join(",")
    }

    function selectedInRowOrder() {
        var out = []
        for (var i = 0; i < rows.count; ++i) {
            if (rows.itemAt(i).rowSelected)
                out.push(rows.itemAt(i).rowUri)
        }
        return out.join(",")
    }

    function list(uris) {
        var out = []
        for (var i = 0; i < uris.length; ++i)
            out.push(uris[i])
        return out.join(",")
    }

    function testSelection() {
        run("plan")
        check(rows.count === 4, "four hits: " + rows.count)
        check(model.selectedCount === 0 && selectedNames() === "", "nothing selected after a search")
        model.toggle(base + "a/plan_one.txt")
        check(model.selectedCount === 1 && selectionSignals === 1, "a tap selects one: " + model.selectedCount)
        check(model.selectedFolders === 0, "a file is not a folder")
        check(selectedNames() === "plan_one.txt", "the row shows it: " + selectedNames())
        model.toggle(base + "b/plan_two.md")
        check(model.selectedCount === 2 && list(model.selectedUris()) === selectedInRowOrder(),
              "selected uris in list order: " + list(model.selectedUris()))
        model.toggle(base + "a/plan_one.txt")
        check(model.selectedCount === 1 && selectedNames() === "plan_two.md", "a second tap drops it: " + selectedNames())
        model.toggle(base + "nowhere.txt")
        check(model.selectedCount === 1, "an unknown uri selects nothing")
        model.selectAll()
        check(model.selectedCount === 4 && selectedNames() === "plan_one.txt,plan_three.txt,plan_two.md,plans",
              "select all: " + selectedNames())
        check(model.selectedFolders === 1, "select all counts the found folder: " + model.selectedFolders)
        model.toggle(base + "plans")
        check(model.selectedFolders === 0 && model.selectedCount === 3, "dropping it: " + model.selectedFolders)
        model.toggle(base + "plans")
        model.clearSelection()
        check(model.selectedCount === 0 && selectedNames() === "", "clear selection: " + selectedNames())
        model.toggle(base + "a/plan_one.txt")
        model.clear()
        check(model.selectedCount === 0, "a new search starts with nothing selected")
    }

    function testLookups() {
        run("plan")
        check(model.kindOf(base + "plans") === "folder", "a found folder: " + model.kindOf(base + "plans"))
        check(model.kindOf(base + "a/plan_one.txt") === "file", "a found file")
        check(model.kindOf(base + "nowhere.txt") === "", "not a result")
        check(model.uriAt(0) === rows.itemAt(0).rowUri && model.uriAt(3) === rows.itemAt(3).rowUri,
              "uri by row: " + model.uriAt(0) + ", " + model.uriAt(3))
        check(model.uriAt(1) !== model.uriAt(0), "each row its own uri")
        check(model.uriAt(4) === "" && model.uriAt(-1) === "", "no uri past the rows")
        check(model.shareType(JSON.stringify([base + "a/plan_one.txt", base + "a/plan_three.txt"])) === "text/plain",
              "two text files: " + model.shareType(JSON.stringify([base + "a/plan_one.txt", base + "a/plan_three.txt"])))
        check(model.shareType(JSON.stringify([base + "a/plan_one.txt", base + "b/plan_two.md"])) === "text/*",
              "text of two kinds: " + model.shareType(JSON.stringify([base + "a/plan_one.txt", base + "b/plan_two.md"])))
        check(model.shareType(JSON.stringify([base + "a/plan_one.txt", base + "plans"])) === "application/octet-stream",
              "a file and a folder")
        check(model.shareType(JSON.stringify([base + "plans"])) === "inode/directory",
              "a folder: " + model.shareType(JSON.stringify([base + "plans"])))
        check(model.shareType(JSON.stringify([base + "nowhere.txt"])) === "application/octet-stream",
              "an unknown uri has no type")
    }

    function testForget() {
        run("plan")
        model.toggle(base + "a/plan_one.txt")
        model.toggle(base + "b/plan_two.md")
        model.forget(JSON.stringify([base + "a/plan_one.txt", base + "plans"]))
        check(rows.count === 2 && rowOf(base + "a/plan_one.txt") === null && rowOf(base + "plans") === null,
              "forgotten rows leave the list: " + rows.count)
        check(model.hitCount === 2, "the count follows: " + model.hitCount)
        check(JSON.parse(model.groupsJson)[0].rows === 2, "the group counts its rows: " + model.groupsJson)
        check(model.selectedCount === 1 && selectedNames() === "plan_two.md", "a forgotten row leaves the selection")
        model.forget("[]")
        model.forget("not json")
        check(rows.count === 2, "nothing to forget changes nothing")
        model.query = "plan_"
        check(model.start(), "a longer text starts")
        check(model.running, "after forgetting, a longer text walks again instead of narrowing the old hits")
        waitIdle()
        check(rowOf(base + "a/plan_one.txt") !== null, "the walk sees the files as they are")
        model.query = "'plan_t"
        check(model.start() && !model.running, "a fresh walk narrows again")
        check(rows.count === 2, "narrowed to plan_three and plan_two: " + rows.count)
    }

    function testForgetWhileRunning() {
        model.query = "plan"
        check(model.start() && model.running, "a search runs")
        model.forget(JSON.stringify([base + "a/plan_one.txt"]))
        waitIdle()
        model.query = "plan_"
        check(model.start(), "a longer text starts")
        check(model.running, "a search changed while running is never narrowed")
        waitIdle()
    }

    function testReplace() {
        run("plan")
        model.toggle(base + "a/plan_three.txt")
        model.replaceUri(base + "a/plan_three.txt", base + "a/notes.md")
        var renamed = rowOf(base + "a/notes.md")
        check(renamed !== null && rowOf(base + "a/plan_three.txt") === null, "the row takes the new uri")
        check(renamed && renamed.rowName === "notes.md", "the row takes the new name")
        check(renamed && renamed.rowRanges === "[]", "the new name has no match to mark")
        check(renamed && renamed.rowMime === "text/markdown", "the row takes the new look: " + (renamed && renamed.rowMime))
        check(renamed && renamed.rowSelected && model.selectedCount === 1, "a selected row stays selected")
        check(list(model.selectedUris()) === base + "a/notes.md", "the selection names the new uri")
        check(model.kindOf(base + "a/notes.md") === "file", "lookups find the new uri")
        model.replaceUri(base + "nowhere.txt", base + "a/x.txt")
        check(rows.count === 4 && rowOf(base + "a/x.txt") === null, "an unknown uri renames nothing")
        model.query = "plan_"
        check(model.start(), "a longer text starts")
        check(model.running, "after a rename, a longer text walks again")
        waitIdle()
    }

    Component.onCompleted: {
        support.prepare()
        support.write("Documents/srch_r1/a/plan_one.txt", "1", 0)
        support.write("Documents/srch_r1/a/plan_three.txt", "3", 0)
        support.write("Documents/srch_r1/b/plan_two.md", "2", 0)
        support.write("Documents/srch_r1/plans/x.txt", "x", 0)
        support.write("Documents/srch_r1/other.txt", "o", 0)
        testSelection()
        testLookups()
        testForget()
        testForgetWhileRunning()
        testReplace()
        reachedEnd = true
    }
}
