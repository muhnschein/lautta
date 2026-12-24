// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import "../../../qml/components/PlaceText.js" as PlaceText
import "../check.js" as Check

QtObject {
    property bool reachedEnd
    function line(format) {
        return function (name) { return format.arg(name) }
    }

    Component.onCompleted: {
        Check.same(PlaceText.around(line("Copied 4 items to %1"), "NAS"),
             { "before": "Copied 4 items to ", "rest": "NAS", "named": true }, "the name at the end")
        Check.same(PlaceText.around(line("%1: 4 items copied"), "NAS"),
             { "before": "", "rest": "NAS: 4 items copied", "named": true }, "the name first")
        Check.same(PlaceText.around(line("Copied to %1 at last"), "Office NAS"),
             { "before": "Copied to ", "rest": "Office NAS at last", "named": true }, "the name inside")
        Check.same(PlaceText.around(function () { return "Deleted 4 items" }, "NAS"),
             { "before": "", "rest": "Deleted 4 items", "named": false }, "a line without the name")
        Check.same(PlaceText.around(line("Copied to %1"), ""),
             { "before": "", "rest": "Copied to ", "named": false }, "no name to mark")
        Check.same(PlaceText.shown("NAS › /Photos", true), "NAS › /Photos", "a known server as it is")
        Check.same(PlaceText.shown("Documents › Uni", false), "Documents › Uni", "a place on this device as it is")
        Check.same(PlaceText.shown("/Photos", true), "lautta-place-server › /Photos", "an unknown server named Server")
        Check.same(PlaceText.shown("/", true), "lautta-place-server", "an unknown server's top folder")
        Check.same(PlaceText.shown("", true), "lautta-place-server", "a transferred item on an unknown server")
        Check.same(PlaceText.shown("", false), "", "no place on this device stays empty")
        reachedEnd = true
    }
}
