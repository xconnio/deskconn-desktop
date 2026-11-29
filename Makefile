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

# A snap, with snapcraft.
snap:
	snapcraft pack

clean:
	cargo clean

.PHONY: run desktop test test-daemon check release snap clean
