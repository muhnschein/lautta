// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0

Item {
    id: root
    property bool reachedEnd

    readonly property string folder: "lautta://user-documents/"

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function waitFor(cond, what) {
        for (var t = 0; t < 30000 && !cond(); t += 20)
            tools.pump(20)
        check(cond(), what)
    }

    ViewerTools { id: tools }
    MarkdownDocument { id: doc }

    function testLinks() {
        check(tools.installFixture(Qt.resolvedUrl("fixtures/links.md"), root.folder + "links.md"), "fixture")
        doc.uri = root.folder + "links.md"
        waitFor(function () { return !doc.loading && doc.blockCount > 0 }, "the document renders")
        check(doc.linkKind("https://example.org/phish?id=1") === "web", "a web link")
        check(doc.linkKind("mailto:a@example.org") === "mail", "a mail link")
        check(doc.linkKind("/etc/passwd") === "", "an absolute path goes nowhere")
        check(doc.linkKind("ftp://example.org/") === "", "other schemes go nowhere")
        check(doc.linkKind("#details") === "heading", "an in-page link")
        check(doc.linkKind("other.md") === "file", "a nearby file")
        check(doc.linkKind("pics/") === "folder", "a nearby folder")
        check(doc.linkedUri("other.md") === root.folder + "other.md", "next door: " + doc.linkedUri("other.md"))
        check(doc.linkKind("../up.md") === "" && doc.linkedUri("../up.md") === "", "nothing above the place's top")
        check(doc.linkedUri("pics/") === root.folder + "pics", "folder: " + doc.linkedUri("pics/"))
        check(doc.linkedUri("#details") === "", "an in-page link names no file")
        var details = doc.anchorBlock("#details")
        check(details > doc.anchorBlock("#intro") && doc.anchorBlock("#intro") > 0, "headings in order: " + details)
        check(doc.blockKind(details) === "heading" && doc.block(details).indexOf("Details") >= 0, "the Details heading")
        check(doc.anchorBlock("#Details") === details, "a heading named as written")
        check(doc.anchorBlock("#nothing") === -1 && doc.anchorBlock("other.md") === -1, "no such heading")
        check(doc.block(1).indexOf("href=\"#details\"") >= 0, "the in-page link stays tappable")
        check(doc.block(1).indexOf("/etc/passwd") < 0, "the absolute path is plain text: " + doc.block(1))
    }

    Component.onCompleted: {
        testLinks()
        reachedEnd = true
    }
}
