APP_NAME := "prettypods"
DESKTOP_FILE := "assets/dev.auxy.prettypods.desktop"
ICON_FILE := "assets/icon.png"

default: build-appimage

build:
    cargo build --release

prepare:
    #!/usr/bin/env bash
    set -euo pipefail

    tmpdir="$(mktemp -d)"
    echo "Building AppDir in: $tmpdir"

    mkdir -p "$tmpdir/usr/bin" dist
    cp target/release/{{APP_NAME}} "$tmpdir/usr/bin/"
    ffmpeg -y -loglevel error -i "{{ICON_FILE}}" \
        -vf "scale=256:256:flags=lanczos,format=rgba" \
        -frames:v 1 \
        dist/dev.auxy.prettypods.png

    echo "$tmpdir" > .appdir_path

bundle:
    #!/usr/bin/env bash
    set -euo pipefail
    tmpdir="$(cat .appdir_path)"

    NO_STRIP=true linuxdeploy \
        --appdir "$tmpdir" \
        --executable "$tmpdir/usr/bin/{{APP_NAME}}" \
        --desktop-file "{{DESKTOP_FILE}}" \
        --icon-file dist/dev.auxy.prettypods.png

build-appimage: build prepare bundle
    #!/usr/bin/env bash
    set -euo pipefail
    tmpdir="$(cat .appdir_path)"
    mkdir -p dist
    appimagetool "$tmpdir" "dist/Prettypods-x86_64.AppImage"
    rm -rf "$tmpdir" .appdir_path dist/dev.auxy.prettypods.png
    echo "Done!"


tarball version:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo vendor vendor
    mkdir -p dist .cargo
    cat > .cargo/config.toml <<'EOF'
    [source.crates-io]
    replace-with = "vendored-sources"
    [source.vendored-sources]
    directory = "vendor"
    EOF
    TAR="prettypods-v{{version}}-source.tar.gz"
    tar -czf "dist/${TAR}" \
      --transform "s,^,prettypods-v{{version}}/," \
      Cargo.toml Cargo.lock build.rs src vendor .cargo assets flatpak gnome-extension/prettypods@auxy
    echo "Created: dist/${TAR}"
