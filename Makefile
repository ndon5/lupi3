.PHONY: deploy install-service

export PATH := $(HOME)/.cargo/bin:$(PATH)
export DOCKER_DEFAULT_PLATFORM := linux/amd64

deploy:
	cd gui && pnpm run build
	rm -rf engine/static/
	mkdir -p engine/static/
	cp -R gui/build/. engine/static/
	cd engine && cross build --release --target aarch64-unknown-linux-gnu
	rsync -avz --delete engine/static/ lupi99@LUMO-99.local:/home/lupi99/static/
	rsync -avz engine/target/aarch64-unknown-linux-gnu/release/engine lupi99@LUMO-99.local:/home/lupi99/

install-service:
	sudo cp deploy/lumo-engine.service /etc/systemd/system/lumo-engine.service
	sudo systemctl daemon-reload
	sudo systemctl enable lumo-engine.service
	sudo systemctl restart lumo-engine.service
