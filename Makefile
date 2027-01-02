# SCU-LAN10 Client — common developer tasks.
#
# The native desktop app and the browser (WebAssembly) app share one codebase;
# these targets wrap the cargo and wasm-bindgen invocations.

SHELL := /bin/bash
CARGO ?= cargo
APP := scu-app
WEB_DIR := app/dist
DIST_DIR ?= dist
PORT ?= 8080
UNAME_S := $(shell uname -s)
# Wayland's GlobalShortcuts portal attributes shortcuts to an app id, which the
# portal resolves from a matching desktop entry. Keep these in sync with
# APP_ID in app/src/hotkeys.rs.
DESKTOP_ID := com.fabiojvalente.scu-app
DESKTOP_DIR ?= $(HOME)/.local/share/applications
APP_BIN := $(CURDIR)/target/release/$(APP)
APP_ICON := $(CURDIR)/static/icon.png
DESKTOP_TEMPLATE := static/$(DESKTOP_ID).desktop.in

.DEFAULT_GOAL := help

.PHONY: help native desktop run bridge rigctld web web-trunk serve test fmt lint clean check-macos app dmg

help: ## Show this help
	@printf "SCU-LAN10 Client targets:\n\n"
	@grep -E '^[a-zA-Z_-]+:.*?## .*$$' $(MAKEFILE_LIST) \
		| awk 'BEGIN {FS = ":.*?## "}; {printf "  \033[36m%-12s\033[0m %s\n", $$1, $$2}'

native: ## Build the native desktop app (release)
	$(CARGO) build --release -p $(APP)

desktop: native ## Install the Linux desktop entry used by the Wayland shortcut portal
	@if [ "$(UNAME_S)" = "Linux" ]; then \
		mkdir -p "$(DESKTOP_DIR)"; \
		sed -e 's|@EXEC@|$(APP_BIN)|g' -e 's|@ICON@|$(APP_ICON)|g' \
			"$(DESKTOP_TEMPLATE)" > "$(DESKTOP_DIR)/$(DESKTOP_ID).desktop"; \
		if command -v update-desktop-database >/dev/null 2>&1; then \
			update-desktop-database "$(DESKTOP_DIR)" >/dev/null 2>&1 || true; \
		fi; \
		echo "installed $(DESKTOP_DIR)/$(DESKTOP_ID).desktop"; \
	fi

run: desktop ## Build and run the native desktop app
	$(CARGO) run --release -p $(APP)

check-macos:
	@if [ "$(UNAME_S)" != "Darwin" ]; then \
		echo "error: this target only runs on macOS (got $(UNAME_S))." >&2; \
		exit 1; \
	fi

app: check-macos ## Build a universal macOS .app bundle into dist/
	./scripts/package-macos.sh --universal --app-only --out $(DIST_DIR)

dmg: check-macos ## Build a universal macOS .dmg installer into dist/
	./scripts/package-macos.sh --universal --out $(DIST_DIR)

bridge: ## Run the WebSocket/UDP bridge needed by the web app
	$(CARGO) run --release -p scu-bridge -- --listen 0.0.0.0:9000

rigctld: ## Run the headless rigctld server (needs --host/--user/--pass)
	$(CARGO) run --release -p scu-rigctld -- $(ARGS)

web: ## Build the browser (WebAssembly) bundle into app/dist
	./scripts/build-web.sh

web-trunk: ## Build the browser bundle with Trunk instead of the script
	cd app && trunk build --release

serve: web ## Build the web bundle and serve it locally on port 8080
	python3 -m http.server $(PORT) --directory $(WEB_DIR)

test: ## Run the workspace test suite
	$(CARGO) test --workspace

fmt: ## Format the workspace
	$(CARGO) fmt --all

lint: ## Run clippy with warnings denied
	$(CARGO) clippy --workspace --all-targets -- -D warnings

clean: ## Remove build artifacts and the web bundle
	$(CARGO) clean
	rm -rf $(WEB_DIR)
