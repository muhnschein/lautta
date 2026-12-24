// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/pages"
import "check.js" as Check

ApplicationWindow {
    id: win
    property bool reachedEnd

    Component.onCompleted: {
        pageStack.push(pageComponent, { "uri": "lautta://nv-nas/docs/" }, PageStackAction.Immediate)
        var over = pageStack.currentPage
        if (Check.that(over.view, "folder view"))
            over.view.openItem("lautta://nv-nas/docs/sub/", true, "", 0)
        var shown = String(pageStack.currentPage.uri)
        Check.that(shown === "lautta://nv-nas/docs/sub/", "the subfolder opens over its folder: " + shown)
        reachedEnd = true
    }

    Component {
        id: pageComponent

        DirectoryPage { }
    }
}
