# SPDX-License-Identifier: LGPL-2.1-or-later

CARGO ?= cargo
HOST_FEATURES = --features netvfs-bridge-proto/fake
SDK_IMAGE ?= mirror.gcr.io/coderus/sailfishos-platform-sdk-aarch64:5.2.0.15@sha256:e5f7596d14502746b308c3dde36f65fc25d7f76c45a01acaed56a1f55b76f592
TARGET ?= SailfishOS-5.2.0.15-aarch64
export SDK_IMAGE TARGET

LUPDATE ?= lupdate
LRELEASE ?= lrelease
LUPDATE_ARGS = -silent -locations none -no-obsolete

.PHONY: translations translations-check comments-check waits-check cover-lanes-check changelog-check fuzz-pin-check check fmt-check clippy test coverage mutants mutants-qt mutants-diff mutants-paths clippy-report rpm check-rpm clean

check: fmt-check comments-check waits-check cover-lanes-check changelog-check fuzz-pin-check translations-check clippy test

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

fmt-check:
	$(CARGO) fmt --all -- --check

clippy:
	$(CARGO) clippy --workspace --all-targets $(HOST_FEATURES) -- -D warnings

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

clippy-report:
	mkdir -p coverage
	$(CARGO) clippy --workspace --all-targets $(HOST_FEATURES) --message-format=json > coverage/clippy.json

MUTANTS_SHARD ?= 0/1
MUTANTS_DIFF ?= mutants.diff
MUTANTS_PATHS = crates/lautta-core/src crates/lautta-pdf/src
MUTANTS_KNOWN_MISSES = crates/lautta-core/src/app.rs \
	crates/lautta-core/src/app_checksum.rs \
	crates/lautta-core/src/app_home.rs \
	crates/lautta-core/src/app_index.rs \
	crates/lautta-core/src/app_operations.rs \
	crates/lautta-core/src/app_search.rs \
	crates/lautta-core/src/app_transfers.rs \
	crates/lautta-core/src/app_viewers.rs \
	crates/lautta-core/src/bridge/client.rs \
	crates/lautta-core/src/bridge/link.rs \
	crates/lautta-core/src/bridge/registry.rs \
	crates/lautta-core/src/bridge/session.rs \
	crates/lautta-core/src/bridge/socket_watch.rs \
	crates/lautta-core/src/compress.rs \
	crates/lautta-core/src/compress/zipstream.rs \
	crates/lautta-core/src/dircache.rs \
	crates/lautta-core/src/entry.rs \
	crates/lautta-core/src/error.rs \
	crates/lautta-core/src/index/crawl.rs \
	crates/lautta-core/src/index/store.rs \
	crates/lautta-core/src/listing.rs \
	crates/lautta-core/src/locations.rs \
	crates/lautta-core/src/mime.rs \
	crates/lautta-core/src/ops/mod.rs \
	crates/lautta-core/src/ops/names.rs \
	crates/lautta-core/src/pdf_pages.rs \
	crates/lautta-core/src/powersave.rs \
	crates/lautta-core/src/preview/audio.rs \
	crates/lautta-core/src/preview/boxes.rs \
	crates/lautta-core/src/preview/exif.rs \
	crates/lautta-core/src/preview/markdown.rs \
	crates/lautta-core/src/preview/svg.rs \
	crates/lautta-core/src/preview/text.rs \
	crates/lautta-core/src/provider/archive.rs \
	crates/lautta-core/src/provider/archive/blocks.rs \
	crates/lautta-core/src/provider/archive/sevenz.rs \
	crates/lautta-core/src/provider/archive/tarfmt.rs \
	crates/lautta-core/src/provider/archive/zipdir.rs \
	crates/lautta-core/src/provider/local/copy.rs \
	crates/lautta-core/src/provider/local/entries.rs \
	crates/lautta-core/src/provider/local/leftovers.rs \
	crates/lautta-core/src/provider/local/mod.rs \
	crates/lautta-core/src/provider/memory.rs \
	crates/lautta-core/src/provider/mod.rs \
	crates/lautta-core/src/provider/netvfs.rs \
	crates/lautta-core/src/room.rs \
	crates/lautta-core/src/scan/detect.rs \
	crates/lautta-core/src/scan/warp.rs \
	crates/lautta-core/src/search.rs \
	crates/lautta-core/src/sys.rs \
	crates/lautta-core/src/thumbs.rs \
	crates/lautta-core/src/thumbs_embedded.rs \
	crates/lautta-core/src/thumbs_pdf.rs \
	crates/lautta-core/src/transfer/engine.rs \
	crates/lautta-core/src/transfer/exec.rs \
	crates/lautta-core/src/trash.rs \
	crates/lautta-core/src/uri.rs \
	crates/lautta-core/src/vpath.rs \
	crates/lautta-core/src/workcopy.rs \
	crates/lautta-core/src/zipcrypto.rs \
	crates/lautta-pdf/src/sample.rs
MUTANTS_QT_KNOWN_MISSES = crates/lautta-qt/src/app.rs \
	crates/lautta-qt/src/directory/model.rs \
	crates/lautta-qt/src/directory/path.rs \
	crates/lautta-qt/src/directory/picker.rs \
	crates/lautta-qt/src/home/bridge.rs \
	crates/lautta-qt/src/home/favourites.rs \
	crates/lautta-qt/src/home/layout.rs \
	crates/lautta-qt/src/home/locations.rs \
	crates/lautta-qt/src/home/mod.rs \
	crates/lautta-qt/src/home/recents.rs \
	crates/lautta-qt/src/home/textthumb.rs \
	crates/lautta-qt/src/json.rs \
	crates/lautta-qt/src/lib.rs \
	crates/lautta-qt/src/operations/singleton.rs \
	crates/lautta-qt/src/operations/trash.rs \
	crates/lautta-qt/src/runtime.rs \
	crates/lautta-qt/src/search/index_info.rs \
	crates/lautta-qt/src/search/search_model.rs \
	crates/lautta-qt/src/search/storage.rs \
	crates/lautta-qt/src/search/testsupport.rs \
	crates/lautta-qt/src/transfers/events.rs \
	crates/lautta-qt/src/transfers/items.rs \
	crates/lautta-qt/src/transfers/list.rs \
	crates/lautta-qt/src/transfers/singleton.rs \
	crates/lautta-qt/src/viewers/audio.rs \
	crates/lautta-qt/src/viewers/docs.rs \
	crates/lautta-qt/src/viewers/exif.rs \
	crates/lautta-qt/src/viewers/images.rs \
	crates/lautta-qt/src/viewers/media.rs \
	crates/lautta-qt/src/viewers/pdf.rs \
	crates/lautta-qt/src/viewers/tools.rs
MUTANTS_COMMON = --no-shuffle -j 2 --timeout 300 --test-tool nextest
MUTANTS_ARGS = $(MUTANTS_COMMON) -p lautta-core -p lautta-pdf
MUTANTS_TEST_ARGS = --max-fail=1:immediate

mutants:
	CARGO_PROFILE_DEV_DEBUG=none $(CARGO) mutants $(MUTANTS_ARGS) $(addprefix -e ,$(MUTANTS_KNOWN_MISSES)) --shard $(MUTANTS_SHARD) -- $(MUTANTS_TEST_ARGS)

mutants-qt:
	CARGO_PROFILE_DEV_DEBUG=none QT_QPA_PLATFORM=offscreen $(CARGO) mutants $(MUTANTS_COMMON) -p lautta-qt $(HOST_FEATURES) $(addprefix -e ,$(MUTANTS_QT_KNOWN_MISSES)) --shard $(MUTANTS_SHARD) -- $(MUTANTS_TEST_ARGS)

mutants-diff:
	CARGO_PROFILE_DEV_DEBUG=none $(CARGO) mutants $(MUTANTS_ARGS) --in-diff $(MUTANTS_DIFF) -- $(MUTANTS_TEST_ARGS)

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
