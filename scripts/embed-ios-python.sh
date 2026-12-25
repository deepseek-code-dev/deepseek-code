#!/usr/bin/env bash
# Xcode build phase: puts CPython into the iOS app. iOS loads code only from
# signed frameworks, so every extension module becomes one, with the tools that
# come with python.org's package. `PYTHON_IOS_URL` can name a mirror.
set -euo pipefail

version=3.15.3
sha256=0b397be1701f9a82169a0105fb726ec094b42cf0c8e8e53a0a23eb459481278e
url=${PYTHON_IOS_URL:-https://www.python.org/ftp/python/$version/python-$version-iOS-XCframework.tar.gz}

root=$(cd "$(dirname "$0")/.." && pwd)
store=$root/target/ios-python/$version
if [ ! -d "$store" ]; then
    rm -rf "$store.part"
    mkdir -p "$store.part"
    curl -fL --retry 3 -o "$store.part/python.tar.gz" "$url"
    echo "$sha256  $store.part/python.tar.gz" | shasum -a 256 -c -
    tar -xzf "$store.part/python.tar.gz" -C "$store.part" Python.xcframework
    rm "$store.part/python.tar.gz"
    mv "$store.part" "$store"
fi

# The tools take a path relative to PROJECT_DIR. ds-go's project uses this script too.
export PROJECT_DIR=$root
framework=target/ios-python/$version/Python.xcframework
source "$root/$framework/build/utils.sh"
case $EFFECTIVE_PLATFORM_NAME in
    -iphonesimulator) slice=ios-arm64_x86_64-simulator ;;
    *) slice=ios-arm64 ;;
esac
# The simulator needs no identity.
export EXPANDED_CODE_SIGN_IDENTITY=${EXPANDED_CODE_SIGN_IDENTITY:--}
export EXPANDED_CODE_SIGN_IDENTITY_NAME=${EXPANDED_CODE_SIGN_IDENTITY_NAME:--}

home=$CODESIGNING_FOLDER_PATH/python
library=python/lib/python${version%.*}
rm -rf "$home"
mkdir -p "$CODESIGNING_FOLDER_PATH/$library" "$CODESIGNING_FOLDER_PATH/Frameworks"
rsync -a --exclude test --exclude idlelib --exclude tkinter --exclude turtledemo --exclude __pycache__ \
    "$root/$framework/lib/python${version%.*}/" "$CODESIGNING_FOLDER_PATH/$library/"
rsync -a "$root/$framework/$slice/lib-$ARCHS/python${version%.*}/" "$CODESIGNING_FOLDER_PATH/$library/"
unzip -p "$CODESIGNING_FOLDER_PATH/$library"/ensurepip/_bundled/pip-*.whl pip/_vendor/certifi/cacert.pem >"$home/cacert.pem"
process_dylibs "$framework" "$library/lib-dynload"

rsync -a --delete --exclude Headers --exclude include "$root/$framework/$slice/Python.framework" "$CODESIGNING_FOLDER_PATH/Frameworks/"
codesign --force --sign "$EXPANDED_CODE_SIGN_IDENTITY" --timestamp=none "$CODESIGNING_FOLDER_PATH/Frameworks/Python.framework"
