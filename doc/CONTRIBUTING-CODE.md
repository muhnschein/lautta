# Code conventions

What Lautta is: `PROJECT.md`. UI: `design/STYLE.md` = Silica style kit for design canvas; artboards live outside repo.

## Toolchain

- Rust **1.95** everywhere (`rust-toolchain.toml`). 5.2 SDK target ships rustc 1.75, so RPM's binary is cross-built with host cargo against SDK's gcc, Qt, sysroot (`tools/ci/lift-sdk.sh`, `tools/ci/cross-build.sh`); `mb2` only packages it.
- `Cargo.lock` from current stable cargo honouring `.cargo/config.toml`'s `incompatible-rust-versions = "fallback"`: `cargo +stable update -p <crate>` / `cargo +stable generate-lockfile`. No crate newer than workspace `rust-version` allows.
- New dependencies: pure Rust preferred; native links only to Harbour's allowed libraries (`PROJECT.md` "Platform").
- `deny.toml` (cargo-deny): no advisory or yanked crate in `Cargo.lock`, licences beyond MIT, Apache-2.0, BSD-3-Clause named per crate, one version per crate, crates.io and netvfs git only; ignored advisory or second version only with `reason`. CI job "Rust supply chain (cargo-deny)" on every PR and push to `main`; advisories again weekly (`scheduled.yml`). Local: `cargo deny --locked check` (cargo-deny 0.20.2).
- RPM reproducible: same commit, same RPM, byte for byte. No build path, time or host reaches it; every input pinned (SDK image by digest, `rust-toolchain.toml`, `Cargo.lock`). CI job "RPM rebuilds byte for byte" runs `tools/verify-rpm.sh` only in hand-started CI runs, required before a release (`VERIFYING.md`).

## Rules

- `make check` passes: `cargo fmt --check`, clippy with all of `clippy::all` denied, host tests.
- No `unwrap()`/`expect()`/`panic!` outside tests: clippy `unwrap_used`, `expect_used`, `panic` denied in every crate (`Cargo.toml` lints; `#[cfg(test)]` and `#[test]` code exempt via `clippy.toml`, files in `crates/*/tests/` via `#![allow]` in line 2). One that cannot fire: `expect()` whose message says why, `#[allow(clippy::expect_used)]` on its function. Return `lautta_core::Error` (`crate::error`) with right `ErrorKind`.
- `unsafe` only in `lautta-core::sys` and `lautta-qt`.
- Unit tests in `#[cfg(test)] mod tests`; cross-module behaviour in `crates/<crate>/tests/`. Tests bite: CI runs `cargo-mutants` on changed lines of `lautta-core` and `lautta-pdf` per PR (about 40 mutants a job, at most 12 jobs; `make mutants-diff MUTANTS_DIFF=<file>` locally), and every other Saturday (even ISO weeks, about a day of runner time; workflow Mutation; by hand: `crates`, `shards: [3,5]` runs only those again) on all of `lautta-core`, `lautta-pdf` and `lautta-qt` but files with known survivors (`MUTANTS_KNOWN_MISSES`, `MUTANTS_QT_KNOWN_MISSES` in `Makefile`; whole run: `make mutants MUTANTS_KNOWN_MISSES=`). File down to zero survivors → off its list; `mutation.yml` shard counts keep about 150 mutants per shard. CI runs mutants under `tools/ci/memory-cap.sh 12G` (systemd scope, no swap): mutant whose test loops while allocating gets its test killed and counts as caught; without cap it takes runner down, shard lost. Timeout (test hangs under mutant) counts as caught too: `make mutants*` fail only on missed mutants or failed baseline (cargo-mutants exit 3 hides missed ones, so `mutants.out/missed.txt` decides). New code ≥ 90 % line coverage (Sonar gates 80 %).
- Fuzzing: `fuzz/` = cargo-fuzz targets for readers of hostile bytes (archives, images, audio tags, text, MP4 boxes, PDF), seeds in `fuzz/seeds/`; panics follow app's rule (`panics::abort_outside_catch`). `tools/ci/fuzz.sh SECONDS [K/N]` (nightly, installs cargo-fuzz). CI `fuzz.yml`: 60 s per target on PRs touching core or PDF, 15 min Tuesday and Friday; corpus minimized (`cargo fuzz cmin`) and kept in actions cache per shard, scheduled and manual runs save it, every run restores it (cache dropped after 7 days unused, hence twice weekly); reproducers as artifact. New reader of file or server bytes → new target. `write_ops` = random sequences of what pages call (copy, move, rename, delete, restore, compress, extract, pause, resume, cancel, retry, conflict answers) on temp home plus fake bridge, 4 bytes per step; after each sequence: no file lost, no temporary left, item marked done in place with source's bytes. One temporary may stay: that of an upload cancelled or paused while running, once app asked server to remove it (fake bridge stores a cut upload's bytes after that removal; servers that write through an open handle don't). Folder still holding a temporary is no source for next step: app may be removing it (transfer reads as cancelled before its temporary is gone). It runs with `-detect_leaks=0` (app threads outlive one input, leak check would run every input twice) and `-entropic=0` (thread timing makes nearly every run look new, entropic bookkeeping then costs 6x); for same reason its corpus is not kept, every run starts from `fuzz/seeds/write_ops`. Its `netvfs-bridge-proto` pin = `Cargo.toml`'s (`make check` compares).
- Sonar gates: cognitive complexity ≤ 15, no duplicated blocks, no commented-out code, no TODO, no empty function.
- CodeQL (`codeql.yml`) scans shipped code only: no `cfg(test)`, default features, no `crates/*/tests`, no `third_party` (`.github/codeql/codeql-config.yml`, `codeql-config-rust.yml`). `rust/access-invalid-pointer` is our copy (`.github/codeql/rust-queries`): silent on `#[derive(QObject)]` signal offsets (`&(*null).field`, reads no memory); its query test (`rust-queries-tests`, planted bugs) runs in same job on `main`, weekly, and in PRs touching `.github/codeql/` or `codeql.yml` (`tools/ci/codeql-query-tests.sh`). Every PR analyses every language: ruleset's code scanning rule blocks a PR missing a configuration `main` has. Finding → fix, or dismiss with reason.
- Paths and names are bytes (`VPath`, `Vec<u8>`); lossy decoding only at display edge. Never log secrets or file contents; paths and host names only at `debug`.
- Blocking file system calls in `tokio::task::spawn_blocking`. Database only through `crate::db::Db` (`Mutex<rusqlite::Connection>`), only from blocking contexts.
- SPDX `// SPDX-License-Identifier: LGPL-2.1-or-later` as line 1 of every source file (`#` in shell, Python, Makefile, YAML, TOML; line 2 after a shebang). Third-party code keeps own licence and headers: `third_party/` (crates), `qml/components/viewers/gallery/` (Jolla Gallery viewer, BSD-3-Clause); `LAUTTA.md` beside it says origin and changes.
- No code comments: AGENTS.md "Comments and docs".
- Strings: `qsTrId("lautta-…")` with `//%` engineering English. Count in text = one plural string with `%n`, called `qsTrId(id, n)`: never "(s)", never separate id for "1 item". `make translations` refreshes all `translations/*.ts`, adds English singular of new plurals: read printed pairs, write singular by hand where it cannot tell. Then fill every language catalogue: `doc/TRANSLATING.md`. `make check` fails on gap.

## Layout

```
crates/lautta-core           no Qt; providers, operations, transfers, persistence
crates/lautta-pdf            PDF parsing, rendering, text (hayro)
crates/lautta-qt             qmetaobject models/facades, C++ glue (SailfishApp, MediaSource)
crates/harbour-lautta        binary (exported C main)
qml/                         pages/, components/, dialogs/, viewers/, cover/
```

Shared core types: `Error`/`ErrorKind` (error.rs), `VPath` (vpath.rs), `Entry`/`Kind`/`EntryFlags`/`Capabilities`/`cap::*` (entry.rs), `Uri`/`LocationId` (uri.rs), `Db` (db.rs), `AppPaths` (paths.rs), `Provider`/`ReadHandle`/`ProviderResolver` (provider/mod.rs), `Plan`/`PlanItem`/`Conflict`/`ConflictChoice`/`OperationKind` (ops/mod.rs).
