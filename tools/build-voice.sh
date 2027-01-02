#!/bin/sh
set -eu
test "$(uname -m)" = x86_64
archive=target/voice-python.tar.gz
curl -fsSL --retry 3 'https://github.com/astral-sh/python-build-standalone/releases/download/20261215/cpython-3.12.16%2B20261215-x86_64-unknown-linux-gnu-install_only_stripped.tar.gz' -o "$archive"
echo "482ab7e324d42b0701f9ae88a8a86e9591b84a9a89d69e91d760796474609aad  $archive" | sha256sum -c -
mkdir -p voice-runtime
tar -xzf "$archive" -C voice-runtime
py=voice-runtime/python/bin/python3.12
"$py" -m pip install --only-binary=:all: -r voice-requirements.txt
"$py" voice.py --prepare
"$py" -c 'import voice; voice.load_model()'
