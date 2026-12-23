# Shortcuts for building and installing genki. `make` lists the targets.

PREFIX ?= $(HOME)/.local
BINDIR ?= $(PREFIX)/bin
CARGO  ?= cargo
# Arguments for genki, e.g. make run ARGS="--profile Marcus"
ARGS   ?= --try-copy

BIN := target/release/genki

.DEFAULT_GOAL := help
.PHONY: help build install uninstall run test fmt lint check clean

help: ## List the targets
	@awk -F ':.*## ' '/^[a-z]+:.*## / { printf "  %-10s %s\n", $$1, $$2 }' $(MAKEFILE_LIST)

build: ## Build the release binary
	$(CARGO) build --locked --release

install: build ## Build and install to ~/.local/bin (or PREFIX=...)
	install -d "$(DESTDIR)$(BINDIR)"
	install -m 755 $(BIN) "$(DESTDIR)$(BINDIR)/genki"

uninstall: ## Remove the installed binary
	rm -f "$(DESTDIR)$(BINDIR)/genki"

run: build ## Run on a throwaway copy of the collection (or ARGS=...)
	$(BIN) $(ARGS)

test: ## Run the tests
	$(CARGO) test --locked

fmt: ## Format the code
	$(CARGO) fmt

lint: ## Check formatting and run clippy, like CI
	$(CARGO) fmt --check
	$(CARGO) clippy --locked -- -D warnings

check: lint test ## Everything CI checks before the build

clean: ## Delete target/ (the next build takes a few minutes)
	$(CARGO) clean
