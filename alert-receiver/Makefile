# Build and run targets for opencode-notify.
# Override variables on the command line, e.g.:
#   make enqueue TITLE="OpenCode" MESSAGE="Task completed"
#   make consume HOST=my-remote

APP        ?= opencode-notify
PKG        ?= ./notify
GO         ?= go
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

.PHONY: all build build-all linux-amd64 linux-arm64 install enqueue consume test vet fmt-check clean help

all: build

# Native build for the machine running make.
build:
	@mkdir -p "$(BIN_DIR)"
	$(GO) build -o "$(LOCAL_BIN)" "$(PKG)"

# Cross-compile Linux binaries for both architectures.
build-all: linux-amd64 linux-arm64

linux-amd64:
	@mkdir -p "$(DIST_DIR)/linux-amd64"
	CGO_ENABLED=0 GOOS=linux GOARCH=amd64 $(GO) build -o "$(DIST_DIR)/linux-amd64/$(APP)" "$(PKG)"

linux-arm64:
	@mkdir -p "$(DIST_DIR)/linux-arm64"
	CGO_ENABLED=0 GOOS=linux GOARCH=arm64 $(GO) build -o "$(DIST_DIR)/linux-arm64/$(APP)" "$(PKG)"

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

# Run the Go test suite (queue, serve and consumer behaviour, plus the exact
# commands built for notify-send, busctl and paplay).
test:
	$(GO) test ./notify

vet:
	$(GO) vet ./notify

# Fail when any Go file would be reformatted by gofmt.
fmt-check:
	@files="$(shell gofmt -l notify)"; \
	if [ -n "$$files" ]; then \
		echo "gofmt needed:"; echo "$$files"; exit 1; \
	fi

clean:
	rm -rf "$(BIN_DIR)" "$(DIST_DIR)"

help:
	@echo "build          Build for the current machine"
	@echo "build-all      Build Linux amd64 and arm64"
	@echo "linux-amd64    Build Linux amd64"
	@echo "linux-arm64    Build Linux arm64"
	@echo "install        Install native binary into ~/.local/bin"
	@echo 'enqueue        Enqueue remotely: make enqueue TITLE="..." MESSAGE="..."'
	@echo "consume        Consume locally: make consume HOST=my-remote [SOUND=none]"
	@echo "test           Run the Go test suite"
	@echo "vet            Run go vet on the Go package"
	@echo "fmt-check      Fail when gofmt would reformat Go files"
	@echo "clean          Remove generated binaries"
