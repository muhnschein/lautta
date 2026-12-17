// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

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
        var unreadable = ErrorText.message("ProtocolError", {{}})
        if (ErrorText.message("ProtocolError", {{ "item": "t.zip" }}) === unreadable)
            console.error("FAILED: a file Lautta can't read is not named")
        reachedEnd = true
    }}
}}
"#,
        js = js.display(),
        list = list.join(", ")
    )
}

fn check(home: &std::path::Path, name: &str, kinds: &[&str]) -> i32 {
    let qml = home.join(format!("tst_{name}.qml"));
    std::fs::write(&qml, scenario(kinds)).unwrap();
    lautta_qt::qml_check(&[qml.display().to_string()])
}

#[test]
fn no_error_kind_says_only_something_went_wrong() {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("QT_QPA_PLATFORM", "offscreen");
    let kinds: Vec<&str> = ErrorKind::ALL.iter().map(|k| k.name()).collect();
    assert_ne!(
        check(home.path(), "no_such_kind", &["NoSuchKind"]),
        0,
        "the check sees the generic text"
    );
    assert_eq!(
        check(home.path(), "every_kind", &kinds),
        0,
        "some kinds say only \"Something went wrong.\" or name nothing"
    );
}
