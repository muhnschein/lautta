// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import "../../../qml/components/search/Marks.js" as Marks

QtObject {
    property bool reachedEnd
    function same(got, want, what) {
        if (JSON.stringify(got) !== JSON.stringify(want))
            console.error("FAILED: " + what + ": " + JSON.stringify(got) + ", not " + JSON.stringify(want))
    }

    Component.onCompleted: {
        var on = "<b><font color=\"#0f0\">"
        var off = "</font></b>"
        same(Marks.ranged("thesis_final.pdf", [[0, 6]], "#0f0"), on + "thesis" + off + "_final.pdf",
             "the match in bold highlight colour")
        same(Marks.ranged("Annual - Report", [[0, 2], [9, 3]], "#0f0"),
             on + "An" + off + "nual - " + on + "Rep" + off + "ort", "every run is marked, the name keeps its case")
        same(Marks.ranged("a<b>&c.txt", [[2, 1]], "#0f0"), "a&lt;" + on + "b" + off + "&gt;&amp;c.txt",
             "the rest of the name is escaped")
        same(Marks.ranged("notes.md", [], "#0f0"), "", "no ranges, nothing marked")
        same(Marks.ranged("notes.md", [[20, 3]], "#0f0"), "", "a range outside the text marks nothing")
        same(Marks.ranged("", [[0, 1]], "#0f0"), "", "no name, nothing marked")
        same(Marks.ranged("abcdef", [[4, 10]], "#0f0"), "abcd" + on + "ef" + off, "a range ends with the text")
        same(Marks.ranged("report", [[9, 3], [14, 2]], "#0f0", 9), on + "rep" + off + "or" + on + "t" + off,
             "a part of the name is marked from where it starts in the name")
        same(Marks.ranges("[[0,6],[9,2]]"), [[0, 6], [9, 2]], "ranges come as JSON")
        same(Marks.ranges(""), [], "no text, no ranges")
        same(Marks.ranges("{\"a\":1}"), [], "anything but a list is no ranges")
        same(Marks.ranges("[[0,"), [], "broken JSON is no ranges")
        same(Marks.rangedLines("annual report.pdf", ["annual", "report.pdf"], [[0, 2], [7, 3]], "#0f0"),
             on + "an" + off + "nual<br>" + on + "rep" + off + "ort.pdf", "each line marks its own part of the name")
        same(Marks.rangedLines("annual report of the year.pdf", ["annual report", "of t…ear.pdf"], [[14, 2], [21, 4]], "#0f0"),
             "annual report<br>" + on + "of" + off + " t…" + on + "ear" + off + ".pdf",
             "a shortened line is marked on both sides of the dots")
        same(Marks.rangedLines("a<b.txt", ["a<b.txt"], [[0, 1]], "#0f0"), on + "a" + off + "&lt;b.txt", "lines are escaped")
        same(Marks.rangedLines("notes.md", ["notes.md"], [], "#0f0"), "", "no ranges, no styled lines")
        same(Marks.rangedLines("notes.md", ["other"], [[0, 2]], "#0f0"), "other", "a line that is not in the name stays plain")
        same(Marks.escaped("<&>"), "&lt;&amp;&gt;", "escaping")
        reachedEnd = true
    }
}
