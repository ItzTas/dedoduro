.PHONY: check test deny up down

check:
	cargo fmt --all --check
	cargo clippy --workspace --all-targets --all-features -- -D warnings
	cargo test --workspace

test:
	cargo test --workspace

deny:
	cargo deny check advisories

up:
	docker compose up -d --wait postgres seaweedfs
	docker compose run --rm seaweedfs-init

down:
	docker compose down
