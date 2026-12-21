// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../wait.js" as Wait

Item {
    id: root
    property bool reachedEnd
    property int recentShows: 0
    property int placeShows: 0

    readonly property string docs: "lautta://user-documents/"

    SearchTestSupport { id: support }
    RecentsModel { id: recents }
    LocationsModel { id: locs }
    FavouritesModel { id: favs }

    Repeater {
        id: rows
        model: locs
        delegate: Item {
            readonly property string rsection: section
            readonly property string rkind: kind
            readonly property string rname: name
        }
    }

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function until(cond) {
        return Wait.until(support.spin, cond, 30)
    }

    function staysQuietFor(ms) {
        support.spin(ms)
    }

    function names() {
        var out = []
        for (var i = 0; i < rows.count; ++i)
            out.push(rows.itemAt(i).rkind + ":" + rows.itemAt(i).rname)
        return out.join(",")
    }

    function inSection(name) {
        var n = 0
        for (var i = 0; i < rows.count; ++i) {
            if (rows.itemAt(i).rsection === name)
                ++n
        }
        return n
    }

    Component.onCompleted: {
        recents.countChanged.connect(function () { root.recentShows += 1 })
        locs.countChanged.connect(function () { root.placeShows += 1 })

        recents.reload()
        recents.reload()
        check(until(function () { return recents.loaded }), "recents load")
        staysQuietFor(500)
        check(recentShows === 1, "only the last of two reloads shows: " + recentShows)

        locs.refresh()
        check(until(function () { return placeShows > 0 && locs.count > 0 }), "places load")
        staysQuietFor(500)
        var device = inSection(rows.itemAt(0).rsection)
        check(device > 0 && locs.sectionCount(rows.itemAt(0).rsection) === device,
              "a section counts its rows: " + locs.sectionCount(rows.itemAt(0).rsection) + " of " + device)
        check(locs.sectionCount("no-such-section") === 0, "an unknown section has no rows")
        check(locs.nearbyCount === 0, "no nearby servers without a bridge: " + locs.nearbyCount)
        placeShows = 0
        locs.refresh()
        locs.refresh()
        check(until(function () { return placeShows > 0 }), "places load again")
        staysQuietFor(500)
        check(placeShows === 1, "only the last of two refreshes shows: " + placeShows)

        var before = names()
        favs.add(docs, "Docs", "")
        check(until(function () { return names().indexOf("favourite:Docs") >= 0 }), "the favourite shows: " + names())
        check(rows.count === locs.count, "a row for each place: " + rows.count + " of " + locs.count)
        favs.removeUri(docs)
        check(until(function () { return locs.count === rows.count && names() === before }),
              "the favourite goes and the rest stays: " + names() + " / " + before + ", " + rows.count + " of " + locs.count)
        reachedEnd = true
    }
}
