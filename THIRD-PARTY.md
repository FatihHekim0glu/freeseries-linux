# Third-party material

freeseries is licensed under the GNU Affero General Public License v3.0 (see `LICENSE`). It ships or relies on the following work by others.

## Shipped in the repository and the installer

- **FxSound virtual audio driver** (`app/src-tauri/resources/fxvad/`: `fxvad.sys`, `fxvad.inf`, `fxvadntamd64.cat`). Copyright FxSound LLC, AGPL-3.0, derived from Microsoft's SYSVAD sample (MS-LPL). Unmodified binaries from <https://github.com/fxsound2/fxsound-app> (`Installer/Drivers/Version14/win10/x64`), signed by the Microsoft Windows Hardware Compatibility Publisher. Source: <https://github.com/fxsound2/fxsound-driver>. The files must stay byte-identical: rebuilding or re-saving them loses the signature. The INF in FxSound's git repository is LF-normalised; the copy here has its original CRLF line endings restored so it matches the signed catalog.
- **Inter** typeface, via `@fontsource-variable/inter`. Copyright The Inter Project Authors, SIL Open Font License 1.1.
- **Noto Sans** (Regular and Bold). Copyright The Noto Project Authors (<https://github.com/notofonts>), SIL Open Font License 1.1 (text at the end of this file). Not shipped as a font file: `tools/oled-glyphs` rasterises a few sizes into bitmaps, committed as `linux/freeseriesd/src/policy/oled_font.rs` and compiled into `freeseriesd` (Linux package `freeseries`) for the headset base-station OLED.
- **Slint** 1.19 (`linux/freeseries-ui`, the native Linux window), used under its GPL-3.0-only option (compatible with AGPL-3.0-or-later); its dependency `blocking` 1.7.0 is vendored with one patch in `linux/freeseries-ui/vendor/blocking` (MIT OR Apache-2.0). No font file is bundled: the window uses the system font, like the React UI.
- **Settings icon** path from Lucide (<https://lucide.dev>), ISC License.

## Used at run time, not shipped

- **AutoEq** headphone presets (<https://github.com/jaakkopasanen/AutoEq>), MIT License for the project; the underlying measurements belong to their authors (oratory1990, Rtings, crinacle and others). freeseries downloads a preset only when the user picks one and does not redistribute the database.
- **Dolby Atmos for Headphones, DTS Headphone:X, Windows Sonic**: the user's own spatial renderer, used through Windows. freeseries contains none of it.

## Knowledge, not code

- The Arctis Nova Pro Wireless base-station protocol (`src/arctis.rs`) follows what HeadsetControl (GPL-3.0), Dakumodo/Nova_pro_reloaded and hardtekpt/arctis_nova_pro_hid document. No code was copied.
- The PSense presets come from the zhelper fork of G-Helper by this project's author.

Rust and npm dependencies carry their own licenses; `cargo tree` and `npm ls` list them.

## Linux package (`packaging/arch`)

- The Arch package `freeseries` ships `freeseriesd`, a systemd user unit, a udev rule, a desktop file and the icons from `app/src-tauri/icons`. `freeseries-ui` ships the native Slint window as `/usr/bin/freeseries`; the optional `freeseries-ui-webkit` (built only with `FREESERIES_WEBKIT=1`) ships the Tauri/WebKitGTK client as `/usr/bin/freeseries-webkit`. Every package carries `LICENSE`; `freeseries` and `freeseries-ui` also carry this file (with the OFL text below) under `/usr/share/licenses/<package>/`.
- **PipeWire** (`libpipewire`), **WirePlumber**, **D-Bus** (`libdbus`) and **curl** are used at run time as system packages, linked or run as separate processes. They are not shipped here.
- **Slint** (GPL-3.0-only option, see above) with its software renderer, **winit**, **swash**, **fontdb** and their dependencies are linked statically into `freeseries-ui`; `cargo tree --manifest-path linux/freeseries-ui/Cargo.toml` lists them. **fontconfig**, **FreeType**, **libdbus**, **libwayland**, **libxkbcommon** and X11 are system libraries, linked or loaded at run time, not shipped. **Fonts:** the Slint window ships no font file. It draws with the system's sans-serif found through fontconfig (Inter or Noto Sans when installed, as in the React UI's font stack), so no font license travels with the package; the OFL text below covers the fonts named above that the repository or the Windows installer carry.
- **WebKitGTK** and **GTK 3** render the optional window of the package `freeseries-ui-webkit`. They come from the distribution and are not bundled; there is no AppImage or Flatpak.
- The Rust crates linked into `freeseriesd` (`pipewire`, `libspa`, `dbus`, `dbus-crossroads`, `wayland-client`, `wayland-protocols`, `libc`, `serde`, `log` and their dependencies) carry their own licenses; `cargo tree -p freeseriesd` lists them.
- **RNNoise** (Xiph.Org Foundation, Mozilla and contributors, BSD-3-Clause), through the `nnnoiseless` crate of the root `freeseries` crate, which `freeseriesd` links. The crate embeds the RNNoise model weights. Copyright Xiph.Org Foundation, Mozilla Corporation, Jean-Marc Valin and the other RNNoise authors; the BSD-3-Clause notice (binary redistribution must reproduce it) is the `COPYING` of the RNNoise project and ships in the `nnnoiseless` crate.
- The Linux build does not ship the FxSound driver or the Windows installer resources.

## SIL Open Font License 1.1 (Noto Sans, Inter)

Copyright The Noto Project Authors. Copyright The Inter Project Authors. These Font Software licenses are the SIL Open Font License, Version 1.1, copied below and available with a FAQ at <https://openfontlicense.org>.

```
-----------------------------------------------------------
SIL OPEN FONT LICENSE Version 1.1 - 26 February 2007
-----------------------------------------------------------

PREAMBLE
The goals of the Open Font License (OFL) are to stimulate worldwide
development of collaborative font projects, to support the font creation
efforts of academic and linguistic communities, and to provide a free and
open framework in which fonts may be shared and improved in partnership
with others.

The OFL allows the licensed fonts to be used, studied, modified and
redistributed freely as long as they are not sold by themselves. The
fonts, including any derivative works, can be bundled, embedded,
redistributed and/or sold with any software provided that any reserved
names are not used by derivative works. The fonts and derivatives,
however, cannot be released under any other type of license. The
requirement for fonts to remain under this license does not apply
to any document created using the fonts or their derivatives.

DEFINITIONS
"Font Software" refers to the set of files released by the Copyright
Holder(s) under this license and clearly marked as such. This may
include source files, build scripts and documentation.

"Reserved Font Name" refers to any names specified as such after the
copyright statement(s).

"Original Version" refers to the collection of Font Software components as
distributed by the Copyright Holder(s).

"Modified Version" refers to any derivative made by adding to, deleting,
or substituting -- in part or in whole -- any of the components of the
Original Version, by changing formats or by porting the Font Software to a
new environment.

"Author" refers to any designer, engineer, programmer, technical
writer or other person who contributed to the Font Software.

PERMISSION & CONDITIONS
Permission is hereby granted, free of charge, to any person obtaining
a copy of the Font Software, to use, study, copy, merge, embed, modify,
redistribute, and sell modified and unmodified copies of the Font
Software, subject to the following conditions:

1) Neither the Font Software nor any of its individual components,
in Original or Modified Versions, may be sold by itself.

2) Original or Modified Versions of the Font Software may be bundled,
redistributed and/or sold with any software, provided that each copy
contains the above copyright notice and this license. These can be
included either as stand-alone text files, human-readable headers or
in the appropriate machine-readable metadata fields within text or
binary files as long as those fields can be easily viewed by the user.

3) No Modified Version of the Font Software may use the Reserved Font
Name(s) unless explicit written permission is granted by the corresponding
Copyright Holder. This restriction only applies to the primary font name as
presented to the users.

4) The name(s) of the Copyright Holder(s) or the Author(s) of the Font
Software shall not be used to promote, endorse or advertise any
Modified Version, except to acknowledge the contribution(s) of the
Copyright Holder(s) and the Author(s) or with their explicit written
permission.

5) The Font Software, modified or unmodified, in part or in whole,
must be distributed entirely under this license, and must not be
distributed under any other license. The requirement for fonts to
remain under this license does not apply to any document created
using the Font Software.

TERMINATION
This license becomes null and void if any of the above conditions are
not met.

DISCLAIMER
THE FONT SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO ANY WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT
OF COPYRIGHT, PATENT, TRADEMARK, OR OTHER RIGHT. IN NO EVENT SHALL THE
COPYRIGHT HOLDER BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
INCLUDING ANY GENERAL, SPECIAL, INDIRECT, INCIDENTAL, OR CONSEQUENTIAL
DAMAGES, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF THE USE OR INABILITY TO USE THE FONT SOFTWARE OR FROM
OTHER DEALINGS IN THE FONT SOFTWARE.
```
