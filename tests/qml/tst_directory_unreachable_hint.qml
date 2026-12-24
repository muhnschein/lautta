// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"
import "check.js" as Check
import "find.js" as Find

ApplicationWindow {
    id: win
    property bool reachedEnd

    function viewAt(uri) {
        pageStack.push(pageComponent, { "uri": uri }, PageStackAction.Immediate)
        var views = Find.all(pageStack.currentPage, function (x) { return x.placeholderHint !== undefined })
        return Check.that(views.length === 1, "one folder view at " + uri + ": " + views.length) ? views[0] : null
    }

    function relisting(name) {
        return name ? qsTrId("lautta-dir-err-unreachable-hint").arg(name) : qsTrId("lautta-dir-err-unreachable-hint-unnamed")
    }

    function actions(view) {
        return view.placeholderButtons("error", "BridgeUnavailable").map(function (b) { return b.action }).join(" ")
    }

    Component.onCompleted: {
        var server = viewAt("lautta://nv-nas/docs/")
        if (server) {
            var name = server.model.locationName
            var hint = server.placeholderHint("error", "TimedOut")
            Check.that(hint === relisting(name), "server folder that timed out says it opens by itself: " + hint)
            hint = server.placeholderHint("error", "ConnectionLost")
            Check.that(hint === relisting(name), "server folder whose connection dropped says it opens by itself: " + hint)
            hint = server.placeholderHint("error", "LocationGone")
            var gone = name ? qsTrId("lautta-err-location-gone").arg(name) : qsTrId("lautta-err-location-gone-unnamed")
            Check.that(hint === gone, "removed server keeps its own line: " + hint)
            hint = server.placeholderHint("error", "BridgeUnavailable")
            Check.that(hint === qsTrId("lautta-err-bridge-gone"), "a stopped network service says so: " + hint)
            Check.that(actions(server) === "retry details", "and offers to try again: " + actions(server))
            Bridge.outdated = true
            hint = server.placeholderHint("error", "BridgeUnavailable")
            Check.that(hint === qsTrId("lautta-err-app-updated"), "an updated Lautta asks to be opened again: " + hint)
            Check.that(actions(server) === "details", "with no way to try again: " + actions(server))
            Bridge.outdated = false
        }
        var local = viewAt("lautta://user-documents/")
        if (local) {
            var plain = local.placeholderHint("error", "TimedOut")
            Check.that(plain === qsTrId("lautta-err-unreachable").arg(local.model.locationName),
                   "device folder promises nothing: " + plain)
        }
        reachedEnd = true
    }

    Component {
        id: pageComponent

        DirectoryPage { }
    }
}
