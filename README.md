<img src="docs/icon.png" width="72" align="left" alt="">

# Deep Field Viewer

A fast Windows viewer for huge images, the multi-gigapixel TIFFs that space telescopes publish, with a crop tool that turns any part of one into a print file or a wallpaper. It opens and saves the other common image formats too (see [Formats](#formats)).

<br clear="left">

![Viewing a 45,680 × 28,406 px image](docs/view.jpg)

## Why

Most viewers either refuse a 50,000 px TIFF or take ten seconds or more to open it, because they decompress it on a single CPU core. Deep Field Viewer decodes it on every core at once into memory and builds a zoom pyramid as it goes, so a 4 GB image is on screen in about 1.5 seconds and zooms and pans with no waiting.

| 45,680 × 28,406 px deflate TIFF (3.9 GB of pixels) | Typical single-core viewer | Deep Field Viewer |
|---|---|---|
| Open to full resolution | ~11 s | ~1.5 s |
| Export a 36 × 24 in print at 300 PPI (JPEG) | ~12 s | ~1.8 s |
| Export a 1920 × 1080 wallpaper | ~9 s | ~0.7 s |

*Measured with version 1.0 on a 16-core / 32-thread Ryzen 9 9950X3D. Fewer cores means slower loading, but it still scales with whatever the PC has.*

### What version 1.1 made faster

Version 1.1 adds `dfv_core.dll`, a small library of the app's own written in Rust, that does on every core what used to run on one: reading and writing PNG, reading and writing JPEG with restart markers, the half-size copies of the zoom pyramid, and the resizing and turning of crops. The app works without it, only slower; the "without" column is what runs then.

| 10800 × 7200 px RGB picture (78 MP) | Without dfv_core.dll | With it |
|---|---|---|
| Open a PNG saved by another program | 0.77 s | 0.08 s |
| Open a JPEG with restart markers (every JPEG this app saves) | 0.51 s | 0.06 s |
| Save the whole picture as JPEG, quality 95 | 0.30 s | 0.04 s |
| Save the whole picture as PNG | 0.26 s (126 MB) | 0.07 s (108 MB) |
| Shrink 3.3× in linear light and save as TIFF | 0.36 s | 0.06 s |

| galactic-center.tif, 48,751 × 53,910 px (6 GB file) | Without dfv_core.dll | With it |
|---|---|---|
| Save the whole picture as PNG | 9.6 s | 3.6 s |
| Shrink 3.3× in linear light and save as TIFF | 12.4 s | 1.0 s |
| Turned crop (7.3°) saved as TIFF | 1.4 s | 0.5 s |

Other formats read on every core through their own libraries: a 10800 × 7200 AVIF opens in about 0.2 s (through libvips alone it takes 2.8 s), and a half-float OpenEXR of that size in 0.8 s.

*Measured on the same Ryzen 9 9950X3D (16 cores, 32 threads; the app uses 28 worker threads there), best of 5 runs with the two roads alternating, while other programs were running. JPEGs without restart markers (most cameras' and other programs' files) still open through libvips, at about the same speed as before: 0.45 s for a 10800 × 7200 one.*

## Features

**Viewing**
- Scroll to zoom at the cursor, from the whole image down to single pixels; drag to pan
- Double-click to switch between 100% and fit; full screen (F11)
- PgUp / PgDn steps through the other images in the folder (a file that won't open is passed over on the next press)
- Pixel coordinates and RGB values under the cursor
- Colour-managed display: a picture with a colour profile (Adobe RGB, Display P3, ProPhoto and so on) is shown converted to sRGB, so its colours look as meant on an ordinary monitor
- A damaged or cut-short file is shown as far as it can be read, with a warning in the status line
- Drag and drop, and "Open with" from Explorer

**Crop and export** (press **C**)

![Crop tool with a turned 4K wallpaper box](docs/crop.jpg)

- **Print:** pick a size in inches (8 × 10 up to 48 × 96, or custom) and a PPI, or keep every source pixel. It shows the real detail you'll get at that size and warns about upsampling or a PPI that's too low for a print lab.
- **Screen / wallpaper:** pick a resolution (Full HD, 4K, 5K, 8K, ultrawide, phone…) or type your own.
- Turn the crop box to any angle by dragging its handle (Shift snaps to 15°) or typing the angle; the export is straightened.
- Thirds grid, and a ¼" trim-safe line that shows what a print lab's edge trim may cut off.
- Save in any format of the [Save](#formats) column. Lossy formats get a quality setting (one scale for all of them: 90 means about what JPEG quality 90 gives) and, where the format has one, a lossless choice. JPEGs are saved without chroma subsampling.
- Lanczos resampling, with optional linear-light downsampling that keeps faint stars brighter.
- Colour profiles: sRGB and Adobe RGB are kept, anything else is converted to sRGB, and untagged images are tagged as sRGB.

**Save as** (**Ctrl+S**) saves the whole picture, every pixel, in another format. Typing an extension (`.webp`, `.jxl` …) picks the format; otherwise the type chosen in the dialog does.

## Formats

Everything is opened into an **8 bits per channel RGB** picture, and saved from it:

- 16-bit pictures (other than FITS) keep their top 8 bits. Saving a 16-bit original says that it is saved with 8 bits per channel.
- Floating-point pictures (OpenEXR, Radiance HDR, PFM) go through the sRGB curve; values above 1 are clipped, there is no tone mapping.
- FITS files, and TIFFs that don't say which number is white (floats outside 0–1, 32-bit, signed), are scaled from their darkest to their brightest pixels; data that is still linear (a dark sky with a few bright stars) gets the usual astronomy auto-stretch.
- Transparency is laid on white. Grey pictures are shown and saved as RGB.
- Only the first page of a multi-page file and the first frame of an animation are read.

| Format | Extensions | Open | Save | Notes |
|---|---|---|---|---|
| TIFF, BigTIFF | .tif .tiff .btf .tf8 | ✓ | ✓ LZW | Grey and RGB TIFFs in strips or tiles (deflate, LZW, Zstandard, LZMA, PackBits, LERC, JPEG 2000, JPEG XL, WebP, uncompressed …) are read on every core; other layouts through libvips or tifffile. |
| JPEG | .jpg .jpeg .jpe .jfif | ✓ | ✓ | Files with restart markers are read on every core, others through libvips. CMYK JPEGs are converted. Up to 65,500 px a side. |
| PNG | .png | ✓ | ✓ lossless | Read and written on every core with dfv_core.dll. An animated PNG shows its first frame. |
| APNG | .apng | first frame | | |
| WebP | .webp | ✓ | ✓ lossy or lossless | Up to 16,383 px a side; lossy up to 150 megapixels. |
| GIF | .gif | first frame | ✓ | 256 colours: photos show banding. |
| AVIF | .avif | ✓ | ✓ lossy or lossless | Up to 16,384 px a side. Slow to write and needs a lot of memory for it. |
| HEIC / HEIF | .heic .heif | ✓ with codecs | | Decoded by Windows: needs Microsoft's **HEIF Image Extensions** and **HEVC Video Extensions** from the Microsoft Store. |
| JPEG XL | .jxl | ✓ | ✓ lossy or lossless | |
| JPEG 2000 | .jp2 .j2k .j2c .jpc .jpf .jpx | ✓ | ✓ .jp2, lossy or lossless | |
| JPEG XR | .jxr .wdp .hdp | ✓ | ✓ | |
| JPEG-LS | .jls | ✓ | | |
| FITS | .fits .fit .fts | ✓ | ✓ 8-bit RGB cube | The first image in the file, including tile-compressed ones (Rice, GZIP, as fpack writes them). |
| Photoshop | .psd .psb | ✓ | | The flattened picture Photoshop stores in the file (8, 16 or 32 bits; RGB, grey, duotone, CMYK; Lab shown as its lightness); layers are not read. |
| Camera RAW | .dng .cr2 .cr3 .nef .nrw .arw .srf .sr2 .raf .orf .rw2 .pef .srw .erf .kdc .dcr .mrw .3fr .x3f | ✓ with codec | | Decoded by Windows: needs Microsoft's free **Raw Image Extension** from the Microsoft Store. Cameras newer than the extension may not open. |
| OpenEXR, Radiance HDR, PFM | .exr .hdr .pfm | ✓ | | See the floating-point note above. |
| BMP | .bmp .dib | ✓ | ✓ uncompressed | Up to 32,767 px a side. |
| TGA | .tga | ✓ | ✓ uncompressed | |
| QOI | .qoi | ✓ | ✓ lossless | Up to about 400 megapixels. |
| Netpbm | .ppm .pgm .pbm .pnm .pam | ✓ | ✓ .ppm | |
| DDS | .dds | ✓ | | |
| Icons | .ico .cur .icns | ✓ | ✓ .ico | An ICO is saved as one 256 × 256 px icon, the picture shrunk onto it. |
| Older formats | .pcx .sgi .rgb .bw .ras .xbm .xpm .im .msp .dcx .blp .pcd | ✓ | | Through Pillow. |
| SVG | .svg | ✓ | | Drawn as pixels by libvips; a small drawing is drawn enlarged to about 4,000 px on its long side. |
| PDF | | | ✓ one page | Write-only: one page at the size and PPI chosen. |

## Download

**[⬇ Download the latest version](https://github.com/Lilmill2000/deep-field-viewer/releases/latest)** for 64-bit Windows 10 or 11. Nothing else is needed: Python and all the libraries are built in.

- **DeepFieldViewer-…-Setup.exe** (recommended, about 42 MB): run it and click through. It installs for your user account only (no admin password), adds a Start menu entry and puts Deep Field Viewer in the right-click **Open with** menu for every type in the table above. It does not change your default apps. You can uninstall it from **Settings > Apps**.
- **DeepFieldViewer-…-Portable.zip** (about 64 MB): extract it anywhere, even a USB stick, and run `Deep Field Viewer.exe` inside. Nothing is installed. Either way the app takes about 150 MB on disk.

> **"Windows protected your PC"?** Windows SmartScreen warns about new downloads until enough people have run them. Click **More info** > **Run anyway**. Releases are built from this source code by [GitHub Actions](.github/workflows/build.yml); see the [code signing policy](CODE_SIGNING_POLICY.md).

To make it your default TIFF viewer, right-click a `.tif` > **Open with** > **Choose another app** > **Deep Field Viewer** > **Always**.

## Run from source

If you'd rather run the Python code directly, you need **64-bit Windows 10 or 11** and **[Python 3.10 or newer](https://www.python.org/downloads/)** (64-bit; the releases and the tests use 3.14).

1. Download this repository (green **Code** button > **Download ZIP**, then extract it) or `git clone` it, and put the folder where you want it to live.
2. In that folder, right-click **setup.ps1** > **Run with PowerShell**, or run:
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\setup.ps1
   ```

Setup installs the libraries into a private `.venv` folder, builds `dfv_core.dll` if [Rust](https://rustup.rs) is installed (and says it skipped it if not), builds the small `Deep Field Viewer.exe` launcher, adds a Start menu shortcut, and adds the app to the **Open with** list for every type in the [Formats](#formats) table. It does not change your default apps.

No administrator rights are needed. To remove it, run `.\setup.ps1 -Uninstall` and then delete the folder.

### Building dfv_core.dll

The Rust source is in `native\`. With Rust installed (`winget install Rustlang.Rustup`, or [rustup.rs](https://rustup.rs)):

```powershell
powershell -ExecutionPolicy Bypass -File native\build.ps1 -Test
```

It builds `dfv_core.dll` next to `imaging.py` (and with `-Test` runs the crate's own tests first). It uses Visual Studio's C++ linker when that is installed, and otherwise installs and uses Rust's GNU toolchain, which brings its own linker, so no C compiler is needed. The DLL uses AVX2 when the CPU has it and SSE4.1 or SSE2 otherwise.

Without the DLL every job falls back to libvips, numpy or Python code that gives the same pictures, just slower (see the table above). PNGs saved with the DLL open through libvips, more slowly, in a copy of the app that doesn't have it.

## Will it run on my PC?

It adapts to the machine:

- **CPU cores:** loading uses all but one or two threads, so 4 threads uses 3 and 32 threads uses 28. A 4-thread PC opens the image above in about 3–6 seconds.
- **Memory:** before loading it checks free RAM. The image above needs about 5 GB to hold at full resolution, and a 55,000 × 58,000 px one about 13 GB. If an image doesn't fit, it keeps a half- or quarter-size copy for viewing (still sharp at normal zoom), and exports read the file from disk instead. That's slower (10–20 s for a big print) but gives the same result.
- **Fast paths:** grey and RGB TIFFs in strips or tiles and FITS are decoded on every core, and so are PNGs and JPEGs with restart markers when `dfv_core.dll` is there. Other JPEGs, WebP, GIF and SVG go through libvips (streamed, on fewer cores); the other formats are decoded whole by the library that reads them best.
- **Display:** works with any display scaling, and over Remote Desktop (it doesn't need a GPU). Colours are converted for an sRGB monitor; the monitor's own profile is not applied.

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
| `+` · `-` | zoom in · out | |
| C · Esc | crop tool on · off | |
| Ctrl+O · Ctrl+S | open · save as another format | |
| PgUp / PgDn | previous / next image | |
| F11 | full screen | |

## Limitations

- 8 bits per channel throughout: 16-bit and floating-point pictures are viewed and saved as 8-bit. There is no 16-bit output.
- Only the first page or frame of multi-page and animated files.
- No editing beyond cropping, turning and resizing.
- HEIC and camera RAW open only with Microsoft's Store extensions installed, and RAW files are developed by Windows' codec with its default settings.
- Some formats cap the size of a saved picture (WebP 16,383 px a side, AVIF 16,384 px, BMP 32,767 px, JPEG 65,500 px); the app says so before saving.
- Pictures larger than free memory are viewed from a half- or quarter-size copy, and their exports are read from disk, which is slower.
- 64-bit Windows 10 or 11 only.

## How it works

- `imaging.py` is the engine. It decodes TIFF strips or tiles in parallel with [tifffile](https://github.com/cgohlke/tifffile) and [imagecodecs](https://github.com/cgohlke/imagecodecs) straight into a NumPy array, builds a 2× pyramid band by band as it goes, and resamples, turns and saves crops. [libvips](https://www.libvips.org/) (through [pyvips](https://github.com/libvips/pyvips)) streams the formats it reads best, colour-manages, and takes over for pictures too big for memory.
- `formats.py` recognises a file from its first bytes and picks the reader for it (imagecodecs, Pillow, small readers of its own for Photoshop, PFM and PAM, or Windows' own codecs), and holds the table of save formats and every encoder's settings.
- `dfv_core.dll` (Rust, in `native\`, loaded by `native.py`) has the multi-core routines: the half-size copies (it replaced OpenCV, which is no longer needed), PNG reading and writing, Lanczos resizing and the turned-crop resampling, and the JPEG strip encoder and damage check that `jpeg_parallel.py` uses to write and read JPEGs on every core (it decodes each stretch between restart markers with libjpeg-turbo, through imagecodecs).
- `deep_field_viewer.py` is the window ([Qt](https://www.qt.io/) through PySide6). It draws only the visible part of the right pyramid level, straight from memory with no copying, so a frame takes a few milliseconds. The engine is imported on a thread while the window opens. `previews.py` finds the small preview (3,000 px) the engine caches for each picture, so a picture opened again shows at once while it loads.
- `launcher.cs` is the tiny `Deep Field Viewer.exe` that gives Windows a real program for "Open with" and the taskbar when running from source. `setup.ps1` compiles it with the C# compiler built into Windows.
- `packaging\` builds the release downloads: [PyInstaller](https://pyinstaller.org/) bundles Python and the libraries into a standalone app (`bundle.py` lists the codec modules it takes and checks that every one the code calls is there), and [Inno Setup](https://jrsoftware.org/isinfo.php) wraps it into the installer. To build locally, run `native\build.ps1`, then `packaging\build.ps1 -SelfTest` (after `pip install pyinstaller` in the `.venv`, and `winget install JRSoftware.InnoSetup`). `-SelfTest` runs the built app's `--self-test`, which opens a test picture, exports it several ways and saves and reopens it in every format, and fails unless `dfv_core.dll` and every codec did their part.

**Tests:** `tests\` holds plain Python scripts. Run them all with `.venv\Scripts\python.exe tests\run_all.py` (about two minutes; pass part of a file name to run only some).

**Making a release:** raise `__version__` in `deep_field_viewer.py`, commit, then `git tag v1.2.3` and `git push --tags`. GitHub Actions builds and tests `dfv_core.dll`, runs the tests, builds the app and self-tests it, signs it (after approval in SignPath), builds the installer, installs, runs and uninstalls it, and publishes the release. Every push and pull request runs the same steps short of signing and publishing.

## Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org). Details, team roles and privacy policy: [CODE_SIGNING_POLICY.md](CODE_SIGNING_POLICY.md).

## Credits

Screenshot image: *Gum 31*. Image: NASA, STScI, Caltech/IPAC; image processing: Joseph DePasquale (STScI), Alyssa Pagan (STScI), Robert Hurt (Caltech/IPAC), Dario Fadda (STScI), Maxime Rizzo (NASA Goddard).

This project is not affiliated with NASA or STScI.

## License

[MIT](LICENSE)
