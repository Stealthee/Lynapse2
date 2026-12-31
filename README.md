# Lynapse 2.2

![Lynapse2: a green headset with a mouse and keyboard](docs/lynapse2.png)

**New in 2.2:** Audio Swap (sound moves to your speakers when the headset is off), and the Viper V3 Pro and BlackShark V3
now work without the OpenRazer driver too. See the [changelog](CHANGELOG.md).

**Tester wanted:** have a BlackShark V3 (non-Pro)? Help us confirm it works with the OpenRazer driver off, such as on
CachyOS's EAC kernel, and [open an issue](https://github.com/Stealthee/Lynapse2/issues) with how it went.

**Razer device settings for Linux, laid out like Razer Synapse.** A small tray app (Rust + Tauri) that talks to your
devices through the [openrazer](https://openrazer.github.io) kernel driver, or directly without it, and to your audio
through PipeWire.

**OpenRazer is optional** for the BlackShark V3 Pro, BlackShark V3 and Viper V3 Pro. The two headsets need the
[right kernel and a USB quirk](#usb-quirk-for-the-blackshark-v3-and-v3-pro) either way.

Built and tested with the **Razer BlackShark V3 Pro** (firmware 1.3.3), **Razer BlackShark V3**, and **Razer Viper V3 Pro** (firmware 1.14). *The regular V3's firmware version is not reported by the Linux driver.*
Every other Razer mouse, headset or keyboard gets a basic page with whatever its driver supports.

> Not affiliated with, endorsed by or connected to Razer Inc., THX Ltd. or Dolby Laboratories.
> "Razer" and "Synapse" are trademarks of Razer Inc.

## Supported devices

| Device | Type | USB ID | Support | Tested firmware | Driver |
|---|---|---|---|---|---|
| **Razer BlackShark V3 Pro** | Wireless headset | `1532:0577` (dongle), `1532:0576` (cable) | Full | 1.3.3 | [Patched openrazer driver](https://github.com/Stealthee/openrazer-v3pro-custom-driver), or none. [USB quirk](#usb-quirk-for-the-blackshark-v3-and-v3-pro) needed |
| **Razer BlackShark V3 Pro for Xbox** | Wireless headset | `1532:0a55` (dongle), `1532:0a4e` (cable) | Experimental, not confirmed yet ([#3](https://github.com/Stealthee/Lynapse2/issues/3)) | — | None. [USB quirk](#usb-quirk-for-the-blackshark-v3-and-v3-pro) needed |
| **Razer BlackShark V3** | Wireless headset | `1532:057a` (dongle), `1532:0579` (cable) | Full (no Pro-only features) | not reported by the driver | [Patched openrazer driver](https://github.com/Stealthee/openrazer-v3pro-custom-driver), or none. [USB quirk](#usb-quirk-for-the-blackshark-v3-and-v3-pro) needed |
| **Razer Viper V3 Pro** | Wireless mouse | `1532:00c1` (dongle), `1532:00c0` (cable) | Full | 1.14 | Stock [openrazer](https://openrazer.github.io), or none |
| Any other Razer device | Mouse / headset / keyboard | — | Basic | — | Stock openrazer |

See [Features](#features) for what each one gets. Have a device that isn't listed? [Open an issue](https://github.com/Stealthee/Lynapse2/issues).

## Screenshots

| Dashboard | Macros |
|---|---|
| ![Dashboard](docs/screenshots/dashboard.png) | ![Macros](docs/screenshots/macros.png) |
| **BlackShark V3 Pro: Sound** | **BlackShark V3 Pro: EQ, game profiles, volume** |
| ![BlackShark V3 Pro Sound tab](docs/screenshots/headset-sound.png) | ![BlackShark V3 Pro EQ](docs/screenshots/headset-eq.png) |

**System tray:** hover the Lynapse icon for every device's battery; optional per-device battery icons (86, 100).

![Tray hover text and battery icons](docs/screenshots/tray.png)

## Features

**Razer BlackShark V3 Pro (full support)**
- **Sound:** 10-band headphone EQ with presets (stored on the headset), game/chat balance, volume, **Spatial Audio**
  (virtual surround, optional, see below)
- **Enhancement:** Audio Enhancement (Sound Normalization, Bass Boost, Voice Clarity), Ultra-Low Latency, ANC/Ambient + level,
  in-call audio mix
- **Mic:** mic volume, Mic Enhancement (Volume Normalization, Vocal Clarity, Mic Noise Cancellation, Voice Gate),
  mic EQ presets + 10 bands (Default / Esports / Broadcast / Flat), sidetone, audio prompts
- **Power:** sleep timer, dongle LED mode
- **Audio Swap:** moves sound and mic to your speakers, monitors and another mic while the headset is off
- **Demo:** a 7.1 test clip to hear Spatial Audio
- Tray quick settings, scroll-wheel pop-ups (game/chat balance, sidetone), per-game profiles (Spatial Audio + EQ while a game is focused)

**Razer BlackShark V3**
- 10-band headphone EQ, game/chat balance, mic EQ presets and bands, sidetone, audio prompts, and microphone/headphone volume
- With the dongle: indicator LED and sleep timer
- **Audio Swap**, as on the Pro (untested on the V3)
- Pro-only ANC, Pro audio enhancement, and per-game profiles are not shown

**Razer Viper V3 Pro (full support)**
- DPI stages, polling rate up to 8000 Hz on the dongle, smart polling-rate switching for full-screen games
- Button remapping + Hypershift layer + macros (software, via evdev/uinput), sensitivity matcher
- Sleep timer, low-power threshold, dongle LED

**Any other Razer device (basic support)**
- Its own tab with name, connection, firmware, battery
- Mouse: DPI, polling rate, sleep timer, low-battery level
- Headset: volume and mic volume (PipeWire)
- Keyboard / mouse lighting: brightness and Off / Static (colour) / Spectrum / Wave / Breathing, per zone
- Only what the device's driver offers is shown. Want more specific support? Contact [Stealthee](https://github.com/Stealthee) (open an issue).

**Everywhere**
- Tray icon whose hover text lists every connected device's battery; optional per-device battery icons in the tray
- Profiles per device, autostart minimised to the tray

### About Audio / Mic Enhancement

In Synapse these run as THX software on the PC, not in the headset. Lynapse rebuilds them as PipeWire filter-chains whose
settings were **fitted to measurements of the real thing** (playback within ~0.4 dB, mic within ~2 dB). Like Synapse, one
mode per side is active at a time. Switching a side on routes your game audio / mic through
"BlackShark V3 Pro Game (Enhanced)" / "BlackShark V3 Pro Mic (Enhanced)". The first time, PipeWire restarts once.
The dynamics run in a small bundled LADSPA plugin (`dsp/razer_dyn.c`), compiled automatically during the build.

### About Spatial Audio

Spatial Audio is a PipeWire convolution filter that makes stereo game sound feel like it comes from around you. It
needs an **HRIR** (head-related impulse response) file. Lynapse ships a free one, `assets/spatial/lynapse-kemar.wav`,
built from the MIT KEMAR dummy-head measurements (see [credits](assets/spatial/CREDITS.md)).

It is **not** Razer's Spatial Audio (that is proprietary Windows software). You can use any other 14-channel
HeSuVi-format HRIR you are allowed to use: `./install-with-spatial.sh --hrir /path/to/file.wav`.

**Closer to Synapse (optional):** if you dual-boot Windows with Razer Synapse, `dsp/synapse/build.py` builds a Spatial
Audio filter and Demo-page clip from **your own** Synapse install: the headset's measured HRTF plus the room
reflections and reverb of your Synapse room preset. Nothing from Razer is shipped in this repo. See
[dsp/synapse/README.md](dsp/synapse/README.md).

## Install

Requirements: a Linux desktop with **PipeWire** (+ WirePlumber).
Made on KDE Plasma (Wayland). The tray and window work elsewhere; the per-game features use KWin scripts.

1. **Choose how Lynapse talks to your device** (Lynapse uses the driver if it is loaded):

   | Device | With OpenRazer | Without OpenRazer |
   |---|---|---|
   | BlackShark V3 Pro | [Patched driver](https://github.com/Stealthee/openrazer-v3pro-custom-driver) + [USB quirk](#usb-quirk-for-the-blackshark-v3-and-v3-pro) | Yes, with the [USB quirk](#usb-quirk-for-the-blackshark-v3-and-v3-pro) |
   | BlackShark V3 | [Patched driver](https://github.com/Stealthee/openrazer-v3pro-custom-driver) + [USB quirk](#usb-quirk-for-the-blackshark-v3-and-v3-pro) | Yes, with the [USB quirk](#usb-quirk-for-the-blackshark-v3-and-v3-pro) (untested, testers wanted) |
   | Viper V3 Pro | Stock OpenRazer | Yes, no quirk needed |
   | Any other Razer device | Stock OpenRazer (for example `openrazer-driver-dkms` on Arch) | Name and battery at most |

   Without OpenRazer is the way to go on kernels that only load signed modules, such as CachyOS's EAC kernel. Lynapse
   then controls the device directly through `/dev/hidraw`; its installer adds the udev rule this needs.
2. **Lynapse:**
   ```sh
   git clone https://github.com/Stealthee/Lynapse2.git
   cd Lynapse2
   ./install-with-spatial.sh       # app + Spatial Audio (recommended for headsets)
   # or
   ./install-without-spatial.sh    # app only
   ```
   The script installs the build dependencies it is missing (Arch/CachyOS, Fedora, Debian/Ubuntu; it asks for your password
   for that), builds the app, installs it to `~/.local/bin/razerctl` with an app-menu entry and autostart, and with
   Spatial Audio also sets up the PipeWire filter. Connect the headset first so the filter is pointed at it.
   Options: `--no-deps`, `--no-autostart`, `--hrir FILE`. `./install.sh --help` lists them.

### USB quirk for the BlackShark V3 and V3 Pro

When it is plugged in, the headset's dongle checks how the PC reads it. Read the usual Linux way, it plays sound but
ignores all settings and reports no battery. A kernel option makes Linux read it the way Windows does. You need it
**with or without OpenRazer**, and you need both:

**1. A kernel that has this quirk** (check yours with `uname -r`):

| Kernel series | Minimum version |
|---|---|
| 7.2 and newer | any |
| 7.1 | 7.1.9 |
| 6.18 LTS | 6.18.45 |
| 6.12 LTS, 6.6 LTS | not available |

**2. The option for your headset**, added to your kernel command line:

| Headset | Kernel option |
|---|---|
| **BlackShark V3 Pro** | `usbcore.quirks=1532:0577:r,1532:0576:r` |
| **BlackShark V3 Pro for Xbox** (experimental) | `usbcore.quirks=1532:0a55:r,1532:0a4e:r` |
| **BlackShark V3** | `usbcore.quirks=1532:057a:r,1532:0579:r` |

(The first ID is the dongle, the second the USB cable.) If you already have a `usbcore.quirks=` option, add these to it
with a comma; don't add a second one. It can't go in `/etc/modprobe.d` on most distros, because `usbcore` is built into
the kernel.

Where to add it:

| Boot loader | Edit | Then run |
|---|---|---|
| GRUB | `GRUB_CMDLINE_LINUX_DEFAULT` in `/etc/default/grub` | `sudo grub-mkconfig -o /boot/grub/grub.cfg` (Debian/Ubuntu: `sudo update-grub`) |
| GRUB on Fedora | nothing | `sudo grubby --update-kernel=ALL --args="<option>"` |
| systemd-boot (CachyOS) | `LINUX_OPTIONS` in `/etc/sdboot-manage.conf` | `sudo sdboot-manage gen` |
| Limine (CachyOS) | `KERNEL_CMDLINE[default]` in `/etc/default/limine` | `sudo limine-mkinitcpio` |
| rEFInd | the line you boot with in `/boot/refind_linux.conf` | nothing |

If you boot more than one kernel (for example the EAC kernel), make sure the one you boot has the option too.

**3. Reboot, then unplug the dongle and plug it back in.** To check that the option is on:
```sh
cat /sys/module/usbcore/parameters/quirks
```
It should print the IDs from the table above.

**Update:** Lynapse tells you when a new version is out (a notification, plus an entry in the tray menu; switch it off
under Settings → Check for updates). To update, run this in your Lynapse2 folder:
```sh
./update.sh
```
It gets the latest version, rebuilds and reinstalls the app, and restarts it. Your settings, your autostart choice and your
Spatial Audio filter (including one built with `dsp/synapse/build.py`) are kept. The notification's **Copy update
command** button puts the exact command on your clipboard. Updating from 2.1 or older (no `update.sh` yet):
`cd Lynapse2 && git pull && ./update.sh`. The update check only asks GitHub for the latest release number; nothing
about you or your devices is sent.
**Uninstall:** `./uninstall.sh` (add `--purge` to also delete your settings).

## Troubleshooting

- **No device tab:** check the driver is loaded: `ls /sys/bus/hid/drivers/ | grep razer`. For a BlackShark V3 Pro without the driver, `razerctl --hid` shows whether Lynapse can reach it directly.
- **Spatial Audio is greyed out:** the filter isn't loaded. Re-run `./install-with-spatial.sh` and check
  `journalctl --user -u pipewire -b | tail`.
- **Enhancement doesn't switch on:** `journalctl --user -u pipewire -b | tail` usually shows why.
- The app's internal name is still `razerctl` (binary, `~/.config/razerctl`, PipeWire node names).

## Building by hand

```sh
cd src-tauri && cargo build --release      # needs Rust, a C compiler, webkit2gtk-4.1, gtk3, ayatana-appindicator, ladspa.h
./target/release/razerctl
```
`dsp/enh.py` is the reference model for the enhancement chains and `dsp/make_hrir.py` regenerates the KEMAR HRIR.
`src-tauri/vendor/tray-icon` is tray-icon 0.25.1 with a one-line patch so the tray hover text works on Linux.

## Credits

- Created by **ShenaniganJoe** (GitHub: [Stealthee](https://github.com/Stealthee)). Want another device supported? Open an
  issue or email j71rivera@gmail.com with screenshots of the device's pages in Synapse. If you like Lynapse, you can
  donate to his Cash App: **$j71rivera**.
- Successor to **Lynapse** ([mehmetbayoglu/blackshark-control](https://github.com/mehmetbayoglu/blackshark-control),
  GPL-2.0-or-later), which some parts (mic EQ tables, the spatial filter) come from.
- [openrazer](https://github.com/openrazer/openrazer) for the device drivers.
- HRTF data: Bill Gardner and Keith Martin, MIT Media Lab, "HRTF Measurements of a KEMAR Dummy-Head Microphone" (1994).

## License

GPL-2.0-or-later. See [LICENSE](LICENSE). The bundled tray-icon patch keeps its MIT/Apache-2.0 license.
