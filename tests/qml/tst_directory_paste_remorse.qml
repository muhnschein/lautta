// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"
import "check.js" as Check
import "find.js" as Find

ApplicationWindow {
    id: window
    property bool reachedEnd

    readonly property string base: "lautta://user-documents/PasteRemorse/"
    readonly property string from: base + "from/"
    readonly property string to: base + "to/"
    property var remorseBefore

    ViewerTools { id: tools }

    DirectoryModel { id: documents; uri: "lautta://user-documents/" }
    DirectoryModel { id: top }
    DirectoryModel { id: source }
    DirectoryModel { id: target }

    Component {
        id: pageComponent

        DirectoryPage {
            uri: window.to
        }
    }

    function names(model) {
        var out = []
        for (var i = 0; i < model.count; ++i)
            out.push(App.nameOf(model.uriAt(i)))
        return JSON.stringify(out)
    }

    function listed(model, name, present) {
        var looks = 0
        model.refresh()
        return Check.waitFor(tools.pump, function () {
            if (++looks % 40 === 0)
                model.refresh()
            return !model.loading && (model.nameKind(name) === "file") === present
        }, function () {
            return name + (present ? " listed in " : " gone from ") + model.uri + ", it lists " + names(model)
        })
    }

    function isOneOf(text, ids) {
        return ids.indexOf(text) >= 0
    }

    function popup() {
        var found = Find.all(window.contentItem, function (x) {
            return x.active !== undefined && x._countdown !== undefined && x.execute !== undefined
        })
        return found.length === 1 ? found[0] : null
    }

    function expectRemorse(ids, what) {
        var remorse = popup()
        if (!Check.that(remorse && remorse.active, what + ": the remorse shows"))
            return null
        Check.that(isOneOf(remorse.text, ids), what + ": the remorse says " + JSON.stringify(ids) + ", not " + remorse.text)
        return remorse
    }

    function pulleyPaste() {
        var menus = Find.all(window.contentItem, function (x) {
            return x._isPullDownMenu === true && x.flickable && x.flickable.visible
        })
        if (!Check.that(menus.length === 1, "one folder pulley: " + menus.length))
            return
        menus[0].active = true
        var entries = Find.all(menus[0]._contentColumn, function (x) {
            return x.hasOwnProperty("__silica_menuitem") && x.visible
                   && (x.text.indexOf("lautta-dir-menu-paste") === 0 || x.text.indexOf("Paste") === 0)
        })
        if (Check.that(entries.length === 1, "the pulley has one Paste entry: " + entries.length))
            entries[0].clicked()
        menus[0].active = false
    }

    function panelPaste() {
        var panels = Find.all(window.contentItem, function (x) { return x.fromText !== undefined && x.open !== undefined })
        if (!Check.that(panels.length === 1, "one paste bar: " + panels.length))
            return
        Check.waitFor(tools.pump, function () { return panels[0].open && panels[0].visibleSize > 0 }, "the paste bar open")
        var buttons = Find.all(panels[0], function (x) {
            return x.accent !== undefined && x.description !== undefined
                   && (x.description === "lautta-dir-clip-paste" || x.description === "Paste here")
        })
        if (Check.that(buttons.length === 1, "one Paste here on the paste bar: " + buttons.length))
            buttons[0].clicked(null)
    }

    function cut(names) {
        Check.that(App.cut(JSON.stringify(names.map(function (n) { return window.from + n }))), "cut " + names)
    }

    function setUp() {
        documents.createFolder("PasteRemorse")
        Check.waitFor(tools.pump, function () { return documents.nameKind("PasteRemorse") === "folder" }, "the folder")
        top.uri = base
        top.createFolder("from")
        Check.waitFor(tools.pump, function () { return top.nameKind("from") === "folder" }, "the source folder")
        top.createFolder("to")
        Check.waitFor(tools.pump, function () { return top.nameKind("to") === "folder" }, "the target folder")
        var names = ["a.md", "b.md", "c.md", "d.md", "e.md"]
        for (var i = 0; i < names.length; ++i)
            Check.that(tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), from + names[i]), "fixture " + names[i])
        source.uri = from
        target.uri = to
        Check.waitFor(tools.pump, function () { return !source.loading && source.count === 5 && !target.loading }, "the folders")
        pageStack.push(pageComponent, {}, PageStackAction.Immediate)
        Check.waitFor(tools.pump, function () {
            var views = Find.all(window.contentItem, function (x) { return x.paste !== undefined && x.runAction !== undefined })
            return views.length === 1 && !views[0].model.loading && views[0].model.writable
        }, "the target folder open")
    }

    function checkCancel() {
        App.setSetting("remorse_seconds", JSON.stringify(60))
        cut(["a.md"])
        pulleyPaste()
        var remorse = expectRemorse(["lautta-dir-moving", "Moving “a.md”"], "pulley")
        if (remorse)
            remorse.cancel()
        Check.that(App.clipboardCut && App.clipboardCount === 1, "a cancelled move leaves the item cut: "
               + App.clipboardCount)
    }

    function checkRunsOut() {
        App.setSetting("remorse_seconds", JSON.stringify(1))
        cut(["b.md", "c.md"])
        panelPaste()
        expectRemorse(["lautta-dir-moving-many", "Moving 2 items"], "paste bar")
        listed(target, "c.md", true)
        listed(target, "b.md", true)
        listed(source, "c.md", false)
        listed(source, "b.md", false)
        Check.that(source.nameKind("a.md") === "file", "the cancelled move left a.md in place")
        Check.that(target.nameKind("a.md") === "", "and did not put it in the target")
        Check.that(App.clipboardCount === 0, "a move that ran takes its items off the clipboard: " + App.clipboardCount)
    }

    function checkCopy() {
        Check.that(App.copy(JSON.stringify([from + "a.md"])), "copy a.md")
        pulleyPaste()
        var remorse = popup()
        Check.that(!remorse || !remorse.active, "a copy has no remorse")
        listed(target, "a.md", true)
        Check.that(source.nameKind("a.md") === "file", "a copy leaves the original")
        Check.that(App.clipboardCount === 1 && !App.clipboardCut, "and stays on the clipboard")
        App.clearClipboard()
    }

    function checkPending() {
        App.setSetting("remorse_seconds", JSON.stringify(60))
        cut(["d.md"])
        pulleyPaste()
        expectRemorse(["lautta-dir-moving", "Moving “d.md”"], "first")
        cut(["e.md"])
        pulleyPaste()
        listed(target, "d.md", true)
        var remorse = expectRemorse(["lautta-dir-moving", "Moving “e.md”"], "second")
        if (remorse)
            remorse.cancel()
        listed(source, "d.md", false)
        Check.that(source.nameKind("e.md") === "file", "the move that waited was cancelled")
        Check.that(target.nameKind("e.md") === "", "and did not happen")
        Check.that(App.clipboardCut && App.clipboardCount === 1, "its item is still cut")
        App.clearClipboard()
    }

    Component.onCompleted: {
        remorseBefore = App.setting("remorse_seconds")
        setUp()
        checkCancel()
        checkRunsOut()
        checkCopy()
        checkPending()
        App.setSetting("remorse_seconds", JSON.stringify(remorseBefore))
        reachedEnd = true
    }
}
