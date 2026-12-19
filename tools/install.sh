#!/bin/sh
# Build the viewer and install it for this user (~/.local). It shows up in the
# app list and under "Open with"; the default PDF app is left as it is.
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
install -m644 crates/viewer/data/corpeti-pdf.svg "$data/icons/hicolor/scalable/apps/corpeti-pdf.svg"
update-desktop-database "$data/applications" 2>/dev/null || true
echo "installed $bin/corpeti-pdf"
