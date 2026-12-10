<img src="docs/icon.png" width="72" align="left" alt="">

# Deep Field Viewer

A fast Windows viewer for huge images, the multi-gigapixel TIFFs that space telescopes publish, with a crop tool that turns any part of one into a print file or a wallpaper.

<br clear="left">

![Viewing a 45,680 × 28,406 px image](docs/view.jpg)

## Why

Most viewers either refuse a 50,000 px TIFF or take ten seconds or more to open it, because they decompress it on a single CPU core. Deep Field Viewer decodes it on every core at once into memory and builds a zoom pyramid as it goes, so a 4 GB image is on screen in about 1.5 seconds and zooms and pans with no waiting.

| 45,680 × 28,406 px deflate TIFF (3.9 GB of pixels) | Typical single-core viewer | Deep Field Viewer |
|---|---|---|
| Open to full resolution | ~11 s | ~1.5 s |
| Export a 36 × 24 in print at 300 PPI (JPEG) | ~12 s | ~1.8 s |
| Export a 1920 × 1080 wallpaper | ~9 s | ~0.7 s |

*Measured on a 16-core / 32-thread Ryzen 9950X3D. Fewer cores means slower loading, but it still scales with whatever the PC has.*

## Features

**Viewing**
- Scroll to zoom at the cursor, from the whole image down to single pixels; drag to pan
- Double-click to switch between 100% and fit; full screen (F11)
- PgUp / PgDn steps through the other images in the folder
- Pixel coordinates and RGB values under the cursor
- Drag and drop, and "Open with" from Explorer

**Crop and export** (press **C**)

![Crop tool with a turned 4K wallpaper box](docs/crop.jpg)

- **Print:** pick a size in inches (8 × 10 up to 48 × 96, or custom) and a PPI, or keep every source pixel. It shows the real detail you'll get at that size and warns about upsampling or a PPI that's too low for a print lab.
- **Screen / wallpaper:** pick a resolution (Full HD, 4K, 5K, 8K, ultrawide, phone…) or type your own.
- Turn the crop box to any angle by dragging its handle (Shift snaps to 15°) or typing the angle; the export is straightened.
- Thirds grid, and a ¼" trim-safe line that shows what a print lab's edge trim may cut off.
- JPEG (quality 100, no chroma subsampling), lossless TIFF (LZW) or PNG; Lanczos resampling, with optional linear-light downsampling that keeps faint stars brighter.
- Colour profiles: sRGB and Adobe RGB are kept, anything else is converted to sRGB, and untagged images are tagged as sRGB.

## Download

**[⬇ Download the latest version](https://github.com/Lilmill2000/deep-field-viewer/releases/latest)** for 64-bit Windows 10 or 11. Nothing else is needed: Python and all the libraries are built in.

- **DeepFieldViewer-…-Setup.exe** (recommended): run it and click through. It installs for your user account only (no admin password), adds a Start menu entry and puts Deep Field Viewer in the right-click **Open with** menu for images. You can uninstall it from **Settings > Apps**.
- **DeepFieldViewer-…-Portable.zip**: extract it anywhere, even a USB stick, and run `Deep Field Viewer.exe` inside. Nothing is installed.

> **"Windows protected your PC"?** Windows SmartScreen warns about new downloads until enough people have run them. Click **More info** > **Run anyway**. Releases are built from this source code by [GitHub Actions](.github/workflows/build.yml); see the [code signing policy](CODE_SIGNING_POLICY.md).

To make it your default TIFF viewer, right-click a `.tif` > **Open with** > **Choose another app** > **Deep Field Viewer** > **Always**.

## Run from source

If you'd rather run the Python code directly, you need **64-bit Windows 10 or 11** and **[Python 3.10 or newer](https://www.python.org/downloads/)** (64-bit).

1. Download this repository (green **Code** button > **Download ZIP**, then extract it) or `git clone` it, and put the folder where you want it to live.
2. In that folder, right-click **setup.ps1** > **Run with PowerShell**, or run:
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\setup.ps1
   ```

Setup installs the libraries into a private `.venv` folder, builds the small `Deep Field Viewer.exe` launcher, adds a Start menu shortcut, and adds the app to the **Open with** list for TIFF, PNG, JPEG, WebP and JPEG XL. It does not change your default apps. To make it your TIFF viewer, right-click a `.tif` > **Open with** > **Choose another app** > **Deep Field Viewer** > **Always**.

No administrator rights are needed. To remove it, run `.\setup.ps1 -Uninstall` and then delete the folder.

## Will it run on my PC?

It adapts to the machine:

- **CPU cores:** loading uses all but one or two threads, so 4 threads uses 3 and 32 threads uses 28. A 4-thread PC opens the image above in about 3–6 seconds.
- **Memory:** before loading it checks free RAM. The image above needs about 5 GB to hold at full resolution, and a 55,000 × 58,000 px one about 13 GB. If an image doesn't fit, it keeps a half- or quarter-size copy for viewing (still sharp at normal zoom), and exports read the file from disk instead. That's slower (10–20 s for a big print) but gives exactly the same result.
- **Fast path:** 8-bit RGB TIFFs made of strips or tiles (deflate, LZW, uncompressed and more) get the parallel decoder. Anything else, such as 16-bit, greyscale, PNG or one-strip TIFFs, still opens through libvips, just on fewer cores.
- **Display:** works with any display scaling, and over Remote Desktop (it doesn't need a GPU).

## Keys

| | View | Crop tool on |
|---|---|---|
| Scroll | zoom at cursor | zoom at cursor |
| Shift + scroll | | resize the box |
| Ctrl + scroll | | turn the box |
| Drag | pan | move the box / a corner / the turn handle; outside the box pans |
| Arrow keys | pan | nudge the box (Shift = 10×) |
| `[` `]` / `{` `}` | | turn 0.1° / 1° |
| F or 0 · 1 | fit · 100% | |
| C · Esc | crop tool on · off | |
| PgUp / PgDn | previous / next image | |
| F11 | full screen | |

## How it works

- `imaging.py` is the engine. It uses [tifffile](https://github.com/cgohlke/tifffile) and [imagecodecs](https://github.com/cgohlke/imagecodecs) to decode TIFF strips or tiles in parallel straight into a NumPy array, builds a 2× box-filter pyramid band by band with [OpenCV](https://opencv.org/), and uses [libvips](https://www.libvips.org/) (through [pyvips](https://github.com/libvips/pyvips)) for Lanczos resampling, rotation, colour management and saving.
- `deep_field_viewer.py` is the window ([Qt](https://www.qt.io/) through PySide6). It draws only the visible part of the right pyramid level, straight from memory with no copying, so a frame takes a few milliseconds.
- `launcher.cs` is the tiny `Deep Field Viewer.exe` that gives Windows a real program for "Open with" and the taskbar when running from source. `setup.ps1` compiles it with the C# compiler built into Windows.
- `packaging\` builds the release downloads: [PyInstaller](https://pyinstaller.org/) bundles Python and the libraries into a standalone app, and [Inno Setup](https://jrsoftware.org/isinfo.php) wraps it into the installer. GitHub Actions runs it for every push and publishes a release for every `v*` tag. To build locally, run `packaging\build.ps1` (after `pip install pyinstaller` in the `.venv`, and `winget install JRSoftware.InnoSetup`).

**Making a release:** raise `__version__` in `deep_field_viewer.py`, commit, then `git tag v1.2.3` and `git push --tags`. The workflow builds, tests, signs (after approval in SignPath) and publishes it.

## Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org). Details, team roles and privacy policy: [CODE_SIGNING_POLICY.md](CODE_SIGNING_POLICY.md).

## Credits

Screenshot image: *Gum 31*. Image: NASA, STScI, Caltech/IPAC; image processing: Joseph DePasquale (STScI), Alyssa Pagan (STScI), Robert Hurt (Caltech/IPAC), Dario Fadda (STScI), Maxime Rizzo (NASA Goddard).

This project is not affiliated with NASA or STScI.

## License

[MIT](LICENSE)
