// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0

Item {
    id: root

    property bool reachedEnd

    SearchTestSupport { id: support }
    SearchModel {
        id: model

        rootUri: "lautta://user-documents/srch_s1"
    }
    Repeater {
        id: rows

        model: model
        delegate: Item {
            property string rowName: name
            property string rowSection: section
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

    function testFolderSections() {
        model.query = "memo"
        check(model.start(), "search starts")
        waitIdle()
        var names = []
        var sections = []
        for (var i = 0; i < rows.count; ++i) {
            names.push(rows.itemAt(i).rowName)
            var s = rows.itemAt(i).rowSection
            if (sections.length === 0 || sections[sections.length - 1] !== s)
                sections.push(s)
        }
        check(names.join(",") === "memo_root.txt,memo_one.txt,memo_two.txt,memo_deep.txt,memo_three.txt",
              "rows by folder, then name: " + names.join(","))
        check(sections.join("|") === "srch_s1|srch_s1 › a|srch_s1 › a › deep|srch_s1 › b",
              "each folder heads its rows once: " + sections.join("|"))
    }

    Component.onCompleted: {
        support.prepare()
        support.write("Documents/srch_s1/a/memo_one.txt", "1", 0)
        support.write("Documents/srch_s1/a/memo_two.txt", "2", 0)
        support.write("Documents/srch_s1/a/deep/memo_deep.txt", "d", 0)
        support.write("Documents/srch_s1/b/memo_three.txt", "3", 0)
        support.write("Documents/srch_s1/memo_root.txt", "r", 0)
        testFolderSections()
        reachedEnd = true
    }
}
