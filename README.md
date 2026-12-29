# f800-ha

A native Home Assistant wall panel for the **F800** car display (ALDI/BAUHN Smart Display AIBCP-1225, Allwinner V851S/V853, 1024×600 touch), written in Rust with [Slint](https://slint.dev).

It runs on mainline Linux from the SD card, built with [Gamadril/f800-buildroot](https://github.com/Gamadril/f800-buildroot). No hardware modification is needed.

## Features

- **Heating:** climate entities with room temperature, target and +/– (debounced `set_temperature`)
- **Lights:** tap the bulb to toggle, tap the tile for a dimmer menu
- **Action button:** runs a script, scene or button (e.g. coffee machine) and shows a status entity
- **Weather:** current conditions, 3 days, tap for the next 24 h hourly (`weather.subscribe_forecast`)
- **Wiener Linien:** live departures from the OGD monitor API
- **Calendar:** tap the date; day, week and month views from HA calendars (`calendar.get_events`)
- **Alarm clock:** tap the time; once, daily or Mon–Fri; rings on the internal speaker, wakes the display, stop by tapping the bell, the "Aus" button or the power key; 9 min snooze
- **Display:** brightness menu, auto-dim, power key toggles the screen
- **System screen:** the terminal icon opens live system info in the style of fastfetch (OS, kernel, uptime, CPU load, memory, storage, WiFi, HA/MQTT status)
- **MQTT discovery:** the panel appears in HA as a device (display on/off and brightness, volume, mute, speaker, Bluetooth, reboot, WiFi rejoin, sensors)
- Status icons for WiFi, Bluetooth, microphone and display; an info page with network and system details

The UI is drawn with Slint's software renderer into RAM and copied to `/dev/fb0` (only the changed areas). Touch and the power key are read from evdev, and HA is reached over its WebSocket API.

## Layout

```
Cargo.toml, Cargo.lock, build.rs   Rust crate
src/                                application (HA client, MQTT, calendar, alarm, device I/O)
ui/app.slint                        user interface
f800-ha.conf                        default configuration (/etc/f800-ha.conf)
buildroot/package/f800-ha/          Buildroot package: Config.in, f800-ha.mk, init scripts
buildroot/package/f800-ui/files/    fonts (Noto Sans subset, FontAwesome 4) with their licenses
mock/mock_ha.py                     small fake Home Assistant for testing on a PC
```

## Building

Inside a Buildroot tree with the f800-buildroot external tree, copy `buildroot/package/*` into its `package/` folder, add them to `Config.in`, enable `BR2_PACKAGE_F800_HA` and run `make`.

For a quick test on a Linux PC:

```sh
pip install websockets
python3 mock/mock_ha.py &
cargo build --release
cat > test.conf << 'CONF'
ha_url=ws://127.0.0.1:8765/api/websocket
ha_token=good
climate=climate.living_room|Wohnung
light=light.wohnzimmer|Wohnzimmer
calendar=calendar.family|Familie
CONF
SLINT_DEFAULT_FONT=buildroot/package/f800-ui/files/NotoSans-Regular.ttf \
SLINT_FONT_PATH=buildroot/package/f800-ui/files/fontawesome-webfont.ttf \
target/release/f800-ha --config test.conf --screenshot out.ppm --wait 2
```

Other options: `--click x,y` (simulate taps before the screenshot), `--demo` (no HA), `--ring` (ring the alarm).

## Configuration

`/etc/f800-ha.conf` is read first, then `/data/f800-ha.conf`. A list key in the later file replaces the whole list. See `f800-ha.conf` for all keys (`climate=`, `light=`, `action=`, `weather=`, `wl_stops=`, `calendar=`, `alarm_volume=`, `dim_after=`, `dim_level=`, `mqtt_host=` …).

Put secrets (`ha_token`, `mqtt_password`) only into `/data/f800-ha.conf` on the device, never into this repository. Use a non-admin HA user with a long-lived access token.

## Updating a running device

```sh
xz -dc f800-ha.xz | ssh root@<f800-ip> 'cat > /tmp/f800-ha'
ssh root@<f800-ip> '/etc/init.d/S90ha stop; mount -o remount,rw / && cp /tmp/f800-ha /usr/bin/f800-ha && chmod 755 /usr/bin/f800-ha && sync; mount -o remount,ro /; /etc/init.d/S90ha start'
```

## License

The code is under the MIT License (see `LICENSE`). The fonts keep their own license: `ui/fonts/DejaVuSansMono-subset.ttf` (embedded in the binary) is under the DejaVu/Bitstream Vera license, see `ui/fonts/DejaVu-LICENSE.txt`; `NotoSans-Regular.ttf` (subset) and `fontawesome-webfont.ttf` (FontAwesome 4.7) are under the SIL Open Font License; see the license files next to them.
