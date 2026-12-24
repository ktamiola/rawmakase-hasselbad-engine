#!/bin/sh
# Creates the Python environment the bake runs in: Python 3.13 and
# spektrafilm pinned to one commit, so a bake is reproducible.
#
# spektrafilm is GPL-3.0 and runs here as a separate program; nothing of it
# is linked into or shipped with the extension. Its film profiles and the
# LUTs baked from them are CC BY-SA 4.0 (SPEKTRAFILM_LICENSE.txt in its
# repository); the generated cubes carry the required credit.
set -eu
cd "$(dirname "$0")"

SPEKTRAFILM_REV=3bb2c2d2801ff68b92019cf1dbcbb133d60832bc  # main, v0.3.4, 2026-06-06

uv venv --python 3.13 .venv
uv pip install --python .venv/bin/python \
    "spektrafilm @ git+https://github.com/andreavolpato/spektrafilm@${SPEKTRAFILM_REV}"
.venv/bin/python -c "import spektrafilm; print('spektrafilm ok')"
