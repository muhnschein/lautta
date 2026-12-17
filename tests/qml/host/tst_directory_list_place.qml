// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../../../qml/components/directory"
import "../wait.js" as Wait

Item {
    id: root

    property bool reachedEnd

    width: 480
    height: 400

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function fill(prefix, n, at) {
        for (var i = 0; i < n; ++i)
            rows.insert(at + i, { "name": prefix + ("000" + i).slice(-3) })
    }

    function topRow() {
        list.forceLayout()
        return list.indexAt(10, list.contentY + 1)
    }

    function topName() {
        return rows.get(topRow()).name
    }

    function drag(fromY, toY) {
        tools.mouse(list, "press", 100, fromY)
        for (var k = 1; k <= 8; ++k)
            tools.mouse(list, "move", 100, fromY + (toY - fromY) * k / 8)
        tools.mouse(list, "release", 100, toY)
        Wait.until(tools.pump, function () { return !list.moving })
    }

    function publish() {
        fake.count = fake.count + 1
    }

    ViewerTools { id: tools }

    ListModel { id: rows }

    QtObject {
        id: fake

        property bool loading: true
        property int count
        signal modelAboutToBeReset

        function uriAt(i) {
            return rows.get(i).name
        }

        function indexOf(uri) {
            for (var i = 0; i < rows.count; ++i) {
                if (rows.get(i).name === uri)
                    return i
            }
            return -1
        }
    }

    ListView {
        id: list

        anchors.fill: parent
        model: rows
        flickDeceleration: 100000
        delegate: Item {
            width: list.width
            height: 40
        }
    }

    ListPlace {
        id: place

        listView: list
        listModel: fake
    }

    Component.onCompleted: {
        fill("m", 100, 0)
        list.positionViewAtIndex(30, ListView.Beginning)
        publish()
        check(topRow() === 0, "an untouched list shows its first row while it loads, not row " + topRow())

        place.active = false
        list.positionViewAtIndex(30, ListView.Beginning)
        publish()
        check(topRow() === 30, "a grid is left alone")
        place.active = true

        fake.modelAboutToBeReset()
        fill("k", 5, 0)
        list.positionViewAtIndex(30, ListView.Beginning)
        publish()
        check(topName() === "k000", "an untouched list shows the new first row after a reset, not " + topName())

        fake.loading = false
        list.positionViewAtIndex(30, ListView.Beginning)
        publish()
        check(topRow() === 30, "the end of the first load leaves the list where the folder put it")
        check(!place.keepTop, "the first load has ended")
        fake.loading = true
        list.positionViewAtIndex(30, ListView.Beginning)
        publish()
        check(topRow() === 30, "a later refresh leaves the list where it is, not at row " + topRow())

        place.restart()
        check(place.keepTop, "a new folder keeps its first row in view again")
        list.positionViewAtBeginning()
        drag(380, 20)
        check(!place.keepTop, "a list the user moved away from the top is not pinned")
        var before = topName()
        var shift = list.contentY - list.itemAt(10, list.contentY + 1).y
        check(before !== "m000", "the drag moved the list")
        check(shift > 0, "the drag stopped inside a row")
        fake.modelAboutToBeReset()
        fill("a", 40, 0)
        list.positionViewAtBeginning()
        publish()
        check(topName() === before, "after a reset the user still sees " + before + ", not " + topName())
        check(Math.abs(list.contentY - list.itemAt(10, list.contentY + 1).y - shift) < 0.5, "and at the same height")

        drag(380, 20)
        var gone = topRow()
        fake.modelAboutToBeReset()
        rows.remove(gone)
        list.positionViewAtBeginning()
        var start = list.contentY
        publish()
        check(list.contentY === start, "a row gone after a reset leaves the list at the top")

        fake.loading = false
        fake.modelAboutToBeReset()
        fill("b", 10, 0)
        list.positionViewAtBeginning()
        publish()
        check(topName() === "b000", "a reset outside loading starts at the top, as before")

        place.restart()
        fake.loading = true
        list.positionViewAtBeginning()
        drag(380, 20)
        drag(20, 380)
        check(place.keepTop, "a list the user brought back to the top stays pinned")

        reachedEnd = true
    }
}
