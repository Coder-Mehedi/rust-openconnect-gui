# Maintainer: Mehedi Hasan <mehedi5051@gmail.com>
pkgname=rust-openconnect-gui
pkgver=0.1.5
pkgrel=1
pkgdesc="Minimal Rust/egui GUI for openconnect VPN: keyring password storage, unattended connects"
arch=('x86_64')
url="https://github.com/Coder-Mehedi/rust-openconnect-gui"
license=('MIT')
depends=('openconnect' 'sudo' 'procps-ng' 'gcc-libs' 'libxkbcommon' 'wayland' 'vulkan-icd-loader' 'hicolor-icon-theme')
makedepends=('cargo')
options=('!debug')
source=("$pkgname-$pkgver.tar.gz::$url/archive/refs/tags/v$pkgver.tar.gz")
sha256sums=('75636e63427bc15bbbcef9098a48e7145aacee801932d05c89ff69327f3109fe')

prepare() {
    cd "$pkgname-$pkgver"
    cargo fetch --locked --target "$CARCH-unknown-linux-gnu"
}

build() {
    cd "$pkgname-$pkgver"
    cargo build --release --frozen
}

package() {
    cd "$pkgname-$pkgver"
    install -Dm755 target/release/rust-openconnect-gui -t "$pkgdir/usr/bin"
    install -Dm644 assets/rust-openconnect-gui.desktop -t "$pkgdir/usr/share/applications"
    install -Dm644 assets/rust-openconnect-gui.svg -t "$pkgdir/usr/share/icons/hicolor/scalable/apps"
    install -Dm644 LICENSE -t "$pkgdir/usr/share/licenses/$pkgname"
}
