# Build and run targets for opencode-notify (Rust).
# Override variables on the command line, e.g.:
#   make enqueue TITLE="OpenCode" MESSAGE="Task completed"
#   make consume HOST=my-remote

APP        ?= opencode-notify
HOST       ?=
TITLE      ?= OpenCode
MESSAGE    ?=
REMOTE_BIN ?= ~/.local/bin/opencode-notify
QUEUE      ?= ~/.local/state/opencode-notify/pending
PLAYER     ?= paplay
SOUND      ?= /usr/share/sounds/freedesktop/stereo/message-new-instant.oga
BIN_DIR    ?= ./bin
DIST_DIR   ?= ./dist
LOCAL_BIN  := $(BIN_DIR)/$(APP)

RS         ?= cargo
RS_DIR     ?= .
RS_PROJ    := opencode-notify

.PHONY: all build build-all linux-amd64 linux-arm64 build-gnu-linux-amd64 build-gnu-linux-arm64 install enqueue consume test clippy fmt-check clean help

all: build

# Native build for the machine running make.
build:
	@mkdir -p "$(BIN_DIR)"
	$(RS) build --manifest-path "$(RS_DIR)/Cargo.toml" --release
	cp "$(RS_DIR)/target/release/$(RS_PROJ)" "$(LOCAL_BIN)"

# Cross-compile static Linux binaries for both architectures.
build-all: linux-amd64 linux-arm64

# Linker choice is probed because the host toolchain is arch-specific:
# clang + lld cover every host (no sysroot needed); a musl cross-gcc for
# the target is next; an empty list works when the host cc matches the
# target architecture.
X86_64_MUSL_LINKER := $(shell \
  if command -v clang >/dev/null 2>&1 && command -v ld.lld >/dev/null 2>&1; then \
    echo "-Clinker=clang -Clink-arg=--target=x86_64-linux-musl -Clink-arg=-fuse-ld=lld"; \
  elif command -v x86_64-linux-musl-gcc >/dev/null 2>&1; then \
    echo "-Clinker=x86_64-linux-musl-gcc"; \
  fi)
AARCH64_MUSL_LINKER := $(shell \
  if command -v clang >/dev/null 2>&1 && command -v ld.lld >/dev/null 2>&1; then \
    echo "-Clinker=clang -Clink-arg=--target=aarch64-linux-musl -Clink-arg=-fuse-ld=lld"; \
  elif command -v aarch64-linux-musl-gcc >/dev/null 2>&1; then \
    echo "-Clinker=aarch64-linux-musl-gcc"; \
  fi)

# Static builds (musl, statically linked) run on any Linux (glibc or musl).
HOST_ARCH := $(shell uname -m)

linux-amd64:
	@mkdir -p "$(DIST_DIR)/linux-amd64"
	@if [ "$(HOST_ARCH)" != "x86_64" ] && [ -z "$(X86_64_MUSL_LINKER)" ]; then \
		echo "WARNING: no linker found for a cross amd64 build. Install clang + lld (e.g. apt install clang lld) or a musl cross toolchain, or run this on an amd64 host." >&2; \
	fi
	RUSTFLAGS="$(X86_64_MUSL_LINKER)" $(RS) build --manifest-path "$(RS_DIR)/Cargo.toml" --release --target x86_64-unknown-linux-musl
	cp "$(RS_DIR)/target/x86_64-unknown-linux-musl/release/$(RS_PROJ)" "$(DIST_DIR)/linux-amd64/$(APP)"

linux-arm64:
	@mkdir -p "$(DIST_DIR)/linux-arm64"
	@if [ "$(HOST_ARCH)" != "aarch64" ] && [ -z "$(AARCH64_MUSL_LINKER)" ]; then \
		echo "WARNING: no linker found for a cross arm64 build. Install clang + lld (e.g. apt install clang lld) or a musl cross toolchain, or run this on an arm64 host." >&2; \
	fi
	RUSTFLAGS="$(AARCH64_MUSL_LINKER)" $(RS) build --manifest-path "$(RS_DIR)/Cargo.toml" --release --target aarch64-unknown-linux-musl
	cp "$(RS_DIR)/target/aarch64-unknown-linux-musl/release/$(RS_PROJ)" "$(DIST_DIR)/linux-arm64/$(APP)"

# glibc (non-musl) builds: native toolchain required for the target arch,
# no extra flags needed — the stock rustc target handles it.
build-gnu-linux-amd64:
	@mkdir -p "$(DIST_DIR)/gnu-linux-amd64"
	$(RS) build --manifest-path "$(RS_DIR)/Cargo.toml" --release --target x86_64-unknown-linux-gnu
	cp "$(RS_DIR)/target/x86_64-unknown-linux-gnu/release/$(RS_PROJ)" "$(DIST_DIR)/gnu-linux-amd64/$(APP)"

build-gnu-linux-arm64:
	@mkdir -p "$(DIST_DIR)/gnu-linux-arm64"
	$(RS) build --manifest-path "$(RS_DIR)/Cargo.toml" --release --target aarch64-unknown-linux-gnu
	cp "$(RS_DIR)/target/aarch64-unknown-linux-gnu/release/$(RS_PROJ)" "$(DIST_DIR)/gnu-linux-arm64/$(APP)"

install: build
	@mkdir -p "$(HOME)/.local/bin"
	install -m 755 "$(LOCAL_BIN)" "$(HOME)/.local/bin/$(APP)"

# Run this target on the REMOTE machine.
enqueue: build
	@if [ -z "$(strip $(MESSAGE))" ]; then \
		echo 'Usage: make enqueue TITLE="OpenCode" MESSAGE="Task completed"'; \
		exit 2; \
	fi
	"$(LOCAL_BIN)" enqueue "$(TITLE)" "$(MESSAGE)"

# Run this target on the LOCAL desktop machine.
# SOUND=none disables the notification sound.
consume: build
	@if [ -z "$(strip $(HOST))" ]; then \
		echo 'Usage: make consume HOST=my-remote'; \
		exit 2; \
	fi
	@if [ "$(strip $(SOUND))" = "none" ]; then \
		"$(LOCAL_BIN)" consume -host "$(HOST)" -remote-bin "$(REMOTE_BIN)" \
			-queue "$(QUEUE)" -player "$(PLAYER)" -sound ""; \
	else \
		"$(LOCAL_BIN)" consume -host "$(HOST)" -remote-bin "$(REMOTE_BIN)" \
			-queue "$(QUEUE)" -player "$(PLAYER)" -sound "$(SOUND)"; \
	fi

# Unit tests: queue, serve and consumer behaviour, plus the exact commands
# built for notify-send, busctl and paplay.
test:
	$(RS) test --manifest-path "$(RS_DIR)/Cargo.toml"

clippy:
	$(RS) clippy --manifest-path "$(RS_DIR)/Cargo.toml" --all-targets -- -D warnings

# Fail when any source file would be reformatted by rustfmt.
fmt-check:
	$(RS) fmt --manifest-path "$(RS_DIR)/Cargo.toml" --check

clean:
	rm -rf "$(BIN_DIR)" "$(DIST_DIR)" "$(RS_DIR)/target"

help:
	@echo "build          Build for the current machine"
	@echo "build-all      Build static Linux amd64 and arm64"
	@echo "linux-amd64    Static Linux amd64 build"
	@echo "linux-arm64    Static Linux arm64 build"
	@echo "build-gnu-linux-amd64   glibc amd64 build (needs a glibc amd64 toolchain)"
	@echo "build-gnu-linux-arm64   glibc arm64 build (needs a glibc arm64 toolchain)"
	@echo "install        Install native binary into ~/.local/bin"
	@echo 'enqueue        Enqueue remotely: make enqueue TITLE="..." MESSAGE="..."'
	@echo "consume        Consume locally: make consume HOST=my-remote [SOUND=none]"
	@echo "test           Run the unit tests"
	@echo "clippy         Lint with clippy"
	@echo "fmt-check      Fail when rustfmt would reformat sources"
	@echo "clean          Remove generated binaries"
