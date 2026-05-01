.PHONY: deploy install-service

export PATH := $(HOME)/.cargo/bin:$(PATH)
export DOCKER_DEFAULT_PLATFORM := linux/amd64

PNPM ?= corepack pnpm
PI_USER ?= lupi99
PI_HOST ?= 192.168.5.25
PI_HOME ?= /home/$(PI_USER)
PI_TARGET := $(PI_USER)@$(PI_HOST)
CROSS_WORKDIR ?= $(HOME)/.codex/build/lupi3/engine

deploy:
	cd gui && $(PNPM) run build
	rm -rf engine/static/
	mkdir -p engine/static/
	cp -R gui/build/. engine/static/
	mkdir -p $(CROSS_WORKDIR)
	rsync -a --delete --exclude target engine/ $(CROSS_WORKDIR)/
	cd $(CROSS_WORKDIR) && cross build --release --target aarch64-unknown-linux-gnu
	rsync -avz --delete engine/static/ $(PI_TARGET):$(PI_HOME)/static/
	rsync -avz $(CROSS_WORKDIR)/target/aarch64-unknown-linux-gnu/release/engine $(PI_TARGET):$(PI_HOME)/

install-service:
	sudo cp deploy/lumo-engine.service /etc/systemd/system/lumo-engine.service
	sudo systemctl daemon-reload
	sudo systemctl enable lumo-engine.service
	sudo systemctl restart lumo-engine.service
