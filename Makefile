SHELL := /bin/sh

.PHONY: help check format test
.PHONY: macos-rust macos-build macos-app macos-sign macos-package macos-kill macos-run macos-reset-permissions

DEFAULT_SEMVER       := $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
SEMVER               ?= $(if $(DEFAULT_SEMVER),$(DEFAULT_SEMVER),0.0.0)
DEFAULT_BUILD_NUMBER := $(shell git rev-list --count HEAD 2>/dev/null || echo 1)
BUILD_NUMBER         ?= $(DEFAULT_BUILD_NUMBER)

MACOS_DIR       := apps/macos
MACOS_APP       := Ashley
MACOS_BUNDLE    := $(MACOS_DIR)/build/$(MACOS_APP).app
MACOS_DIST_DIR  := $(MACOS_DIR)/build/dist
MACOS_PACKAGE   := $(MACOS_DIST_DIR)/$(MACOS_APP)-v$(SEMVER).dmg
MACOS_BUNDLE_ID := com.balthild.ashley
MACOS_CONFIG    ?= Debug
MACOS_ARCHS     ?= arm64
MKDMG           ?=

# Signing.
#
#   MACOS_SIGN_IDENTITY=-
#     Ad-hoc (default). No setup required, but the cdhash changes on every
#     rebuild and resets TCC grants.
#   MACOS_SIGN_IDENTITY=auto
#     Sign with the self-signed certificate so the Designated Requirement (and
#     TCC grants) stay stable across rebuilds. Fetch it using
#     MACOS_SIGNING_SOURCE:
#       - op (default): 1Password item MACOS_OP_ITEM_REF
#       - env: $SIGNING_P12_BASE64 + $SIGNING_P12_PASSWORD
#   MACOS_SIGN_IDENTITY=<name>
#     An identity already in a keychain.
#
# MACOS_SIGN_OPTIONS carries extra codesign flags and is empty by default.
# Pass MACOS_SIGN_OPTIONS='--options runtime --timestamp' for Developer ID builds.
MACOS_SIGN_IDENTITY  ?= -
MACOS_SIGNING_SOURCE ?= op
MACOS_OP_ITEM_REF    ?= Ashley-Signing
MACOS_SIGN_OPTIONS   ?=

help: ## Show this help.
	@echo "Ashley $(SEMVER) - available targets:"
	@grep -E '^[a-zA-Z_-]+:.*?## .*$$' $(MAKEFILE_LIST) \
		| awk 'BEGIN {FS = ":.*?## "}; {printf "  \033[36m%s\t\033[0m %s\n", $$1, $$2}' \
		| column -t -s $$'\t'

check: ## Check code style, licensing, and linting.
	cargo clippy --all-targets
	cargo fmt --all --check
	cargo deny check
	dprint check

format: ## Format source code.
	dprint fmt
	cargo fmt --all

test: ## Run workspace tests.
	cargo test --workspace

macos-rust: ## Build the Rust static library for macOS.
	cd $(MACOS_DIR) && env \
		ARCHS="$(MACOS_ARCHS)" \
		CONFIGURATION=$(MACOS_CONFIG) \
		Scripts/build-rust.sh

macos-build: macos-rust ## Build the bare unsigned SwiftPM executable for macOS.
	cd $(MACOS_DIR) && env \
		ARCHS="$(MACOS_ARCHS)" \
		CONFIGURATION=$(MACOS_CONFIG) \
		Scripts/build-swift.sh

macos-app: macos-build ## Assemble unsigned Ashley.app for macOS.
	cd $(MACOS_DIR) && env \
		ARCHS="$(MACOS_ARCHS)" \
		CONFIGURATION=$(MACOS_CONFIG) \
		SEMVER="$(SEMVER)" \
		BUILD_NUMBER="$(BUILD_NUMBER)" \
		Scripts/bundle.sh

macos-sign: macos-app ## Codesign Ashley.app (see MACOS_SIGN_IDENTITY).
	@SIGN_IDENTITY='$(MACOS_SIGN_IDENTITY)' \
		SIGNING_SOURCE='$(MACOS_SIGNING_SOURCE)' \
		SIGN_OPTIONS='$(MACOS_SIGN_OPTIONS)' \
		OP_ITEM_REF='$(MACOS_OP_ITEM_REF)' \
		$(MACOS_DIR)/Scripts/sign-app.sh "$(MACOS_BUNDLE)"
	@codesign --verify --verbose=2 "$(MACOS_BUNDLE)"

macos-package: macos-sign ## Package signed Ashley.app into a DMG under apps/macos/build/dist.
	@SEMVER='$(SEMVER)' MKDMG='$(MKDMG)' \
		$(MACOS_DIR)/Scripts/package-dmg.sh "$(MACOS_BUNDLE)" "$(MACOS_PACKAGE)"

macos-kill: ## Stop any running Ashley.app instance.
	pkill -f "Contents/MacOS/$(MACOS_APP)" || true

macos-run: macos-sign macos-kill ## Build, sign, and launch Ashley.app via LaunchServices.
	open -n "$(MACOS_BUNDLE)"

macos-reset-permissions: ## Reset macOS Accessibility, Screen Recording, and Full Disk Access permissions for Ashley.
	tccutil reset Accessibility $(MACOS_BUNDLE_ID)
	tccutil reset ScreenCapture $(MACOS_BUNDLE_ID)
	tccutil reset SystemPolicyAllFiles $(MACOS_BUNDLE_ID)
