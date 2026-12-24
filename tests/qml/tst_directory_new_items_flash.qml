// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/components/directory"
import "check.js" as Check
import "find.js" as Find

ApplicationWindow {
    id: window
    property bool reachedEnd

    readonly property string base: "lautta://user-documents/NewFolderFlash/"
    readonly property string source: "lautta://user-documents/NewFolderFlashSrc/"
    readonly property int filler: 60
    property var flashes: []

    ViewerTools { id: tools }

    DirectoryModel {
        id: documents

        uri: "lautta://user-documents/"
    }

    DirectoryModel { id: here }
    DirectoryModel { id: sources }

    function layOut(root) {
        var views = Find.lists(root)
        for (var i = 0; i < views.length; ++i)
            views[i].forceLayout()
    }

    function flashOf(root, uri) {
        layOut(root)
        var found = Find.all(root, function (x) { return x.running !== undefined && x.owner !== undefined && x.uri === uri })
        return found.length === 1 ? found[0] : null
    }

    function inView(item, view, covered) {
        var top = item.mapToItem(view, 0, 0).y
        return top >= 0 && top + item.height <= view.height - (covered || 0)
    }

    function name(i) {
        return "d" + (i < 10 ? "0" : "") + i
    }

    function setUp() {
        documents.createFolder("NewFolderFlash")
        documents.createFolder("NewFolderFlashSrc")
        documents.refresh()
        Check.waitFor(tools.pump, function () {
            return !documents.loading && documents.nameKind("NewFolderFlash") === "folder"
                   && documents.nameKind("NewFolderFlashSrc") === "folder"
        }, "the test folders")
        here.uri = base
        for (var i = 0; i < filler; ++i)
            here.createFolder(name(i))
        Check.waitFor(tools.pump, function () {
            if (!here.loading && here.count < filler)
                here.refresh()
            return !here.loading && here.count === filler
        }, "the filler folders")
    }

    function checkFlash(view, act, uris, what, firstOnly) {
        flashes = []
        view.flickable.positionViewAtBeginning()
        act()
        if (!Check.waitFor(tools.pump, function () { return flashes.length >= uris.length }, what + ": the flash"))
            return
        Check.that(JSON.stringify(flashes.slice().sort()) === JSON.stringify(uris.slice().sort()),
               what + ": one flash per new item: " + JSON.stringify(flashes))
        var first = Math.min.apply(null, uris.map(view.model.indexOf))
        for (var i = 0; i < uris.length; ++i) {
            if (firstOnly && view.model.indexOf(uris[i]) !== first)
                continue
            var flash = flashOf(view.flickable, uris[i])
            if (!Check.that(flash, what + ": " + uris[i] + " has its highlight"))
                continue
            Check.that(flash.running, what + ": its highlight runs")
            Check.that(inView(flash, view.flickable, view.coveredHeight), what + ": " + uris[i] + " is scrolled into view")
        }
        var others = Find.all(view.flickable, function (x) { return x.running === true && x.owner === view && uris.indexOf(x.uri) < 0 })
        Check.that(others.length === 0, what + ": no other row lights up: " + others.length)
        checkDim(view, uris, what)
    }

    function shownOpacity(item) {
        var o = 1
        for (var x = item; x; x = x.parent)
            o *= x.opacity
        return o
    }

    function checkDim(view, uris, what) {
        if (!Check.waitFor(tools.pump, function () { return view.spotlight === 1 }, what + ": the others to dim"))
            return
        layOut(view.flickable)
        var rows = Find.all(view.flickable, function (x) {
            return x.running !== undefined && x.owner === view && x.uri !== undefined && x.color !== undefined
        })
        var others = rows.filter(function (x) { return uris.indexOf(x.uri) < 0 })
        var dim = others.map(function (x) { return shownOpacity(x.parent) })
        Check.that(JSON.stringify(view.spotlitUris.slice().sort()) === JSON.stringify(uris.slice().sort()),
               what + ": the new items are the ones kept bright: " + JSON.stringify(view.spotlitUris))
        Check.that(uris.every(function (u) { return view.dimFor(u) === 1 }), what + ": the new items stay bright")
        Check.that(dim.length > 0 && dim.every(function (o) { return Math.abs(o - Theme.opacityLow) < 0.01 }),
               what + ": the other items dim: " + JSON.stringify(dim))
        if (!Check.waitFor(tools.pump, function () { return view.spotlight === 0 && view.spotlitUris.length === 0 }, what + ": the others to come back"))
            return
        var after = others.map(function (x) { return shownOpacity(x.parent) })
        Check.that(after.every(function (o) { return Math.abs(o - 1) < 0.01 }), what + ": the other items bright again: " + JSON.stringify(after))
    }

    function checkGridCaption(view, uri, name) {
        var flash = flashOf(view.flickable, uri)
        var names = Find.all(view.flickable, function (x) { return x.objectName === "gridName" && x.text === name })
        if (!Check.that(flash && names.length === 1, "grid caption: tile and name of " + name))
            return
        var caption = names[0].parent
        var details = Find.named(caption, "gridCaption0")
        if (!Check.that(details.length === 1, "grid caption: details line of " + name))
            return
        if (!Check.waitFor(tools.pump, function () { return !flash.running }, "grid caption: highlight over"))
            return
        Check.that(Qt.colorEqual(names[0].color, Theme.primaryColor), "grid caption: name back to plain: " + names[0].color)
        Check.that(Qt.colorEqual(details[0].color, Theme.secondaryColor), "grid caption: details back to plain: " + details[0].color)
        flash.opacity = 1
        Check.that(Qt.colorEqual(names[0].color, Theme.highlightColor), "grid caption: name in ambience colour: " + names[0].color)
        Check.that(Qt.colorEqual(details[0].color, Theme.secondaryHighlightColor),
               "grid caption: details in ambience colour: " + details[0].color)
        flash.opacity = 0
    }

    function checkView(view, made, what) {
        checkFlash(view, function () { view.model.createFolder(made) }, [base + made], what)
    }

    function fixture(uri) {
        Check.that(tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), uri), "fixture " + uri)
    }

    function finished(act, what) {
        var done = { "uri": "" }
        var on = function (urisJson) { done.uri = JSON.parse(urisJson)[0] }
        flashes = []
        Transfers.landed.connect(on)
        act()
        Check.waitFor(tools.pump, function () { return done.uri !== "" && flashes.indexOf(done.uri) >= 0 }, what + " and its flash")
        Transfers.landed.disconnect(on)
        Check.waitFor(tools.pump, function () { return flashes.indexOf(done.uri) >= 0 }, what + ": its flash")
        return done.uri
    }

    function checkLanded(view) {
        fixture(source + "zz-pasted.md")
        fixture(source + "zz-inner.md")
        fixture(source + "zz-pasted-2.md")
        checkFlash(view, function () { Operations.copyTo(JSON.stringify([source + "zz-pasted.md", source + "zz-pasted-2.md"]), base) },
                   [base + "zz-pasted.md", base + "zz-pasted-2.md"], "paste two")
        sources.uri = source
        sources.createFolder("aa-top")
        Check.waitFor(tools.pump, function () {
            if (!sources.loading && sources.nameKind("aa-top") !== "folder")
                sources.refresh()
            return !sources.loading && sources.nameKind("aa-top") === "folder"
        }, "the folder to paste")
        fixture(source + "zz-bottom.md")
        checkFlash(view, function () {
            view.flickable.positionViewAtEnd()
            Operations.copyTo(JSON.stringify([source + "aa-top", source + "zz-bottom.md"]), base)
        }, [base + "aa-top", base + "zz-bottom.md"], "paste far apart", true)
        fixture(base + "zz-late.md")
        Check.waitFor(tools.pump, function () { return !view.model.loading && view.model.indexOf(base + "zz-late.md") >= 0 }, "the late file listed")
        checkFlash(view, function () { view.landed([base + "zz-late.md"], true) }, [base + "zz-late.md"], "late word")
        fixture(source + "zz-under-panel.md")
        Check.that(App.copy(JSON.stringify([source + "zz-under-panel.md"])), "copy for the panel")
        Check.waitFor(tools.pump, function () { return view.coveredHeight >= Theme.itemSizeLarge }, "the clipboard panel's room")
        checkFlash(view, function () { Operations.copyTo(JSON.stringify([source + "zz-under-panel.md"]), base) },
                   [base + "zz-under-panel.md"], "paste under the clipboard panel")
        App.clearClipboard()
        checkFlash(view, function () { Operations.compress(JSON.stringify([source + "zz-inner.md"]), base, "zz-packed", "zip", "") },
                   [base + "zz-packed.zip"], "compress")
        var one = finished(function () {
            Operations.compress(JSON.stringify([source + "zz-inner.md"]), base, "zz-one", "zip", "")
        }, "the compressed file of one item")
        checkFlash(view, function () { Operations.extract(one, "") }, [base + "zz-inner.md"], "extract one item")
        var two = finished(function () {
            Operations.compress(JSON.stringify([source + "zz-inner.md", source + "zz-pasted.md"]), base, "zz-two", "zip", "")
        }, "the compressed file of two items")
        checkFlash(view, function () { Operations.extract(two, "") }, [base + "zz-two"], "extract into a new folder")
        fixture(base + "zz-scan.pdf")
        Check.waitFor(tools.pump, function () { return !view.model.loading && view.model.indexOf(base + "zz-scan.pdf") >= 0 }, "the scan file listed")
        checkFlash(view, function () { view.endScan(Qt.createQmlObject("import QtQuick 2.6; QtObject {}", window), base + "zz-scan.pdf") },
                   [base + "zz-scan.pdf"], "scan saved")
        fixture(base + "a-rename.md")
        Check.waitFor(tools.pump, function () { return view.model.indexOf(base + "a-rename.md") >= 0 }, "the file to rename")
        checkFlash(view, function () {
            view.renamingDir = false
            view.model.rename(base + "a-rename.md", "zz-renamed.md")
        }, [base + "zz-renamed.md"], "rename")
        view.forgetRename(view.renamed)
    }

    Component.onCompleted: {
        App.setSetting("view_mode", JSON.stringify("list"))
        setUp()
        var page = pageStack.push(pageComponent, {}, PageStackAction.Immediate)
        var view = page.view
        view.flashed.connect(function (itemUri) { window.flashes.push(itemUri) })
        Check.waitFor(tools.pump, function () { return !view.model.loading && view.model.count === filler }, "the folder")
        checkView(view, "zx", "list")
        checkLanded(view)
        view.model.setViewPrefs(JSON.stringify({ "viewMode": "grid" }))
        Check.waitFor(tools.pump, function () { return view.gridMode }, "the grid")
        checkView(view, "zy", "grid")
        checkGridCaption(view, base + "zy", "zy")
        pageStack.pop(null, PageStackAction.Immediate)
        reachedEnd = true
    }

    Component {
        id: pageComponent

        Page {
            property alias view: folder

            DirectoryView {
                id: folder
                width: parent.width
                height: 1000
                uri: window.base
            }
        }
    }
}
