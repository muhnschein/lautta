// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0
import "../wait.js" as Wait

Item {
    id: root

    readonly property string base: "lautta://user-documents/srch_dep/"
    property bool reachedEnd

    SearchTestSupport { id: support }
    SearchModel {
        id: model

        rootUri: "lautta://user-documents/srch_dep"
    }
    DirectoryModel { id: renamer }

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    function until(cond, what) {
        Wait.until(support.spin, cond)
        check(cond(), what + ": " + shown())
    }

    function shown() {
        var out = []
        for (var i = 0; i < model.rowCount(); ++i)
            out.push(model.uriAt(i).slice(base.length))
        return out.sort().join(" ")
    }

    function search(text) {
        model.query = text
        check(model.start(), "search starts: " + text)
        until(function () { return !model.running }, "search ends")
    }

    function shows(names, what) {
        until(function () { return shown() === names }, what)
    }

    function testDeletedElsewhere() {
        search("shot")
        shows("a/shot_1.txt a/shot_2.txt b/shot_3.txt shots shots/deep/shot_4.txt shotsaver.txt", "all found")
        model.toggle(base + "a/shot_1.txt")
        Operations.remove(JSON.stringify([base + "a/shot_1.txt"]))
        shows("a/shot_2.txt b/shot_3.txt shots shots/deep/shot_4.txt shotsaver.txt", "a deleted file leaves")
        check(model.selectedCount === 0, "and is no longer selected")
        Operations.remove(JSON.stringify([base + "shots"]))
        shows("a/shot_2.txt b/shot_3.txt shotsaver.txt", "a deleted folder leaves with all in it")
        model.query = "shot_"
        check(model.start() && !model.running, "a longer text narrows")
        check(shown() === "a/shot_2.txt b/shot_3.txt", "narrowing brings nothing back: " + shown())
    }

    function testDeletedForGood() {
        App.setSetting("recently_deleted", "false")
        search("shot_")
        Operations.remove(JSON.stringify([base + "b/shot_3.txt"]))
        shows("a/shot_2.txt", "a file deleted for good leaves")
        App.setSetting("recently_deleted", "true")
    }

    function testRenamedElsewhere() {
        search("shot_")
        renamer.rename(base + "a/shot_2.txt", "shot_new.txt")
        shows("a/shot_new.txt", "a renamed file shows its new name")
        model.query = "shot_n"
        check(model.start() && model.running, "after a rename a longer text searches anew")
        shows("a/shot_new.txt", "and finds the new name")
    }

    function testMovedElsewhere() {
        search("shot_")
        Operations.moveTo(JSON.stringify([base + "a/shot_new.txt"]), "lautta://user-documents/srch_else")
        shows("", "a moved file leaves")
    }

    Component.onCompleted: {
        support.prepare()
        support.write("Documents/srch_dep/a/shot_1.txt", "1", 0)
        support.write("Documents/srch_dep/a/shot_2.txt", "2", 0)
        support.write("Documents/srch_dep/b/shot_3.txt", "3", 0)
        support.write("Documents/srch_dep/shots/deep/shot_4.txt", "4", 0)
        support.write("Documents/srch_dep/shotsaver.txt", "5", 0)
        support.write("Documents/srch_else/here.txt", "6", 0)
        testDeletedElsewhere()
        testDeletedForGood()
        testRenamedElsewhere()
        testMovedElsewhere()
        reachedEnd = true
    }
}
