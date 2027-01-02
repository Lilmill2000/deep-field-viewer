# dfv-server for Arch Linux and what is made from it (Omarchy), from its finished .tar.gz. Not published anywhere. To
# build it, put this file as PKGBUILD beside dfv-server-<version>-linux-x64.tar.gz and run `makepkg`.
pkgname=dfv-server
pkgver=1.0.0
pkgrel=1
pkgdesc="Engine that reads, shrinks and converts pictures for other programs, over HTTP"
arch=(x86_64 aarch64)
url=https://github.com/Lilmill2000/deep-field-viewer
license=(MIT)
depends=(glibc libgcc)
optdepends=('libheif: reads HEIC photos' 'ttf-dejavu: letters in drawings and PDFs that bring no font')
backup=(etc/dfv-server.env)
options=(!strip !debug)
# (For a release: its address before the name, and its hash from there.)
source_x86_64=("dfv-server-$pkgver-linux-x64.tar.gz")
source_aarch64=("dfv-server-$pkgver-linux-arm64.tar.gz")
sha256sums_x86_64=(SKIP)
sha256sums_aarch64=(SKIP)

package() {
    cd "dfv-server-$pkgver"
    install -Dm755 dfv-server -t "$pkgdir/usr/bin"
    sed -i 's|/usr/local/bin/|/usr/bin/|' systemd/system/dfv-server.service
    sed -i 's|%h/.local/bin/|/usr/bin/|' systemd/user/dfv-server.service
    install -Dm644 systemd/system/dfv-server.service -t "$pkgdir/usr/lib/systemd/system"
    install -Dm644 systemd/user/dfv-server.service -t "$pkgdir/usr/lib/systemd/user"
    install -Dm644 docs/SERVER.md examples/* -t "$pkgdir/usr/share/doc/dfv-server"
    install -Dm644 LICENSE.txt licences.txt -t "$pkgdir/usr/share/licenses/dfv-server"
    # Only root reads it: a token may stand in it.
    install -dm755 "$pkgdir/etc"
    echo '# DFV_SERVER_LISTEN=127.0.0.1:8790' | install -m600 /dev/stdin "$pkgdir/etc/dfv-server.env"
}
