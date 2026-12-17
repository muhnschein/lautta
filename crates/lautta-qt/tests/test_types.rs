// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

const HELPERS: [&str; 2] = ["ViewerTools", "SearchTestSupport"];

fn probe(helpers_offered: bool) -> String {
    format!(
        r#"import QtQuick 2.6
Item {{
    id: root
    property bool reachedEnd
    function made(type) {{
        try {{
            return Qt.createQmlObject("import Lautta 1.0\n" + type + " {{}}", root) !== null
        }} catch (e) {{
            return false
        }}
    }}
    Component.onCompleted: {{
        if (!made("ViewerNotes"))
            console.error("FAILED: the probe makes no app type")
        var helpers = ["{}"]
        for (var i = 0; i < helpers.length; ++i) {{
            if (made(helpers[i]) !== {helpers_offered})
                console.error("FAILED: " + helpers[i] + " offered: " + !{helpers_offered})
        }}
        reachedEnd = true
    }}
}}
"#,
        HELPERS.join("\", \"")
    )
}

fn write_probe(home: &Path, name: &str, helpers_offered: bool) -> String {
    let file = home.join(format!("tst_{name}.qml"));
    std::fs::write(&file, probe(helpers_offered)).unwrap();
    file.display().to_string()
}

#[test]
fn only_the_qml_check_offers_the_test_helpers() {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("QT_QPA_PLATFORM", "offscreen");
    let app = write_probe(home.path(), "app", false);
    assert_eq!(
        lautta_qt::qml_check_as_app(&[app]),
        0,
        "the app offers a test helper"
    );
    let check = write_probe(home.path(), "check", true);
    assert_eq!(
        lautta_qt::qml_check(&[check]),
        0,
        "the QML check lacks a test helper"
    );
}

fn qml_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            qml_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "qml" || e == "js") {
            out.push(path);
        }
    }
}

#[test]
fn no_shipped_qml_uses_a_test_helper() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qml");
    let mut files = Vec::new();
    qml_files(&root, &mut files);
    assert!(files.len() > 50, "found only {} QML files", files.len());
    let users: Vec<String> = files
        .iter()
        .filter(|f| {
            let text = std::fs::read_to_string(f).unwrap();
            HELPERS.iter().any(|h| text.contains(h))
        })
        .map(|f| f.display().to_string())
        .collect();
    assert!(users.is_empty(), "shipped QML uses a test helper: {users:?}");
}
