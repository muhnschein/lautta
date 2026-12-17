#!/usr/bin/env python3
# SPDX-License-Identifier: LGPL-2.1-or-later
import contextlib
import io
import os
import subprocess
import tempfile
import unittest

import test_waits as tw

TEST = "crates/lautta-core/tests/x.rs"
SOURCE = "crates/lautta-core/src/x.rs"
PAGE = "tests/qml/tst_x.qml"


def lines(path, text):
    return [text.count("\n", 0, at) + 1 for at in tw.offences(path, text)]


class Rust(unittest.TestCase):
    def test_every_kind_of_sleep_in_a_test_file_is_found(self):
        text = (
            "async fn opens() {\n    tokio::time::sleep(D).await;\n    std::thread::sleep(D);\n"
            "    sleep(D).await;\n    tokio::time::sleep_until(at).await;\n    QThread::msleep(2);\n}\n"
        )
        self.assertEqual(lines(TEST, text), [2, 3, 4, 5, 6])

    def test_unit_test_files_and_folders_are_test_code(self):
        text = "fn opens() {\n    sleep(D);\n}\n"
        for path in ("crates/a/src/b/tests.rs", "crates/a/src/b_tests.rs", "crates/a/src/b/tests/c.rs"):
            self.assertEqual(lines(path, text), [2], path)

    def test_in_a_source_file_only_test_items_are_checked(self):
        text = (
            "async fn retry() {\n    tokio::time::sleep(BACKOFF).await;\n}\n\n"
            "#[cfg(test)]\nmod tests {\n    fn opens() {\n        sleep(D);\n    }\n}\n\n"
            "fn later() {\n    sleep(D);\n}\n"
        )
        self.assertEqual(lines(SOURCE, text), [8])

    def test_a_test_item_without_a_body_checks_nothing_after_it(self):
        text = "#[cfg(test)]\nmod tests;\n\nfn retry() {\n    sleep(D);\n}\n"
        self.assertEqual(lines(SOURCE, text), [])

    def test_a_test_named_for_what_must_not_happen_may_sleep(self):
        for name in ("a_poke_tries_nothing", "it_never_wakes", "makes_no_attempt", "is_not_served",
                     "rows_stay_put", "it_stays_paused", "only_one_runs", "finds_none"):
            self.assertEqual(lines(TEST, f"fn {name}() {{\n    sleep(D);\n}}\n"), [], name)

    def test_a_word_inside_another_word_names_nothing(self):
        for name in ("notes_open", "nobody_home", "a_note", "wait_for_nothingness", "settle"):
            self.assertEqual(lines(TEST, f"fn {name}() {{\n    sleep(D);\n}}\n"), [2], name)

    def test_the_innermost_function_is_the_one_named(self):
        text = "fn it_never_wakes() {\n    fn settle() {\n        sleep(D);\n    }\n    sleep(D);\n}\n"
        self.assertEqual(lines(TEST, text), [3])

    def test_a_paused_clock_may_sleep(self):
        attribute = "#[tokio::test(start_paused = true)]\nasync fn backs_off() {\n    sleep(D).await;\n}\n"
        call = "#[tokio::test]\nasync fn backs_off() {\n    tokio::time::pause();\n    sleep(D).await;\n}\n"
        self.assertEqual(lines(TEST, attribute), [])
        self.assertEqual(lines(TEST, call), [])

    def test_a_paused_clock_covers_only_its_own_test(self):
        text = (
            "#[tokio::test(start_paused = true)]\nasync fn backs_off() {\n    sleep(D).await;\n}\n\n"
            "#[tokio::test]\nasync fn opens() {\n    sleep(D).await;\n}\n"
        )
        self.assertEqual(lines(TEST, text), [8])

    def test_strings_comments_and_other_names_are_no_sleep(self):
        text = (
            'fn opens() {\n    let _ = "sleep(1)";\n    // sleep(1)\n    let asleep = asleep(task);\n'
            "    Command::new(\"sleep\").arg(\"600\");\n    job.wait(D);\n}\n"
        )
        self.assertEqual(lines(TEST, text), [])

    def test_text_over_several_lines_keeps_the_line_count(self):
        text = 'fn opens() {\n    let _ = "one\n        two";\n    /* three\n    four */\n    sleep(D);\n}\n'
        self.assertEqual(lines(TEST, text), [6])

    def test_a_signature_with_a_semicolon_or_a_where_clause_keeps_its_body(self):
        array = "fn stays_put(key: [u8; 4]) {\n    sleep(D);\n}\n"
        bound = "fn stays_put<F>(f: F)\nwhere\n    F: Fn() -> bool,\n{\n    sleep(D);\n}\n"
        self.assertEqual(lines(TEST, array), [])
        self.assertEqual(lines(TEST, bound), [])

    def test_a_declaration_without_a_body_names_nothing(self):
        text = "trait Quiet {\n    fn stays_put(&self);\n}\n\nfn opens() {\n    sleep(D);\n}\n"
        self.assertEqual(lines(TEST, text), [6])

    def test_an_unclosed_block_runs_to_the_end(self):
        self.assertEqual(lines(TEST, "fn opens() {\n    sleep(D);\n"), [2])
        self.assertEqual(lines(TEST, "fn opens(\n    sleep(D);\n"), [2])

    def test_the_shared_helper_may_sleep(self):
        text = "pub async fn eventually() {\n    tokio::time::sleep(POLL).await;\n}\n"
        self.assertEqual(lines(tw.HELPERS[0], text), [])
        self.assertEqual(lines("crates/lautta-core/tests/other/mod.rs", text), [2])


class Qml(unittest.TestCase):
    def test_pump_spin_and_wait_are_found(self):
        text = "Item {\n    function opened() {\n        tools.pump(300)\n        support.spin(10)\n        wait(300)\n    }\n}\n"
        self.assertEqual(lines(PAGE, text), [3, 4, 5])

    def test_a_handler_has_no_name_to_go_by(self):
        text = "Item {\n    Component.onCompleted: {\n        tools.pump(300)\n    }\n}\n"
        self.assertEqual(lines(PAGE, text), [3])

    def test_a_function_named_for_what_must_not_happen_may_wait(self):
        for name in ("testAskingAgainChangesNothing", "linksNeverCome", "testNotFolders", "aHeldTileSelectsNothing"):
            text = f"Item {{\n    function {name}() {{\n        tools.pump(300)\n    }}\n}}\n"
            self.assertEqual(lines(PAGE, text), [], name)

    def test_a_word_inside_another_word_names_nothing(self):
        for name in ("testNotes", "testNobody", "settle", "waitFor"):
            text = f"Item {{\n    function {name}() {{\n        tools.pump(300)\n    }}\n}}\n"
            self.assertEqual(lines(PAGE, text), [3], name)

    def test_the_pump_handed_to_the_helper_is_no_call(self):
        text = "Item {\n    function waitFor(done) {\n        return Wait.until(tools.pump, done)\n    }\n}\n"
        self.assertEqual(lines(PAGE, text), [])

    def test_a_wait_of_another_object_or_its_own_definition_is_no_call(self):
        text = "Item {\n    function wait(ms) {\n        job.wait(ms)\n    }\n}\n"
        self.assertEqual(lines(PAGE, text), [])

    def test_strings_and_regexes_are_no_call(self):
        text = "Item {\n    function opened() {\n        var a = \"tools.pump(300)\"\n        var b = /wait(1)/\n    }\n}\n"
        self.assertEqual(lines(PAGE, text), [])

    def test_only_test_pages_are_checked(self):
        text = "Item {\n    function opened() {\n        tools.pump(300)\n    }\n}\n"
        self.assertEqual(lines("qml/pages/Home.qml", text), [])
        self.assertEqual(lines("crates/lautta-qt/tests/home_models.qml", text), [3])
        self.assertEqual(lines("tests/qml/host/tst_x.qml", text), [3])
        self.assertEqual(lines(tw.HELPERS[1], text), [])


class Words(unittest.TestCase):
    def test_names_split_at_underscores_and_capitals(self):
        self.assertEqual(tw.words("a_poke_tries_nothing"), {"a", "poke", "tries", "nothing"})
        self.assertEqual(tw.words("linksOf2FilesNeverCome"), {"links", "of2", "files", "never", "come"})

    def test_other_formats_are_unchecked(self):
        self.assertEqual(lines("tools/x.py", "time.sleep(1)\n"), [])
        self.assertIsNone(tw.language("Makefile"))


class Run(unittest.TestCase):
    def setUp(self):
        self.before = os.getcwd()
        self.repo = tempfile.TemporaryDirectory()
        os.chdir(self.repo.name)
        subprocess.run(["git", "init", "-q"], check=True)

    def tearDown(self):
        os.chdir(self.before)
        self.repo.cleanup()

    def write(self, path, text):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as f:
            f.write(text)
        subprocess.run(["git", "add", path], check=True)

    def run_main(self, argv):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            status = tw.main(argv)
        return status, out.getvalue(), err.getvalue()

    def test_a_clean_tree_passes_in_silence(self):
        self.write(TEST, "fn opens() {\n    wait::eventually();\n}\n")
        self.write("tools/x.py", "time.sleep(1)\n")
        with open("x.png", "wb") as f:
            f.write(b"\x89PNG\xff\xfe")
        subprocess.run(["git", "add", "x.png"], check=True)
        self.assertEqual(self.run_main([]), (0, "", ""))

    def test_a_sleep_fails_and_names_its_place(self):
        self.write(TEST, "fn opens() {\n    let x = 1;\n    sleep(D);\n}\n")
        self.write(PAGE, "Item {\n    function opened() {\n        tools.pump(300)\n    }\n}\n")
        status, out, err = self.run_main([])
        self.assertEqual(status, 1)
        self.assertEqual(out, f"{TEST}:3: sleep(D);\n{PAGE}:3: tools.pump(300)\n")
        self.assertIn("2 sleep(s)", err)
        self.assertIn(tw.HELPERS[0], err)

    def test_named_files_alone_are_checked(self):
        self.write(TEST, "fn opens() {\n    sleep(D);\n}\n")
        self.write(PAGE, "Item {\n    function opened() {\n        tools.pump(300)\n    }\n}\n")
        status, out, _ = self.run_main([PAGE])
        self.assertEqual((status, out), (1, f"{PAGE}:3: tools.pump(300)\n"))
        self.assertEqual(self.run_main(["tools/x.py"]), (0, "", ""))


if __name__ == "__main__":
    unittest.main()
