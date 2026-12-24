// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;

const FILE_VAR: &str = "LAUTTA_QML_HOST_FILE";
const PASSED_VAR: &str = "LAUTTA_QML_HOST_PASSED";
const AT_ONCE: usize = 16;

#[test]
fn host_qml_tests_pass() {
    if let (Ok(file), Ok(passed)) = (std::env::var(FILE_VAR), std::env::var(PASSED_VAR)) {
        check_one(&file);
        std::fs::write(passed, "").unwrap();
        return;
    }
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/qml/host");
    let mut files: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("tst_"))
        })
        .map(|p| p.canonicalize().unwrap().display().to_string())
        .collect();
    files.sort();
    assert!(!files.is_empty());
    let exe = std::env::current_exe().unwrap();
    let marks = tempfile::tempdir().unwrap();
    let waiting = Mutex::new(files.iter().enumerate());
    let failed = Mutex::new(Vec::new());
    let run_files = || loop {
        let next = waiting.lock().unwrap().next();
        let Some((i, file)) = next else {
            return;
        };
        let passed = marks.path().join(i.to_string());
        let status = Command::new(&exe)
            .args([
                "--exact",
                "host_qml_tests_pass",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(FILE_VAR, file)
            .env(PASSED_VAR, &passed)
            .status()
            .unwrap();
        if !status.success() || !passed.exists() {
            failed.lock().unwrap().push(file);
        }
    };
    std::thread::scope(|s| {
        for _ in 0..AT_ONCE {
            s.spawn(run_files);
        }
    });
    let failed = failed.into_inner().unwrap();
    assert!(
        failed.is_empty(),
        "QML host tests failed (see output): {failed:?}"
    );
}

fn check_one(file: &str) {
    let home = tempfile::tempdir().unwrap();
    for d in ["Documents", "Downloads", "Pictures"] {
        std::fs::create_dir_all(home.path().join(d)).unwrap();
    }
    std::env::set_var("HOME", home.path());
    std::env::set_var("QT_QPA_PLATFORM", "offscreen");
    let fonts_conf = home.path().join("fonts.conf");
    std::fs::write(&fonts_conf, "<fontconfig></fontconfig>").unwrap();
    std::env::set_var("FONTCONFIG_FILE", &fonts_conf);
    let fonts = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fonts");
    assert_eq!(
        lautta_qt::qml_check(&["-F".into(), fonts.display().to_string(), file.to_string()]),
        0,
        "QML host test failed: {file}"
    );
}
