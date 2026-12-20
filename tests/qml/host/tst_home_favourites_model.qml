// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../wait.js" as Wait

Item {
    id: root
    property bool reachedEnd
    property string failedKind: ""

    readonly property string docs: "lautta://user-documents/"
    readonly property string music: "lautta://user-music/"

    SearchTestSupport { id: support }
    FavouritesModel { id: favs }

    Repeater {
        id: rows
        model: favs
        delegate: Item {
            readonly property int fid: itemId
            readonly property string furi: uri
            readonly property string flabel: label
            readonly property string fcolour: colour
            readonly property string fplace: place
            readonly property bool fdir: isDir
            readonly property string ficon: icon
            readonly property string fdefault: defaultIcon
        }
    }

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function until(cond) {
        return Wait.until(support.spin, cond, 30)
    }

    Component.onCompleted: {
        favs.failed.connect(function (kind) { root.failedKind = kind })
        check(!favs.loaded, "nothing loaded before the first reload")
        favs.reload()
        check(until(function () { return favs.loaded }), "the list loads")
        favs.add(docs, "Docs", "#e7a33c")
        check(until(function () { return favs.count === 1 }), "the first favourite is stored first: " + favs.count)
        favs.add(music, "Tunes", "")
        check(until(function () { return favs.count === 2 }), "two favourites: " + favs.count)
        check(rows.count === 2, "a row for each favourite: " + rows.count)
        var first = rows.itemAt(0)
        check(first.fid === favs.idOf(docs) && first.fid > 0, "the row's id: " + first.fid)
        check(first.furi === docs && first.flabel === "Docs" && first.fcolour === "#e7a33c",
              "the row's address, label and colour: " + first.furi + ", " + first.flabel + ", " + first.fcolour)
        check(first.fplace === "Documents" && first.fdir, "the row's place and kind: " + first.fplace + ", " + first.fdir)
        check(first.ficon === "" && first.fdefault === "image://theme/icon-m-favorite",
              "the row's icons: " + first.ficon + ", " + first.fdefault)
        check(rows.itemAt(1).furi === music && rows.itemAt(1).flabel === "Tunes", "the second row: " + rows.itemAt(1).furi)
        favs.add("junk", "Junk", "")
        check(until(function () { return root.failedKind !== "" }), "a bad address is reported")
        favs.removeUri(docs)
        favs.removeUri(music)
        check(until(function () { return favs.count === 0 && rows.count === 0 }), "favourites removed")
        reachedEnd = true
    }
}
