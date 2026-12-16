// SPDX-License-Identifier: LGPL-2.1-or-later

const FLOW: &str = r#"
import QtQuick 2.6
import Lautta 1.0

Item {
    id: root

    property bool scenarioRunning: true
    property string kept: "lautta://user-documents/kept.txt"
    property string cancelled: "lautta://user-documents/cancelled.txt"
    property int keptId
    property int cancelledId
    property double started

    function check(ok, what) {
        if (!ok)
            console.error("FAILED: " + what)
        return ok
    }

    Timer {
        id: quiet
        repeat: false
        onTriggered: root.scenarioRunning = false
    }

    Component.onCompleted: {
        App.externalReady.connect(function(id, uri, fileUrl) {
            check(id !== root.cancelledId && uri !== root.cancelled, "the cancelled copy still reported ready")
            if (id !== root.keptId)
                return
            check(uri === root.kept, "the kept copy reports its own address: " + uri)
            check(fileUrl.slice(-"/Documents/kept.txt".length) === "/Documents/kept.txt", "the kept copy is the file: " + fileUrl)
            quiet.interval = Math.max(200, 2 * (Date.now() - root.started))
            quiet.start()
        })
        App.externalFailed.connect(function(id, uri, kind, message) { check(false, "no copy fails: " + kind + " " + message) })
        root.started = Date.now()
        root.cancelledId = App.prepareExternal(root.cancelled)
        App.cancelExternal(root.cancelledId)
        root.keptId = App.prepareExternal(root.kept)
        App.cancelExternal(root.keptId + 1000)
        check(root.cancelledId > 0 && root.keptId > root.cancelledId,
              "each copy has its own id: " + root.cancelledId + ", " + root.keptId)
        check(App.prepareExternal("not an address") === 0, "a bad address gets no id")
    }
}
"#;

#[test]
fn a_cancelled_external_copy_never_reports_within_twice_the_time_a_copy_takes() {
    let home = tempfile::tempdir().unwrap();
    for d in ["Documents", "Downloads", "Pictures"] {
        std::fs::create_dir_all(home.path().join(d)).unwrap();
    }
    let docs = home.path().join("Documents");
    std::fs::write(docs.join("kept.txt"), b"kept").unwrap();
    std::fs::write(docs.join("cancelled.txt"), b"cancelled").unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("QT_QPA_PLATFORM", "offscreen");
    let qml = home.path().join("flow.qml");
    std::fs::write(&qml, FLOW).unwrap();

    let rc = lautta_qt::qml_check(&[qml.display().to_string()]);
    assert_eq!(rc, 0, "the QML flow reported failures (see output)");
}
