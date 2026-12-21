// SPDX-License-Identifier: LGPL-2.1-or-later
import QtQuick 2.6
import Lautta 1.0

Item {
    id: root
    property bool reachedEnd

    function check(cond, what) {
        if (!cond)
            console.error("FAILED: " + what)
    }

    PathModel {
        id: path
        uri: "lautta://user-pictures/Uni/Thesis"
    }

    Repeater {
        id: steps
        model: path
        delegate: Item {
            readonly property string stepUri: model.uri
            readonly property string stepName: model.name
        }
    }

    Component.onCompleted: {
        check(path.count === 3, "a place and two folders: " + path.count)
        check(steps.count === 3, "a row for each step: " + steps.count)
        var uris = []
        var names = []
        for (var i = 0; i < steps.count; ++i) {
            uris.push(steps.itemAt(i).stepUri)
            names.push(steps.itemAt(i).stepName)
        }
        check(JSON.stringify(uris) === JSON.stringify(["lautta://user-pictures/", "lautta://user-pictures/Uni",
                                                      "lautta://user-pictures/Uni/Thesis"]), "step addresses: " + uris)
        check(JSON.stringify(names.slice(1)) === JSON.stringify(["Uni", "Thesis"]), "step names: " + names)
        check(names[0] === App.locationName("lautta://user-pictures/") && names[0] !== "", "the place's name comes first: " + names[0])
        reachedEnd = true
    }
}
