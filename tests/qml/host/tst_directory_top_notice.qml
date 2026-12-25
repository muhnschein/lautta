// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import "../../../qml/components/directory/TopNotice.js" as TopNotice

Item {
    id: root
    property bool reachedEnd

    function same(a, b, what) {
        if (a !== b)
            console.error("FAILED: " + what + ": " + a + " != " + b)
    }

    function pick(names) {
        var state = {}
        names.forEach(function (n) { state[n] = true })
        return TopNotice.pick(state)
    }

    function testOneNoticeAtATime() {
        same(pick([]), "", "nothing to say")
        same(pick(["offline", "failed", "large", "loading", "restricted", "suggestGrid"]), "offline", "offline first")
        same(pick(["failed", "large", "loading", "restricted", "suggestGrid"]), "error", "then a failed listing")
        same(pick(["large", "loading", "restricted", "suggestGrid"]), "large", "a large folder can be stopped while it loads")
        same(pick(["large", "restricted", "suggestGrid"]), "access", "read only stays")
        same(pick(["loading", "restricted"]), "access", "loading alone says nothing")
        same(pick(["large", "suggestGrid"]), "large", "a large folder")
        same(pick(["suggestGrid"]), "grid", "the hint comes last")
    }

    function testWhatTheNoticeAlreadySays() {
        ["NetworkUnreachable", "ConnectionLost", "TimedOut"].forEach(function (kind) {
            same(TopNotice.covers("offline", "", kind), true, "offline covers " + kind)
        })
        same(TopNotice.covers("offline", "", "AlreadyExists"), false, "a taken name is news while offline")
        same(TopNotice.covers("error", "TimedOut", "TimedOut"), true, "the same lost connection")
        same(TopNotice.covers("error", "TimedOut", "ConnectionLost"), false, "another failure")
        same(TopNotice.covers("error", "PermissionDenied", "PermissionDenied"), false, "a rename that is refused is news")
        same(TopNotice.covers("access", "PermissionDenied", "PermissionDenied"), false, "read only is no failure")
        same(TopNotice.covers("", "", ""), false, "no notice")
    }

    Component.onCompleted: {
        testOneNoticeAtATime()
        testWhatTheNoticeAlreadySays()
        reachedEnd = true
    }
}
