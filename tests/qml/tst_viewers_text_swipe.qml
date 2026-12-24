// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import QtQuick.Window 2.2 as QtQuick
import QtTest 1.0
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/viewers"
import "check.js" as Check
import "find.js" as Find

QtQuick.Window {
    id: window
    property bool reachedEnd

    property var __silica_applicationwindow_instance: app
    property var pageStack: app.pageStack

    ViewerTools { id: tools }
    TestEvent { id: events }

    function listOf(viewer) {
        return Find.all(viewer, function(x) { return x.headerItem !== undefined })[0]
    }

    function openText(uri) {
        var viewer = app.pageStack.push(textComponent, { "uri": uri }, PageStackAction.Immediate)
        var view = listOf(viewer)
        Check.waitFor(tools.pump, function() { return view.count > 0 && !app.pageStack.busy }, uri)
        view.forceLayout()
        return viewer
    }

    function swipe(page) {
        var y = page.height * 0.7
        events.mousePress(page, 20, y, Qt.LeftButton, Qt.NoModifier, -1)
        for (var x = 30; x <= page.width - 20; x += 10)
            events.mouseMove(page, x, y, 15, Qt.LeftButton)
        events.mouseRelease(page, page.width - 20, y, Qt.LeftButton, Qt.NoModifier, 15)
        Check.waitFor(tools.pump, function() { return !app.pageStack.busy && app.pageStack.currentPage !== page }, "the swipe to end")
    }

    function swipesBack(viewer, below, what) {
        swipe(viewer)
        if (!Check.that(app.pageStack.currentPage === below, what + ": a swipe goes back, depth " + app.pageStack.depth))
            app.pageStack.pop(below, PageStackAction.Immediate)
    }

    function vertical(view) {
        return view.flickableDirection === Flickable.VerticalFlick && view.contentWidth <= view.width
    }

    function isOneOf(text, id, english) {
        return text === id || text === english
    }

    function pulleyTexts(viewer) {
        return Find.all(viewer, function(x) { return x.hasOwnProperty("__silica_menuitem") })
            .map(function(item) { return item.text })
    }

    function wraps(below) {
        var viewer = openText("lautta://user-documents/wide.txt")
        var view = listOf(viewer)
        Check.that(viewer.wrap === undefined, "there is no way to unwrap")
        var entries = pulleyTexts(viewer)
        Check.that(entries.length === 2 && isOneOf(entries[0], "lautta-viewers-open-with", "Open with")
               && isOneOf(entries[1], "lautta-viewers-share", "Share"),
               "the pulley has Open with and Share only: " + JSON.stringify(entries))
        Check.that(vertical(view), "the list flicks only up and down: direction " + view.flickableDirection
               + ", " + view.contentWidth + " wide in " + view.width)
        Check.that(Math.abs(view.contentY - view.originY) < 0.5 && view.headerItem.description.trim() !== "",
               "the whole header shows: contentY " + view.contentY + ", originY " + view.originY)
        view.positionViewAtIndex(3, ListView.Beginning)
        view.forceLayout()
        var wide = Find.all(view.contentItem, function(x) { return x.text !== undefined && String(x.text).indexOf("let address") === 0 })
        Check.that(wide.length === 1 && wide[0].lineCount > 1 && wide[0].width < view.width,
               "the wide line wraps: " + (wide.length ? wide[0].lineCount + " rows, " + wide[0].width + " wide" : "not shown"))
        swipesBack(viewer, below, "wrapped")
        var narrow = openText("lautta://user-documents/short.txt")
        Check.that(listOf(narrow).count > 0 && vertical(listOf(narrow)), "narrow lines flick only up and down")
        swipesBack(narrow, below, "narrow lines")
    }

    function viewSource() {
        var markdown = app.pageStack.push(markdownComponent, {}, PageStackAction.Immediate)
        var item = []
        if (!Check.waitFor(tools.pump, function() {
            item = Find.all(markdown, function(x) {
                return x.text === "lautta-viewers-view-source" || x.text === "View source"
            })
            return item.length === 1
        }, "a View source item"))
            return
        item[0].clicked(null)
        Check.waitFor(tools.pump, function() { return app.pageStack.currentPage !== markdown && !app.pageStack.busy }, "the source")
        var source = app.pageStack.currentPage
        var view = listOf(source)
        if (!Check.that(view && Find.named(source, "textBackdrop").length === 1,
                    "View source opens the text viewer"))
            return
        Check.waitFor(tools.pump, function() { return view.count > 0 }, "the source's lines")
        Check.that(vertical(view), "the source flicks only up and down")
        swipesBack(source, markdown, "source")
    }

    Component.onCompleted: {
        tools.installFixture(Qt.resolvedUrl("host/fixtures/wide-code.md"), "lautta://user-documents/wide.txt")
        tools.installFixture(Qt.resolvedUrl("host/fixtures/short-lines.txt"), "lautta://user-documents/short.txt")
        tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), "lautta://user-documents/source.md")
        var below = app.pageStack.push(emptyPage, {}, PageStackAction.Immediate)
        wraps(below)
        viewSource()
        reachedEnd = true
    }

    width: 540
    height: 960

    ApplicationWindow {
        id: app
    }

    Component {
        id: emptyPage
        Page { }
    }

    Component {
        id: textComponent
        TextViewer { }
    }

    Component {
        id: markdownComponent
        MarkdownViewer { uri: "lautta://user-documents/source.md" }
    }
}
