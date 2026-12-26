#!/bin/sh
#
# Build AnyLinux AppImage for AppManager using quick-sharun + sharun
#
# Produces a truly portable AppImage that works on any Linux distro,
# including old glibc, musl-based, and non-FHS systems.
#
# The script auto-detects whether it's running inside Arch Linux.
# If not, it will use podman to run itself inside a container.
#
# Usage:  ./scripts/make-anyimage.sh
# Output: ./build-anyimage/dist/AppManager-<version>-anylinux-<arch>.AppImage
#

set -eu

CONTAINER_IMAGE="ghcr.io/pkgforge-dev/archlinux:latest"

# ── Container bootstrap ─────────────────────────────────────────────
# If not running inside the Arch container, re-exec inside one.
_inside_arch() {
    [ -f /etc/arch-release ] 2>/dev/null
}

if ! _inside_arch; then
    if ! command -v podman >/dev/null 2>&1; then
        echo "Error: podman is required to build outside of Arch Linux."
        echo "Install it with your package manager, e.g.:"
        echo "  sudo dnf install podman   # Fedora"
        echo "  sudo apt install podman   # Debian/Ubuntu"
        exit 1
    fi

    # Check if image is available locally
    if ! podman image exists "$CONTAINER_IMAGE" 2>/dev/null; then
        printf "Arch container image not found locally.\n"
        printf "Pull %s? [Y/n] " "$CONTAINER_IMAGE"
        read -r answer </dev/tty || answer=""
        case "$answer" in
            [nN]*) echo "Aborted."; exit 1 ;;
        esac
        podman pull "$CONTAINER_IMAGE"
    fi

    # Throwaway container, removed after the build so nothing is left behind.
    echo "=== Building in a temporary Arch Linux container ==="
    exec podman run --rm \
        -v "$PWD":/src:Z \
        -w /src \
        "$CONTAINER_IMAGE" \
        sh scripts/make-anyimage.sh
fi

# ── From here on we are inside Arch Linux ────────────────────────────

ARCH=$(uname -m)
SHARUN_URL="https://raw.githubusercontent.com/pkgforge-dev/Anylinux-AppImages/refs/heads/main/useful-tools/quick-sharun.sh"
DEBLOATED_URL="https://raw.githubusercontent.com/pkgforge-dev/Anylinux-AppImages/refs/heads/main/useful-tools/get-debloated-pkgs.sh"

# ── Install build dependencies ──────────────────────────────────────
echo "Installing build dependencies..."
echo "---------------------------------------------------------------"
pacman -Syu --noconfirm \
    base-devel \
    meson \
    vala \
    glib2 \
    gtk4 \
    libadwaita \
    json-glib \
    libgee \
    libsoup3 \
    libsecret \
    gnutls \
    gvfs \
    desktop-file-utils \
    squashfs-tools \
    patchelf \
    wget \
    xorg-server-xvfb \
    rust \
    zsync

# ── Install debloated packages ──────────────────────────────────────
echo "Installing debloated packages..."
echo "---------------------------------------------------------------"
if command -v get-debloated-pkgs >/dev/null 2>&1; then
    get-debloated-pkgs --add-common --prefer-nano
else
    wget --retry-connrefused --tries=30 "$DEBLOATED_URL" -O /tmp/get-debloated-pkgs.sh
    chmod +x /tmp/get-debloated-pkgs.sh
    /tmp/get-debloated-pkgs.sh --add-common --prefer-nano
fi

# The debloated gtk4 can lag behind the repo libadwaita (aarch64 gtk4-mini
# 4.22.5 vs libadwaita needing >= 4.23.1). Fall back to the repo gtk4 then.
if ! pkg-config --exists libadwaita-1; then
    echo "Debloated gtk4 too old for libadwaita, reinstalling repo gtk4..."
    pacman -S --noconfirm gtk4
fi

# ── Build and install app-manager ────────────────────────────────────
echo "Building app-manager..."
echo "---------------------------------------------------------------"
# Use a separate build dir to avoid conflicts with the host build/
rm -rf build-anyimage
meson setup build-anyimage --prefix=/usr \
    -Dbuild_tests=false \
    -Dbundle_dwarfs=true \
    -Dbundle_zsync=true \
    -Dbundle_unsquashfs=false
meson compile -C build-anyimage
meson install -C build-anyimage

# ── Get version ──────────────────────────────────────────────────────
VERSION=$(meson introspect build-anyimage --projectinfo 2>/dev/null \
    | awk -F'"' '/"version"/{print $4}')

# ── Configure AppImage ───────────────────────────────────────────────
export ARCH VERSION
export APPDIR=./build-anyimage/AppDir
export OUTPATH=./build-anyimage/dist
export OUTNAME="AppManager-${VERSION}-anylinux-${ARCH}.AppImage"
export UPINFO="gh-releases-zsync|kem-a|AppManager|latest|*anylinux*${ARCH}.AppImage.zsync"
export ICON=/usr/share/icons/hicolor/scalable/apps/com.github.AppManager.svg
export DESKTOP=/usr/share/applications/com.github.AppManager.desktop
export ANYLINUX_LIB=1
export USE_HOST_DRIVERS=1

# ── uruntime with the suspend guard ─────────────────────────────────
# From the kem-a fork until VHSgunzo/uruntime#32 lands upstream. Fetched
# here and passed as a file: appimagetool does not verify a custom URL.
URUNTIME_TAG=v0.8.5-guard.1
case "$ARCH" in
    x86_64)  URUNTIME_SHA=cb4c488e34cdb3a939ca01e2e90479307ba1774a04515d20b628e9d6eded9786 ;;
    aarch64) URUNTIME_SHA=b256179e753aa574880a6e4dea2948fa54e321380d02b10bd45e4c696c7e8c75 ;;
    *) echo "Error: no pinned uruntime for $ARCH" >&2; exit 1 ;;
esac
wget --retry-connrefused --tries=30 \
    "https://github.com/kem-a/uruntime/releases/download/$URUNTIME_TAG/uruntime-appimage-dwarfs-lite-$ARCH" \
    -O /tmp/uruntime
echo "$URUNTIME_SHA  /tmp/uruntime" | sha256sum -c -
export RUNTIME=/tmp/uruntime

# ── Download quick-sharun if not already available ───────────────────
if command -v quick-sharun >/dev/null 2>&1; then
    QS=quick-sharun
else
    wget --retry-connrefused --tries=30 "$SHARUN_URL" -O /tmp/quick-sharun
    chmod +x /tmp/quick-sharun
    QS=/tmp/quick-sharun
fi

# ── Bundle with quick-sharun ────────────────────────────────────────
echo "Bundling AppImage..."
echo "---------------------------------------------------------------"

# Bundle main binary + helper tools invoked as subprocesses.
# quick-sharun will auto-detect GTK4, libadwaita, and all their deps.
# The helper tools (dwarfs, zsync-rs, unsquashfs) are installed
# by meson to /usr/bin — they need to be passed explicitly since the
# app invokes them as child processes, not via dynamic linking.
#
# Additional notes:
#   - unsquashfs is provided by the squashfs-tools Arch package (installed via pacman)
#   - squashfuse and dwarfs are the FUSE *drivers* the sandbox mounts AppImages with,
#     which is a different job from the unsquashfs/dwarfsextract extractors above
#   - bwrap and xdg-dbus-proxy are deliberately NOT bundled: bwrap may be setuid on
#     some distros and bundling breaks that, and the proxy links the host's glib.
#     Both are host runtime dependencies, packaged by every major distro.

"$QS" \
    /usr/bin/app-manager \
    /usr/bin/dwarfsextract \
    /usr/bin/zsync-rs \
    /usr/bin/unsquashfs \
    /usr/bin/squashfuse \
    /usr/bin/dwarfs

#   - GIO modules for TLS and proxy are needed since the app uses libsoup3 for networking
#   - this has been fixed upstream, but let's keep an eye on it https://github.com/pkgforge-dev/Anylinux-AppImages/pull/340
#   /usr/lib/gio/modules/libgiognomeproxy.so \
#   /usr/lib/gio/modules/libgiognutls.so \
#   /usr/lib/gio/modules/libgiolibproxy.so

# ── Neutralize quick-sharun's startup /tmp symlink creation ──────────
# quick-sharun's path-mapping hook creates fixed /tmp/<token> symlinks at
# AppRun startup. On multi-user hosts the second user is blocked by /tmp's
# sticky bit, and whoever makes them first chooses what is loaded from
# there. AppManager makes none and uses none: TLS gets the host CA bundle
# directly (src/core/tls_session.vala) and helper tools are not looked up
# there (AppPaths.system_tool_dirs).
echo "Neutralizing startup /tmp symlinks (TLS reads the host CA bundle)..."

# 1) Keep only the literal _tmp_* token assignments, a record of this
#    build's /tmp names, so AppRun startup writes nothing. Matching the
#    link code instead broke unnoticed when quick-sharun rewrote it (4.0.2
#    shipped the hook whole).
#    Abort if the hook is missing: a silent skip here ships the symlink
#    leak unnoticed (the .src.hook misnaming that did exactly that).
path_hook="$APPDIR/bin/01-path-mapping-hardcoded.hook"
[ -f "$path_hook" ] || { echo "Error: $path_hook missing; TLS neutralization aborted." >&2; exit 1; }
grep -E '^_tmp_(bin|lib|share)=[A-Za-z0-9_="-]*$' "$path_hook" > "$path_hook.tmp" || :
mv "$path_hook.tmp" "$path_hook"

# 2) Replace the cert hook with a comment-only stub. TlsSession ensures the
#    persistent XDG_CONFIG_HOME/anylinux-ca/trust-anchors.pem link before TLS.
#    Do this in the app, after main.vala restores non-portable user dirs.
cert_hook="$APPDIR/bin/01-check-ca-certs.hook"
[ -f "$cert_hook" ] || { echo "Error: $cert_hook missing; TLS neutralization aborted." >&2; exit 1; }
cat > "$cert_hook" <<'HOOK_EOF'
#!/bin/sh
# AppManager: the persistent per-user anylinux-ca/trust-anchors.pem link is
# ensured before TLS by src/core/tls_session.vala, after user dirs are restored.
# This hook is intentionally a no-op.
HOOK_EOF

# ── Restore toolkit locale files removed by quick-sharun debloating ──
# quick-sharun's DEBLOAT_LOCALE deletes .mo files that don't match a
# bundled binary name. That strips toolkit translations such as GTK's
# built-in text entry context menu labels along with libadwaita strings.
# Restore only the locales the app actually ships (po/LINGUAS).
echo "Restoring toolkit locale files..."

restore_locale_domain() {
    domain=$1
    while IFS= read -r lang; do
        case "$lang" in \#*|"") continue ;; esac
        src="/usr/share/locale/$lang/LC_MESSAGES/$domain.mo"
        dst="$APPDIR/share/locale/$lang/LC_MESSAGES"
        if [ -f "$src" ]; then
            mkdir -p "$dst"
            cp "$src" "$dst/"
        fi
    done < po/LINGUAS
}

# GTK owns the standard text-edit popup menu strings. On Arch there is
# no separate gio20.mo catalog; related framework strings come from
# glib20.mo, so restore GTK, GLib, and libadwaita here.
for domain in gtk40 glib20 libadwaita; do
    restore_locale_domain "$domain"
done

# ── Bundle AppStream metainfo ───────────────────────────────────────
# quick-sharun copies a share/ folder only when its name is a string in
# the binary, so the metainfo would be included only by chance.
install -Dm644 /usr/share/metainfo/com.github.AppManager.metainfo.xml \
    "$APPDIR/share/metainfo/com.github.AppManager.metainfo.xml"

# ── Create AppImage ─────────────────────────────────────────────────
# Metadata sidecar lets SquashFS-only tools like libappimage read the
# desktop entry and icon (issue #233). Needs appimagetool >= 0.6.
SQUASHFS_METADATA_SIDECAR=1 "$QS" --make-appimage

# ── Clean up intermediate artifacts ─────────────────────────────────
rm -rf "$APPDIR"
rm -f "$OUTPATH"/appinfo

echo ""
echo "=== AnyLinux AppImage created ==="
echo "Output: $OUTPATH/$OUTNAME"
