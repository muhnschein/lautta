// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::Write;

const FLOW: &str = r#"
import QtQuick 2.6
import Lautta 1.0

Item {
    id: root

    property bool scenarioRunning: true
    property string kept: "lautta://user-documents/kept.bz2"
    property string cancelled: "lautta://user-documents/cancelled.bz2"
    property double started
    property int tookMs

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
        Operations.failed.connect(function(kind, message) { console.error("FAILED: " + kind + " " + message) })
        Operations.archiveOpened.connect(function(uri, rootUri) {
            check(uri !== root.cancelled, "the cancelled open still opened")
            if (uri !== root.kept)
                return
            check(Operations.isArchive(rootUri), "the kept open opened")
            quiet.interval = Math.max(200, 2 * (Date.now() - root.started))
            quiet.start()
        })
        var first = Operations.openArchive(root.cancelled, "")
        Operations.cancelArchiveOpen(first)
        root.started = Date.now()
        var second = Operations.openArchive(root.kept, "")
        check(first > 0 && second > first, "each open has its own id: " + first + ", " + second)
    }
}
"#;

fn big_bz2(path: &std::path::Path) {
    let file = std::fs::File::create(path).unwrap();
    let mut enc = bzip2::write::BzEncoder::new(file, bzip2::Compression::fast());
    let block = vec![0u8; 1 << 20];
    for _ in 0..256 {
        enc.write_all(&block).unwrap();
    }
    enc.finish().unwrap();
}

#[test]
fn a_cancelled_archive_open_never_opens_within_twice_the_time_an_open_takes() {
    let home = tempfile::tempdir().unwrap();
    for d in ["Documents", "Downloads", "Pictures"] {
        std::fs::create_dir_all(home.path().join(d)).unwrap();
    }
    let docs = home.path().join("Documents");
    big_bz2(&docs.join("kept.bz2"));
    std::fs::copy(docs.join("kept.bz2"), docs.join("cancelled.bz2")).unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("QT_QPA_PLATFORM", "offscreen");
    let qml = home.path().join("flow.qml");
    std::fs::write(&qml, FLOW).unwrap();

    let rc = lautta_qt::qml_check(&[qml.display().to_string()]);
    assert_eq!(rc, 0, "the QML flow reported failures (see output)");
}
