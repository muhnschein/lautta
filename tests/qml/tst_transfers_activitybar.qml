// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/components"
import "../../qml/components/transfers"
import "../../qml/pages"
import "wait.js" as Wait

ApplicationWindow {
    id: test
    property bool reachedEnd
    property var bar
    property int ended

    ViewerTools { id: tools }

    OperationsHandlers {
        id: handlers

        shareEnabled: false
    }

    initialPage: barPage

    Component {
        id: barPage

        Page {
            readonly property real coveredHeight: activityBar.space

            ActivityBar {
                id: activityBar

                Component.onCompleted: test.bar = activityBar
            }
        }
    }

    Component {
        id: laterBar

        ActivityBar { }
    }

    Component {
        id: activityPage

        TransfersPage { }
    }

    Connections {
        target: Transfers
        onFinished: ++test.ended
    }

    function expect(ok, what) {
        if (!ok)
            console.error("FAILED: " + what)
        return ok
    }

    function same(a, b, what) {
        return expect(String(a) === String(b), what + ": " + a + " != " + b)
    }

    function waitFor(done, what) {
        Wait.until(tools.pump, done)
        return expect(done(), "timed out waiting for " + what)
    }

    function named(item, name) {
        if (item.objectName === name)
            return item
        for (var i = 0; i < item.children.length; ++i) {
            var found = named(item.children[i], name)
            if (found)
                return found
        }
        return null
    }

    function spread(c) {
        return Math.max(c.r, c.g, c.b) - Math.min(c.r, c.g, c.b)
    }

    function checkColours() {
        var normal = Theme.highlightBackgroundColor
        var glows = {}
        var looks = ["running", "waiting", "paused", "question", "failed"]
        looks.forEach(function (look) {
            bar.look = look
            glows[look] = String(bar.glow)
        })
        same(glows.running, String(normal), "running glows in the ambience's colour")
        same(glows.waiting, glows.paused, "waiting and paused look the same")
        same(glows.failed, String(Theme.errorColor), "failed glows in the error colour")
        expect(spread(bar.dull) > 0 && spread(bar.dull) < 0.2 * spread(normal),
               "waiting is less saturated: " + bar.dull + " beside " + normal)
        bar.look = "question"
        var c = bar.glow
        expect(c.r > 0.8 && c.g > 0.6 && c.g < c.r && c.b < 0.3, "a question glows yellow: " + c)
        bar.look = "running"
    }

    function askAboutACopy() {
        var file = "activity-bar.md"
        expect(tools.installFixture(Qt.resolvedUrl("host/fixtures/doc.md"), "lautta://user-documents/" + file)
               && tools.installFixture(Qt.resolvedUrl("host/fixtures/line.md"), "lautta://user-downloads/" + file), "fixtures")
        Transfers.queueCopy(JSON.stringify(["lautta://user-documents/" + file]), "lautta://user-downloads/")
        waitFor(function () { return bar.mode === "question" }, "the question")
    }

    function tap(item) {
        tools.mouse(item, "press", item.width / 2, item.height / 2)
        tools.mouse(item, "release", item.width / 2, item.height / 2)
    }

    function swipe(item, length) {
        var middle = item.width / 2
        var y = item.height / 2
        tools.mouse(item, "press", middle, y)
        for (var i = 1; i <= 20; ++i)
            tools.mouse(item, "move", middle + length * i / 20, y)
        tools.mouse(item, "release", middle + length, y)
    }

    function aside() {
        return named(bar, "barBackground").mapToItem(bar, 0, 0).x
    }

    function checkASwipeHidesIt() {
        var first = bar
        pageStack.push(barPage, {}, PageStackAction.Immediate)
        var ways = [1, -1]
        ways.forEach(function (way) {
            askAboutACopy()
            var copy = Transfers.barTransferId
            waitFor(function () { return bar.opacity === 1 }, "the bar to fade in")
            swipe(bar, way * bar.width * 0.2)
            same(Transfers.barMode, "question", "a short swipe keeps the bar")
            same(aside(), 0, "back in its place")
            swipe(bar, way * bar.width * 0.45)
            same(Transfers.barMode, "hidden", "a swipe hides the bar, way " + way)
            expect(way * aside() > bar.width / 3, "it fades where the finger left it: " + aside())
            same(pageStack.depth, 2, "and neither opens nor leaves a page")
            Transfers.cancel(copy)
            waitFor(function () { return Transfers.pendingCount === 0 && !bar.visible }, "the copy to go")
            same(aside(), 0, "the next one starts in its place")
        })
        pageStack.pop(null, PageStackAction.Immediate)
        bar = first
    }

    function noticeOf(item) {
        for (var i = 0; i < item.resources.length; ++i) {
            if (item.resources[i].show !== undefined && item.resources[i].text !== undefined)
                return item.resources[i]
        }
        return null
    }

    function checkAQuestion() {
        var fill = named(bar, "activityBarFill")
        var words = named(bar, "activityBarText")
        same(bar.space, 0, "no bar, no room")
        askAboutACopy()
        same(bar.space, Theme.itemSizeSmall, "one slim line")
        same(bar.height, Theme.itemSizeSmall, "its height")
        same(bar.look, "question", "it asks")
        same(words.text, bar.words, "the words are on it")
        expect(bar.words.length > 0, "and there are some")
        waitFor(function () { return bar.opacity === 1 }, "the bar to fade in")
        waitFor(function () { return Math.abs(fill.width - bar.width) < 1 }, "a question to fill the bar")
        expect(Math.abs(words.x + words.width / 2 - bar.width / 2) < 1, "the words are in the middle")
        var later = laterBar.createObject(bar.parent)
        same([later.opacity, later.words], [1, bar.words], "a page opened later has the bar from the start")
        later.mode = "done"
        same([later.shown, later.opacity], [false, 1], "a bar that ended is still in sight")
        tap(later)
        same(pageStack.currentPage.objectName, "transfersPage", "and a tap on it opens Activity, not what lies under it")
        waitFor(function () { return !pageStack.busy }, "Activity to slide in")
        pageStack.pop(null, PageStackAction.Immediate)
        waitFor(function () { return pageStack.depth === 1 && !pageStack.busy }, "Activity to go")
        later.destroy()
        Operations.failed("NotFound", "", "lautta://user-documents/gone.txt")
        same(noticeOf(handlers).verticalOffset, -Theme.itemSizeSmall, "a notice stays above the bar")
        var text = bar.words
        Transfers.cancel(Transfers.barTransferId)
        waitFor(function () { return bar.mode === "hidden" }, "the bar to go")
        same(bar.space, 0, "its room is free at once")
        same(bar.words, text, "its words stay while it fades")
        waitFor(function () { return !bar.visible }, "the bar to fade out")
        Operations.failed("NotFound", "", "lautta://user-documents/gone.txt")
        same(noticeOf(handlers).verticalOffset, 0, "a notice without a bar sits at the bottom")
    }

    function checkTheFillFollowsProgress() {
        var fill = named(bar, "activityBarFill")
        bar.fraction = 0.25
        waitFor(function () { return Math.abs(fill.width - bar.width / 4) < 1 }, "a quarter of the bar")
        same(fill.height, bar.height, "the fill is as high as the bar")
    }

    function checkADoneBarLeavesFull() {
        askAboutACopy()
        waitFor(function () { return bar.opacity === 1 }, "the bar to fade in")
        var question = bar.words
        bar.fraction = 0.25
        Transfers.answer(Transfers.barTransferId, 0, "Replace", false)
        waitFor(function () { return Transfers.barMode === "done" }, "the copy to end")
        same(bar.space, 0, "a done bar takes no room")
        same(bar.fraction, 1, "the glow reaches the end")
        var missed = laterBar.createObject(bar.parent, { "look": "question", "words": question })
        same([missed.mode, missed.look], ["done", "running"], "a bar that last asked ends in the normal colour")
        expect(missed.words.length > 0 && missed.words !== question, "and no longer asks: " + missed.words)
        missed.destroy()
        waitFor(function () { return !bar.visible }, "the bar to fade out")
    }

    function fail(times) {
        for (var i = 0; i < times; ++i) {
            var before = ended
            Operations.compress(JSON.stringify(["lautta://user-documents/gone.txt"]), "lautta://user-documents/",
                                "packed" + ended, "zip", "")
            waitFor(function () { return ended === before + 1 }, "the compress to fail")
        }
    }

    function checkFailuresLeaveOnceSeen() {
        fail(2)
        same([Transfers.barMode, Transfers.barCount], ["failed", 2], "both failures count")
        same(bar.look, "failed", "the bar turns red")
        pageStack.push(activityPage, {}, PageStackAction.Immediate)
        waitFor(function () { return Transfers.barMode === "hidden" }, "Activity to count as seen")
        fail(1)
        same(Transfers.barMode, "failed", "a failure while Activity is open")
        pageStack.pop(null, PageStackAction.Immediate)
        waitFor(function () { return Transfers.barMode === "hidden" }, "a failure seen in Activity to stay there")
    }

    Component.onCompleted: {
        checkColours()
        checkTheFillFollowsProgress()
        checkASwipeHidesIt()
        checkAQuestion()
        checkADoneBarLeavesFull()
        checkFailuresLeaveOnceSeen()
        reachedEnd = true
    }
}
