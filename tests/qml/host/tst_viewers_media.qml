// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../../../qml/components/ErrorText.js" as ErrorText
import "../../../qml/components/viewers"
import "../wait.js" as Wait

Item {
    id: root
    property bool reachedEnd

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function until(done) {
        Wait.until(tools.pump, done)
    }

    ViewerTools { id: tools }
    MediaSource { id: idle }
    MediaSource { id: streaming }
    MediaSource { id: copying; preferDownload: true }
    MediaSource { id: deepCopy; preferDownload: true }
    MediaSource { id: late }
    MediaSource { id: switched }
    MediaSource { id: early }
    MediaPlayback { id: deep }
    MediaPlayback { id: device }

    function staysQuietFor(ms) {
        tools.pump(ms)
    }

    function nothingMovesTheWaitingSeekWhileStopped() {
        tools.pump(600)
        check(streaming.position === 5000, "nothing moves the waiting seek while stopped: " + streaming.position)
    }

    Component.onCompleted: {
        check(tools.installFixture(Qt.resolvedUrl("fixtures/data.bin"), "lautta://user-documents/a.mp3"), "fixture")
        check(tools.installFixture(Qt.resolvedUrl("fixtures/nested-boxes.mp4"), "lautta://user-documents/deep.mp4"),
              "nested fixture")
        check(tools.installLink("/dev/zero", "lautta://user-documents/zero.mp3"), "link to a device")
        check(App.localUrl("lautta://user-documents/a.mp3").indexOf("file:///") === 0, "a file has a local URL")
        check(App.localUrl("lautta://user-documents/zero.mp3") === "", "a link to a device has none")

        check(idle.state === "" && !idle.playing && idle.uri === "" && !idle.local, "idle source")
        idle.play()
        idle.seek(1000)
        idle.pause()
        idle.stop()
        check(!idle.playing, "controls on an idle source are harmless")
        check(idle.playerErrorKind(0, 6) === "", "no error, no kind")
        check(idle.playerErrorKind(2, 8) === "NotPlayable", "unplayable file: " + idle.playerErrorKind(2, 8))
        check(idle.playerErrorKind(2, 6) === "NoSound",
              "missing decoder while the rest plays: " + idle.playerErrorKind(2, 6))
        check(idle.playerErrorKind(4, 8) === "PermissionDenied", "access denied: " + idle.playerErrorKind(4, 8))
        check(!ErrorText.stopsPlayback("") && !ErrorText.stopsPlayback("NoSound"),
              "a video without its sound keeps playing its picture")
        check(ErrorText.stopsPlayback("NotPlayable") && ErrorText.stopsPlayback("ConnectionLost"),
              "other errors stop the video")

        streaming.uri = "lautta://user-documents/a.mp3"
        check(streaming.mediaObject !== null && streaming.mediaObject !== undefined, "mediaObject is the player")
        check(streaming.mode === "stream" && streaming.loading, "streaming starts")
        streaming.play()
        until(function() { return !streaming.loading && streaming.errorKind !== "" })
        check(!streaming.loading, "source opened")
        check(streaming.errorKind === "NotPlayable", "no backend is reported: '" + streaming.errorKind + "'")
        check(streaming.errorMessage !== "", "the player says why")
        check(!streaming.playing && streaming.state === "stopped", "not playing")
        streaming.seek(5000)
        check(streaming.position === 5000, "a seek on a stopped stream waits for playback: " + streaming.position)
        nothingMovesTheWaitingSeekWhileStopped()
        check(streaming.local && streaming.mode === "stream" && !streaming.downloading,
              "a device file streams: " + streaming.local + " " + streaming.mode)
        streaming.uri = "lautta://user-documents/missing.mp3"
        until(function() { return !streaming.loading && streaming.errorKind !== "" })
        check(streaming.errorKind === "NotFound", "missing file: " + streaming.errorKind)
        check(streaming.position === 0, "a new file drops the waiting seek: " + streaming.position)

        copying.uri = "lautta://user-documents/a.mp3"
        check(copying.mode === "download" && copying.downloading, "download mode from the start")
        check(copying.downloadProgress === -1, "a download starts with its size unknown: " + copying.downloadProgress)
        until(function() { return !copying.downloading })
        check(!copying.downloading && copying.downloadProgress === 1, "downloaded: " + copying.downloadProgress)
        check(copying.mode === "download", "stays in download mode")

        deep.uri = "lautta://user-documents/deep.mp4"
        check(deep.videoSource.uri === deep.uri, "device files play through the checked source")
        until(function() { return !deep.loading && deep.errorKind !== "" })
        check(deep.errorKind === "NotPlayable" && deep.failed, "nested boxes are refused: " + deep.errorKind)
        check(deep.videoSource.errorMessage === "media nested too deeply to play",
              "refused before the player sees it: " + deep.videoSource.errorMessage)
        deepCopy.uri = "lautta://user-documents/deep.mp4"
        until(function() { return !deepCopy.downloading && deepCopy.errorKind !== "" })
        check(deepCopy.errorMessage === "media nested too deeply to play",
              "a downloaded copy is checked too: " + deepCopy.errorMessage)

        early.uri = "lautta://user-documents/a.mp3"
        early.preferDownload = true
        check(early.mode === "stream" && !early.downloading, "a stream still opening is not switched to a copy")
        switched.uri = "lautta://user-documents/a.mp3"
        until(function() { return !switched.loading })
        switched.preferDownload = true
        check(switched.mode === "download" && switched.downloading, "an open stream switches to a copy when asked")

        late.uri = "lautta://user-documents/a.mp3"
        late.uri = ""
        until(function() { return !switched.downloading })
        staysQuietFor(500)
        check(late.errorKind === "" && !late.downloading, "a file no longer wanted shows nothing: " + late.errorKind)

        device.uri = "lautta://user-documents/zero.mp3"
        until(function() { return !device.loading && device.errorKind !== "" })
        check(device.errorKind === "NotAFile" && device.failed, "a link to a device is not played: " + device.errorKind)
        reachedEnd = true
    }
}
