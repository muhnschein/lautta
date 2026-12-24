// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"

ApplicationWindow {
    id: win
    property bool reachedEnd

    function expect(ok, what) {
        if (!ok)
            console.error("FAILED: " + what)
        return ok
    }

    Component.onCompleted: {
        pageStack.push(pageComponent, { "uri": "lautta://nv-nas/docs/" }, PageStackAction.Immediate)
        var over = pageStack.currentPage
        if (expect(over.view, "folder view"))
            over.view.openItem("lautta://nv-nas/docs/sub/", true, "", 0)
        var shown = String(pageStack.currentPage.uri)
        expect(shown === "lautta://nv-nas/docs/sub/", "the subfolder opens over its folder: " + shown)
        reachedEnd = true
    }

    Component {
        id: pageComponent

        DirectoryPage { }
    }
}
