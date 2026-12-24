// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

#[test]
fn a_failure_reported_through_the_shared_check_fails_the_file() {
    std::env::set_var("QT_QPA_PLATFORM", "offscreen");
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/qml/canary/tst_must_fail_shared_check.qml")
        .canonicalize()
        .unwrap();
    assert_eq!(lautta_qt::qml_check(&[file.display().to_string()]), 1);
}
