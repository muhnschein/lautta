// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::entry::{Entry, Kind};
use crate::ops::conflict::replaces;
use crate::ops::{Conflict, ConflictChoice, PlanItem};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WriteMode {
    pub replace: bool,
    pub resume: bool,
    pub merge: bool,
    pub permissions: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Proceed(WriteMode),
    Skip,
    KeepBoth,
    Ask(Conflict),
}

const SAME_DATE_WITHIN_MS: i64 = 2000;

fn is_real_dir(e: &Entry) -> bool {
    e.kind == Kind::Dir
}

#[must_use]
pub fn build_conflict(
    plan: &PlanItem,
    dst: &Entry,
    same_file: bool,
    can_resume: bool,
    add_only: bool,
) -> Conflict {
    let src_is_dir = plan.kind == Kind::Dir;
    let dst_is_dir = is_real_dir(dst);
    let same_item = same_file || plan.src == plan.dst;
    let resumable = !same_item
        && !src_is_dir
        && !dst_is_dir
        && can_resume
        && !add_only
        && matches!((dst.size, plan.size), (Some(d), Some(s)) if d > 0 && d < s);
    let choices = if same_item {
        vec![ConflictChoice::KeepBoth, ConflictChoice::Skip]
    } else if src_is_dir && dst_is_dir {
        vec![
            ConflictChoice::Merge,
            ConflictChoice::KeepBoth,
            ConflictChoice::Skip,
        ]
    } else if src_is_dir || dst_is_dir {
        vec![ConflictChoice::KeepBoth, ConflictChoice::Skip]
    } else {
        let mut c = vec![
            ConflictChoice::KeepBoth,
            ConflictChoice::Skip,
            ConflictChoice::Replace,
            ConflictChoice::ReplaceIfNewer,
        ];
        if resumable {
            c.push(ConflictChoice::Resume);
        }
        if add_only {
            c.retain(|c| !replaces(*c));
        }
        c
    };
    Conflict {
        dst_is_dir,
        src_is_dir,
        src_size: plan.size,
        dst_size: dst.size,
        src_mtime_ms: plan.mtime_ms,
        dst_mtime_ms: dst.modified_ms(),
        resumable,
        choices,
        add_only,
    }
}

#[must_use]
pub fn decide(
    plan: &PlanItem,
    dst: Option<&Entry>,
    same_file: bool,
    default: Option<ConflictChoice>,
    can_resume: bool,
    add_only: bool,
) -> Decision {
    let Some(dst) = dst else {
        return Decision::Proceed(WriteMode::default());
    };
    let conflict = build_conflict(plan, dst, same_file, can_resume, add_only);
    let same_item = same_file || plan.src == plan.dst;
    let choice = plan
        .resolution
        .or(default)
        .filter(|c| !same_item || matches!(c, ConflictChoice::KeepBoth | ConflictChoice::Skip));
    let both_dirs = conflict.src_is_dir && conflict.dst_is_dir;
    let both_files = !conflict.src_is_dir && !conflict.dst_is_dir;
    let replace = Decision::Proceed(WriteMode {
        replace: true,
        permissions: dst.mode.filter(|_| dst.kind == Kind::File).map(|m| m & 0o777),
        ..WriteMode::default()
    });
    match choice {
        Some(ConflictChoice::Skip) => Decision::Skip,
        Some(ConflictChoice::KeepBoth) => Decision::KeepBoth,
        Some(ConflictChoice::Merge | ConflictChoice::Replace | ConflictChoice::ReplaceIfNewer)
            if both_dirs =>
        {
            Decision::Proceed(WriteMode {
                merge: true,
                ..WriteMode::default()
            })
        }
        Some(c) if add_only && both_files && replaces(c) => Decision::Ask(conflict),
        Some(ConflictChoice::Replace) if both_files => replace,
        Some(ConflictChoice::ReplaceIfNewer) if both_files => match (plan.mtime_ms, conflict.dst_mtime_ms) {
            (Some(s), Some(d)) if s.saturating_sub(d) >= SAME_DATE_WITHIN_MS => replace,
            _ => Decision::Skip,
        },
        Some(ConflictChoice::Resume) if conflict.resumable => Decision::Proceed(WriteMode {
            resume: true,
            ..WriteMode::default()
        }),
        _ => Decision::Ask(conflict),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::ms_to_system_time;
    use crate::transfer::testutil::plan_item;

    fn dst_entry(kind: Kind, size: u64, mtime_ms: i64) -> Entry {
        let mut e = Entry::new(b"x", kind);
        e.size = Some(size);
        e.modified = Some(ms_to_system_time(mtime_ms));
        e
    }

    fn file(size: u64) -> PlanItem {
        plan_item("x", "x", Kind::File, size)
    }

    fn resolved(mut p: PlanItem, c: ConflictChoice) -> PlanItem {
        p.resolution = Some(c);
        p
    }

    fn proceed(replace: bool, resume: bool, merge: bool) -> Decision {
        Decision::Proceed(WriteMode {
            replace,
            resume,
            merge,
            permissions: None,
        })
    }

    fn same_item(kind: Kind) -> PlanItem {
        let mut p = plan_item("x", "x", kind, 10);
        p.dst = p.src.clone();
        p
    }

    #[test]
    fn the_same_item_is_only_kept_both_or_skipped_whatever_was_answered_before() {
        let d = dst_entry(Kind::File, 3, 500);
        for kind in [Kind::File, Kind::Dir] {
            let dst = if kind == Kind::Dir {
                dst_entry(Kind::Dir, 0, 500)
            } else {
                d.clone()
            };
            for answer in [
                Some(ConflictChoice::Replace),
                Some(ConflictChoice::ReplaceIfNewer),
                Some(ConflictChoice::Resume),
                Some(ConflictChoice::Merge),
                None,
            ] {
                let Decision::Ask(c) = decide(&same_item(kind), Some(&dst), false, answer, true, false)
                else {
                    panic!("{kind:?} with {answer:?} asks");
                };
                assert_eq!(c.choices, [ConflictChoice::KeepBoth, ConflictChoice::Skip]);
                assert!(!c.resumable);
            }
            assert_eq!(
                decide(
                    &same_item(kind),
                    Some(&dst),
                    false,
                    Some(ConflictChoice::KeepBoth),
                    true,
                    false
                ),
                Decision::KeepBoth
            );
            assert_eq!(
                decide(
                    &resolved(same_item(kind), ConflictChoice::Skip),
                    Some(&dst),
                    false,
                    Some(ConflictChoice::Replace),
                    true,
                    false
                ),
                Decision::Skip
            );
        }
    }

    #[test]
    fn nothing_there_proceeds_even_with_a_resolution() {
        let p = resolved(file(5), ConflictChoice::Skip);
        assert_eq!(
            decide(&p, None, false, None, true, false),
            proceed(false, false, false)
        );
    }

    #[test]
    fn unresolved_file_conflict_asks_and_never_defaults_to_replace() {
        let d = dst_entry(Kind::File, 3, 500);
        let Decision::Ask(c) = decide(&file(10), Some(&d), false, None, true, false) else {
            panic!("expected a question");
        };
        assert_eq!(c.choices[0], ConflictChoice::KeepBoth);
        assert!(c.choices.contains(&ConflictChoice::Replace));
        assert!(c.resumable && c.choices.contains(&ConflictChoice::Resume));
        assert_eq!((c.src_size, c.dst_size), (Some(10), Some(3)));
        assert_eq!((c.src_mtime_ms, c.dst_mtime_ms), (Some(1000), Some(500)));
        assert!(!c.dst_is_dir && !c.src_is_dir);
    }

    #[test]
    fn one_item_under_two_paths_is_only_kept_both_or_skipped_whatever_was_answered_before() {
        let d = dst_entry(Kind::File, 3, 500);
        for answer in [
            Some(ConflictChoice::Replace),
            Some(ConflictChoice::ReplaceIfNewer),
            Some(ConflictChoice::Resume),
            None,
        ] {
            let Decision::Ask(c) = decide(&file(10), Some(&d), true, answer, true, false) else {
                panic!("{answer:?} asks");
            };
            assert_eq!(c.choices, [ConflictChoice::KeepBoth, ConflictChoice::Skip]);
            assert!(!c.resumable);
            let Decision::Ask(c) = decide(
                &resolved(file(10), ConflictChoice::Replace),
                Some(&d),
                true,
                answer,
                true,
                false,
            ) else {
                panic!("{answer:?} after Replace asks");
            };
            assert_eq!(c.choices, [ConflictChoice::KeepBoth, ConflictChoice::Skip]);
        }
        let dir = dst_entry(Kind::Dir, 0, 500);
        let Decision::Ask(c) = decide(
            &plan_item("a/d", "b/d", Kind::Dir, 0),
            Some(&dir),
            true,
            Some(ConflictChoice::Merge),
            true,
            false,
        ) else {
            panic!("a folder onto itself asks");
        };
        assert_eq!(c.choices, [ConflictChoice::KeepBoth, ConflictChoice::Skip]);
        assert_eq!(
            build_conflict(&file(10), &d, true, true, false).choices,
            [ConflictChoice::KeepBoth, ConflictChoice::Skip]
        );
    }

    #[test]
    fn resume_is_offered_only_for_a_shorter_nonempty_prefix_on_capable_dest() {
        let ask = |dst_size: u64, can: bool| match decide(
            &file(10),
            Some(&dst_entry(Kind::File, dst_size, 0)),
            false,
            None,
            can,
            false,
        ) {
            Decision::Ask(c) => c.resumable,
            other => panic!("{other:?}"),
        };
        assert!(ask(5, true));
        assert!(!ask(5, false));
        assert!(!ask(0, true));
        assert!(!ask(10, true));
        assert!(!ask(11, true));
    }

    #[test]
    fn where_items_stay_a_replace_is_asked_again() {
        let d = dst_entry(Kind::File, 5, 500);
        let p = file(10);
        let Decision::Ask(c) = decide(&p, Some(&d), false, None, true, true) else {
            panic!("asked")
        };
        assert_eq!(c.choices, vec![ConflictChoice::KeepBoth, ConflictChoice::Skip]);
        assert!(c.add_only && !c.resumable);
        for choice in [
            ConflictChoice::Replace,
            ConflictChoice::ReplaceIfNewer,
            ConflictChoice::Resume,
        ] {
            let go = decide(&resolved(file(10), choice), Some(&d), false, None, true, true);
            assert!(matches!(go, Decision::Ask(_)), "{choice:?}");
        }
        let skip = decide(
            &resolved(file(10), ConflictChoice::Skip),
            Some(&d),
            false,
            None,
            true,
            true,
        );
        assert_eq!(skip, Decision::Skip);
        let dirs = decide(
            &resolved(plan_item("d", "d", Kind::Dir, 0), ConflictChoice::Replace),
            Some(&dst_entry(Kind::Dir, 0, 0)),
            false,
            None,
            true,
            true,
        );
        assert_eq!(dirs, proceed(false, false, true), "folders merge, adding only");
    }

    #[test]
    fn file_choices() {
        let d = dst_entry(Kind::File, 10, 500);
        let go = |c| decide(&resolved(file(10), c), Some(&d), false, None, true, false);
        assert_eq!(go(ConflictChoice::Replace), proceed(true, false, false));
        assert_eq!(go(ConflictChoice::Skip), Decision::Skip);
        assert_eq!(go(ConflictChoice::KeepBoth), Decision::KeepBoth);
        assert!(matches!(go(ConflictChoice::Merge), Decision::Ask(_)));
        assert!(matches!(go(ConflictChoice::Resume), Decision::Ask(_)));
    }

    #[test]
    fn replace_if_newer_compares_mtimes() {
        let newer = |dst_mtime: i64| {
            decide(
                &PlanItem {
                    mtime_ms: Some(10_000),
                    ..resolved(file(1), ConflictChoice::ReplaceIfNewer)
                },
                Some(&dst_entry(Kind::File, 1, dst_mtime)),
                false,
                None,
                false,
                false,
            )
        };
        assert_eq!(newer(8000), proceed(true, false, false));
        assert_eq!(newer(8001), Decision::Skip, "a card keeps steps of two seconds");
        assert_eq!(newer(10_000), Decision::Skip);
        assert_eq!(newer(20_000), Decision::Skip);
        let mut unknown = dst_entry(Kind::File, 1, 0);
        unknown.modified = None;
        let p = resolved(file(1), ConflictChoice::ReplaceIfNewer);
        assert_eq!(
            decide(&p, Some(&unknown), false, None, false, false),
            Decision::Skip
        );
    }

    #[test]
    fn resume_in_place() {
        let p = resolved(file(10), ConflictChoice::Resume);
        let d = dst_entry(Kind::File, 4, 0);
        assert_eq!(
            decide(&p, Some(&d), false, None, true, false),
            proceed(false, true, false)
        );
        assert!(matches!(
            decide(&p, Some(&d), false, None, false, false),
            Decision::Ask(_)
        ));
    }

    #[test]
    fn folders_merge_and_offer_their_own_choices() {
        let dir = plan_item("d", "d", Kind::Dir, 0);
        let d = dst_entry(Kind::Dir, 0, 0);
        let Decision::Ask(c) = decide(&dir, Some(&d), false, None, true, false) else {
            panic!()
        };
        assert_eq!(
            c.choices,
            vec![
                ConflictChoice::Merge,
                ConflictChoice::KeepBoth,
                ConflictChoice::Skip
            ]
        );
        for choice in [
            ConflictChoice::Merge,
            ConflictChoice::Replace,
            ConflictChoice::ReplaceIfNewer,
        ] {
            assert_eq!(
                decide(&resolved(dir.clone(), choice), Some(&d), false, None, true, false),
                proceed(false, false, true)
            );
        }
    }

    #[test]
    fn the_planner_and_a_running_transfer_offer_the_same_choices() {
        use crate::ops::conflict::{make_conflict, ConflictContext, Side};
        let sorted = |mut v: Vec<ConflictChoice>| {
            v.sort_by_key(|c| format!("{c:?}"));
            v
        };
        let kind = |dir: bool| if dir { Kind::Dir } else { Kind::File };
        let side = |is_dir, size, mtime| Side {
            is_dir,
            size: Some(size),
            mtime_ms: Some(mtime),
        };
        for (src_dir, dst_dir) in [(false, false), (true, true), (true, false), (false, true)] {
            let ran = build_conflict(
                &plan_item("x", "x", kind(src_dir), 10),
                &dst_entry(kind(dst_dir), 20, 500),
                false,
                false,
                false,
            );
            let planned = make_conflict(
                side(src_dir, 10, 1000),
                side(dst_dir, 20, 500),
                ConflictContext::default(),
            );
            assert_eq!(
                sorted(ran.choices),
                sorted(planned.choices),
                "{src_dir} {dst_dir}"
            );
        }
    }

    #[test]
    fn kind_mismatch_offers_only_keep_both_or_skip() {
        let d = dst_entry(Kind::Dir, 0, 0);
        let Decision::Ask(c) = decide(&file(1), Some(&d), false, None, true, false) else {
            panic!()
        };
        assert!(c.dst_is_dir && !c.src_is_dir);
        assert_eq!(c.choices, vec![ConflictChoice::KeepBoth, ConflictChoice::Skip]);
        assert!(matches!(
            decide(
                &resolved(file(1), ConflictChoice::Replace),
                Some(&d),
                false,
                None,
                true,
                false
            ),
            Decision::Ask(_)
        ));
        for choice in [ConflictChoice::ReplaceIfNewer, ConflictChoice::Merge] {
            assert!(matches!(
                decide(&resolved(file(1), choice), Some(&d), false, None, true, false),
                Decision::Ask(_)
            ));
        }
        let dir = plan_item("d", "d", Kind::Dir, 0);
        let f = dst_entry(Kind::File, 1, 0);
        let Decision::Ask(c) = decide(&dir, Some(&f), false, None, true, false) else {
            panic!()
        };
        assert!(c.src_is_dir && !c.dst_is_dir);
    }

    #[test]
    fn default_answer_applies_and_item_resolution_wins() {
        let d = dst_entry(Kind::File, 1, 0);
        assert_eq!(
            decide(
                &file(1),
                Some(&d),
                false,
                Some(ConflictChoice::Skip),
                false,
                false
            ),
            Decision::Skip
        );
        let p = resolved(file(1), ConflictChoice::KeepBoth);
        assert_eq!(
            decide(&p, Some(&d), false, Some(ConflictChoice::Skip), false, false),
            Decision::KeepBoth
        );
    }

    #[test]
    fn only_a_replaced_file_hands_on_its_permissions() {
        let plan = resolved(file(1), ConflictChoice::Replace);
        for (kind, permissions) in [(Kind::File, Some(0o755)), (Kind::Symlink, None)] {
            let mut dst = dst_entry(kind, 1, 1);
            dst.mode = Some(0o4755);
            let want = WriteMode {
                replace: true,
                permissions,
                ..WriteMode::default()
            };
            let got = decide(&plan, Some(&dst), false, None, false, false);
            assert_eq!(got, Decision::Proceed(want));
        }
    }
}
