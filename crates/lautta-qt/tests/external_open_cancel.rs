// SPDX-License-Identifier: LGPL-2.1-or-later

use std::io::Write;

const FLOW: &str = r#"
import QtQuick 2.6
import Lautta 1.0

Item {
    id: root

    property bool scenarioRunning: true
    property string archive: "lautta://user-documents/big.bz2"
    property string entry
    property int ready
    property double started

    function check(ok, what) {
        if (!ok)
            console.error("FAILED: " + what)
        return ok
    }

    Timer {
        id: quiet
        repeat: false
        onTriggered: {
            check(root.ready === 1, "only the open that was not cancelled got its copy: " + root.ready)
            root.scenarioRunning = false
        }
    }

    Timer {
        interval: 60000
        running: true
        onTriggered: {
            check(false, "the copy never arrived")
            root.scenarioRunning = false
        }
    }

    Component.onCompleted: {
        Operations.failed.connect(function(kind, message) { console.error("FAILED: " + kind + " " + message) })
        App.externalFailed.connect(function(uri, kind, message) { check(false, "getting the copy failed: " + kind + " " + message) })
        App.externalReady.connect(function(uri, fileUrl) {
            if (uri !== root.entry)
                return
            root.ready += 1
            if (root.ready === 1) {
                quiet.interval = Math.max(200, Date.now() - root.started)
                quiet.start()
            }
        })
        Operations.archiveOpened.connect(function(uri, rootUri) {
            root.entry = rootUri + "big"
            var first = App.prepareExternal(root.entry)
            App.cancelExternal(first)
            root.started = Date.now()
            var second = App.prepareExternal(root.entry)
            check(first > 0 && second > first, "each copy has its own id: " + first + ", " + second)
        })
        Operations.openArchive(root.archive, "")
    }
}
"#;

#[test]
fn a_cancelled_copy_for_another_app_never_arrives_and_leaves_nothing_behind() {
    let home = tempfile::tempdir().unwrap();
    for d in ["Documents", "Downloads", "Pictures"] {
        std::fs::create_dir_all(home.path().join(d)).unwrap();
    }
    let file = std::fs::File::create(home.path().join("Documents/big.bz2")).unwrap();
    let mut enc = bzip2::write::BzEncoder::new(file, bzip2::Compression::fast());
    let block = vec![0u8; 1 << 20];
    for _ in 0..32 {
        enc.write_all(&block).unwrap();
    }
    enc.finish().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("QT_QPA_PLATFORM", "offscreen");
    let qml = home.path().join("flow.qml");
    std::fs::write(&qml, FLOW).unwrap();

    let rc = lautta_qt::qml_check(&[qml.display().to_string()]);
    assert_eq!(rc, 0, "the QML flow reported failures (see output)");
    let opened = home.path().join("Downloads/Lautta/Opened");
    assert_eq!(
        std::fs::read_dir(opened).unwrap().count(),
        1,
        "one copy, no partial one"
    );
}
