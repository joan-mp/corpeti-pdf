#!/bin/sh
# Build the viewer and install it for this user (~/.local). It shows up in the
# app list. It does not say that it opens PDFs: where no default is set, the
# first app in ~/.local that says so becomes the default. To make it that:
#   tools/install.sh --default
set -e
cd "$(dirname "$0")/.."
cargo build --release -p corpeti-viewer
data=${XDG_DATA_HOME:-$HOME/.local/share}
bin=$HOME/.local/bin
mkdir -p "$bin" "$data/applications" "$data/icons/hicolor/scalable/apps"
# Replaced in one step: a running viewer keeps the old one.
install -m755 target/release/corpeti-pdf "$bin/corpeti-pdf.new"
mv "$bin/corpeti-pdf.new" "$bin/corpeti-pdf"
sed "s|@BIN@|$bin|" crates/viewer/data/corpeti-pdf.desktop > "$data/applications/corpeti-pdf.desktop"
if [ "$1" = --default ]; then
    echo "MimeType=application/pdf;" >> "$data/applications/corpeti-pdf.desktop"
fi
install -m644 crates/viewer/data/corpeti-pdf.svg "$data/icons/hicolor/scalable/apps/corpeti-pdf.svg"
update-desktop-database "$data/applications" 2>/dev/null || true
if [ "$1" = --default ]; then
    xdg-mime default corpeti-pdf.desktop application/pdf
fi
echo "installed $bin/corpeti-pdf; PDFs open with $(xdg-mime query default application/pdf)"
