// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/components/viewers"

ApplicationWindow {
    id: window
    property bool reachedEnd
    property var failures: []
    readonly property string first: "lautta://nv-nas/photos/one.jpg"
    readonly property string second: "lautta://nv-nas/photos/two.jpg"

    ViewerTools { id: tools }

    function waitFor(done, what) {
        for (var i = 0; i < 200 && !done(); ++i)
            tools.pump(50)
        if (!done())
            console.error("FAILED: timed out waiting for " + what)
        return done()
    }

    ExternalActions {
        id: external
        uri: window.first
        onFailed: window.failures = window.failures.concat([kind])
    }

    Component.onCompleted: {
        external.share()
        if (!external.busy) {
            console.error("FAILED: Share on a server photo starts getting it")
            return
        }
        var firstAsk = external.asked
        external.uri = window.second
        if (external.busy) {
            console.error("FAILED: a swipe drops the photo being got")
            return
        }
        external.share()
        if (!external.busy || external.asked === firstAsk) {
            console.error("FAILED: Share on the next photo starts its own get")
            return
        }
        if (!waitFor(function () { return !external.busy }, "the next photo's get to end"))
            return
        if (window.failures.length !== 1) {
            console.error("FAILED: only the next photo's get reports: " + JSON.stringify(window.failures))
            return
        }
        external.openWith()
        if (!external.busy) {
            console.error("FAILED: Open with works again after a get ended")
            return
        }
        reachedEnd = true
    }
}
