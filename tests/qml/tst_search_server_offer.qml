// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/dialogs"
import "check.js" as Check
import "find.js" as Find

ApplicationWindow {
    id: win
    property bool reachedEnd
    property var base

    ViewerTools { id: tools }

    function either(text, english, id) {
        return text === english || text === id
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
        var header = Find.all(dialog, function (x) { return x.defaultAcceptText !== undefined })
        if (!Check.that(header.length === 1, "the introduction has one dialog header"))
            return
        Check.that(either(header[0].acceptText, "Next", "lautta-add-next"), "accept leads on: " + header[0].acceptText)
        Check.that(either(header[0].cancelText, "Not now", "lautta-server-search-not-now"),
               "cancel puts it off: " + header[0].cancelText)
        var title = Find.named(dialog, "serverSearchTitle")
        Check.that(title.length === 1 && either(title[0].text, "Lautta can search your servers faster, too.",
                                            "lautta-server-search-title"), "the title says what it offers")
        var points = Find.named(dialog, "serverSearchPoint")
        Check.that(points.length === 4, "four points explain it: " + points.length)
        var glyphs = Find.all(dialog, function (x) {
            return x.source !== undefined && String(x.source).indexOf("image://lautta-icon/") === 0
        }).map(function (x) { return String(x.source).replace(/.*\/([a-z-]+)\.svg\?.*/, "$1") })
        Check.that(JSON.stringify(glyphs) === JSON.stringify(["search-servers", "gauge", "shield", "bricks", "leaf"]),
               "a glyph on top and one per point: " + glyphs)
        Check.that(App.setting("search_servers_asked") !== true, "showing it asks nothing yet")
        dialog.reject()
        Check.waitFor(tools.pump, settled(base), "the search page again")
        Check.that(App.setting("search_servers_asked") === true, "Not now counts as asked: it is not shown again")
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
        var rows = Find.named(dialog, "serverSearchServer")
        Check.that(rows.length === 2 && rows.every(function (r) { return r.checked && r.enabled }),
               "every server is picked at first")
        rows[1].clicked(null)
        Check.that(JSON.stringify(dialog.picked) === JSON.stringify(["nv-a"]) && !rows[1].checked,
               "a tap leaves a server out: " + JSON.stringify(dialog.picked))
        rows[1].clicked(null)
        Check.that(dialog.picked.length === 2 && rows[1].checked, "and a second tap takes it back")
        rows[0].clicked(null)
        dialog.servers = dialog.servers.slice()
        Check.that(JSON.stringify(dialog.picked) === JSON.stringify(["nv-b"]),
               "a fresh server list keeps what was picked: " + JSON.stringify(dialog.picked))
        var charger = Find.named(dialog, "serverSearchCharger")[0]
        var mobile = Find.named(dialog, "serverSearchMobile")[0]
        Check.that(!charger.checked && !mobile.checked, "updates start as Settings has them")
        charger.clicked(null)
        Check.that(charger.checked && App.setting("index_on_charger") !== true, "a switch here waits for Done")
        dialog.accept()
        Check.waitFor(tools.pump, settled(base), "Done to return to the search page")
        Check.that(App.setting("search_servers_asked") === true, "Done counts as asked")
        Check.that(App.setting("index_on_charger") === true && App.setting("index_on_mobile") === false,
               "Done stores the update switches")
        reset()
    }

    function checkNo() {
        App.setSetting("index_on_mobile", "true")
        var dialog = setup([{ "kind": "server", "location": "nv-a", "name": "A", "wanted": false }])
        var yes = Find.named(dialog, "serverSearchYes")[0]
        var no = Find.named(dialog, "serverSearchNo")[0]
        Check.that(yes.checked && !no.checked, "Yes is the choice at first")
        Check.that(Find.named(dialog, "serverSearchMobile")[0].checked, "a stored switch shows on")
        no.clicked(null)
        Check.that(!yes.checked && no.checked, "No replaces Yes")
        var dimmed = Find.named(dialog, "serverSearchServer").concat(Find.named(dialog, "serverSearchCharger"),
                                                                Find.named(dialog, "serverSearchMobile"))
        Check.that(dimmed.length === 3 && dimmed.every(function (x) { return !x.enabled }),
               "with No, servers and updates can't be changed")
        Find.named(dialog, "serverSearchCharger")[0].clicked(null)
        dialog.accept()
        Check.waitFor(tools.pump, settled(base), "Done to return to the search page")
        Check.that(App.setting("search_servers_asked") === true, "No is an answer too")
        Check.that(App.setting("index_on_charger") === false && App.setting("index_on_mobile") === true,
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
