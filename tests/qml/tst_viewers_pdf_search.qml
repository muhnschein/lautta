// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/viewers"
import "check.js" as Check
import "find.js" as Find

ApplicationWindow {
    id: window
    property bool reachedEnd

    ViewerTools { id: tools }

    function named(root, name) {
        var all = Find.named(root, name)
        Check.that(all.length === 1, "one " + name + ": " + all.length)
        return all[0]
    }

    function yOf(viewer, item, at) {
        return item.mapToItem(viewer, 0, at).y
    }

    function checkLayout(viewer, label) {
        var bar = named(viewer, "pdfSearchBar")
        var view = named(viewer, "pdfPages")
        var menus = Find.pulleys(viewer)
        var fields = Find.all(viewer, function (x) { return x.placeholderText === qsTrId("lautta-viewers-pdf-search-placeholder") })
        if (!Check.that(menus.length === 1 && fields.length === 1, label + ": one pulley, one search field: "
                    + menus.length + " " + fields.length) || !bar || !view)
            return
        var field = fields[0]
        var host = menus[0].flickable
        view.positionViewAtBeginning()
        Check.that(bar.visible && field.visible, label + ": the search bar shows")
        Check.that(Math.abs(yOf(viewer, bar, bar.height) - viewer.height) < 0.5,
               label + ": the search bar sits at the bottom: " + yOf(viewer, bar, bar.height) + " vs " + viewer.height)
        Check.that(Math.abs(yOf(viewer, view, view.height) - yOf(viewer, bar, 0)) < 0.5,
               label + ": the pages end where the search bar starts: " + yOf(viewer, view, view.height)
               + " vs " + yOf(viewer, bar, 0))
        Check.that(yOf(viewer, field, 0) >= yOf(viewer, bar, 0) - 0.5,
               label + ": the search field is in the bar: " + yOf(viewer, field, 0))
        Check.that(Math.abs(yOf(viewer, host, 0)) < 0.5,
               label + ": the pulley's flickable starts at the page's top edge: " + yOf(viewer, host, 0))
        Check.that(Math.abs(yOf(viewer, menus[0], menus[0].height)) < 1,
               label + ": the pulley comes out at the top edge, above the header: "
               + yOf(viewer, menus[0], menus[0].height))
    }

    Component.onCompleted: {
        if (!tools.installFixture(Qt.resolvedUrl("host/fixtures/searchable.pdf"), "lautta://user-documents/bar-search.pdf"))
            console.error("FAILED: fixture not installed")
        pageStack.push(emptyPage, {}, PageStackAction.Immediate)
        var viewer = pageStack.push(viewerComponent, {}, PageStackAction.Immediate)
        Check.waitFor(tools.pump, function () { return viewer.document.loaded && !pageStack.busy }, "the PDF")
        var bar = named(viewer, "pdfSearchBar")
        var view = named(viewer, "pdfPages")
        Check.that(!bar.visible && Math.abs(yOf(viewer, view, view.height) - viewer.height) < 0.5,
               "no search: no bar, the pages reach the bottom: " + yOf(viewer, view, view.height))
        viewer.openSearch()
        viewer.searchText = "lautta"
        Check.waitFor(tools.pump, function () { return viewer.document.currentHit > 0 && !viewer.document.searching }, "a hit")
        checkLayout(viewer, "portrait")
        window.deviceOrientation = Orientation.Landscape
        Check.waitFor(tools.pump, function () { return viewer.isLandscape && !viewer.orientationTransitionRunning }, "landscape")
        checkLayout(viewer, "landscape")
        window.deviceOrientation = Orientation.Portrait
        Check.waitFor(tools.pump, function () { return !viewer.isLandscape && !viewer.orientationTransitionRunning }, "portrait again")
        viewer.closeSearch()
        Check.that(!bar.visible && Math.abs(yOf(viewer, view, view.height) - viewer.height) < 0.5,
               "search closed: the bar goes, the pages reach the bottom again: " + yOf(viewer, view, view.height))
        reachedEnd = true
    }

    Component {
        id: emptyPage
        Page { }
    }

    Component {
        id: viewerComponent
        PdfViewer { uri: "lautta://user-documents/bar-search.pdf" }
    }
}
