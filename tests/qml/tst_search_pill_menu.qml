// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import "../../qml/components/search"

ApplicationWindow {
    id: win

    property bool scenarioRunning: true
    property bool reachedEnd
    property int step: 0
    property int waited: 0
    property string current: "any"
    property var menu
    property var anchorItem

    function fail(what) {
        console.error("FAILED: " + what)
        scenarioRunning = false
    }

    function expect(ok, what) {
        if (!ok)
            console.error("FAILED: " + what)
    }

    function next() {
        step++
        waited = 0
    }

    function row(value) {
        var kids = menu._contentColumn ? menu._contentColumn.children : []
        for (var i = 0; i < kids.length; ++i) {
            if (kids[i].objectName === "pillChoice" && kids[i].value === value)
                return kids[i]
        }
        return null
    }

    function press(value) {
        var item = row(value)
        menu._highlightMenuItem(item.y + item.height / 2)
        return menu._highlightedItem === item
    }

    function lit(value) {
        var item = row(value)
        return String(item.color) === String(item.palette.highlightColor)
    }

    function dim(value) {
        var item = row(value)
        return String(item.color) === String(item.palette.primaryColor)
    }

    function colours() {
        return ["any", "today", "week"].map(function (v) { return v + "=" + row(v).color }).join(" ")
    }

    initialPage: Component {
        Page {
            Column {
                width: parent.width

                Item {
                    width: parent.width
                    height: Theme.itemSizeSmall
                    Component.onCompleted: win.anchorItem = this
                }

                PillMenu {
                    current: win.current
                    choices: [
                        { value: "any", label: "Any time" },
                        { value: "today", label: "Today" },
                        { value: "week", label: "This week" }
                    ]
                    onChosen: win.current = value
                    Component.onCompleted: win.menu = this
                }
            }
        }
    }

    Timer {
        interval: 100
        repeat: true
        running: win.scenarioRunning
        onTriggered: {
            win.waited++
            if (win.waited > 50)
                return win.fail("step " + win.step + " timed out: " + (win.menu && win.row("any") ? win.colours() : ""))
            switch (win.step) {
            case 0:
                if (!win.menu || !win.anchorItem)
                    break
                win.menu.open(win.anchorItem)
                win.next()
                break
            case 1:
                if (!win.menu._expanded || !win.lit("any") || !win.dim("today") || !win.dim("week"))
                    break
                if (!win.press("today"))
                    return win.fail("a finger on Today highlights it in the menu")
                win.next()
                break
            case 2:
                if (!win.lit("today") || !win.lit("any"))
                    break
                win.menu._activatedMenuItem(win.menu._highlightedItem)
                win.next()
                break
            case 3:
                if (win.menu._open || win.menu.parent !== null)
                    break
                win.expect(win.current === "today", "picking Today chooses it: " + win.current)
                win.menu.open(win.anchorItem)
                win.next()
                break
            case 4:
                if (!win.menu._expanded || !win.lit("today") || !win.dim("any") || !win.dim("week"))
                    break
                if (!win.press("week"))
                    return win.fail("a finger on This week highlights it in the menu")
                win.next()
                break
            case 5:
                if (!win.lit("week") || !win.lit("today"))
                    break
                win.menu._setHighlightedItem(null)
                win.next()
                break
            case 6:
                if (!win.dim("week") || !win.lit("today") || !win.dim("any"))
                    break
                win.current = "any"
                win.next()
                break
            case 7:
                if (!win.lit("any") || !win.dim("today") || !win.dim("week"))
                    break
                win.reachedEnd = true
                win.scenarioRunning = false
                break
            }
        }
    }
}
