run:
	cargo run -p deskconn-terminal

desktop:
	cargo run -p deskconn-desktop

test:
	cargo test --workspace

# Needs a running, signed-in deskconn daemon.
test-daemon:
	cargo test --workspace -- --ignored

check:
	cargo fmt --check
	cargo clippy --workspace --all-targets -- -D warnings

release:
	cargo build --workspace --release

# The snaps.
#
# Snapcraft doesn't build the apps: building them in its container, from nothing each time, took
# too long. Each app is built here, as it is for running, and snapcraft packs that build, with the
# libraries it needs. A snap's base is core26, which is Ubuntu 26.04, so the apps are to be built
# on Ubuntu 26.04 for their snaps, or older: built against a newer C library than core26's, an app
# won't start in its snap, so make stops before packing it, reading what the app needs from its
# symbols, with objdump. They're built without the RUSTFLAGS of the environment or of cargo's
# configuration, as -C target-cpu=native, for the snaps to run on any machine.
#
# SNAP_BINARIES=<folder> packs the apps built already, <folder>/<app>, rather than building them:
# CI builds them once, and makes their snaps on another machine. How they were built, flags and
# all, is then up to whoever built them.
#
# Snapcraft only takes a project from the folder it runs in, with the project's description in a
# snap/ folder at its top, and its container sees only that folder. So each snap is made in a
# folder of its own, snap-build/<app>, holding only what's in the snap: the app's snap/ folder,
# its build, its icon, and its version. What snapcraft leaves in it, building on this machine
# rather than in a container, is kept, for it to start from what it did before.
#
# A snap's version is the apps', from the workspace's Cargo.toml, with the commit after it unless
# the commit is tagged v<version>. Uncommitted changes, new files included, add -dirty to it.
# SNAP_VERSION=<version> gives it outright, as CI does for a release, which is tagged only once
# it's built. make writes it in the copy of the app's snapcraft.yaml that snapcraft builds from:
# set in a part instead, with craftctl, a build after another fails, as snapcraft then finds it
# set already.
#
# snapcraft runs with --verbosity debug, to show all it does: a failed build then says why.
# SNAPCRAFT and SNAPCRAFT_ARGS change how it's run: CI packs on an Ubuntu 26.04 machine of its own,
# with SNAPCRAFT="sudo snapcraft" SNAPCRAFT_ARGS=--destructive-mode, rather than in a container for
# each snap, so what the GNOME extension installs is installed once for both.

SNAP_BUILD := snap-build
# core26's C library: an app built against a newer one won't start in its snap.
SNAP_GLIBC := 2.43
SNAP_BINARIES ?=
SNAP_VERSION ?=
SNAPCRAFT ?= snapcraft
SNAPCRAFT_ARGS ?=

# The app as built, to pack.
snap_binary = $(if $(SNAP_BINARIES),$(SNAP_BINARIES)/$(1),target/release/$(1))

# $(call snap,<app>) builds the app, unless it's built already, makes its snap in
# snap-build/<app>, and moves the snap here.
define snap
	$(if $(SNAP_BINARIES),,RUSTFLAGS= CARGO_ENCODED_RUSTFLAGS= cargo build --release --locked -p $(1))
	@symbols=$$(objdump -T $(call snap_binary,$(1))) || exit 1; \
	glibc=$$(echo "$$symbols" | grep -o 'GLIBC_[0-9.]*' | cut -d _ -f 2 | sort -V | tail -n 1); \
	if [ -z "$$glibc" ]; then \
		echo "Found no C library version that $(1) needs, with objdump." >&2; \
		exit 1; \
	fi; \
	if [ "$$(printf '%s\n' "$$glibc" $(SNAP_GLIBC) | sort -V | tail -n 1)" != $(SNAP_GLIBC) ]; then \
		echo "$(1) needs C library $$glibc, newer than core26's, $(SNAP_GLIBC):" \
			"build it on Ubuntu 26.04 or older." >&2; \
		exit 1; \
	fi
	mkdir -p $(SNAP_BUILD)/$(1)
	find $(SNAP_BUILD)/$(1) -mindepth 1 -maxdepth 1 -not -name parts -not -name stage \
		-not -name prime -not -name .snapcraft -exec rm -rf {} +
	mkdir -p $(SNAP_BUILD)/$(1)/app/bin
	cp -r apps/$(1)/snap $(SNAP_BUILD)/$(1)/snap
	install -m 755 $(call snap_binary,$(1)) $(SNAP_BUILD)/$(1)/app/bin/$(1)
	cp apps/$(1)/assets/icon.png $(SNAP_BUILD)/$(1)/icon.png
	version='$(SNAP_VERSION)'; \
	if [ -z "$$version" ]; then \
		version=$$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"$$/\1/p' Cargo.toml); \
		if [ -z "$$version" ]; then \
			echo "Found no version in Cargo.toml's [workspace.package]." >&2; \
			exit 1; \
		fi; \
		if [ -z "$$(git tag --points-at HEAD --list "v$$version")" ]; then \
			version="$$version+$$(git rev-parse HEAD | cut -c 1-7)"; \
		fi; \
		if [ -n "$$(git status --porcelain -- . $(if $(SNAP_BINARIES),':!$(SNAP_BINARIES)'))" ]; then \
			version="$$version-dirty"; \
		fi; \
	fi; \
	sed -i "s/^version: set-by-make$$/version: '$$version'/" $(SNAP_BUILD)/$(1)/snap/snapcraft.yaml; \
	grep -qx "version: '$$version'" $(SNAP_BUILD)/$(1)/snap/snapcraft.yaml
	cd $(SNAP_BUILD)/$(1) && $(SNAPCRAFT) pack --verbosity debug $(SNAPCRAFT_ARGS)
	mv $(SNAP_BUILD)/$(1)/$(1)_*.snap .
endef

snap-terminal:
	$(call snap,deskconn-terminal)

snap-desktop:
	$(call snap,deskconn-desktop)

clean:
	cargo clean

.PHONY: run desktop test test-daemon check release snap-terminal snap-desktop clean
