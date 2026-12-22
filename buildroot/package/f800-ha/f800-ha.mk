################################################################################
#
# f800-ha
#
################################################################################

F800_HA_VERSION = 0.1.0
F800_HA_SITE = $(F800_HA_PKGDIR)/src
F800_HA_SITE_METHOD = local
F800_HA_DEPENDENCIES = f800-ui # fonts; its S90ui is removed below
F800_HA_LICENSE = MIT (app), GPL-3.0-only or Slint Royalty-free (Slint)

# local sources are not vendored by the cargo infrastructure: fetch the
# locked crates into its cargo home (needs network at build time)
define F800_HA_CARGO_FETCH
	cd $(@D) && $(HOST_MAKE_ENV) CARGO_HOME=$(BR_CARGO_HOME) \
		cargo fetch --locked --manifest-path Cargo.toml
endef
F800_HA_PRE_BUILD_HOOKS += F800_HA_CARGO_FETCH

define F800_HA_INSTALL_FILES
	$(INSTALL) -D -m 0644 $(F800_HA_PKGDIR)/files/f800-ha.conf $(TARGET_DIR)/etc/f800-ha.conf
	$(INSTALL) -D -m 0755 $(F800_HA_PKGDIR)/files/S90ha $(TARGET_DIR)/etc/init.d/S90ha
	$(INSTALL) -D -m 0755 $(F800_HA_PKGDIR)/files/S48ntpd $(TARGET_DIR)/etc/init.d/S48ntpd
	$(INSTALL) -D -m 0755 $(F800_HA_PKGDIR)/files/S49wifiwd $(TARGET_DIR)/etc/init.d/S49wifiwd
	$(INSTALL) -D -m 0755 $(F800_HA_PKGDIR)/files/wifi-watchdog $(TARGET_DIR)/usr/bin/wifi-watchdog
	# the panel takes the screen: f800-ui stays installed but does not start
	rm -f $(TARGET_DIR)/etc/init.d/S90ui
endef
F800_HA_POST_INSTALL_TARGET_HOOKS += F800_HA_INSTALL_FILES

$(eval $(cargo-package))
