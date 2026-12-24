// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "find.js" as Find

ApplicationWindow {
    id: win

    readonly property string folder: "lautta://user-documents/RemoveMe"
    property bool scenarioRunning: true
    property bool reachedEnd
    property int step: 0
    property int waited: 0
    property var home
    property var row

    FavouritesModel {
        id: favs
    }

    initialPage: Component {
        Loader {
            source: Qt.resolvedUrl("../../qml/pages/HomePage.qml")
            onLoaded: win.home = item
        }
    }

    function fail(what) {
        console.error("FAILED: " + what)
        scenarioRunning = false
    }

    function favouriteRow() {
        var views = Find.lists(win.contentItem)
        for (var i = 0; i < views.length; ++i)
            views[i].forceLayout()
        var rows = Find.all(win.contentItem, function(x) { return x.kind === "favourite" && x.openMenu !== undefined })
        return rows.length > 0 ? rows[0] : null
    }

    Timer {
        interval: 100
        repeat: true
        running: win.scenarioRunning
        onTriggered: {
            win.waited++
            if (win.waited > 150)
                return win.fail("step " + win.step + " timed out")
            switch (win.step) {
            case 0:
                favs.add(win.folder, "Remove me", "")
                win.step++
                win.waited = 0
                break
            case 1:
                win.row = favouriteRow()
                if (win.row) {
                    win.row.openMenu()
                    win.step++
                    win.waited = 0
                }
                break
            case 2:
                var items = Find.all(win.row._menuItem, function(x) {
                    return x.text === "lautta-home-remove-favourite" || x.text === "Remove from favourites"
                })
                if (items.length === 0)
                    break
                items[0].clicked(null)
                win.home.listModel = null
                win.step++
                win.waited = 0
                break
            case 3:
                favs.reload()
                win.step++
                break
            case 4:
                if (favs.loaded && favs.idOf(win.folder) === -1) {
                    win.reachedEnd = true
                    win.scenarioRunning = false
                } else if (win.waited % 10 === 0)
                    favs.reload()
                break
            }
        }
    }
}
