UUID := prettypods@auxy
EXT_DIR := $(UUID)
DIST_DIR := dist
ZIP := $(DIST_DIR)/$(UUID).shell-extension.zip

.PHONY: pack install install-dev clean

pack:
	mkdir -p $(DIST_DIR)
	gnome-extensions pack $(EXT_DIR) \
		--force \
		--out-dir=$(DIST_DIR) \
		--extra-source=icons \
		--extra-source=LICENSE

install: pack
	gnome-extensions install --force $(ZIP)

install-dev:
	./install.sh

clean:
	rm -rf $(DIST_DIR)
