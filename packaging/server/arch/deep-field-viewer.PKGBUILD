# Deep Field Viewer for Arch Linux and what is made from it (Omarchy), from its finished .tar.gz, with the entry that
# has file managers (Nautilus, Thunar) draw their small pictures with it. That entry works only from below /usr, which
# is why neither the .tar.gz nor the AppImage brings it. It needs `dfv convert --fit`, which 2.0.0 doesn't have yet.
# Not published anywhere. To build it, put this file as PKGBUILD beside dfv.thumbnailer (packaging/linux) and
# DeepFieldViewer-<version>-Linux-x64.tar.gz, set pkgver to that version, and run `makepkg`.
pkgname=deep-field-viewer
pkgver=2.1.0
pkgrel=1
pkgdesc="Opens and converts pictures of every kind, very large ones too"
arch=(x86_64 aarch64)
url=https://github.com/Lilmill2000/deep-field-viewer
license=(MIT)
depends=(glibc libgcc hicolor-icon-theme)
optdepends=('libheif: reads HEIC photos')
options=(!strip !debug)
source=(dfv.thumbnailer)
source_x86_64=("DeepFieldViewer-$pkgver-Linux-x64.tar.gz")
source_aarch64=("DeepFieldViewer-$pkgver-Linux-arm64.tar.gz")
sha256sums=(SKIP)
sha256sums_x86_64=(SKIP)
sha256sums_aarch64=(SKIP)

package() {
    install -Dm644 dfv.thumbnailer -t "$pkgdir/usr/share/thumbnailers"
    cd "deep-field-viewer-$pkgver"
    install -Dm755 dfv -t "$pkgdir/usr/bin"
    cp -r share "$pkgdir/usr/"
    install -Dm644 LICENSE.txt licences.txt -t "$pkgdir/usr/share/licenses/deep-field-viewer"
}
