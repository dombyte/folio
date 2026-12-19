# Entry points for contributors and CI. `make check` is the gate before every merge.
.PHONY: check fmt fmt-check lint test deny licenses licenses-check dev build cksumvfs release install-desktop clean e2e

check: fmt-check lint test deny licenses-check

fmt:
	cargo fmt --all

fmt-check:
	cargo fmt --all --check

lint:
	cargo clippy --workspace --all-targets -- -D warnings

# Includes the 100-run crash loop (~25 s).
test:
	cargo test --workspace

# Advisories need network access to the RustSec database.
deny:
	cargo deny check

# Third-party notices for the app and every package; after every dependency change.
# Needs cargo-about: cargo install cargo-about --version 0.9.3 --locked --features cli
licenses:
	packaging/licenses.sh
	packaging/check-licenses.sh

# Like `licenses`, but fails when the notices were out of date (they are regenerated either way).
licenses-check:
	@old=$$(mktemp) && trap 'rm -f "$$old"' EXIT && cp crates/app/assets/licenses.txt "$$old" && \
	  $(MAKE) licenses && { cmp -s "$$old" crates/app/assets/licenses.txt || \
	  { echo "error: licenses.txt was out of date and is now regenerated; commit it" >&2; exit 1; }; }

# The app with Slint's MCP server on http://127.0.0.1:8080/mcp (no authentication: dev only), beside a
# fake-data workspace under target/dev/. SLINT_BACKEND=headless runs it without a display.
# `make dev ARGS=--gallery` shows the component gallery.
dev:
	cargo run -q -p folio-workflow --example dev_workspace
	FOLIO_CONFIG=$(CURDIR)/target/dev/config SLINT_EMIT_DEBUG_INFO=1 SLINT_MCP_PORT=8080 cargo run -p folio --features slint/mcp -- $(ARGS)

# The real app, headless, against made-up workspaces in a temporary folder (Linux; needs Python 3).
e2e:
	python3 e2e/run.py

# After a SQLite update: the checksum source of the same version.
cksumvfs:
	packaging/cksumvfs.sh

# The version of local builds is dev-<commit>; ".dirty" marks uncommitted changes.
COMMIT = $(shell git describe --always --dirty=.dirty --exclude='*')

# Local build with thin LTO, much faster. CI and `make release` keep the fat LTO of Cargo.toml.
build:
	FOLIO_VERSION=dev-$(COMMIT) CARGO_PROFILE_RELEASE_LTO=thin CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 cargo build --release

# Every Linux and Windows package from one x86_64 Linux machine, in a container (podman, or
# CONTAINER=docker), into dist/. macOS and the published packages come from the release workflow.
release:
	packaging/release.sh $(COMMIT)

# Linux: Wayland takes the taskbar icon from the .desktop file named like the app id ("folio"),
# never from the window. Registers the release build for the current user.
ICONS := crates/app/assets/icons/linux
install-desktop:
	cargo build --release -p folio
	mkdir -p ~/.local/share/applications ~/.local/share/icons/hicolor
	cp -r $(ICONS)/hicolor/. ~/.local/share/icons/hicolor/
	cp -r $(ICONS)/scalable ~/.local/share/icons/hicolor/
	sed 's|^Exec=.*|Exec=$(CURDIR)/target/release/folio|' $(ICONS)/folio.desktop > ~/.local/share/applications/folio.desktop

clean:
	cargo clean
