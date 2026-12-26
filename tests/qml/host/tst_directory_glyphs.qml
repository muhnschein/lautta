// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import "../../../qml/components/FileIcons.js" as FileIcons

Item {
    property bool reachedEnd
    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function same(a, b, what) {
        check(JSON.stringify(a) === JSON.stringify(b), what + ": " + JSON.stringify(a) + " != " + JSON.stringify(b))
    }

    function sets(sizes) {
        return sizes.map(function (px) { return FileIcons.setFor(px) })
    }

    function testSets() {
        same(sets([64, 80, 96, 112, 128]), [32, 80, 32, 28, 32], "list sizes")
        same(sets([28, 56, 84, 112, 140, 168, 196, 224, 252]), [28, 28, 28, 28, 28, 28, 28, 28, 28],
             "multiples of 28: the grid")
        same(sets([32, 160, 192]), [32, 32, 32], "multiples of 32 that are not of 28")
        same(sets([240, 400]), [80, 80], "multiples of 80 that are not of 28 or 32")
        same(sets([0, 24, 30, 36, 42, 48, 100]), [28, 28, 28, 28, 28, 28, 28], "no set fits: the 28-unit one")
        same(sets([63.6, 79.5, 111.7]), [32, 80, 28], "a fractional size is rounded first")
    }

    function testSnap() {
        same([84, 97.9, 98, 170, 228, 340].map(function (px) { return FileIcons.snap(px) }),
             [84, 84, 112, 168, 224, 336], "the nearest multiple of 28")
        same([0, 10, 41].map(function (px) { return FileIcons.snap(px) }), [28, 28, 28], "at least 28")
    }

    function testKinds() {
        var categories = ["folder", "image", "video", "audio", "archive", "package", "database",
                          "text", "code", "markdown", "pdf", "document", "spreadsheet", "presentation",
                          "mail", "calendar", "contact", "notebook", "key", "executable", "font", "disk", "cad",
                          "file", ""]
        same(categories.map(function (c) { return FileIcons.kind(c, false) }),
             ["folder", "image", "video", "audio", "archive", "package", "database",
              "text", "code", "markdown", "pdf", "document", "spreadsheet", "presentation",
              "mail", "calendar", "contact", "notebook", "key", "executable", "font", "disk", "cad", "file",
              "file"], "the glyph of each category, unknown ones the plain page")
        same(FileIcons.kind("image", true), "folder", "a folder is a folder, whatever its name says")
    }

    function testTokens() {
        same([FileIcons.sized("file-folder", 64), FileIcons.sized("file-document", 80),
              FileIcons.sized("file-image", 168)],
             ["file-folder-32", "file-document-80", "file-image-28"], "a glyph token gets the set of its size")
        same(FileIcons.sized("image://theme/icon-m-favorite", 64), "image://theme/icon-m-favorite",
             "a theme icon stays")
        same(FileIcons.sized("dir-copy", 64), "dir-copy", "another app icon stays")
        same([FileIcons.glyph("pdf", false, 112), FileIcons.glyph("video", true, 96),
              FileIcons.glyph("archive", false, 84)],
             ["file-pdf-28", "file-folder-32", "file-archive-28"], "the glyph of an item at a size")
    }

    function ask(source, side) {
        var size = FileIcons.request(source, side, side)
        check(size.width === side && size.height >= side && size.height <= side * 5 / 4,
              source + " at " + side + " is asked for almost square: " + JSON.stringify(size))
        return size
    }

    function testRequest() {
        var sides = [58, 107, 152, 161, 64, 341]
        var stamps = ["#1000.5.", "#1000.6.", "#2000.5.", ""]
        var keys = [1]
        var asks = 0
        for (var i = 0; i < stamps.length; ++i) {
            for (var k = 0; k < sides.length; ++k) {
                if (i > 1 && sides[k] === 58)
                    continue
                var size = ask("file:///a%231.2.jpg" + stamps[i], sides[k])
                var key = size.width ^ size.height
                check(keys.indexOf(key) < 0, "one file's pictures never share the system's key: " + key + " of " + keys)
                keys.push(key)
                ++asks
            }
        }
        same(asks, 22, "every size of every version was asked for")
        same(ask("file:///a%231.2.jpg#1000.5.", 152), ask("file:///a%231.2.jpg#1000.5.", 152), "the same picture is asked for the same way")
        same(ask("file:///a%232.jpg", 152), { "width": 152, "height": 152 }, "another file's first picture is exactly the tile")
        same(FileIcons.request("file:///cover.jpg", 240, 384), { "width": 240, "height": 385 },
             "a picture that isn't square is asked for taller, so the row the system may leave black is cut off")
        same(FileIcons.request("file:///a.jpg", 0, 152), { "width": 0, "height": 0 }, "a tile of no width asks for nothing")
        same(FileIcons.request("file:///tiny.jpg", 3, 2), { "width": 3, "height": 2 }, "a tiny one still gets an answer")
    }

    function testManyVersions() {
        for (var version = 0; version < 200; ++version)
            ask("file:///growing.mp4#" + version + ".5.", 152)
        var last = ask("file:///growing.mp4#199.5.", 152)
        var next = ask("file:///growing.mp4#200.5.", 152)
        check((last.width ^ last.height) !== (next.width ^ next.height), "after many versions a new one still differs from the last")
    }

    function testManyFiles() {
        ask("file:///many/0.jpg", 58)
        same(ask("file:///many/0.jpg", 64).height > 64, true, "a second size gives way to the first")
        var file = 0
        var browse = function (files) {
            for (var last = file + files; file < last; )
                ask("file:///many/" + (++file) + ".jpg", 58)
        }
        browse(4000)
        same(ask("file:///many/0.jpg", 107).height > 107, true, "after 4000 other files its sizes still give way to each other")
        browse(4000)
        same(ask("file:///many/0.jpg", 152).height > 152, true, "a file asked for again is kept for as long again")
        browse(8000)
        same(ask("file:///many/0.jpg", 64), { "width": 64, "height": 64 }, "after 8000 files it doesn't come back to, it is forgotten")
    }

    function testWhole() {
        same([151.9999999, 152, 152.0000001, 214.2].map(FileIcons.whole), [152, 152, 152, 215], "whole pixels, never short of the tile")
    }

    Image {
        id: drawn
    }

    function testSource() {
        var want = String(Qt.resolvedUrl("../../../qml/icons/server.svg")).replace(/^file:\/\//, "")
        same(FileIcons.source("server", 1.5), "image://lautta-icon" + want + "?stroke=3",
             "an app icon comes from the icon provider, outlines 2 units at the pixel ratio")
        same(FileIcons.source("file-folder-28", 1.75).slice(-11), "?stroke=3.5", "pixel ratio 1.75: 3.5 px")
        same(FileIcons.source("image://theme/icon-m-favorite", 1.5), "image://theme/icon-m-favorite", "a theme icon stays")
        same(FileIcons.source("", 1.5), "", "no icon stays none")
        drawn.sourceSize = Qt.size(168, 168)
        drawn.source = FileIcons.source("file-folder-28", 1.5)
        check(drawn.status === Image.Ready && drawn.implicitWidth === 168,
              "the provider draws the glyph at its size: status " + drawn.status + ", " + drawn.implicitWidth + " px")
    }

    Component.onCompleted: {
        testSource()
        testSets()
        testSnap()
        testKinds()
        testTokens()
        testRequest()
        testManyVersions()
        testManyFiles()
        testWhole()
        reachedEnd = true
    }
}
