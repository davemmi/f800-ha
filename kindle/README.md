# Kindle Fire HD 7 (2013, "soho")

The panel on an Amazon Kindle Fire HD 7 3rd generation (KFSOWI, OMAP4470), running a
mainline kernel and Alpine Linux instead of Android. The kernel and the root file system
are not part of this repository; these are the files that go on top of an Alpine root.

Working: display with rotation, touch, keys, WLAN, SSH, battery and charging, speakers,
Bluetooth music from a phone (A2DP) with a shared volume.

| File | Goes to | Purpose |
|---|---|---|
| `f800-ha.conf` | `/etc` | example settings; secrets go into `/data/f800-ha.conf` |
| `asound.conf` | `/etc` | software mixer, so that several programs can play |
| `soho-start` | `/usr/sbin` | WLAN with watchdog, SSH (keys only), starts the rest |
| `soho-panel` | `/usr/sbin` | starts the panel |
| `soho-audio` | `/usr/sbin` | mixer setup |
| `soho-bt`, `bt-pair` | `/usr/sbin` | Bluetooth, pairing for two minutes |
| `soho-btaudio` | `/usr/sbin` | starts and stops the three below |
| `soho-btplay` | `/usr/sbin` | plays what the phone sends |
| `soho-btlink` | `/usr/sbin` | keeps Bluetooth audio complete next to WLAN |
| `soho-btvol` | `/usr/sbin` | phone slider and tablet keys share one volume |
| `src/soho-btprio.c` | | helper for `soho-btlink` |

Build the panel with `./cross-kindle.sh`, the helper with

    arm-linux-gnueabihf-gcc -Os -static -o soho-btprio kindle/src/soho-btprio.c

Alpine packages: bluez, bluez-alsa, alsa-utils, dbus, iw, wpa_supplicant, dropbear.
