// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/components/ErrorText.js" as ErrorText
import "../../qml/components/viewers/ViewerImage.js" as ViewerImage
import "../../qml/components/viewers/gallery"
import "wait.js" as Wait

ApplicationWindow {
    id: window

    property bool reachedEnd
    readonly property string uri: "lautta://nv-away/a.jpg"

    ViewerTools { id: tools }

    Component {
        id: galleryMaker
        GalleryImage { width: 540; height: 960 }
    }

    Component {
        id: pageComponent
        Page {}
    }

    function expect(ok, what) {
        if (!ok)
            console.error("FAILED: " + what)
        return ok
    }

    function busySigns(item) {
        var running = item.running === true ? 1 : 0
        var kids = item.children || []
        for (var i = 0; i < kids.length; ++i)
            running += busySigns(kids[i])
        return running
    }

    function child(item, name) {
        for (var i = 0; i < item.children.length; ++i) {
            if (item.children[i].objectName === name)
                return item.children[i]
        }
        return null
    }

    Component.onCompleted: {
        pageStack.push(pageComponent, {}, PageStackAction.Immediate)
        var shown = galleryMaker.createObject(pageStack.currentPage,
                                              { "uri": uri, "source": ViewerImage.source(uri) })
        var label = child(shown, "waitLabel")
        Wait.until(tools.pump, function () { return shown.waitsForServer })
        expect(shown.waitsForServer && label.visible, "a photo of a server that is away waits for it")
        expect(label.text !== ""
               && label.text === ErrorText.message("LocationGone", { "location": App.locationName(uri), "open": true }),
               "and says why: " + label.text)
        expect(!shown.error, "it did not fail")
        expect(busySigns(shown) === 0, "no busy sign while nothing loads")
        shown.uri = "lautta://user-pictures/a.jpg"
        expect(!label.visible, "only the photo that waits says so")
        shown.destroy()
        reachedEnd = true
    }
}
