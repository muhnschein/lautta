# SPDX-License-Identifier: LGPL-2.1-or-later

CARGO ?= cargo
HOST_FEATURES = --features netvfs-bridge-proto/fake
SDK_IMAGE ?= mirror.gcr.io/coderus/sailfishos-platform-sdk-aarch64:5.2.0.15@sha256:e5f7596d14502746b308c3dde36f65fc25d7f76c45a01acaed56a1f55b76f592
TARGET ?= SailfishOS-5.2.0.15-aarch64
export SDK_IMAGE TARGET

LUPDATE ?= lupdate
LRELEASE ?= lrelease
LUPDATE_ARGS = -silent -locations none -no-obsolete

.PHONY: translations translations-check comments-check waits-check cover-lanes-check changelog-check fuzz-pin-check shell-check qml-lint check fmt-check clippy doc test coverage mutants mutants-qt mutants-diff mutants-list mutants-paths rpm check-rpm clean

check: fmt-check comments-check waits-check cover-lanes-check changelog-check fuzz-pin-check shell-check qml-lint translations-check clippy doc test

comments-check:
	python3 tools/no_comments_test.py
	python3 tools/no_comments.py

waits-check:
	python3 tools/test_waits_test.py
	python3 tools/test_waits.py

cover-lanes-check:
	python3 tools/cover_lanes_test.py
	python3 tools/cover_lanes.py --check

changelog-check:
	python3 tools/changelog_test.py
	python3 tools/changelog.py --check

fuzz-pin-check:
	@pin() { grep -o 'muhnschein/netvfs", rev = "[0-9a-f]*"' "$$1"; }; \
	test -n "$$(pin Cargo.toml)" && test "$$(pin Cargo.toml)" = "$$(pin fuzz/Cargo.toml)" || \
		{ echo "fuzz-pin-check: fuzz/Cargo.toml pins another netvfs-bridge-proto than Cargo.toml"; exit 1; }

shell-check:
	@if command -v shellcheck >/dev/null 2>&1; then \
		git grep -lE '^#!/(usr/)?bin/(env )?(ba)?sh' -- ':!third_party' ':!tests/qml/host/fixtures' | xargs shellcheck; \
	elif [ -n "$$GITHUB_ACTIONS" ]; then \
		echo "shell-check: FAIL (shellcheck not installed)"; exit 1; \
	else \
		echo "shell-check: SKIP (shellcheck not installed)"; \
	fi

qml-lint:
	@if command -v qmllint >/dev/null 2>&1; then \
		git ls-files -z '*.qml' '*.js' ':!third_party' | xargs -0 qmllint; \
	elif [ -n "$$GITHUB_ACTIONS" ]; then \
		echo "qml-lint: FAIL (qmllint not installed)"; exit 1; \
	else \
		echo "qml-lint: SKIP (qmllint not installed)"; \
	fi

fmt-check:
	$(CARGO) fmt --all -- --check

clippy:
	$(CARGO) clippy --locked --workspace --all-targets $(HOST_FEATURES) -- -D warnings

doc:
	RUSTDOCFLAGS="-D warnings" $(CARGO) doc --locked --workspace --no-deps $(HOST_FEATURES)

test:
	@if command -v cargo-nextest >/dev/null 2>&1; then \
		QT_QPA_PLATFORM=offscreen $(CARGO) nextest run --workspace $(HOST_FEATURES); \
	else \
		echo "test: cargo-nextest not installed, running cargo test (install-host-deps.sh nextest)"; \
		QT_QPA_PLATFORM=offscreen $(CARGO) test --workspace $(HOST_FEATURES); \
	fi
	$(CARGO) test --workspace --doc $(HOST_FEATURES)

coverage:
	mkdir -p coverage
	QT_QPA_PLATFORM=offscreen $(CARGO) llvm-cov --workspace $(HOST_FEATURES) --lcov --output-path coverage/lcov.info
	python3 -m coverage run --data-file=coverage/python.data --include='tools/*' tools/no_comments_test.py
	python3 -m coverage run --append --data-file=coverage/python.data --include='tools/*' tools/test_waits_test.py
	python3 -m coverage run --append --data-file=coverage/python.data --include='tools/*' tools/cover_lanes_test.py
	python3 -m coverage run --append --data-file=coverage/python.data --include='tools/*' tools/changelog_test.py
	python3 -m coverage xml --data-file=coverage/python.data -o coverage/python.xml

MUTANTS_SHARD ?= 0/1
MUTANTS_DIFF ?= mutants.diff
MUTANTS_PATHS = crates/lautta-core/src crates/lautta-pdf/src
MUTANTS_KNOWN_MISSES =
MUTANTS_QT_KNOWN_MISSES =
MUTANTS_COMMON = --no-shuffle -j 2 --timeout 300 --test-tool nextest
MUTANTS_ARGS = $(MUTANTS_COMMON) -p lautta-core -p lautta-pdf
MUTANTS_TEST_ARGS = --max-fail=1:immediate
MUTANTS_TIMEOUTS_ONLY = status=$$?; [ $$status -eq 3 ] && [ ! -s mutants.out/missed.txt ]

mutants:
	CARGO_PROFILE_DEV_DEBUG=none $(CARGO) mutants $(MUTANTS_ARGS) $(addprefix -e ,$(MUTANTS_KNOWN_MISSES)) --shard $(MUTANTS_SHARD) -- $(MUTANTS_TEST_ARGS) || { $(MUTANTS_TIMEOUTS_ONLY); }

mutants-qt:
	CARGO_PROFILE_DEV_DEBUG=none QT_QPA_PLATFORM=offscreen $(CARGO) mutants $(MUTANTS_COMMON) -p lautta-qt $(HOST_FEATURES) $(addprefix -e ,$(MUTANTS_QT_KNOWN_MISSES)) --shard $(MUTANTS_SHARD) -- $(MUTANTS_TEST_ARGS) || { $(MUTANTS_TIMEOUTS_ONLY); }

mutants-diff:
	CARGO_PROFILE_DEV_DEBUG=none $(CARGO) mutants $(MUTANTS_ARGS) --in-diff $(MUTANTS_DIFF) --shard $(MUTANTS_SHARD) -- $(MUTANTS_TEST_ARGS) || { $(MUTANTS_TIMEOUTS_ONLY); }

mutants-list:
	@$(CARGO) mutants $(MUTANTS_ARGS) --in-diff $(MUTANTS_DIFF) --list

mutants-paths:
	@echo $(MUTANTS_PATHS)

rpm:
	./tools/ci/build-rpm.sh

check-rpm:
	./tools/ci/check-rpm.sh

translations:
	$(LUPDATE) $(LUPDATE_ARGS) qml -ts translations/*.ts
	python3 tools/english-plurals.py fill < translations/harbour-lautta.ts > $${TMPDIR:-/tmp}/lautta-ts-filled.ts
	mv $${TMPDIR:-/tmp}/lautta-ts-filled.ts translations/harbour-lautta.ts

translations-check:
	LUPDATE="$(LUPDATE) $(LUPDATE_ARGS)" LRELEASE="$(LRELEASE)" ./tools/translations-check.sh

clean:
	$(CARGO) clean
	rm -rf coverage mutants.out* RPMS prebuilt build-sdk-cross
