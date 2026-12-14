// SPDX-License-Identifier: LGPL-2.1-or-later

const PROBE: &str = r#"import QtQuick 2.6
Item {
    property bool reachedEnd
    function made(type) {
        try {
            return Qt.createQmlObject("import Lautta 1.0\n" + type + " {}", this) !== null
        } catch (e) {
            return false
        }
    }
    Component.onCompleted: {
        if (!made("ViewerNotes"))
            console.error("FAILED: the probe makes no app type")
        var helpers = ["ViewerTools", "SearchTestSupport"]
        for (var i = 0; i < helpers.length; ++i) {
            if (made(helpers[i]))
                console.error("FAILED: " + helpers[i] + " is offered")
        }
        reachedEnd = true
    }
}
"#;

#[test]
fn only_the_qml_check_offers_the_test_helpers() {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("QT_QPA_PLATFORM", "offscreen");
    let probe = home.path().join("tst_probe.qml");
    std::fs::write(&probe, PROBE).unwrap();
    let file = probe.display().to_string();
    assert_eq!(
        lautta_qt::qml_check_as_app(std::slice::from_ref(&file)),
        0,
        "the app offers a test helper"
    );
    assert_ne!(
        lautta_qt::qml_check(&[file]),
        0,
        "the QML check lacks a test helper"
    );
}
