// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0

Item {
    id: root
    property bool reachedEnd
    property int cleared: 0
    property string failure: ""

    SearchTestSupport { id: support }

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function until(cond, ms) {
        for (var i = 0; i < ms / 10 && !cond(); ++i)
            support.spin(10)
        return cond()
    }

    Component.onCompleted: {
        check(App.setSetting("view_mode", JSON.stringify("grid")), "grid view set")
        check(App.setSetting("remorse_seconds", JSON.stringify(8)), "remorse set")
        App.appDataCleared.connect(function () { root.cleared += 1 })
        App.appDataFailed.connect(function (kind) { root.failure = kind })
        var shown = []
        App.settingsJsonChanged.connect(function () { shown.push(JSON.parse(App.settingsJson).view_mode) })
        App.clearAppData()
        check(App.clearingAppData, "busy while clearing")
        check(until(function () { return root.cleared > 0 || root.failure !== "" }, 30000), "app data cleared")
        check(root.failure === "", "no failure: " + root.failure)
        check(!App.clearingAppData, "not busy once cleared")
        check(App.setting("view_mode") === "list", "view back to the list: " + App.setting("view_mode"))
        check(App.setting("remorse_seconds") === 5, "remorse back to 5 s: " + App.setting("remorse_seconds"))
        check(JSON.stringify(shown) === JSON.stringify(["list"]), "the default settings are published: " + JSON.stringify(shown))
        reachedEnd = true
    }
}
