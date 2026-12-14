// SPDX-License-Identifier: LGPL-2.1-or-later

use lautta_core::ErrorKind;
use std::path::PathBuf;

fn scenario(kinds: &[&str]) -> String {
    let js = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../qml/components/ErrorText.js")
        .canonicalize()
        .unwrap();
    let list: Vec<String> = kinds.iter().map(|k| format!("\"{k}\"")).collect();
    format!(
        r#"import QtQuick 2.6
import "file://{js}" as ErrorText
Item {{
    property bool reachedEnd
    Component.onCompleted: {{
        var generic = ErrorText.message("", {{}})
        var kinds = [{list}]
        for (var i = 0; i < kinds.length; ++i) {{
            var named = ErrorText.message(kinds[i], {{ "location": "NAS", "item": "a.txt" }})
            var unnamed = ErrorText.message(kinds[i], {{}})
            if (named === generic || unnamed === generic)
                console.error("FAILED: " + kinds[i] + " says only " + generic)
        }}
        reachedEnd = true
    }}
}}
"#,
        js = js.display(),
        list = list.join(", ")
    )
}

fn check(kinds: &[&str]) -> i32 {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("QT_QPA_PLATFORM", "offscreen");
    let qml = home.path().join("tst_every_kind.qml");
    std::fs::write(&qml, scenario(kinds)).unwrap();
    lautta_qt::qml_check(&[qml.display().to_string()])
}

#[test]
fn every_error_kind_has_its_own_text() {
    let kinds: Vec<&str> = ErrorKind::ALL.iter().map(|k| k.name()).collect();
    assert_ne!(check(&["NoSuchKind"]), 0, "the check sees the generic text");
    assert_eq!(check(&kinds), 0, "some kinds say only \"Something went wrong.\"");
}
