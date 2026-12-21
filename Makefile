.PHONY: build test fmt lint check check-evidence clean python-test check-formatting lint-python hygiene

# Build the ProcureSettle Soroban contract.
build:
	stellar contract build --locked --package procuresettle

# Run all Rust workspace tests.
test:
	cargo test --workspace --locked

# Verify Rust formatting without modifying files.
fmt:
	cargo fmt --all -- --check

# Run strict Clippy checks across all workspace targets.
lint:
	cargo clippy --workspace --all-targets --locked -- -D warnings

# Run the standard development checks.
check: fmt lint test check-evidence

# Verify evidence bundle checksums.
check-evidence:
	python3 scripts/verify-evidence-checksums.py

python-test:
	python3 -m unittest discover -s tests -v

check-formatting:
	bash scripts/check-formatting.sh

lint-python:
	./scripts/lint-python.sh

hygiene:
	./scripts/check-repo-hygiene.sh

# Remove generated Cargo build artifacts.
clean:
	cargo clean
