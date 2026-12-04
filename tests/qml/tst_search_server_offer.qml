// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/dialogs"

ApplicationWindow {
    id: win
    property bool reachedEnd
    property var base

    ViewerTools { id: tools }

    function expect(ok, what) {
        if (!ok)
            console.error("FAILED: " + what)
        return ok
    }

    function findAll(item, pred, out, seen) {
        seen = seen || []
        if (!item || seen.indexOf(item) >= 0)
            return out
        seen.push(item)
        if (pred(item))
            out.push(item)
        var kids = item.children || []
        for (var i = 0; i < kids.length; ++i)
            findAll(kids[i], pred, out, seen)
        if (item.contentItem)
            findAll(item.contentItem, pred, out, seen)
        return out
    }

    function named(item, name) {
        return findAll(item, function (x) { return x.objectName === name }, [])
    }

    function either(text, english, id) {
        return text === english || text === id
    }

    function waitFor(done, what) {
        for (var i = 0; i < 200 && !done(); ++i)
            tools.pump(50)
        return expect(done(), "timed out waiting for " + what)
    }

    function settled(page) {
        return function () { return !pageStack.busy && pageStack.currentPage === page }
    }

    function reset() {
        App.setSetting("search_servers_asked", "false")
        App.setSetting("index_on_charger", "false")
        App.setSetting("index_on_mobile", "false")
    }

    function checkIntro() {
        var dialog = pageStack.push(introComponent, { "returnTo": base }, PageStackAction.Immediate)
        var header = findAll(dialog, function (x) { return x.defaultAcceptText !== undefined }, [])
        if (!expect(header.length === 1, "the introduction has one dialog header"))
            return
        expect(either(header[0].acceptText, "Next", "lautta-add-next"), "accept leads on: " + header[0].acceptText)
        expect(either(header[0].cancelText, "Not now", "lautta-server-search-not-now"),
               "cancel puts it off: " + header[0].cancelText)
        var title = named(dialog, "serverSearchTitle")
        expect(title.length === 1 && either(title[0].text, "Lautta can search your servers faster, too.",
                                            "lautta-server-search-title"), "the title says what it offers")
        var points = named(dialog, "serverSearchPoint")
        expect(points.length === 4, "four points explain it: " + points.length)
        var glyphs = findAll(dialog, function (x) {
            return x.source !== undefined && String(x.source).indexOf("image://lautta-icon/") === 0
        }, []).map(function (x) { return String(x.source).replace(/.*\/([a-z-]+)\.svg\?.*/, "$1") })
        expect(JSON.stringify(glyphs) === JSON.stringify(["search-servers", "gauge", "shield", "bricks", "leaf"]),
               "a glyph on top and one per point: " + glyphs)
        expect(App.setting("search_servers_asked") !== true, "showing it asks nothing yet")
        dialog.reject()
        waitFor(settled(base), "the search page again")
        expect(App.setting("search_servers_asked") === true, "Not now counts as asked: it is not shown again")
        reset()
    }

    function setup(servers) {
        var dialog = pageStack.push(setupComponent, { "returnTo": base }, PageStackAction.Immediate)
        dialog.servers = servers
        return dialog
    }

    function checkYes() {
        var dialog = setup([{ "kind": "server", "location": "nv-a", "name": "A", "wanted": false },
                            { "kind": "server", "location": "nv-b", "name": "B", "wanted": false }])
        var rows = named(dialog, "serverSearchServer")
        expect(rows.length === 2 && rows.every(function (r) { return r.checked && r.enabled }),
               "every server is picked at first")
        rows[1].clicked(null)
        expect(JSON.stringify(dialog.picked) === JSON.stringify(["nv-a"]) && !rows[1].checked,
               "a tap leaves a server out: " + JSON.stringify(dialog.picked))
        rows[1].clicked(null)
        expect(dialog.picked.length === 2 && rows[1].checked, "and a second tap takes it back")
        rows[0].clicked(null)
        dialog.servers = dialog.servers.slice()
        expect(JSON.stringify(dialog.picked) === JSON.stringify(["nv-b"]),
               "a fresh server list keeps what was picked: " + JSON.stringify(dialog.picked))
        var charger = named(dialog, "serverSearchCharger")[0]
        var mobile = named(dialog, "serverSearchMobile")[0]
        expect(!charger.checked && !mobile.checked, "updates start as Settings has them")
        charger.clicked(null)
        expect(charger.checked && App.setting("index_on_charger") !== true, "a switch here waits for Done")
        dialog.accept()
        waitFor(settled(base), "Done to return to the search page")
        expect(App.setting("search_servers_asked") === true, "Done counts as asked")
        expect(App.setting("index_on_charger") === true && App.setting("index_on_mobile") === false,
               "Done stores the update switches")
        reset()
    }

    function checkNo() {
        App.setSetting("index_on_mobile", "true")
        var dialog = setup([{ "kind": "server", "location": "nv-a", "name": "A", "wanted": false }])
        var yes = named(dialog, "serverSearchYes")[0]
        var no = named(dialog, "serverSearchNo")[0]
        expect(yes.checked && !no.checked, "Yes is the choice at first")
        expect(named(dialog, "serverSearchMobile")[0].checked, "a stored switch shows on")
        no.clicked(null)
        expect(!yes.checked && no.checked, "No replaces Yes")
        var dimmed = named(dialog, "serverSearchServer").concat(named(dialog, "serverSearchCharger"),
                                                                named(dialog, "serverSearchMobile"))
        expect(dimmed.length === 3 && dimmed.every(function (x) { return !x.enabled }),
               "with No, servers and updates can't be changed")
        named(dialog, "serverSearchCharger")[0].clicked(null)
        dialog.accept()
        waitFor(settled(base), "Done to return to the search page")
        expect(App.setting("search_servers_asked") === true, "No is an answer too")
        expect(App.setting("index_on_charger") === false && App.setting("index_on_mobile") === true,
               "No changes no update setting")
        reset()
    }

    Component.onCompleted: {
        reset()
        base = pageStack.push(baseComponent, {}, PageStackAction.Immediate)
        checkIntro()
        checkYes()
        checkNo()
        reachedEnd = true
    }

    Component {
        id: baseComponent
        Page { }
    }

    Component {
        id: introComponent
        ServerSearchIntroDialog { }
    }

    Component {
        id: setupComponent
        ServerSearchSetupDialog { }
    }
}
