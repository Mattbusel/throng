#
# throng-router for OpenWrt: a swarm coordinator on the router.
#
# Two ways to build (docs/openwrt.md):
#  1. From source in the OpenWrt SDK or buildroot, with the packages feed's
#     Rust toolchain (lang/rust):  make package/throng-router/compile
#  2. From a binary built by cargo (what CI does for every target, faster):
#     make package/throng-router/compile THRONG_PREBUILT=/path/to/throng-router
#
include $(TOPDIR)/rules.mk

PKG_NAME:=throng-router
PKG_VERSION:=0.5.10
PKG_RELEASE:=1

PKG_LICENSE:=MIT
PKG_LICENSE_FILES:=LICENSE
PKG_MAINTAINER:=Matthew Busel <mattbusel@tensorust.com>

ifeq ($(THRONG_PREBUILT),)
PKG_SOURCE_PROTO:=git
PKG_SOURCE_URL:=https://github.com/Mattbusel/throng.git
PKG_SOURCE_VERSION:=$(if $(THRONG_GIT_REF),$(THRONG_GIT_REF),openwrt)
PKG_MIRROR_HASH:=skip
PKG_BUILD_DEPENDS:=rust/host
PKG_BUILD_PARALLEL:=1
endif

include $(INCLUDE_DIR)/package.mk
ifeq ($(THRONG_PREBUILT),)
include $(TOPDIR)/feeds/packages/lang/rust/rust-package.mk
endif

define Package/throng-router
  SECTION:=net
  CATEGORY:=Network
  TITLE:=throng swarm coordinator: an AI agent workforce run from the router
  URL:=https://github.com/Mattbusel/throng
  DEPENDS:=+ca-bundle $(if $(THRONG_PREBUILT),,$(RUST_ARCH_DEPENDS))
  USERID:=throng=377:throng=377
endef

define Package/throng-router/description
  Plans jobs with a model API (the key stays on the router), schedules
  autonomous jobs, discovers and ranks workers on the LAN and across the
  internet (Noise XX links, per-node keys, signed tasks and results),
  dispatches tasks to `throng worker` machines and accepts only results the
  throng engine verified. Runs as an unprivileged user under procd.
endef

define Package/throng-router/conffiles
/etc/config/throng
/etc/throng/
endef

ifneq ($(THRONG_PREBUILT),)
define Build/Prepare
	mkdir -p $(PKG_BUILD_DIR)
endef

define Build/Configure
endef

define Build/Compile
	$(CP) $(THRONG_PREBUILT) $(PKG_BUILD_DIR)/throng-router
endef

THRONG_BIN:=$(PKG_BUILD_DIR)/throng-router
else
# Size-first build: the workspace's `router` profile (opt-level z, fat LTO,
# panic=abort, stripped).
CARGO_PKG_PROFILE:=router

define Build/Compile
	$(call Build/Compile/Cargo,crates/router)
endef

THRONG_BIN:=$(PKG_INSTALL_DIR)/bin/throng-router
endif

define Package/throng-router/install
	$(INSTALL_DIR) $(1)/usr/bin $(1)/etc/init.d $(1)/etc/config $(1)/usr/share/acl.d
	$(INSTALL_BIN) $(THRONG_BIN) $(1)/usr/bin/throng-router
	$(INSTALL_BIN) ./files/throng.init $(1)/etc/init.d/throng
	$(INSTALL_CONF) ./files/throng.config $(1)/etc/config/throng
	$(INSTALL_DATA) ./files/throng.acl.json $(1)/usr/share/acl.d/throng.json
endef

$(eval $(call BuildPackage,throng-router))
