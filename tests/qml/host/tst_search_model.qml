// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0

Item {
    id: root
    property bool reachedEnd
    property int resets: 0
    property int removals: 0
    property int inserts: 0

    SearchTestSupport { id: support }
    SearchModel {
        id: model
        rootUri: "lautta://user-documents/srch_t1"
    }
    Repeater {
        id: rows
        model: model
        delegate: Item {
            property string rowSection: section
            property string rowName: name
            property string rowUri: uri
            property bool rowIsDir: isDir
            property string rowRanges: matchRanges
            property string rowCategory: category
            property string rowGroup: group
            property string rowPlace: place
            property string rowMime: mimeType
            property string rowTypeIcon: typeIcon
            property int rowGroupIndex: groupIndex
        }
    }

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function waitIdle() {
        for (var i = 0; i < 3000 && model.running; ++i)
            support.spin(10)
        check(!model.running, "search finished")
    }

    function names() {
        var out = []
        for (var i = 0; i < rows.count; ++i)
            out.push(rows.itemAt(i).rowName)
        out.sort()
        return out.join(",")
    }

    function ordered() {
        var out = []
        for (var i = 0; i < rows.count; ++i)
            out.push(rows.itemAt(i).rowName)
        return out.join(",")
    }

    function row(name) {
        for (var i = 0; i < rows.count; ++i) {
            if (rows.itemAt(i).rowName === name)
                return rows.itemAt(i)
        }
        return null
    }

    function run(query, mode, types, size, date, hidden) {
        model.query = query
        model.types = JSON.stringify(types)
        model.sizePreset = size
        model.datePreset = date
        model.includeHidden = hidden
        var started = model.start()
        waitIdle()
        return started
    }

    Component.onCompleted: {
        support.prepare()
        support.write("Documents/srch_t1/Uni/thesis_draft.odt", "d", 0)
        support.write("Documents/srch_t1/Uni/Thesis/final.pdf", "ffff", 0)
        support.write("Documents/srch_t1/Uni/Thesis/Thesis_notes.md", "n", 0)
        support.write("Documents/srch_t1/Uni/.thesis_hidden", "h", 0)
        support.write("Documents/srch_t1/big_thesis.zip", new Array(2001).join("x"), 0)
        support.write("Documents/srch_t1/old_thesis.txt", "o", 1000000000)
        support.write("Documents/srch_t1/other.txt", "o", 0)

        check(App.setting("search_fuzzy") === true && App.setting("search_by_relevance") === true,
              "fuzzy search and relevance order are on unless turned off")
        App.setSetting("search_fuzzy", "false")
        App.setSetting("search_by_relevance", "false")

        check(model.rootName === "srch_t1", "root name: " + model.rootName)
        check(!model.canSearch(), "an empty request cannot search")
        check(!model.start(), "start refuses an empty request")
        check(!model.running, "refused start does not run")

        check(run("thesis", "substring", [], "any", "any", false), "substring search starts")
        check(names() === "Thesis,Thesis_notes.md,big_thesis.zip,old_thesis.txt,thesis_draft.odt",
              "substring hits: " + names())
        check(model.hitCount === 5, "hit count " + model.hitCount)
        check(model.folderCount >= 3, "folders searched " + model.folderCount)
        check(model.depthLimit === -1, "local search is unlimited")

        var sections = []
        for (var i = 0; i < rows.count; ++i) {
            var s = rows.itemAt(i).rowSection
            if (sections.length === 0 || sections[sections.length - 1] !== s)
                sections.push(s)
        }
        check(sections.length === 3, "one run per folder: " + sections.join("|"))
        check(sections.indexOf("srch_t1") >= 0, "root section")
        check(sections.indexOf("srch_t1 › Uni") >= 0, "nested section: " + sections.join("|"))
        check(sections.indexOf("srch_t1 › Uni › Thesis") >= 0, "deep section")

        var found = false
        for (var j = 0; j < rows.count; ++j) {
            var r = rows.itemAt(j)
            if (r.rowName === "thesis_draft.odt") {
                found = true
                check(r.rowRanges === "[[0,6]]", "highlight " + r.rowRanges)
                check(r.rowUri === "lautta://user-documents/srch_t1/Uni/thesis_draft.odt", "hit uri " + r.rowUri)
                check(!r.rowIsDir, "file is no folder")
            }
            if (r.rowName === "Thesis")
                check(r.rowIsDir && r.rowCategory === "folder", "folder hit")
        }
        check(found, "draft found")

        check(JSON.parse(model.recentSearchesJson).length === 0,
              "a search alone is not remembered: " + model.recentSearchesJson)
        model.rememberSearch()
        var recent = JSON.parse(model.recentSearchesJson)
        check(recent.length === 1 && recent[0] === "thesis", "recent searches: " + model.recentSearchesJson)

        run("*thesis*.md", "glob", [], "any", "any", false)
        check(names() === "Thesis_notes.md", "glob hits: " + names())
        model.rememberSearch()
        check(JSON.parse(model.recentSearchesJson)[0] === "*thesis*.md", "newest recent first")

        run("thesis", "substring", ["document", "archive"], "any", "any", false)
        check(names() === "big_thesis.zip,thesis_draft.odt", "type filter: " + names())
        run("thesis", "substring", ["folder"], "any", "any", false)
        check(names() === "Thesis", "folder type: " + names())

        run("thesis", "substring", [], "gt1m", "any", false)
        check(rows.count === 0, "nothing over 1 MB")
        run("", "substring", [], "lt1m", "any", false)
        check(rows.count > 0 && model.canSearch(), "a filter alone can search")
        run("thesis", "substring", [], "any", "year", false)
        check(names().indexOf("old_thesis.txt") < 0 && names().indexOf("Thesis_notes.md") >= 0,
              "date filter keeps recent files only: " + names())

        run("thesis", "substring", [], "any", "any", true)
        check(names().indexOf(".thesis_hidden") >= 0, "hidden files with the toggle")
        run("thesis", "substring", [], "any", "any", false)
        check(names().indexOf(".thesis_hidden") < 0, "hidden files stay out by default")

        model.query = "thesis"
        model.types = "[]"
        check(model.start(), "start for cancel")
        model.cancel()
        check(!model.running, "cancel stops at once")
        var before = model.hitCount
        support.spin(300)
        check(model.hitCount === before, "no hits after cancel: " + before + " -> " + model.hitCount)
        check(rows.count === before, "no rows after cancel")

        model.query = "thes"
        model.rememberSearch()
        model.query = "thesis_dr"
        model.rememberSearch()
        check(JSON.stringify(JSON.parse(model.recentSearchesJson)) === JSON.stringify(["thesis_dr", "*thesis*.md", "thesis"]),
              "a longer search replaces the one it grew from: " + model.recentSearchesJson)

        model.clear()
        check(rows.count === 0 && model.hitCount === 0, "clear empties the list")
        model.clearRecent()
        check(JSON.parse(model.recentSearchesJson).length === 0, "recent searches cleared")

        check(model.scope === "", "a new model searches its folder")
        model.scope = "device"
        check(JSON.parse(model.recentSearchesJson).length === 0, "the device keeps its own recent searches")
        run("thesis_draft", "substring", [], "any", "any", false)
        var groups = JSON.parse(model.groupsJson)
        check(groups.length === 1 && groups[0].key === "@device" && groups[0].kind === "device",
              "device scope is one group: " + model.groupsJson)
        check(groups[0].rows === 1, "the group counts its rows: " + model.groupsJson)
        check(groups[0].state === "done" && groups[0].hits === 1 && groups[0].folders >= 4,
              "the group reports its outcome: " + model.groupsJson)
        check(rows.count === 1, "one hit on the whole device: " + names())
        var d = rows.itemAt(0)
        check(d.rowSection === "@device" && d.rowGroup === "@device" && d.rowGroupIndex === 0,
              "device rows are sectioned by group: " + d.rowSection)
        check(d.rowPlace === "Documents › srch_t1 › Uni", "place names the device folder: " + d.rowPlace)
        check(d.rowMime.length > 0 && d.rowTypeIcon.length > 0, "rows carry their look: " + d.rowMime + " " + d.rowTypeIcon)
        check(JSON.parse(model.recentSearchesJson).length === 0, "nothing remembered before asked")
        model.rememberSearch()
        check(JSON.stringify(JSON.parse(model.recentSearchesJson)) === JSON.stringify(["thesis_draft"]),
              "device recents: " + model.recentSearchesJson)
        check(!model.hasOtherPlaces(), "no servers or cards here")
        model.scope = "folder"
        check(JSON.parse(model.recentSearchesJson).indexOf("thesis_draft") < 0, "folder recents stay apart")

        run("thesis", "substring", [], "any", "any", false)
        var full = rows.count
        check(full === 5, "a finished search to narrow: " + names())
        support.write("Documents/srch_t1/thesis_late.odt", "l", 0)
        model.types = JSON.stringify(["document"])
        check(model.start(), "a narrower request starts")
        check(!model.running, "adding a type filter needs no walk")
        check(names() === "thesis_draft.odt", "the type filter narrows the finished hits only: " + names())
        model.types = "[]"
        model.query = "thesis_d"
        check(model.start() && !model.running, "a longer text needs no walk either")
        check(names() === "thesis_draft.odt", "longer text narrows: " + names())
        model.query = "thesis"
        check(model.start() && !model.running, "back to the finished request needs no walk")
        check(rows.count === full, "back to the full finished result: " + names())
        check(JSON.parse(model.groupsJson)[0].state === "done", "narrowed groups keep their state")
        model.query = "late"
        check(model.start() && model.running, "a different text walks again")
        waitIdle()
        check(names() === "thesis_late.odt", "a new walk sees new files: " + names())
        model.query = "thesis"
        check(model.start(), "start to stop")
        model.cancel()
        model.query = "thesis_l"
        check(model.start() && model.running, "a stopped search is never narrowed")
        waitIdle()
        check(names() === "thesis_late.odt", "the new walk finds it: " + names())

        check(!model.ranked, "with relevance order off the list is grouped by place")
        App.setSetting("search_by_relevance", "true")
        model.query = "thesis_l"
        check(model.start() && model.running, "another order is a new search, not a narrowed one")
        waitIdle()
        check(model.ranked, "the list says it is in relevance order")

        App.setSetting("search_fuzzy", "true")
        support.write("Documents/srch_t1/Annual - Report 2025.pdf", "a", 0)
        support.write("Documents/srch_t1/Uni/report annual old.txt", "o", 1000000000)
        support.write("Documents/srch_t1/Uni/report annual new.txt", "n", 0)
        support.write("Documents/srch_t1/Uni/Thesis/reannualport.txt", "x", 0)
        support.write("Documents/srch_t1/annual.txt", "x", 0)
        run("annual report", "fuzzy", [], "any", "any", false)
        check(ordered() === "report annual new.txt,report annual old.txt,Annual - Report 2025.pdf,reannualport.txt",
              "best score first, then the shorter name, then the newer file: " + ordered())
        for (var k = 0; k < rows.count; ++k)
            check(rows.itemAt(k).rowSection === "", "a relevance list has no sections: " + rows.itemAt(k).rowSection)
        check(row("Annual - Report 2025.pdf").rowRanges === "[[0,6],[9,6]]",
              "each word is marked where it matched: " + row("Annual - Report 2025.pdf").rowRanges)
        check(row("Annual - Report 2025.pdf").rowPlace === "srch_t1" && row("report annual new.txt").rowPlace === "srch_t1 › Uni",
              "each row names its place: " + row("report annual new.txt").rowPlace)
        check(JSON.parse(model.groupsJson)[0].rows === 4, "the group still counts its rows: " + model.groupsJson)

        model.query = "annual report 2025"
        check(model.start() && !model.running, "one more word narrows the finished fuzzy result without a walk")
        check(ordered() === "Annual - Report 2025.pdf", "narrowed fuzzy hits: " + ordered())
        model.query = "annual"
        check(model.start() && model.running, "one word less is a wider search and walks")
        waitIdle()
        check(ordered().indexOf("annual.txt,") === 0, "the name that is all match comes first: " + ordered())

        run("anrep", "fuzzy", [], "any", "any", false)
        check(ordered() === "Annual - Report 2025.pdf", "letters match across words: " + ordered())
        check(row("Annual - Report 2025.pdf").rowRanges === "[[0,2],[9,3]]",
              "scattered letters are marked one run each: " + row("Annual - Report 2025.pdf").rowRanges)
        run("annual !report", "fuzzy", [], "any", "any", false)
        check(ordered() === "annual.txt,reannualport.txt", "a word after ! leaves out names that hold it in one piece: " + ordered())
        run("*annual*.txt", "glob", [], "any", "any", false)
        check(names() === "annual.txt,reannualport.txt,report annual new.txt,report annual old.txt",
              "patterns work with fuzzy search on: " + names())

        model.scope = "device"
        run("anrep", "fuzzy", [], "any", "any", false)
        check(rows.count === 1 && rows.itemAt(0).rowPlace === "Documents › srch_t1",
              "a device row names its folder from the top: " + (rows.count === 1 ? rows.itemAt(0).rowPlace : rows.count))
        check(rows.itemAt(0).rowSection === "" && rows.itemAt(0).rowGroup === "@device", "no section, the group is kept")
        model.scope = "folder"

        var alternating = []
        for (var n = 0; n < 600; ++n) {
            var numbered = "zq" + ("00" + n).slice(-3) + ".bin"
            alternating.push(numbered)
            support.write("Documents/srch_t1/Many/" + (n % 2 ? "odd" : "even") + "/" + numbered, "z", 1000000000)
        }
        model.modelReset.connect(function () { root.resets++ })
        model.rowsRemoved.connect(function () { root.removals++ })
        model.rowsInserted.connect(function () { root.inserts++ })
        run("zq", "fuzzy", [], "any", "any", false)
        check(ordered() === alternating.join(","),
              "names of two folders that alternate in rank are listed in rank order: " + rows.count)
        check(resets === 1, "later rows slide in, the list is only cleared as the search starts: " + resets)
        check(inserts === 258, "the first folder is one insert, of the second 256 runs slide in and the rest is one: " + inserts)
        check(removals === 1, "past the exact runs the rows below are replaced once: " + removals)

        model.rootUri = "lautta://user-documents/nonexistent_dir"
        run("x", "substring", [], "any", "any", false)
        check(model.errorKind.length > 0, "a missing root reports an error: " + model.errorKind)
        reachedEnd = true
    }
}
