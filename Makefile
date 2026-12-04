SHELL := /bin/sh

VERSION := $(shell cat VERSION.txt)
PKG     := teleport-viewer
RELEASE := 1
PREFIX  ?= /usr
DESTDIR ?=

BUILD := build
DIST  := dist
BIN   := target/release/$(PKG)

ARCH_DEB := $(shell dpkg --print-architecture 2>/dev/null || echo amd64)
ARCH_RPM := $(shell uname -m)
GLIBC_VERSION ?= $(shell ldd --version 2>/dev/null | head -1 | awk '{print $$NF}')
GLIBC_VERSION := $(if $(GLIBC_VERSION),$(GLIBC_VERSION),2.41)

TRIXIE_IMAGE ?= teleport-viewer-deb-trixie
TRIXIE_DIST  := $(DIST)/trixie
DOCKER       ?= docker

SOURCES := Cargo.toml Cargo.lock VERSION.txt $(shell find src -type f | sort)

.PHONY: all release test check-version install uninstall deb rpm deb-trixie dist dist-all apk clean distclean help

all: release

release: $(BIN)

$(BIN): $(SOURCES)
	cargo build --release

test:
	cargo test

check-version:
	@cargo_version=$$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1); \
	if [ "$$cargo_version" != "$(VERSION)" ]; then \
		echo "error: Cargo.toml version ($$cargo_version) does not match VERSION.txt ($(VERSION))" >&2; \
		exit 1; \
	fi

install: release
	install -Dm755 $(BIN) $(DESTDIR)$(PREFIX)/bin/$(PKG)
	install -Dm644 packaging/$(PKG).desktop \
		$(DESTDIR)$(PREFIX)/share/applications/$(PKG).desktop
	install -Dm644 packaging/$(PKG).png \
		$(DESTDIR)$(PREFIX)/share/icons/hicolor/256x256/apps/$(PKG).png
	install -Dm644 packaging/$(PKG).1 \
		$(DESTDIR)$(PREFIX)/share/man/man1/$(PKG).1
	install -Dm644 README.md $(DESTDIR)$(PREFIX)/share/doc/$(PKG)/README.md
	install -Dm644 docs/protocol.md $(DESTDIR)$(PREFIX)/share/doc/$(PKG)/protocol.md
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/doc/$(PKG)/LICENSE

uninstall:
	rm -f $(DESTDIR)$(PREFIX)/bin/$(PKG)
	rm -f $(DESTDIR)$(PREFIX)/share/applications/$(PKG).desktop
	rm -f $(DESTDIR)$(PREFIX)/share/icons/hicolor/256x256/apps/$(PKG).png
	rm -f $(DESTDIR)$(PREFIX)/share/man/man1/$(PKG).1
	rm -rf $(DESTDIR)$(PREFIX)/share/doc/$(PKG)

deb: release check-version
	@command -v dpkg-deb >/dev/null || { echo "error: dpkg-deb is required" >&2; exit 1; }
	rm -rf $(BUILD)/deb
	mkdir -p $(BUILD)/deb/DEBIAN $(DIST)
	$(MAKE) install DESTDIR=$(abspath $(BUILD)/deb) PREFIX=/usr
	find $(BUILD)/deb -type d -exec chmod 755 {} +
	size=$$(du -sk $(BUILD)/deb/usr | cut -f1); \
	sed -e 's/@VERSION@/$(VERSION)/g' \
	    -e 's/@RELEASE@/$(RELEASE)/g' \
	    -e 's/@ARCH@/$(ARCH_DEB)/g' \
	    -e 's/@GLIBC@/$(GLIBC_VERSION)/g' \
	    -e "s/@SIZE@/$$size/g" \
	    packaging/deb/control.in > $(BUILD)/deb/DEBIAN/control
	(cd $(BUILD)/deb && find usr -type f -print0 | sort -z | xargs -0 md5sum > DEBIAN/md5sums)
	dpkg-deb --root-owner-group -Zxz --build $(BUILD)/deb \
		$(DIST)/$(PKG)_$(VERSION)-$(RELEASE)_$(ARCH_DEB).deb
	@echo "Debian package: $(DIST)/$(PKG)_$(VERSION)-$(RELEASE)_$(ARCH_DEB).deb"

deb-trixie: check-version
	@command -v $(DOCKER) >/dev/null || { echo "error: docker is required" >&2; exit 1; }
	$(DOCKER) build -f packaging/debian-trixie/Dockerfile -t $(TRIXIE_IMAGE) packaging/debian-trixie
	rm -rf $(TRIXIE_DIST)
	mkdir -p $(TRIXIE_DIST)
	$(DOCKER) run --rm \
		--user "$$(id -u):$$(id -g)" \
		-e HOME=/tmp \
		-e CARGO_HOME=/tmp/cargo \
		-e CARGO_TARGET_DIR=/tmp/target \
		-v "$(CURDIR)":/src:ro \
		-v "$(abspath $(TRIXIE_DIST))":/out \
		-w /src \
		$(TRIXIE_IMAGE) \
		bash /src/packaging/debian-trixie/build.sh
	@echo "Trixie package: $(TRIXIE_DIST)/$(PKG)_$(VERSION)-$(RELEASE)_$(ARCH_DEB).deb"

rpm: release check-version
	@command -v rpmbuild >/dev/null || { echo "error: rpmbuild is required" >&2; exit 1; }
	rm -rf $(BUILD)/rpm
	mkdir -p $(BUILD)/rpm/BUILD $(BUILD)/rpm/RPMS $(BUILD)/rpm/SOURCES \
		$(BUILD)/rpm/SPECS $(BUILD)/rpm/SRPMS $(BUILD)/rpm/db
	stage=$(abspath $(BUILD)/rpm/root)/$(PKG)-$(VERSION); \
	rm -rf "$$stage"; mkdir -p "$$stage/docs"; \
	cp $(BIN) "$$stage/$(PKG)"; \
	cp README.md LICENSE "$$stage/"; \
	cp docs/protocol.md "$$stage/docs/"; \
	cp packaging/$(PKG).desktop packaging/$(PKG).png packaging/$(PKG).1 "$$stage/"; \
	tar -C $(abspath $(BUILD)/rpm/root) -czf \
		$(BUILD)/rpm/SOURCES/$(PKG)-$(VERSION).tar.gz $(PKG)-$(VERSION)
	sed -e 's/@VERSION@/$(VERSION)/g' -e 's/@ARCH@/$(ARCH_RPM)/g' \
		-e 's/@GLIBC@/$(GLIBC_VERSION)/g' \
		packaging/$(PKG).spec.in > $(BUILD)/rpm/SPECS/$(PKG).spec
	rpmbuild -bb \
		--define "_topdir $(abspath $(BUILD)/rpm)" \
		--define "_dbpath $(abspath $(BUILD)/rpm/db)" \
		$(BUILD)/rpm/SPECS/$(PKG).spec
	cp $(BUILD)/rpm/RPMS/$(ARCH_RPM)/*.rpm $(DIST)/
	@echo "RPM package: $(DIST)/$(PKG)-$(VERSION)-$(RELEASE).$(ARCH_RPM).rpm"

dist: deb rpm

dist-all: dist deb-trixie

apk:
	./android/build-apk.sh

clean:
	rm -rf $(BUILD) $(DIST)

distclean: clean
	cargo clean

help:
	@echo "Targets:"
	@echo "  release    Build the release binary"
	@echo "  test       Run cargo tests"
	@echo "  install    Install to PREFIX (default /usr); uses DESTDIR if set"
	@echo "  deb        Build a Debian package in $(DIST)/"
	@echo "  deb-trixie Build a Debian 13 (trixie) package in $(TRIXIE_DIST)/ using Docker"
	@echo "  rpm        Build an RPM package in $(DIST)/"
	@echo "  dist       Build both deb and rpm"
	@echo "  dist-all   Build deb, rpm and the trixie Docker package"
	@echo "  apk        Build the Android phone and TV APKs"
	@echo "  clean      Remove build/ and dist/"
	@echo "  distclean  Also run cargo clean"
