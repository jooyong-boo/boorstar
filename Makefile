.PHONY: run verify-quick package install
run:
	cargo run --locked

verify-quick:
	cargo fmt --check
	cargo clippy --locked --all-targets -- -D warnings
	cargo test --locked --no-default-features --test acceptance handles_large_stdin_timeout_and_unknown_settings -- --exact
	cargo test --locked --no-default-features --test acceptance changing_models_preserves_external_repo_edits -- --exact
	cargo test --locked --no-default-features --test install -- --test-threads=1
	PYTHONDONTWRITEBYTECODE=1 python3 tests/test_install.py
	PYTHONDONTWRITEBYTECODE=1 python3 tests/test_device_history.py
	PYTHONDONTWRITEBYTECODE=1 python3 tests/test_repo_connection.py
	PYTHONDONTWRITEBYTECODE=1 python3 tests/test_memory_status.py MemoryStatus

package:
	sh tools/package-macos.sh

# 앱 목록(Launchpad·Spotlight)에 보이도록 /Applications 에 설치한다. 기존 앱은 교체한다.
INSTALL_DIR ?= /Applications
install: package
	rm -rf "$(INSTALL_DIR)/Boorstar.app"
	ditto dist/Boorstar.app "$(INSTALL_DIR)/Boorstar.app"
	python3 tools/check-public.py "$(INSTALL_DIR)/Boorstar.app"
	@echo "설치: $(INSTALL_DIR)/Boorstar.app"
