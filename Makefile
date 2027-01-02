# Build and install wrapper around Cargo.
#   make && sudo make install                 PREFIX defaults to /usr/local
#   make install PREFIX=$HOME/.local          user install, no sudo
#   make uninstall PREFIX=...                 same PREFIX as the install
#   make BUNDLE=                              use the host's helper tools

PREFIX ?= /usr/local
BINDIR ?= $(PREFIX)/bin
DATADIR ?= $(PREFIX)/share
CARGO ?= cargo
CARGO_FLAGS ?=
TARGET ?= $(or $(CARGO_TARGET_DIR),target)

APP_ID = com.github.AppManager
# Languages in LINGUAS that have a .po file
LANGS := $(filter $(shell sed 's/#.*//' po/LINGUAS),$(basename $(notdir $(wildcard po/*.po))))
MO = $(LANGS:%=$(TARGET)/share/locale/%/LC_MESSAGES/app-manager.mo)
APPS = $(DESTDIR)$(DATADIR)/applications
META = $(DESTDIR)$(DATADIR)/metainfo
ICONS = $(DESTDIR)$(DATADIR)/icons/hicolor
SCHEMAS = $(DESTDIR)$(DATADIR)/glib-2.0/schemas

# Helper tools installed beside the app: unpackers, FUSE drivers and the
# delta update client. Fetching and building them needs network access.
BUNDLE ?= dwarfs squashfuse unsquashfs zsync-rs
DWARFS_VERSION = 0.15.10
UNSQUASHFS_VERSION = 4.7.5
# Keep in step with package.nix
ZSYNC_RS_VERSION = 0.3.0

ARCH := $(shell uname -m)
DWARFS_ARCH := $(patsubst armv%,arm,$(patsubst i%86,i386,$(ARCH)))
bundled := $(filter dwarfs squashfuse unsquashfs zsync-rs,$(BUNDLE))
ifeq ($(filter $(DWARFS_ARCH),x86_64 aarch64 arm i386 ppc64 ppc64le riscv64 s390x),)
  bundled := $(filter-out dwarfs,$(bundled))
endif
# pkgforge's bincache publishes squashfuse for two architectures only
ifeq ($(filter $(ARCH),x86_64 aarch64),)
  bundled := $(filter-out squashfuse,$(bundled))
endif
tools := $(bundled) $(if $(filter dwarfs,$(bundled)),dwarfsextract)
TOOLS = $(TARGET)/tools

# The .mo files sit next to the binary's ../share/locale, so translations also
# work from the build tree. The schema and the tools are for running from it:
#   GSETTINGS_SCHEMA_DIR=target/schemas PATH=target/tools:$PATH target/release/app-manager
all: $(MO) $(TARGET)/schemas/gschemas.compiled $(tools:%=$(TOOLS)/%)
	$(CARGO) build --release --locked $(CARGO_FLAGS)

$(TARGET)/share/locale/%/LC_MESSAGES/app-manager.mo: po/%.po
	mkdir -p $(@D) && msgfmt -o $@ $<

$(TARGET)/schemas/gschemas.compiled: data/$(APP_ID).gschema.xml
	mkdir -p $(@D) && glib-compile-schemas --targetdir=$(@D) data

$(TOOLS)/dwarfs:
	sh scripts/fetch-dwarfs-tools.sh $(DWARFS_VERSION) $(DWARFS_ARCH) $(TOOLS)

# From the same tarball
$(TOOLS)/dwarfsextract: $(TOOLS)/dwarfs

$(TOOLS)/squashfuse:
	sh scripts/fetch-squashfuse.sh $(ARCH) $(TOOLS)

$(TOOLS)/unsquashfs:
	sh scripts/build-unsquashfs.sh $(UNSQUASHFS_VERSION) $(TOOLS)

$(TOOLS)/zsync-rs:
	sh scripts/build-zsync-rs.sh $(CARGO) $(ZSYNC_RS_VERSION) $(TOOLS)

# Host tools a suite needs and does not find make it report SKIP. After a check in
# a container without FUSE, run tests/run.sh again on the host.
check: $(TARGET)/schemas/gschemas.compiled $(tools:%=$(TOOLS)/%)
	$(CARGO) test --workspace --locked $(CARGO_FLAGS)
	$(CARGO) build --workspace --locked $(CARGO_FLAGS)
	TARGET=$(TARGET) tests/run.sh

# Copies only, so `sudo make install` never runs cargo as root
install:
	install -Dm755 $(TARGET)/release/app-manager $(DESTDIR)$(BINDIR)/app-manager
	for tool in $(tools); do \
	  install -m755 $(TOOLS)/$$tool $(DESTDIR)$(BINDIR)/$$tool || exit 1; done
	install -d $(APPS)
	sed 's|@bindir@|$(BINDIR)|' data/app-manager.desktop.in > $(APPS)/$(APP_ID).desktop
	chmod 644 $(APPS)/$(APP_ID).desktop
	install -Dm644 data/$(APP_ID).metainfo.xml $(META)/$(APP_ID).metainfo.xml
	install -Dm644 data/icons/hicolor/scalable/apps/$(APP_ID).svg $(ICONS)/scalable/apps/$(APP_ID).svg
	install -Dm644 data/$(APP_ID).gschema.xml $(SCHEMAS)/$(APP_ID).gschema.xml
	for l in $(LANGS); do \
	  install -Dm644 $(TARGET)/share/locale/$$l/LC_MESSAGES/app-manager.mo \
	    $(DESTDIR)$(DATADIR)/locale/$$l/LC_MESSAGES/app-manager.mo || exit 1; done
	glib-compile-schemas $(SCHEMAS)
	$(refresh_caches)

uninstall:
	rm -f $(DESTDIR)$(BINDIR)/app-manager $(tools:%=$(DESTDIR)$(BINDIR)/%) \
	  $(APPS)/$(APP_ID).desktop $(META)/$(APP_ID).metainfo.xml \
	  $(ICONS)/scalable/apps/$(APP_ID).svg $(SCHEMAS)/$(APP_ID).gschema.xml \
	  $(LANGS:%=$(DESTDIR)$(DATADIR)/locale/%/LC_MESSAGES/app-manager.mo)
	[ -n "$(DESTDIR)" ] || glib-compile-schemas $(SCHEMAS)
	$(refresh_caches)

# A package runs these from its own hooks
define refresh_caches
@[ -n "$(DESTDIR)" ] || { \
  update-desktop-database -q $(APPS) || true; \
  gtk4-update-icon-cache -qtf $(ICONS) || gtk-update-icon-cache -qtf $(ICONS) || true; }
endef

clean:
	$(CARGO) clean

.PHONY: all check install uninstall clean
