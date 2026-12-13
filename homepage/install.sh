#!/bin/sh
# Install a verified GitHub release without sudo.
set -eu

main() {
    install_dir=${MOLDS_INSTALL_DIR:-"$HOME/.local/bin"}
    os=$(uname -s)
    arch=$(uname -m)
    case "$arch" in
        x86_64|amd64) arch=x86_64 ;;
        aarch64|arm64) arch=aarch64 ;;
        *) echo "molds: unsupported architecture: $arch" >&2; exit 1 ;;
    esac
    case "$os" in
        Linux) target=$arch-unknown-linux-musl ;;
        Darwin) target=$arch-apple-darwin ;;
        *) echo "molds: supported systems are Linux and macOS" >&2; exit 1 ;;
    esac

    repo=https://github.com/manuelschipper/molds
    version=${MOLDS_VERSION:-}
    if [ -z "$version" ]; then
        release_url=$(curl -fsSL -o /dev/null -w '%{url_effective}' "$repo/releases/latest")
        version=${release_url##*/}
    fi
    case "$version" in
        v[0-9]*) ;;
        *) echo "molds: expected a release tag such as v0.4.2" >&2; exit 1 ;;
    esac
    case "$version" in
        *[!A-Za-z0-9._-]*) echo "molds: invalid release tag" >&2; exit 1 ;;
    esac
    base=$repo/releases/download/$version
    asset=molds-$target.tar.gz
    download_dir=$(mktemp -d)
    trap 'rm -rf "$download_dir"' EXIT
    trap 'exit 1' HUP INT TERM

    echo "Downloading molds $version for $target..."
    curl -fsSL -o "$download_dir/$asset" "$base/$asset"
    curl -fsSL -o "$download_dir/sha256sums.txt" "$base/sha256sums.txt"
    expected=$(awk -v asset="$asset" '
        $2 == asset && length($1) == 64 && $1 !~ /[^0-9A-Fa-f]/ { print tolower($1) }
    ' "$download_dir/sha256sums.txt")
    case "$os" in
        Linux) actual=$(sha256sum "$download_dir/$asset") ;;
        Darwin) actual=$(shasum -a 256 "$download_dir/$asset") ;;
    esac
    actual=${actual%% *}
    if [ -z "$expected" ] || [ "$actual" != "$expected" ]; then
        echo "molds: checksum verification failed; installation unchanged" >&2
        exit 1
    fi

    tar -xzf "$download_dir/$asset" -C "$download_dir" molds
    test "$("$download_dir/molds" --version)" = "molds ${version#v}"
    mkdir -p "$install_dir"
    test ! -d "$install_dir/molds"
    # Stage beside the destination so replacement is atomic even while molds is running.
    staged_binary=$(mktemp "$install_dir/.molds.XXXXXX")
    trap 'rm -rf "$download_dir"; rm -f "$staged_binary"' EXIT
    cp "$download_dir/molds" "$staged_binary"
    chmod 755 "$staged_binary"
    mv -f "$staged_binary" "$install_dir/molds"
    echo "Installed molds ${version#v} to $install_dir/molds"
    case ":$PATH:" in
        *":$install_dir:"*) ;;
        *) printf '\nAdd this directory to PATH in your shell profile:\n  export PATH="%s:$PATH"\n' "$install_dir" ;;
    esac
    printf '\nNext: molds init (or molds docs start)\n'
}

main
