// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import QtMultimedia 5.6 as MM
import Sailfish.Silica 1.0
import Lautta 1.0
import "../../qml/components/viewers"
import "wait.js" as Wait

ApplicationWindow {
    id: window

    readonly property string clip: "lautta://user-pictures/clip.avi"
    readonly property string nextClip: "lautta://user-pictures/next.avi"
    property string current: clip
    property bool reachedEnd

    ViewerTools { id: tools }

    function waitFor(done, what) {
        var ok = Wait.until(tools.pump, done)
        if (!ok)
            console.error("FAILED: timed out waiting for " + what)
        return ok
    }

    function plays() {
        film.active = true
        var playback = film.item.playback
        return waitFor(function () { return playback.playing && playback.position > 0 && playback.duration > 0 },
                       "the film to play: '" + playback.errorKind + "'")
    }

    function closeAfter(step) {
        var source = film.item.playback.videoSource
        step(source)
        source.stop()
        film.active = false
    }

    function pausedAfterStoppingWhileItOpened() {
        var loadingMedia = 2
        var mediaInvalid = 8
        film.active = true
        var source = film.item.playback.videoSource
        if (!waitFor(function () { return !source.loading }, "the film to open"))
            return false
        var player = source.mediaObject
        var opening = player.mediaStatus === loadingMedia
        source.stop()
        var stopped = opening
                && waitFor(function () { return player.mediaStatus !== loadingMedia }, "the player to give up the film")
                && player.mediaStatus === mediaInvalid
        if (stopped)
            source.pause()
        film.active = false
        return stopped
    }

    function nextFilmPlaysThoughTheFirstWasStillOpening() {
        film.active = true
        var playback = film.item.playback
        if (!waitFor(function () { return !playback.loading }, "the film to open"))
            return
        current = nextClip
        if (!Wait.untilOnASlowMachine(tools.pump, function () { return playback.playing && playback.position > 0 }))
            console.error("FAILED: the next film does not play: '" + playback.errorKind + "'")
        film.active = false
        current = clip
    }

    Component.onCompleted: {
        if (!tools.installFixture(Qt.resolvedUrl("host/fixtures/clip.avi"), clip))
            console.error("FAILED: fixture clip.avi")
        if (!tools.installFixture(Qt.resolvedUrl("host/fixtures/clip.avi"), nextClip))
            console.error("FAILED: fixture next.avi")
        if (plays())
            closeAfter(function (film) { film.seek(4000) })
        for (var seeks = 0; seeks < 3; ++seeks) {
            if (plays())
                closeAfter(function (film) {
                    film.pause()
                    film.seek(4000)
                })
        }
        film.active = true
        if (waitFor(function () { return !film.item.playback.loading }, "the film to open"))
            closeAfter(function () { })
        var paused = 0
        waitFor(function () {
            paused += pausedAfterStoppingWhileItOpened()
            return paused === 8
        }, "eight films stopped while they opened")
        nextFilmPlaysThoughTheFirstWasStillOpening()
        if (plays())
            closeAfter(function () { })
        reachedEnd = true
    }

    Loader {
        id: film

        anchors.fill: parent
        active: false
        sourceComponent: Item {
            property alias playback: playback

            MM.VideoOutput {
                id: output
                anchors.fill: parent
                source: playback.videoSource
            }

            MediaPlayback {
                id: playback
                uri: window.current
                output: output
                appActive: true
            }
        }
    }
}
