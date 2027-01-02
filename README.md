<img src="docs/icon.png" width="72" align="left" alt="">

# Deep Field Viewer

A photo viewer and converter for Windows, macOS and Linux. It opens every image format in normal use (see [Formats](#formats)), from phone photos and camera RAW files to the multi-gigapixel TIFFs that space telescopes publish, and it converts them to any format it can write. A crop tool turns any part of a picture into a print file or a wallpaper.
<!-- row: PHASE6_DESIGN 1.1 (systems, the wording about formats), 4.4 (crop tool) -->

<br clear="left">

![Viewing a 45,680 × 28,406 px image](docs/view.jpg)

## Why

Many programs read a picture on a single CPU core and refuse the ones that are too big for memory. Deep Field Viewer does most of its reading, shrinking and saving on all cores, and most pictures that don't fit into memory are shown at a smaller size and saved from the file itself.
<!-- row: PHASE6_DESIGN 6.3 (notes of F20a and F20b), native/dfv_engine/src/budget.rs (cores) -->

These are times for the whole job on the command line, from starting the program to the finished file:

| Picture | to JPEG | to PNG | to TIFF |
|---|---|---|---|
| JPEG photo, 5,202 × 3,464 px (18 MP) | 0.05 s | 0.05 s | 0.07 s |
| PNG, 10,800 × 7,200 px (78 MP) | 0.19 s | 0.23 s | 0.22 s |
| Canon CR2 RAW, 5,184 × 3,456 px (18 MP) | 0.10 s | 0.10 s | 0.12 s |

*Measured on 30 December 2026 on a Ryzen 9 9950X3D (16 cores, 32 threads) while other programs were running, with each format's usual settings. The middle one of 7 runs. A PC with fewer cores takes longer.*

The same kind of job against other programs, on GitHub's test machines. The table says how many times as fast Deep Field Viewer was as the fastest of the others:

| 24-megapixel picture | Windows 11 on Arm | Mac, Apple silicon | Mac, Intel | Linux, x86 | Linux, Arm |
|---|---|---|---|---|---|
| JPEG to PNG | 2.5× | 2.3× | 2.6× | 10.7× | 11.4× |
| JPEG to WebP | 4.6× | 2.5× | 3.2× | 2.6× | 4.4× |
| PNG to JPEG | 4.0× | 2.3× | 4.9× | 5.4× | 4.9× |
| TIFF to JPEG | 6.5× | 3.3× | 5.7× | 3.2× | 3.4× |
| WebP to PNG | 2.4× | 1.8× | 2.1× | 6.1× | 6.5× |
| JPEG to a JPEG of half the size | 3.0× | 2.2× | 2.3× | 2.1× | 2.3× |
| 100 small JPEGs to JPEG | 1.7× | 1.7× | 1.9× | 2.3× | 2.1× |

*Measured on 30 December 2026 on machines with 4 cores (the Apple silicon Mac: 3), on pictures made for the test (the 100 small ones have 2 megapixels each). Each system was tried twice, and the lower result is shown. The others were Windows' own codecs and ImageMagick 7.1.2 on Windows, sips on both Macs, ImageMagick 7.1.2 and libvips 8.19 on the Apple silicon Mac, ImageMagick 6.9.12 and libvips 8.15.1 on Linux, and cwebp and dwebp for WebP: all of them command-line tools or program libraries that convert pictures. All were set to about the same quality, and to PNG files of about the same size. Only sips can't be set as closely: its JPEGs were about half as large again as ours. An ordinary Windows PC was not among these machines.*

HEIC is not in this table, because on Linux and on Macs we are not faster at converting it: turning one into a JPEG takes as long as with the others on Linux, and about as long as with Apple's sips on a Mac with Apple silicon (in one of two tries a little longer).

And opened in the window, against seven other viewers on a Windows PC, in seconds from starting the program to the whole picture on the screen:

| Picture | Deep Field Viewer | The fastest other |
|---|---|---|
| JPEG photo, 12 MP | 0.06 s | 0.17 s (FastStone) |
| JPEG photo, 18 MP | 0.06 s | 0.34 s (XnView MP) |
| HEIC photo, 18 MP | 0.10 s | 0.43 s (XnView MP) |
| Canon CR2 RAW, 18 MP (the JPEG that the camera put in it) | 0.06 s | 0.32 s (XnView MP) |
| PNG, 78 MP | 0.12 s | 0.96 s (IrfanView) |
| TIFF, 604 MP | 0.28 s | 4.93 s (IrfanView) |
| The next picture in a folder of JPEGs, 18 MP each, from the key press | 0.022 s | 0.030 s (nomacs) |

*Measured on 1 January 2027 on the same Ryzen 9 9950X3D, with a screen of 1920 × 1080 and 60 pictures a second. The middle one of 5 runs (the 604-megapixel TIFF: 3; the next picture: 17 key presses), the files already in the PC's memory. The others were Windows Photos, Paint, IrfanView 4.76, XnView MP 1.12.3, FastStone 8.5, ImageGlass 10.0.6 and nomacs 3.22.5. Photos and Paint did not show the 604-megapixel TIFF, and Paint doesn't open CR2. ImageGlass does show that TIFF, but it was not timed here, because its update window lay over the picture (in our earlier tests it took 19 to 24 s); and it did not react to the key that our test pressed for the next picture (Page Down). ImageGlass 10.1, out since 18 December, was not tested. On a PC with fewer cores the lead is smaller.*
<!-- row: docs/GATE6.md, section 3, "On the PC's screen" -->
<!-- row: docs/GATE6.md, section 3 (GitHub's Speed run 52824245088); PHASE6_DESIGN 9.6, "R6, second part" for the first table -->

## Features

**Viewing**
- Scroll to zoom at the cursor, from the whole picture down to single pixels; drag to pan
- Above 100% the picture is smoothed. S, or the button in the top bar, shows its pixels as squares instead, for this picture; the settings (Ctrl+,) say how each picture starts
- Double-click to switch between 100% and fit; full screen (F11)
- PgUp / PgDn steps through the other pictures in the folder
- Animations play by themselves (GIF, WebP, animated PNG, AVIF, JPEG XL); Space pauses them
- Files with several pages show a page count, and Ctrl+PgUp / PgDn turns the page (TIFF, PDF and others)
- SVG drawings and PDF pages are drawn again as you zoom in, so they stay sharp
- Pixel coordinates and RGB values under the cursor
- A picture with a colour profile (Adobe RGB, Display P3, ProPhoto and so on) is shown in its right colours. HDR photos in HEIC, AVIF and JPEG XL are brought into the range of an ordinary screen
- A damaged or cut-short file is shown as far as it can be read, with a warning in the status line
- Drag and drop, and "Open with" from your file manager
<!-- row: PHASE6_DESIGN 4.4 (V14, V15), 5.1 (F11, F23), 5.3 (F7, F18, F19), 6.2 (F8, F8b); keys: native/dfv_app/src/viewer/app_input.rs -->

**Crop and export** (press **C**)

![Crop tool with a turned 4K wallpaper box](docs/crop.jpg)

- **Resolution:** pick a screen (Full HD, 4K, 5K, 8K, ultrawide, phone and others) or type your own size in pixels.
- **Print:** pick a size in inches (8 × 10 up to 48 × 96, or custom) and a PPI, or keep every source pixel. It shows the real detail you get at that size.
- **Freeform:** drag the edges of the box to any shape.
- Turn the crop box to any angle by dragging its handle (Shift snaps to 15°) or by typing the angle. The export is straightened.
- A thirds grid, and a ¼" trim-safe line that shows what a print lab's edge trim may cut off.
- A preview of the result before you save it, with the settings you chose.
- Linear-light shrinking, if you want it: it keeps faint stars brighter.
- Drop several files or a folder on the open panel to convert them all. They go into a folder named Converted beside the first one, and no file that is there is overwritten.

**Save as** (**Ctrl+S**) saves the whole picture, every pixel, in another format.

**What a saved file keeps**
- Transparency, up to 16 bits per channel or floating point, the colour profile, and the photo's details (EXIF, XMP, IPTC), wherever the new format can hold them. The [second table](#formats) says which can. What gets lost is told in one line.
- Animations stay animations in GIF, WebP and PNG. All pages of a file are kept in TIFF and PDF.
- The place where a photo was taken is kept too. Tick **Remove location** to leave it out, or **Remove all details** to leave out everything.
<!-- row: PHASE6_DESIGN 6.1 to 6.5 (E5, F15, M2, B2), words: native/dfv_app/src/viewer/tools/words.rs -->

### On the command line

The same program converts without opening a window. In PowerShell, in the folder where the program is (`%LOCALAPPDATA%\Programs\Deep Field Viewer` after an installation):

```powershell
& ".\Deep Field Viewer" convert photo.heic photo.jpg
& ".\Deep Field Viewer" convert C:\Photos --to webp --out C:\Converted --recurse
& ".\Deep Field Viewer" convert scan1.png scan2.png --out both.pdf
& ".\Deep Field Viewer" info photo.jpg
& ".\Deep Field Viewer" --help
```

On Linux the program is called `dfv` (`dfv convert photo.heic photo.jpg`). On a Mac it is inside the app: `"/Applications/Deep Field Viewer.app/Contents/MacOS/Deep Field Viewer" convert photo.heic photo.jpg`.
<!-- row: PHASE6_DESIGN 6.5 and 7.4 (R9, R3, R4); native/dfv_app/src/args.rs -->

## The engine, for other programs

What opens, shrinks and converts the pictures here can do that for other programs, too: a photo gallery, a file manager, a web application, a Nextcloud. It is an engine that you run on your own machine, not a service on the internet: no picture goes anywhere, and nobody has to host anything. There are three ways in:

- **`dfv-server`** (Linux): a small program that others send a picture to and get a preview, another format or facts about it back, over HTTP or a Unix socket. So it works with any programming language. Each picture is read in a locked-in process of its own, which makes it the way for files from strangers. → [docs/SERVER.md](docs/SERVER.md)
- **A C library**, `deepfield` (Linux, Windows, macOS): the same inside your own program, without that protection. → [docs/EMBED.md](docs/EMBED.md)
- **The command line**, as above, for scripts.

```sh
curl --data-binary @photo.cr2 -o small.jpg "http://127.0.0.1:8790/v1/thumbnail?width=256&height=256"
```

The server and the library are new and not released yet: for now you build them [from source](docs/SERVER.md#building-it).
<!-- row: ENGINE_DESIGN 1, 3 and 5.2 -->

## Formats

<!-- formats: made by packaging/readme_formats.py from the program's own list; don't edit it by hand -->
It opens 47 kinds of picture, by 108 file extensions, and saves in 31 formats.

| Format | Extensions | Open | Save as |
| --- | --- | --- | --- |
| JPEG | .jpg .jpeg .jpe .jfif .mpo | yes | .jpg .jpeg .jpe .jfif |
| PNG | .png | yes | .png |
| APNG | .apng | yes | .apng |
| TIFF | .tif .tiff .btf .tf8 | yes | .tif .tiff |
| WebP | .webp | yes | .webp |
| GIF | .gif | yes | .gif |
| AVIF | .avif .avifs | yes | .avif |
| JPEG XL | .jxl | yes | .jxl |
| HEIC | .heic .heif .hif .heics | yes | no |
| JPEG 2000 | .jp2 .j2k .j2c .jpc .jpf .jpx .jph | yes | .jp2 .j2k |
| JPEG XR | .jxr .wdp .hdp | yes | .jxr .wdp .hdp |
| Camera RAW | .dng .cr2 .cr3 .nef .nrw .arw .srf .sr2 .raf .orf .rw2 .pef .srw .erf .kdc .dcr .mrw .3fr .x3f .crw .rwl .iiq .mos .mef .fff .gpr .raw | yes | no |
| BMP | .bmp .dib | yes | .bmp .dib |
| TGA | .tga | yes | .tga |
| QOI | .qoi | yes | .qoi |
| PPM | .ppm .pgm .pbm .pnm | yes | .ppm .pnm .pgm |
| ICO | .ico | yes | .ico |
| FITS | .fits .fit .fts | yes | .fits .fit .fts |
| SVG | .svg .svgz | yes | no |
| Photoshop | .psd .psb | yes | .psd |
| OpenEXR | .exr | yes | .exr |
| Radiance HDR | .hdr | yes | .hdr |
| PDF | .pdf | yes | .pdf |
| JPEG-LS | .jls | yes | .jls |
| PCX | .pcx | yes | .pcx |
| CUR | .cur | yes | .cur |
| DDS | .dds | yes | .dds |
| PFM | .pfm | yes | .pfm |
| PAM | .pam | yes | .pam |
| ICNS | .icns | yes | .icns |
| SGI | .sgi .rgb .bw | yes | .sgi |
| XBM | .xbm | yes | .xbm |
| XPM | .xpm | yes | .xpm |
| Sun raster | .ras | yes | no |
| IM | .im | yes | no |
| MSP | .msp | yes | no |
| DCX | .dcx | yes | no |
| BLP | .blp | yes | no |
| Photo CD | .pcd | yes | no |
| WBMP | .wbmp | yes | .wbmp |
| DPX | .dpx | yes | no |
| IFF | .iff .lbm .ilbm | yes | no |
| XCF | .xcf | yes | no |
| DICOM | .dcm .dicom | yes | no |
| ANI | .ani | yes | no |
| PICT | .pict .pct | yes | no |
| EPS | .eps .epsi .epsf | yes | no |

What a saved file keeps:

| Format | `KEY` | Loss | Transparency | Bits per channel | Colours | Colour profile | Photo details | Of several pictures |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| JPEG | `jpeg` | yes | no | 8 | all | kept | EXIF, XMP, IPTC | the first |
| PNG | `png` | never | yes | 16 | all | kept | EXIF, XMP, IPTC | animation |
| TIFF | `tiff` | never | yes | 32 (floating point) | all | kept | EXIF, XMP, IPTC | all pages |
| WebP | `webp` | your choice | yes | 8 | all | kept | EXIF, XMP | animation |
| GIF | `gif` | yes | on or off | 8 | 256 | made sRGB | XMP | animation |
| AVIF | `avif` | your choice | yes | 10 | all | kept | EXIF, XMP | the first |
| JPEG XL | `jxl` | your choice | yes | 32 (floating point) | all | made sRGB | EXIF, XMP | the first |
| JPEG 2000 | `jp2` | your choice | yes | 16 | all | kept | EXIF, XMP, IPTC | the first |
| JPEG XR | `jxr` | your choice | yes | 32 (floating point) | all | kept | EXIF, XMP, IPTC | the first |
| BMP | `bmp` | never | no | 8 | all | made sRGB | no | the first |
| TGA | `tga` | never | yes | 8 | all | made sRGB | no | the first |
| QOI | `qoi` | never | yes | 8 | all | made sRGB | no | the first |
| PPM | `ppm` | never | no | 16 | all | made sRGB | no | the first |
| PGM | `pgm` | yes | no | 16 | grey only | made sRGB | no | the first |
| ICO | `ico` | yes, shrunk to 256 px | yes | 8 | all | made sRGB | no | the first |
| FITS | `fits` | never | no | 8 | all | made sRGB | no | the first |
| Photoshop | `psd` | never | yes | 16 | all | kept | EXIF, XMP, IPTC | the first |
| OpenEXR | `exr` | never | yes | 32 (floating point) | all | made sRGB | no | the first |
| Radiance HDR | `hdr` | yes | no | 32 (floating point) | all | made sRGB | no | the first |
| PDF | `pdf` | your choice | no | 8 | all | kept | no | all pages |
| JPEG-LS | `jls` | never | no | 16 | all | made sRGB | no | the first |
| PCX | `pcx` | never | no | 8 | all | made sRGB | no | the first |
| CUR | `cur` | yes, shrunk to 256 px | yes | 8 | all | made sRGB | no | the first |
| DDS | `dds` | never | yes | 8 | all | made sRGB | no | the first |
| PFM | `pfm` | never | no | 32 (floating point) | all | made sRGB | no | the first |
| PAM | `pam` | never | yes | 16 | all | made sRGB | no | the first |
| ICNS | `icns` | yes, shrunk to 1,024 px | yes | 8 | all | kept | no | the first |
| SGI | `sgi` | never | yes | 8 | all | made sRGB | no | the first |
| XBM | `xbm` | yes | no | 8 | black and white only | made sRGB | no | the first |
| XPM | `xpm` | yes | on or off | 8 | 256 | made sRGB | no | the first |
| WBMP | `wbmp` | yes | no | 8 | black and white only | made sRGB | no | the first |
<!-- formats: end -->

`KEY` is the name on the command line (`--to KEY`). **Loss** says whether an ordinary photo with 8 bits per channel comes back changed. Icons are square: a larger picture is shrunk to the size in the table, and the rest of the square is left empty or white. OpenEXR rounds each value a little, too little to change a colour of 8 bits. A picture with more bits or with transparency also loses what the format has no room for. Pictures with transparency are laid on white where the format has none. "Made sRGB" means that the colours are converted to sRGB, and no profile is put into the file.

Some notes:

- **HEIC** is read by a decoder that the system has. macOS has one. Windows needs Microsoft's **HEIF Image Extensions** and **HEVC Video Extensions** from the Microsoft Store. Linux needs the package libheif with its HEVC decoder libde265. <!-- row: PHASE6_DESIGN 5.1, notes of P6-F11 -->
- **Camera RAW** needs nothing else on any system. The camera's own preview is shown first when it is large enough. The sensor's data is read when you zoom past 100%, crop or save. Not every camera could be tried. <!-- row: PHASE6_DESIGN 5.2, F10 and F10b -->
- **Photoshop** files show the flattened picture stored in them, not the layers. **EPS** shows the preview stored in the file. **PICT** shows the photos inside it, not drawings. **Photo CD** is read up to 768 × 512 px. <!-- row: PHASE6_DESIGN 9.7, F14, F17 and F2 -->
- **FITS**, and TIFFs that don't say which number is white, are scaled from their darkest to their brightest pixels. Data that is still linear (a dark sky with a few bright stars) gets the usual astronomy stretch. <!-- row: native/dfv_engine/src/fits/mod.rs, native/dfv_engine/src/tiff/tone.rs -->
- Not read: Krita, OpenRaster and PaintShop Pro files, WMF and EMF drawings, and PostScript pages. <!-- row: PHASE6_DESIGN 6.1, tier 3 -->

## Download

**[⬇ Download the latest version](https://github.com/Lilmill2000/deep-field-viewer/releases/latest)**

**Windows** (64-bit Windows 10 or 11, or Windows 11 on Arm)
- **DeepFieldViewer-…-Setup.exe** (recommended, 25 MB): run it and click through. It installs for your user account only (no admin password), adds a Start menu entry and puts Deep Field Viewer in the **Open with** menu for every type it opens. It does not change your default apps. It also updates version 1.1. It holds the programs for both kinds of PC and installs the right one, so you needn't know which yours is. If you leave its tick there, the Explorer shows thumbnails for the kinds of file that Windows has none for, such as PSD, EXR, FITS and PDF. You can uninstall it from **Settings > Apps**.
- **DeepFieldViewer-…-Portable.zip** (17 MB): extract it anywhere, even a USB stick, and run `Deep Field Viewer.exe` inside. Nothing is installed. On Windows on Arm take **-Portable-arm64.zip**.

Installed it takes about 80 MB on disk, half of it for the thumbnails; unpacked from the zip about 40 MB.
<!-- row: PHASE6_DESIGN 7.4 (R2), 7.5 (Windows on Arm) and 1.3 (size of the program's folder) -->

> **"Windows protected your PC"?** This version is not signed with a certificate, so Windows warns when you start it for the first time. Click **More info** > **Run anyway**. The downloads are built from this source code by [GitHub Actions](.github/workflows/package-windows.yml), not on somebody's PC.

**Thumbnails in the Explorer.** Out of the box Windows keeps making those it can make itself. The setting **Use Deep Field Viewer for all picture thumbnails, and for PDF, EPS and SVG** hands them all to Deep Field Viewer, also those that another program makes: it is off until you switch it on, in the settings (**Ctrl+,** or a right click on the window's title > **Settings…**) or with `"Deep Field Viewer" thumbnails all`. Switched off again, or uninstalled, every type goes back to the program that made its thumbnails before. What Deep Field Viewer can't read, that program is still asked for. Files that are online only aren't downloaded for a thumbnail. The zip has no thumbnails: they need the installer. If you have switched User Account Control off, or use Windows' built-in Administrator account, install for all users: Windows then ignores thumbnails that are set up for one user only. <!-- row: docs/EXPLORER_THUMBNAILS.md -->

**macOS** (11 or later, Intel and Apple silicon)
- **DeepFieldViewer-…-macOS.dmg** (25 MB): open it and drag the app to Applications. It is not signed with an Apple certificate and not checked ("notarised") by Apple, so macOS refuses to open it the first time. Then open **System Settings > Privacy & Security**, scroll down and click **Open Anyway**. You do this once.

**Linux** (64-bit x86 or Arm, X11 or Wayland)
- **DeepFieldViewer-…-Linux-x64.AppImage** or **-arm64.AppImage** (17 to 18 MB): make it executable and run it. It needs FUSE. If it says that it can't mount, start it with `--appimage-extract-and-run`, or take the other file.
- **DeepFieldViewer-…-Linux-x64.tar.gz** or **-arm64.tar.gz** (17 to 19 MB): unpack it and run `./dfv` inside. `INSTALL.txt` in it says how to put it in your menu.
<!-- row: PHASE6_DESIGN 7.4, "R3 and R4, first part"; names: packaging/unix.py -->

`SHA256SUMS.txt` on the download page has the checksum of each file.
<!-- row: PHASE6_DESIGN 7.4 (R8), packaging/release.py -->

## Build from source

You need [Rust](https://rustup.rs) (with rustup), Python 3.11 or newer, Git, and the tools below for the C and C++ libraries.

**Windows:** the C compiler must be the MinGW GCC of [WinLibs](https://winlibs.com) in its msvcrt build. Microsoft's compiler can't be used. The tools are looked for in the folder that `DFV_TOOLS` names, else in `dev-tools` in your user folder, and there under these names:

- `mingw64`: GCC 16.2 from WinLibs
- `cmake`: CMake 4.5.1
- `nasm-3.02`: NASM 3.02

[fetch.sh](native/ci/windows-tools/fetch.sh) has the address and the hash of each. Then, in PowerShell:

```powershell
python native\third_party\build_deps.py --fetch --tools "$HOME\dev-tools" --perl "$env:ProgramFiles\Git\usr\bin\perl.exe"
powershell -ExecutionPolicy Bypass -File native\build_app.ps1
```

The first line downloads the sources of the C and C++ libraries, each checked by its hash, and builds them. The second builds `dfv_app.exe` in `native\target\release`. `packaging\build.ps1 -X64Only` makes an installer and a zip for this kind of PC; it needs Inno Setup 6 as well.

The program for Windows on Arm is built on the same PC, by clang: put [llvm-mingw](native/ci/windows-tools/llvm-mingw.sh) (the address and the hash are there) into the same folder as `llvm-mingw`, run `rustup target add aarch64-pc-windows-gnullvm --toolchain stable-x86_64-pc-windows-gnu`, and add `--target aarch64-pc-windows-gnullvm` to the first line and `-Arm` to the second. Then `packaging\build.ps1` makes the installer for both.

**Linux and macOS:** you need CMake, Ninja, Perl, NASM (not on Arm) and GCC with G++, on a Mac Xcode's command line tools instead of GCC. The first line downloads and builds the libraries, the second the program, as `native/target/release/dfv_app`:

```sh
python3 -I native/third_party/build_deps.py --fetch
(cd native && cargo build --release --locked -p dfv_app)
```

The downloads are made in two steps. They want the version of Rust whose licences are shipped. On Linux they want GCC 14, squashfs-tools and binutils as well, and the libraries and the program must be built on a system with glibc 2.28, or `package` refuses the program. The container manylinux_2_28 is such a system:

```sh
# Linux
export RUSTUP_TOOLCHAIN=$(python3 packaging/unix.py rust x64)    # on Arm: arm64
rustup toolchain install $RUSTUP_TOOLCHAIN --profile minimal
bash packaging/linux/build.sh program
bash packaging/linux/build.sh package --fetch

# macOS: "half" on an Apple silicon Mac and on an Intel Mac, then "package" with the two programs
export RUSTUP_TOOLCHAIN=$(python3 packaging/unix.py rust macos)
rustup toolchain install $RUSTUP_TOOLCHAIN --profile minimal
bash packaging/macos/build.sh half
bash packaging/macos/build.sh package ARM64_PROGRAM INTEL_PROGRAM
```

[package-linux.yml](.github/workflows/package-linux.yml) and [package-macos.yml](.github/workflows/package-macos.yml) show every step, with that container.
<!-- row: PHASE6_DESIGN 7.1 and 7.4; native/build_app.ps1, native/ci/windows-tools/fetch.sh and llvm-mingw.sh, native/third_party/build_deps.py, packaging/linux/build.sh, packaging/macos/build.sh -->

Versions 1.0 and 1.1 were a Python program. It is no longer what you download. Its code is under the tag [v1.1.0](https://github.com/Lilmill2000/deep-field-viewer/tree/v1.1.0), and it is still in this folder (`deep_field_viewer.py`, `imaging.py` and others), because the tests compare the new program with it.

## Will it run on my PC?

- **System:** 64-bit Windows 10 or 11; macOS 11 or later; Linux with glibc 2.28 or later (Debian 10, Ubuntu 20.04, RHEL 8 and newer). For Windows 11 on Arm there is a program of its own. Not 32-bit systems, Windows 7 or 8, Windows 10 on Arm, or Alpine Linux. <!-- row: PHASE6_DESIGN 1.1 and 7.5 -->
- **Tried on:** the downloads were installed or unpacked, started and used to convert a picture on Windows Server 2025, Windows 11 on Arm, macOS 26 (Intel and Apple silicon), and Debian 10, Ubuntu 24.04 and Fedora 45 (x86 and Arm each). All of this was on GitHub's test machines, the Linux systems in containers and without a real screen. The program itself is also tested on a PC with Windows 11. Nobody has tried it on Windows 10 yet. <!-- row: docs/GATE6.md, section 2 -->
- **Macs:** it is built for macOS 11 but tested on macOS 26 only. Support for Intel Macs is temporary: it ends when there are no machines left to test it on. <!-- row: PHASE6_DESIGN 1.1 and 7.1 -->
- **CPU:** any 64-bit one. It uses faster instructions (AVX2) where they are there, and works without. Of up to 8 CPU threads it uses all, and the window goes first; of more it leaves some free: of 32 it uses 28. <!-- row: native/dfv_engine/src/budget.rs, worker_count_for -->
- **With 2 cores and 2 GB of memory:** on GitHub's Linux machines, held to that, a 12-megapixel JPEG, PNG, WebP, AVIF, TIFF or JPEG XL is opened in 0.03 to 0.23 s (without the time to show it), and a PNG, WebP, AVIF, TIFF or JPEG XL of that size becomes a JPEG in 0.06 to 0.28 s. HEIC takes about 1 s for either. A real old PC takes longer: these machines have few cores, not slow ones. <!-- row: docs/GATE6.md, section 4 (GitHub's Speed run 52824245088, weak PC) -->
- **A very large picture on such a PC:** a JPEG of 600 megapixels is saved as a new JPEG in 2.0 s (x86) and 2.3 s (Arm), in less than 70 MB of memory; the program library libvips took 2.6 and 3.4 s. But Deep Field Viewer doesn't open such a picture at full size there, it shows a smaller copy. Two program libraries, libvips and libjpeg-turbo, do open it. <!-- row: docs/GATE6.md, section 4 -->
- **Memory:** before opening a picture it looks how much is free. A picture of 45,680 × 28,406 px needs about 5 GB at full size. If it doesn't fit, a copy of half the size, a quarter or less is kept for viewing, and what you save is read from the file, at full detail. That is slower. <!-- row: native/dfv_engine/src/budget.rs, LevelPlan: 3 bytes a pixel and a third more for the smaller copies -->
- **Display:** it needs no graphics card, works with any display scaling, and works over Remote Desktop. <!-- row: PHASE6_DESIGN 4.1 and 4.2; native/dfv_app/src/viewer/remote.rs -->

## Keys

On a Mac, Command takes the place of Ctrl, and Control+Command+F is full screen too.

| | View | Crop tool on |
|---|---|---|
| Scroll | zoom at cursor | zoom at cursor |
| Shift + scroll | | resize the box |
| Ctrl + scroll | | turn the box |
| Drag | pan | move the box / a corner / the turn handle; outside the box pans |
| Double-click | 100% · fit | |
| Arrow keys | pan (Shift = 5×) | nudge the box (Shift = 10×) |
| `[` `]` / `{` `}` | | turn 0.1° / 1° |
| F or 0 · 1 | fit · 100% | |
| `+` · `-` | zoom in · out | |
| C | crop tool on | crop tool off |
| S | above 100%: smooth, or pixels as squares | the same |
| Esc | | crop tool off |
| Ctrl+O · Ctrl+S | open · save as another format | |
| Ctrl+, | the settings | |
| PgUp / PgDn | previous / next picture | |
| Ctrl+PgUp / PgDn | previous / next page | |
| Ctrl+Home / End | first / last page | |
| Space | pause or play an animation | |
| F11 · Esc | full screen on or off · leave it | |

## Limitations

- The screen shows 8 bits per channel. Files with more are shown with 8, and saved with all they have where the format can. HDR is not sent to HDR screens.
- On Windows and Linux colours are made for an sRGB screen; the screen's own profile is not applied. macOS applies it. <!-- row: PHASE6_DESIGN 4.2 -->
- No editing beyond cropping, turning and resizing.
- Animated AVIF and JPEG XL files play, but only GIF, WebP and PNG can be written as animations.
- A few rare sorts of picture can't be opened when they don't fit into memory, such as layered JPEG XL files. An AVIF that is stored in one piece, not in tiles, has to be decoded whole: on a PC with 2 GB of free memory up to about 700 megapixels. <!-- row: PHASE6_DESIGN 6.3, F20a and F20b -->
- Some formats cap the size of a saved picture: JPEG 65,500 px a side, BMP 32,767, Photoshop 30,000, WebP 16,383, AVIF 16,384. The program refuses a larger picture and says why.
- Icons are small: a larger picture is shrunk to 256 px a side for ICO and CUR, and to 1,024 px for ICNS. An icon file is no copy of a photo. <!-- row: native/dfv_engine/src/export/formats.rs and extra.rs -->
- Screen readers, high-contrast themes and the system's text size are supported on Windows only. <!-- row: PHASE6_DESIGN 9.6, R7; R7b is open -->

## How it works

- `native/dfv_engine` reads and writes the pictures. It is written in Rust and uses open-source libraries for some formats: libjpeg-turbo, dav1d and libaom (AVIF), libjxl (JPEG XL), libwebp and OpenJPEG (JPEG 2000). They are built from source and are part of the program, so nothing else has to be installed.
- `native/src` (`dfv_core`) is the part below it that works on all cores: PNG, resizing and the smaller copies that make zooming quick.
- `native/dfv_app` is the program: the window, the crop tool and the command line. The window is drawn by the CPU. What converting a picture takes, and the work itself, is in `native/dfv_jobs`.
- `native/dfv_server` and `native/dfv_lib` are [the engine for other programs](#the-engine-for-other-programs), on the same `dfv_jobs`; `packaging/server` makes their packages.
- `packaging` makes the downloads, and the format list above comes from the program itself (`packaging/readme_formats.py`).
- A small preview of large pictures is kept so that they show at once the next time (at most 100 files or 400 MB). On Windows it is in `%LOCALAPPDATA%\DeepFieldViewer`. The program sends nothing over the network.
<!-- row: native/dfv_app/src/viewer/previews.rs; CODE_SIGNING_POLICY.md, privacy policy -->

**Tests:** once the libraries are built (see [Build from source](#build-from-source)), `native\build_app.ps1 -Test` on Windows, elsewhere `cargo test --release --locked -p dfv_core -p dfv_engine -p dfv_jobs -p dfv_app` in `native`, and `python tests_native/run_all.py --headless` for the finished program.

**Making a release:** raise the version in `native/dfv_app/Cargo.toml`, commit and tag it (`v2.0.0`), then start the workflow [release.yml](.github/workflows/release.yml) on that tag. It builds and tries all downloads and makes a draft. Nothing is public until somebody presses **Publish release** on GitHub.
<!-- row: PHASE6_DESIGN 7.4 (R8) -->

## Code signing policy

Version 2.0.0 is not signed. Planned for later versions: free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org). Details, team roles and privacy policy: [CODE_SIGNING_POLICY.md](CODE_SIGNING_POLICY.md).

## Credits

Screenshot image: *Gum 31*. Image: NASA, STScI, Caltech/IPAC; image processing: Joseph DePasquale (STScI), Alyssa Pagan (STScI), Robert Hurt (Caltech/IPAC), Dario Fadda (STScI), Maxime Rizzo (NASA Goddard).

This project is not affiliated with NASA or STScI.

The open-source parts of the program and their licences: [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt).

## License

[MIT](LICENSE), except for parts that others made and that keep their own licences. Of the RAW reader some files are under the CDDL 1.0 (after LibRaw) and its list of cameras is under CC-BY-SA 3.0 (after RawSpeed). `licences.txt` beside the program, or [the same text here](native/third_party/notices/windows.txt) ([Windows on Arm](native/third_party/notices/windows-arm64.txt)), names every part.
