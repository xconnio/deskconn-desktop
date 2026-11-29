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
# Each app's snap is described in a snap/ folder beside its code, as apps/deskconn-terminal/snap.
# Snapcraft only looks for that description in a snap/ folder at the top of the folder it builds,
# and the build can only see inside that folder, though an app needs the whole workspace to build.
# So each snap is built from a copy of the repository, in snap-build/<app>, with the app's snap/
# folder put at the top. The copy is kept, with what snapcraft built in it, so the next build
# starts from there, and only what's changed since is copied over.
#
# snapcraft runs with --verbosity debug, to show all it does: a failed build then says why.

SNAP_BUILD := snap-build
# Not copied: the copies themselves, and what builds leave behind, cargo's and snapcraft's.
SNAP_SKIP := --exclude=/$(SNAP_BUILD) --exclude=/target --exclude=/parts --exclude=/stage \
	--exclude=/prime --exclude=/.snapcraft --exclude='/*.snap'

# $(call snap,<app>) copies the repository to snap-build/<app>, with the app's snap/ at its top,
# builds the snap there, and moves it here.
define snap
	mkdir -p $(SNAP_BUILD)/$(1)
	rsync -a --delete $(SNAP_SKIP) --exclude=/snap ./ $(SNAP_BUILD)/$(1)/
	rsync -a --delete apps/$(1)/snap/ $(SNAP_BUILD)/$(1)/snap/
	cd $(SNAP_BUILD)/$(1) && snapcraft pack --verbosity debug
	mv $(SNAP_BUILD)/$(1)/$(1)_*.snap .
endef

snap-terminal:
	$(call snap,deskconn-terminal)

snap-desktop:
	$(call snap,deskconn-desktop)

clean:
	cargo clean

.PHONY: run desktop test test-daemon check release snap-terminal snap-desktop clean
