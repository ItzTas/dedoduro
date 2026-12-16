.PHONY: check test deny up down

check:
	cargo fmt --all --check
	cargo clippy --workspace --all-targets --all-features -- -D warnings
	cargo test --workspace

test:
	cargo test --workspace

# The CLI is left out: its keyring dependency pulls in unmaintained zbus crates that the server image never ships.
deny:
	cargo deny --exclude dedoduro-cli check advisories

up:
	docker compose up -d --wait

down:
	docker compose down
