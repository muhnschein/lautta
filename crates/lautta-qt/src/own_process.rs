// SPDX-License-Identifier: LGPL-2.1-or-later

use std::process::Command;

const CHILD: &str = "LAUTTA_QT_OWN_PROCESS";

pub fn is_child(here: &str) -> bool {
    let name = here.strip_prefix("lautta_qt::").unwrap_or(here);
    let name = name.strip_suffix("::here").unwrap_or(name);
    if std::env::var("NEXTEST_EXECUTION_MODE").as_deref() == Ok("process-per-test")
        || std::env::var(CHILD).as_deref() == Ok(name)
    {
        return true;
    }
    let out = Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", name, "--test-threads=1", "--nocapture"])
        .env(CHILD, name)
        .output()
        .expect("test starts in its own process");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("test result: ok. 1 passed"),
        "{name} failed in its own process:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    false
}
