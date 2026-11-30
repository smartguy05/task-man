#!/usr/bin/env bash
# Build task-man_<version>_<arch>.deb into target/deb/. Run as your normal user.
# Runtime dependencies are derived from the libraries the binaries actually link.
#
# Each build stages into a fresh mktemp directory under target/deb/ (so the script never
# deletes anything); `make clean` removes them along with the rest of target/.
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
ARCH=$(dpkg --print-architecture)
MAINTAINER=${MAINTAINER:-"Task Manager packagers <noreply@invalid.example>"}
NAME=task-man
OUT=target/deb/${NAME}_${VERSION}_${ARCH}.deb

make build
mkdir -p target/deb
STAGE=$(mktemp -d "$PWD/target/deb/stage.XXXXXX")
make install DESTDIR="$STAGE" PREFIX=/usr
make install-helper DESTDIR="$STAGE" HELPER_DIR=/usr/libexec
strip --strip-unneeded "$STAGE/usr/bin/task-man" "$STAGE/usr/libexec/task-man-helper"

# ---- dependencies from the libraries each binary links *directly* (ELF NEEDED entries,
# like dpkg-shlibdeps); GTK's own dependencies come in through libgtk-4-1 itself ----
pkgs=$(
  for bin in "$STAGE/usr/bin/task-man" "$STAGE/usr/libexec/task-man-helper"; do
    resolved=$(ldd "$bin")
    readelf -d "$bin" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' | while read -r soname; do
      lib=$(echo "$resolved" | awk -v n="$soname" '$1==n && $3 ~ /^\// {print $3; exit}')
      [ -n "$lib" ] || continue
      real=$(readlink -f "$lib")
      for cand in "$lib" "$real" "${real#/usr}" "/usr${real}"; do
        if p=$(dpkg-query -S "$cand" 2>/dev/null | head -1 | cut -d: -f1) && [ -n "$p" ]; then echo "$p"; break; fi
      done
    done
  done | sort -u
)
DEPENDS=$(echo "$pkgs" | paste -sd, - | sed 's/,/, /g')
# The code is compiled against GTK 4.12 / libadwaita 1.5 APIs, so say so.
DEPENDS=$(echo "$DEPENDS" | sed -e 's/libgtk-4-1/libgtk-4-1 (>= 4.12)/' -e 's/libadwaita-1-0/libadwaita-1-0 (>= 1.5)/')
[ -n "$DEPENDS" ] || { echo "could not determine dependencies" >&2; exit 1; }

# ---- metadata ----
install -d "$STAGE/DEBIAN" "$STAGE/usr/share/doc/$NAME"
cp LICENSE "$STAGE/usr/share/doc/$NAME/copyright"
printf '%s (%s) unstable; urgency=low\n\n  * Release %s.\n\n -- %s  %s\n' "$NAME" "$VERSION" "$VERSION" "$MAINTAINER" "$(date -R)" | gzip -9n > "$STAGE/usr/share/doc/$NAME/changelog.gz"
SIZE=$(du -sk "$STAGE" | cut -f1)
cat > "$STAGE/DEBIAN/control" <<CONTROL
Package: $NAME
Version: $VERSION
Section: utils
Priority: optional
Architecture: $ARCH
Installed-Size: $SIZE
Maintainer: $MAINTAINER
Depends: $DEPENDS
Recommends: polkitd, dbus
Description: Windows 11 style task manager for Linux
 Processes grouped into apps, background and system processes; live graphs
 for CPU, memory, disks, network and GPU; a details view; systemd services;
 and startup apps. Includes an optional root helper (asks for your password
 through polkit) for acting on other users' processes.
CONTROL

# Normalise permissions (the build user's umask may leave group-writable files).
find "$STAGE" -type d -exec chmod 0755 {} +
find "$STAGE" -type f -perm -u+x -exec chmod 0755 {} +
find "$STAGE" -type f ! -perm -u+x -exec chmod 0644 {} +

dpkg-deb --root-owner-group --build "$STAGE" "$OUT" >/dev/null
echo "Built $OUT"
dpkg-deb -I "$OUT" | sed -n '1,/^ Description/p'
