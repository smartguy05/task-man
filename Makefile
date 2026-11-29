# Task Manager — build/install helper.
#
#   make build                      build release binaries
#   make install PREFIX=~/.local    per-user install (no root needed)
#   sudo make install-helper        optional: the administrator helper (needs a prior `make build`)
#   make deb                        build a .deb into target/deb/
#   make test
#
# The helper is started by D-Bus *as root, without a password prompt*, so its binary
# MUST live in a root-owned directory. `install-helper` refuses anything else.

PREFIX     ?= /usr/local
DESTDIR    ?=
APP_ID     := io.github.smartguy05.TaskMan
BINDIR     := $(PREFIX)/bin
DATADIR    := $(PREFIX)/share
HELPER_DIR ?= /usr/local/libexec

.PHONY: build test install uninstall install-helper uninstall-helper deb clean

build:
	cargo build --release --locked

test:
	cargo test --workspace --locked

install:
	@test -x target/release/task-man || { echo "Run 'make build' first (not as root)."; exit 1; }
	install -Dm755 target/release/task-man $(DESTDIR)$(BINDIR)/task-man
	install -d $(DESTDIR)$(DATADIR)/applications
	sed 's|^Exec=task-man|Exec=$(BINDIR)/task-man|' data/$(APP_ID).desktop > $(DESTDIR)$(DATADIR)/applications/$(APP_ID).desktop
	install -Dm644 data/icons/hicolor/scalable/apps/$(APP_ID).svg $(DESTDIR)$(DATADIR)/icons/hicolor/scalable/apps/$(APP_ID).svg
	install -Dm644 data/$(APP_ID).metainfo.xml $(DESTDIR)$(DATADIR)/metainfo/$(APP_ID).metainfo.xml
ifeq ($(DESTDIR),)
	-update-desktop-database $(DATADIR)/applications 2>/dev/null
	-gtk-update-icon-cache -qt $(DATADIR)/icons/hicolor 2>/dev/null
endif

uninstall:
	rm -f $(DESTDIR)$(BINDIR)/task-man $(DESTDIR)$(DATADIR)/applications/$(APP_ID).desktop \
	      $(DESTDIR)$(DATADIR)/icons/hicolor/scalable/apps/$(APP_ID).svg $(DESTDIR)$(DATADIR)/metainfo/$(APP_ID).metainfo.xml

install-helper:
	@if [ -z "$(DESTDIR)" ] && [ "$$(id -u)" != 0 ]; then echo "install-helper must run as root: sudo make install-helper"; exit 1; fi
	@case "$(HELPER_DIR)" in /home/*|/tmp/*|/var/tmp/*|/root/*) echo "Refusing: the helper runs as root, so $(HELPER_DIR) must be a root-owned system directory."; exit 1;; esac
	@test -x target/release/task-man-helper || { echo "Run 'make build' first (as your normal user)."; exit 1; }
	install -Dm755 target/release/task-man-helper $(DESTDIR)$(HELPER_DIR)/task-man-helper
	install -Dm644 data/helper/$(APP_ID).policy $(DESTDIR)/usr/share/polkit-1/actions/$(APP_ID).policy
	install -Dm644 data/helper/$(APP_ID).Helper.conf $(DESTDIR)/usr/share/dbus-1/system.d/$(APP_ID).Helper.conf
	install -d $(DESTDIR)/usr/share/dbus-1/system-services
	sed 's|@HELPER@|$(HELPER_DIR)/task-man-helper|' data/helper/$(APP_ID).Helper.service.in > $(DESTDIR)/usr/share/dbus-1/system-services/$(APP_ID).Helper.service
ifeq ($(DESTDIR),)
	-busctl --system call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus ReloadConfig 2>/dev/null
endif

uninstall-helper:
	rm -f $(DESTDIR)$(HELPER_DIR)/task-man-helper $(DESTDIR)/usr/share/polkit-1/actions/$(APP_ID).policy \
	      $(DESTDIR)/usr/share/dbus-1/system.d/$(APP_ID).Helper.conf $(DESTDIR)/usr/share/dbus-1/system-services/$(APP_ID).Helper.service

deb:
	./packaging/build-deb.sh

clean:
	cargo clean
