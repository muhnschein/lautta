// SPDX-License-Identifier: LGPL-2.1-or-later

use std::io::Write;

const FLOW: &str = r#"
import QtQuick 2.6
import Lautta 1.0

Item {
    id: root

    property bool scenarioRunning: true
    property string tiny: "lautta://user-documents/tiny.bz2"
    property string rootUri: "lautta://@ID@/"

    function check(ok, what) {
        if (!ok)
            console.error("FAILED: " + what)
        return ok
    }

    Timer {
        id: closed
        interval: 10
        repeat: true
        onTriggered: {
            if (Operations.isArchive(root.rootUri))
                return
            stop()
            root.scenarioRunning = false
        }
    }

    Timer {
        interval: 10000
        running: true
        onTriggered: {
            check(false, "the archive stays open after its open was cancelled")
            root.scenarioRunning = false
        }
    }

    Component.onCompleted: {
        Operations.failed.connect(function(kind, message) { console.error("FAILED: " + kind + " " + message) })
        Operations.archiveOpened.connect(function(uri, rootUri) {
            check(false, "the cancelled open still opened " + uri)
        })
        var id = Operations.openArchive(root.tiny, "")
        var until = Date.now() + 10000
        while (!Operations.isArchive(root.rootUri) && Date.now() < until) {}
        check(Operations.isArchive(root.rootUri), "the open finished")
        Operations.cancelArchiveOpen(id)
        closed.start()
    }
}
"#;

#[test]
fn an_open_cancelled_after_it_finished_closes_its_archive_and_never_reports_it() {
    let home = tempfile::tempdir().unwrap();
    for d in ["Documents", "Downloads", "Pictures"] {
        std::fs::create_dir_all(home.path().join(d)).unwrap();
    }
    let file = std::fs::File::create(home.path().join("Documents/tiny.bz2")).unwrap();
    let mut enc = bzip2::write::BzEncoder::new(file, bzip2::Compression::fast());
    enc.write_all(b"tiny").unwrap();
    enc.finish().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("QT_QPA_PLATFORM", "offscreen");
    let id = lautta_core::provider::archive::archive_location_id_str("lautta://user-documents/tiny.bz2");
    let qml = home.path().join("flow.qml");
    std::fs::write(&qml, FLOW.replace("@ID@", &id)).unwrap();

    let rc = lautta_qt::qml_check(&[qml.display().to_string()]);
    assert_eq!(rc, 0, "the QML flow reported failures (see output)");
}
