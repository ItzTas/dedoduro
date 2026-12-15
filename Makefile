.PHONY: check test up down

check:
	cargo fmt --all --check
	cargo clippy --workspace --all-targets --all-features -- -D warnings
	cargo test --workspace

test:
	cargo test --workspace

up:
	docker compose up -d --wait

down:
	docker compose down
